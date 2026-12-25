//! Session titles, written in the background after a session's first
//! exchange so lists show what each conversation was about.
//!
//! One short model call, off the reply's path: the provider's cheaper side
//! model when it has one (`OSCAR_AUX_MODEL` overrides it), else the chat's
//! own model; a failure with the side model is tried once with the chat's.
//! A title is only written while the session has none, so a title set with
//! `/title`, `!title` or `oscar sessions rename` is never replaced.
//! `session_titles = off` turns the whole thing off.

use crate::{Cfg, Source};
use oscar_core::{CompletionRequest, Message, Provider, Role};
use oscar_state::Store;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Characters of the first message handed to the model.
const INPUT_CHARS: usize = 1000;
/// Characters of the first reply handed to the model.
const REPLY_CHARS: usize = 400;
/// The longest title kept; a longer one is cut at a word.
pub const MAX_TITLE_CHARS: usize = 60;
/// More words than this is an answer, not a title.
const MAX_TITLE_WORDS: usize = 12;
/// A title call that takes longer is abandoned.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
/// Tokens a title's answer takes at most; the model may think first (see
/// [`oscar_core::with_thinking_room`]).
const ANSWER_TOKENS: u32 = 300;

const PROMPT: &str = "\
You name chat sessions so they can be found again in a list. Read the opening of the \
conversation and write a title for it.\n\
Rules:\n\
- 3 to 7 words, sentence case.\n\
- Say what the user wants done or asked about, not that they asked.\n\
- Keep file names, numbers, error codes and technical terms exact.\n\
- No quotes, no trailing punctuation, no \"Title:\" prefix.\n\
- Never answer the message: name it.\n\
- Use the language the user wrote in.\n\
Reply with JSON only: {\"title\": \"...\"}";

/// Whether titles are written (`session_titles`, default on).
pub fn enabled(cfg: &Cfg) -> bool {
    crate::connectors::Lookup::load(&cfg.home)
        .get("OSCAR_SESSION_TITLES")
        .map(|v| {
            !matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "0" | "off" | "false" | "no"
            )
        })
        .unwrap_or(true)
}

/// Sessions being titled now, so two turns never title one session twice.
fn in_flight() -> &'static Mutex<HashSet<String>> {
    static SET: std::sync::OnceLock<Mutex<HashSet<String>>> = std::sync::OnceLock::new();
    SET.get_or_init(Default::default)
}

/// Running title calls, for [`settle`].
fn handles() -> &'static Mutex<Vec<tokio::task::JoinHandle<()>>> {
    static HANDLES: std::sync::OnceLock<Mutex<Vec<tokio::task::JoinHandle<()>>>> =
        std::sync::OnceLock::new();
    HANDLES.get_or_init(Default::default)
}

/// Told the title once it is written.
pub type Notify = Arc<dyn Fn(String) + Send + Sync>;

/// The first user message and the first reply with text, when the session
/// has both and no title yet.
fn opening(store: &Store, session: &str) -> Option<(String, String)> {
    if store.session_title(session).ok()?.is_some() {
        return None;
    }
    let messages = store.messages(session).ok()?;
    let user = messages
        .iter()
        .find(|m| m.role == Role::User && !m.content.trim().is_empty())?;
    let reply = messages
        .iter()
        .find(|m| m.role == Role::Assistant && !m.content.trim().is_empty())?;
    Some((user.content.clone(), reply.content.clone()))
}

/// After a turn: title the session in the background if it has its first
/// exchange and no title. Never waits, never fails the turn.
pub fn after_turn(
    cfg: &Cfg,
    provider: Arc<dyn Provider>,
    model: &str,
    store: &Arc<Mutex<Store>>,
    session: &str,
    notify: Option<Notify>,
) {
    if !enabled(cfg) {
        return;
    }
    let Some((first, reply)) = store.lock().ok().and_then(|s| opening(&s, session)) else {
        return;
    };
    let fresh = in_flight()
        .lock()
        .map(|mut set| set.insert(session.to_string()))
        .unwrap_or(false);
    if !fresh {
        return;
    }
    let candidates = models(cfg, provider, model);
    let (store, session) = (store.clone(), session.to_string());
    let handle = tokio::spawn(async move {
        let mut title = None;
        for (provider, model) in candidates {
            match generate(provider.as_ref(), &model, &first, &reply).await {
                Ok(found) => {
                    title = Some(found);
                    break;
                }
                Err(e) => tracing::debug!(session, model, "no title from this model: {e}"),
            }
        }
        let written = title.filter(|title| {
            store
                .lock()
                .ok()
                .and_then(|s| s.set_title_if_unset(&session, title).ok())
                .unwrap_or(false)
        });
        if let Ok(mut set) = in_flight().lock() {
            set.remove(&session);
        }
        if let (Some(title), Some(notify)) = (written, notify) {
            notify(title);
        }
    });
    if let Ok(mut list) = handles().lock() {
        list.retain(|h| !h.is_finished());
        list.push(handle);
    }
}

/// Let running title calls finish, up to `limit` (before a chat exits).
pub async fn settle(limit: Duration) {
    let running: Vec<tokio::task::JoinHandle<()>> = handles()
        .lock()
        .map(|mut list| std::mem::take(&mut *list))
        .unwrap_or_default();
    if running.is_empty() {
        return;
    }
    let _ = tokio::time::timeout(limit, async {
        for handle in running {
            let _ = handle.await;
        }
    })
    .await;
}

/// Who writes the title, in order: the side model (`title_model`, else
/// `aux_model`, on any provider; else the provider's documented cheaper
/// model), then the chat's own model. The proposed next message
/// ([`crate::next_message`]) is written by the same.
pub(crate) fn models(
    cfg: &Cfg,
    provider: Arc<dyn Provider>,
    model: &str,
) -> Vec<(Arc<dyn Provider>, String)> {
    let mut out: Vec<(Arc<dyn Provider>, String)> = Vec::new();
    match crate::side_models::build(cfg, crate::side_models::Task::Title, true) {
        Some(Ok((side, built, _))) => {
            out.push((side, built));
            out.push((provider, model.to_string()));
            return out;
        }
        Some(Err(e)) => {
            crate::notes::warn_once(&format!(
                "the model for session titles (title_model, else aux_model) is unusable, \
                 another writes them: {e}"
            ));
        }
        None => {}
    }
    let side = crate::side_models::builtin(cfg, &cfg.settings);
    if let Some(side) = side.filter(|m| m != model) {
        let mut settings = cfg.settings.clone();
        settings.model = Some((side.clone(), Source::Flag("session titles")));
        match settings.build() {
            Ok((provider, built)) => out.push((Arc::from(provider), built)),
            Err(e) => tracing::debug!("side model {side} unusable for titles: {e}"),
        }
    }
    out.push((provider, model.to_string()));
    out
}

/// One title call. The opening goes in redacted.
pub async fn generate(
    provider: &dyn Provider,
    model: &str,
    first: &str,
    reply: &str,
) -> Result<String, String> {
    let clip = |text: &str, n: usize| -> String {
        oscar_core::redact(text.trim()).chars().take(n).collect()
    };
    let opening = format!(
        "The user wrote:\n{}\n\nThe assistant began its reply with:\n{}",
        clip(first, INPUT_CHARS),
        clip(reply, REPLY_CHARS)
    );
    let mut request =
        CompletionRequest::new(model, vec![Message::system(PROMPT), Message::user(opening)]);
    let cap = oscar_core::with_thinking_room(ANSWER_TOKENS);
    request.max_tokens = cap;
    request.temperature = 0.2;
    request.cache = false;
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let completion = tokio::time::timeout(CALL_TIMEOUT, provider.complete(request, tx))
        .await
        .map_err(|_| "timed out".to_string())?
        .map_err(|e| e.to_string())?;
    clean(&completion.message.content).ok_or_else(|| {
        if completion.cut_off() && completion.message.content.trim().is_empty() {
            format!("the reply was cut off at {cap} tokens before a title")
        } else {
            "no usable title in the reply".into()
        }
    })
}

/// The title in a model's reply: the `title` of a JSON object (fenced or
/// not), else the first line; quotes, a `Title:` prefix, markdown and the
/// trailing full stop removed, control characters dropped, at most
/// [`MAX_TITLE_CHARS`]. `None` for nothing usable or something that reads
/// as an answer rather than a title.
pub fn clean(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let from_json = raw
        .find('{')
        .zip(raw.rfind('}'))
        .filter(|(start, end)| start < end)
        .and_then(|(start, end)| serde_json::from_str::<serde_json::Value>(&raw[start..=end]).ok())
        .and_then(|v| v.get("title").and_then(|t| t.as_str()).map(str::to_string));
    let text = match from_json {
        Some(title) => title,
        None => raw
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("```"))?
            .to_string(),
    };
    let mut text: String = text
        .chars()
        .map(|c| if c.is_whitespace() { ' ' } else { c })
        .filter(|c| !c.is_control() && !crate::is_format_control(*c))
        .collect();
    text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    for prefix in ["title:", "title -", "session title:"] {
        if text.to_lowercase().starts_with(prefix) {
            text = text[prefix.len()..].trim().to_string();
        }
    }
    let text = text
        .trim_matches(|c: char| matches!(c, '"' | '\'' | '`' | '*' | '#' | '“' | '”' | '‘' | '’'))
        .trim()
        .trim_end_matches(['.', '。', '!', '?', ':', ';', ','])
        .trim()
        .to_string();
    if text.is_empty() || text.split_whitespace().count() > MAX_TITLE_WORDS {
        return None;
    }
    if text.chars().count() <= MAX_TITLE_CHARS {
        return Some(text);
    }
    // Cut at the last word that fits.
    let mut out = String::new();
    for word in text.split_whitespace() {
        if out.chars().count() + word.chars().count() + 1 > MAX_TITLE_CHARS {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        out = text.chars().take(MAX_TITLE_CHARS).collect();
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_come_out_of_json_or_plain_replies_clean() {
        assert_eq!(
            clean(r#"{"title": "Fix the deploy script"}"#).as_deref(),
            Some("Fix the deploy script")
        );
        assert_eq!(
            clean("```json\n{\"title\": \"Postgres pool exhaustion.\"}\n```").as_deref(),
            Some("Postgres pool exhaustion")
        );
        assert_eq!(
            clean("Title: \"Walrus migration plan\"").as_deref(),
            Some("Walrus migration plan")
        );
        assert_eq!(
            clean("**Rust lifetimes**\n").as_deref(),
            Some("Rust lifetimes")
        );
        assert_eq!(clean("  "), None);
        assert_eq!(clean(r#"{"title": ""}"#), None);
        // An answer is not a title.
        assert_eq!(
            clean(
                "Sure! To fix the login button you should first check the event handler and then \
                 look at the CSS rules for mobile screens"
            ),
            None
        );
        // Control and bidi characters never reach a list.
        assert_eq!(
            clean("Deploy\u{1b}[2J \u{202e}notes").as_deref(),
            Some("Deploy[2J notes")
        );
        // Long titles are cut at a word.
        let long =
            clean("Investigate intermittent failures in the nightly integration pipeline runner")
                .unwrap();
        assert!(long.chars().count() <= MAX_TITLE_CHARS, "{long}");
        assert!(long.starts_with("Investigate intermittent"));
        assert!(!long.ends_with(' '));
    }

    #[tokio::test]
    async fn a_title_is_written_once_from_the_opening() {
        struct Fixed(std::sync::Mutex<Vec<String>>);
        #[async_trait::async_trait]
        impl Provider for Fixed {
            fn name(&self) -> &str {
                "fixed"
            }
            async fn complete(
                &self,
                request: CompletionRequest,
                _sink: oscar_core::DeltaSink,
            ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
                let text = request
                    .messages
                    .iter()
                    .map(|m| m.content.clone())
                    .collect::<Vec<_>>()
                    .join("\n");
                self.0.lock().unwrap().push(text);
                Ok(oscar_core::Completion {
                    message: Message::assistant(r#"{"title": "Plan the walrus trip"}"#, vec![]),
                    usage: Default::default(),
                    stop: oscar_core::StopReason::EndTurn,
                })
            }
        }
        let provider = Fixed(Default::default());
        let title = generate(
            &provider,
            "m",
            "help me plan a trip with my walrus, key sk-abcdefghijklmnopqrstuvwxyz",
            "Sure, here is a plan",
        )
        .await
        .unwrap();
        assert_eq!(title, "Plan the walrus trip");
        let sent = provider.0.lock().unwrap().join("\n");
        assert!(sent.contains("plan a trip with my walrus"));
        assert!(
            !sent.contains("abcdefghijklmnopqrstuvwxyz"),
            "redacted: {sent}"
        );
    }

    /// A model that thinks this many tokens before it answers, its thinking
    /// counted against the request's cap: a cap it spends thinking leaves
    /// an empty reply, cut off.
    struct Thinks(u32);

    #[async_trait::async_trait]
    impl Provider for Thinks {
        fn name(&self) -> &str {
            "thinks"
        }
        async fn complete(
            &self,
            request: CompletionRequest,
            _sink: oscar_core::DeltaSink,
        ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
            let room = request.max_tokens >= self.0 + 100;
            Ok(oscar_core::Completion {
                message: Message::assistant(
                    if room {
                        r#"{"title": "Plan the walrus trip"}"#
                    } else {
                        ""
                    },
                    vec![],
                ),
                usage: Default::default(),
                stop: if room {
                    oscar_core::StopReason::EndTurn
                } else {
                    oscar_core::StopReason::MaxTokens
                },
            })
        }
    }

    #[tokio::test]
    async fn a_model_that_thinks_first_still_writes_the_title() {
        let title = generate(&Thinks(2_000), "m", "plan a walrus trip", "Sure")
            .await
            .unwrap();
        assert_eq!(title, "Plan the walrus trip");
        let err = generate(&Thinks(20_000), "m", "plan a walrus trip", "Sure")
            .await
            .unwrap_err();
        assert_eq!(err, "the reply was cut off at 3300 tokens before a title");
    }
}

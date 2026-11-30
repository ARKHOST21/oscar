//! Usage and limits: `oscar usage`, `/usage` in the chats and `!usage` in
//! the chat gateways.
//!
//! - this session: how full the context window is, how long it has run,
//!   tokens, and the cost split into input, output and cache reads (at the
//!   prices Oscar knows; "unknown" where it knows none);
//! - the provider account, where an API tells: OpenRouter's credits
//!   (`/credits`) and the key's limit (`/key`), and the rate limits the last
//!   responses reported (`x-ratelimit-*`, `anthropic-ratelimit-*`, the Codex
//!   backend's five-hour and weekly windows). Anything else is "unknown",
//!   never guessed.

use crate::config::Settings;
use anyhow::{Result, anyhow};
use oscar_providers::claude_code::SignIn;
use oscar_state::Store;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(clap::Args, Debug, Clone, Default)]
pub struct UsageArgs {
    /// The session: an id, a unique prefix or a title (default: the most
    /// recent one).
    #[arg(long, value_name = "SESSION")]
    pub session: Option<String>,
    /// Only what is known here; do not ask the provider for account limits.
    #[arg(long)]
    pub offline: bool,
}

/// Where the rate limits seen by the chats are kept between processes.
pub fn limits_file(home: &Path) -> PathBuf {
    home.join("cache").join("ratelimits.json")
}

/// Keep the rate limits this process saw for `oscar usage` (after a turn).
pub fn save_limits(home: &Path) {
    oscar_providers::ratelimit::save(&limits_file(home));
}

fn home_slot() -> &'static std::sync::OnceLock<PathBuf> {
    static HOME: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    &HOME
}

/// The home this process saves rate limits under (set once at start).
pub fn set_home(home: &Path) {
    let _ = home_slot().set(home.to_path_buf());
}

/// [`save_limits`] under the home set at start, if any.
pub fn save_limits_now() {
    if let Some(home) = home_slot().get() {
        save_limits(home);
    }
}

/// `1h 5m`, `3m 20s`, `42s`.
fn duration_words(secs: i64) -> String {
    let secs = secs.max(0);
    if secs >= 86_400 {
        format!("{}d {}h", secs / 86_400, (secs % 86_400) / 3600)
    } else if secs >= 3600 {
        format!("{}h {}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m {}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// `12,345`.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// The session's lines: context, duration, tokens, cost split. `context`
/// is (estimated tokens of the next request, the window when known);
/// `paid`: what paid for its Claude Code turns ([`paid_by`]).
pub fn session_lines(
    store: &Store,
    session: &str,
    context: Option<(u64, Option<u64>)>,
    paid: PaidBy,
) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    let info = store
        .resolve_session(session, &Default::default())
        .ok()
        .and_then(|r| match r {
            oscar_state::sessions::Resolved::One(info) => Some(*info),
            _ => None,
        });
    let started = info
        .as_ref()
        .and_then(|i| chrono::DateTime::parse_from_rfc3339(&i.created_at).ok());
    let duration = started
        .map(|s| duration_words(chrono::Utc::now().timestamp() - s.timestamp()))
        .unwrap_or_else(|| "unknown".into());
    lines.push(format!(
        "Session {session}: running {duration}{}",
        info.as_ref()
            .map(|i| format!(", {} messages", i.messages))
            .unwrap_or_default()
    ));
    lines.push(match context {
        Some((used, Some(window))) if window > 0 => format!(
            "Context: about {} of {} tokens ({}%)",
            thousands(used),
            thousands(window),
            (used.saturating_mul(100) / window).min(999)
        ),
        Some((used, None)) => format!("Context: about {} tokens (window unknown)", thousands(used)),
        _ => "Context: unknown".into(),
    });
    let rows = store.usage_by_model(session)?;
    let (mut prompt, mut completion, mut cached) = (0u64, 0u64, 0u64);
    let (mut input_cost, mut output_cost, mut cache_cost) = (0f64, 0f64, 0f64);
    let mut priced = false;
    let mut unpriced = Vec::new();
    for row in &rows {
        prompt += row.prompt;
        completion += row.completion;
        cached += row.cached;
        match oscar_core::price_for(&row.model) {
            Some(price) => {
                priced = true;
                let uncached = row.prompt.saturating_sub(row.cached) as f64;
                input_cost += uncached * price.input / 1_000_000.0;
                cache_cost += row.cached as f64 * price.cached_input / 1_000_000.0;
                output_cost += row.completion as f64 * price.output / 1_000_000.0;
            }
            None if row.prompt + row.completion > 0 => unpriced.push(if row.model.is_empty() {
                "(no model recorded)".to_string()
            } else {
                row.model.clone()
            }),
            None => {}
        }
    }
    lines.push(format!(
        "Tokens: {} in ({} of them cache reads), {} out",
        thousands(prompt),
        thousands(cached),
        thousands(completion)
    ));
    let fmt = oscar_core::format_usd;
    lines.push(if priced {
        format!(
            "Cost: {} — input {}, output {}, cache reads {}{}",
            fmt(input_cost + output_cost + cache_cost),
            fmt(input_cost),
            fmt(output_cost),
            fmt(cache_cost),
            if unpriced.is_empty() {
                String::new()
            } else {
                format!(" (unknown for {}: no price)", unpriced.join(", "))
            }
        )
    } else if unpriced.is_empty() {
        "Cost: nothing yet".into()
    } else {
        match paid {
            PaidBy::Plan => {
                "Cost: none per token: included in your Claude plan, whose usage limits apply"
                    .into()
            }
            PaidBy::Other(sign_in) => format!(
                "Cost: unknown (no price for {}): Claude Code signed in with {} for this \
                 session, not your Claude plan",
                unpriced.join(", "),
                sign_in.words()
            ),
            PaidBy::Unknown => format!(
                "Cost: unknown (no price for {}): how Claude Code signed in for this session \
                 was not recorded, so it is unknown whether your Claude plan or a key paid",
                unpriced.join(", ")
            ),
            PaidBy::Priced => format!("Cost: unknown (no price for {})", unpriced.join(", ")),
        }
    });
    if rows.len() > 1 {
        for row in &rows {
            lines.push(format!(
                "  {}: {} in, {} out",
                if row.model.is_empty() {
                    "?"
                } else {
                    &row.model
                },
                thousands(row.prompt),
                thousands(row.completion)
            ));
        }
    }
    Ok(lines)
}

/// Rate limits for `label`: this process's, else the ones saved by
/// another (with their age).
fn rate_limit_lines(home: &Path, label: &str) -> Option<Vec<String>> {
    let now = chrono::Utc::now().timestamp();
    let snap = oscar_providers::ratelimit::last(label)
        .or_else(|| oscar_providers::ratelimit::load(&limits_file(home)).remove(label))?;
    let lines = oscar_providers::ratelimit::describe(&snap, now);
    if lines.is_empty() {
        return None;
    }
    let age = now - snap.seen_at;
    let mut out = vec![format!(
        "Rate limits ({label}, from a response {} ago):",
        duration_words(age)
    )];
    out.extend(lines.into_iter().map(|l| format!("  {l}")));
    Some(out)
}

/// OpenRouter's credits and key limit, asked now.
async fn openrouter_lines(base: &str, key: &str) -> Vec<String> {
    let client = oscar_net::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();
    let get = |path: &str| {
        let url = format!("{}/{path}", base.trim_end_matches('/'));
        let request = client.get(url).bearer_auth(key);
        async move {
            let response = request.send().await.ok()?;
            if !response.status().is_success() {
                return None;
            }
            response
                .json::<serde_json::Value>()
                .await
                .ok()
                .map(|v| v["data"].clone())
        }
    };
    let mut out = Vec::new();
    let number = |v: &serde_json::Value| v.as_f64();
    match get("credits").await {
        Some(data) => match (number(&data["total_credits"]), number(&data["total_usage"])) {
            (Some(total), Some(used)) => out.push(format!(
                "OpenRouter credits: {} left ({} bought, {} used)",
                oscar_core::format_usd((total - used).max(0.0)),
                oscar_core::format_usd(total),
                oscar_core::format_usd(used)
            )),
            _ => out.push("OpenRouter credits: unknown (unexpected answer)".into()),
        },
        None => {
            out.push("OpenRouter credits: unknown (the credits endpoint did not answer)".into())
        }
    }
    if let Some(data) = get("key").await {
        match (number(&data["limit"]), number(&data["limit_remaining"])) {
            (Some(limit), Some(left)) if limit > 0.0 => out.push(format!(
                "This key: {} of {} left{}",
                oscar_core::format_usd(left),
                oscar_core::format_usd(limit),
                data["limit_reset"]
                    .as_str()
                    .map(|r| format!(", resets {r}"))
                    .unwrap_or_default()
            )),
            _ => {
                if let Some(used) = number(&data["usage"]) {
                    out.push(format!(
                        "This key: no spending limit; {} used",
                        oscar_core::format_usd(used)
                    ));
                }
            }
        }
    }
    out
}

/// The account lines for the provider of `settings`.
pub async fn account_lines(home: &Path, settings: &Settings, offline: bool) -> Vec<String> {
    let Some(label) = settings.provider_label() else {
        return vec!["Account limits: unknown (no provider configured)".into()];
    };
    let mut out = Vec::new();
    if settings.provider_id() == Some(oscar_providers::ProviderId::OpenRouter)
        && settings.custom.is_none()
    {
        match (settings.api_key(), offline) {
            (Some(key), false) => {
                let base = settings
                    .base
                    .as_ref()
                    .map(|(b, _)| b.clone())
                    .unwrap_or_else(|| "https://openrouter.ai/api/v1".into());
                out.extend(openrouter_lines(&base, key).await);
            }
            (Some(_), true) => out.push("OpenRouter credits: not asked (--offline)".into()),
            (None, _) => out.push("OpenRouter credits: unknown (no key)".into()),
        }
    }
    match rate_limit_lines(home, &label) {
        Some(lines) => out.extend(lines),
        None if out.is_empty() => out.push(format!(
            "Account limits: unknown ({label} reported none on the responses seen so far, and \
             has no API Oscar asks)"
        )),
        None => out.push(format!(
            "Rate limits: unknown (no response from {label} reported them yet)"
        )),
    }
    out
}

/// `/usage` in a chat: the session and the account.
pub async fn chat_report(
    home: &Path,
    settings: &Settings,
    store: &std::sync::Mutex<Store>,
    session: &str,
    context: Option<(u64, Option<u64>)>,
) -> String {
    let mut lines = match store.lock() {
        Ok(store) => {
            let paid = paid_by(&store, session, settings);
            session_lines(&store, session, context, paid).unwrap_or_else(|e| vec![e.to_string()])
        }
        Err(_) => vec!["usage: the session store is busy".into()],
    };
    lines.extend(account_lines(home, settings, false).await);
    lines.join("\n")
}

/// `oscar usage`.
pub async fn run(home: &Path, settings: &Settings, args: UsageArgs) -> Result<()> {
    let store = Store::open(home.join("oscar.db"))?;
    let session = match &args.session {
        Some(name) => match store.resolve_session(name, &Default::default())? {
            oscar_state::sessions::Resolved::One(info) => info.id,
            oscar_state::sessions::Resolved::Many(found) => {
                return Err(anyhow!(
                    "`{name}` matches {} sessions; use more of the id",
                    found.len()
                ));
            }
            oscar_state::sessions::Resolved::None => {
                return Err(anyhow!("no session matches `{name}`"));
            }
        },
        None => match crate::sessions_cmd::terminal_list(&store, 1)?
            .into_iter()
            .next()
        {
            Some(info) => info.id,
            None => String::new(),
        },
    };
    if session.is_empty() {
        println!("No sessions yet.");
    } else {
        let history = store.messages(&session).unwrap_or_default();
        let window = settings
            .model_id()
            .and_then(|model| window_of(home, settings, model));
        let context = Some((oscar_core::estimate_tokens(&history), window));
        let paid = paid_by(&store, &session, settings);
        for line in session_lines(&store, &session, context, paid)? {
            println!("{}", crate::visible_inline(&line));
        }
    }
    for line in account_lines(home, settings, args.offline).await {
        println!("{}", crate::visible_inline(&line));
    }
    Ok(())
}

/// Whether `settings` name Claude Code as the model.
fn is_claude_code(settings: &crate::config::Settings) -> bool {
    settings
        .provider_id()
        .is_some_and(|p| p.id() == oscar_providers::claude_code::ID)
}

/// The session setting that keeps how Claude Code signed in for a
/// session's turns ([`SignIn::name`]: a name, never a value).
const SIGN_IN_SETTING: &str = "claude_code_sign_in";

/// What paid for a session's Claude Code turns: as recorded when they ran,
/// not as the environment of whoever looks at the session would have it
/// (`oscar usage` in another shell, a gateway's session read from a
/// terminal).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaidBy {
    /// No Claude Code in it: turns have their model's price, or none.
    Priced,
    /// Claude Code, signed in with the Claude subscription: a plan.
    Plan,
    /// Claude Code, signed in another way (a key, a cloud): billed there.
    Other(SignIn),
    /// Claude Code, but how it signed in was not recorded (a session from
    /// before Oscar kept it).
    Unknown,
}

/// Keep with `session` how Claude Code signed in for it, when Claude Code
/// was started for it since the last time this was asked (each start says
/// it once). Called as a turn's usage is recorded.
pub(crate) fn remember_sign_in(store: &Store, session: &str) {
    if let Some(sign_in) = oscar_providers::claude_code::take_sign_in_used(session)
        && let Err(e) = store.set_session_setting(session, SIGN_IN_SETTING, Some(&sign_in.name()))
    {
        tracing::warn!("failed to record how Claude Code signed in: {e}");
    }
}

/// What paid for `session`'s Claude Code turns: what was recorded with it;
/// without a record, unknown when `settings` name Claude Code as the
/// model (never guessed from the environment of whoever asks).
pub(crate) fn paid_by(store: &Store, session: &str, settings: &Settings) -> PaidBy {
    let recorded = store
        .session_setting(session, SIGN_IN_SETTING)
        .ok()
        .flatten();
    match recorded.as_deref().map(SignIn::named) {
        Some(Some(sign_in)) if sign_in.is_subscription() => PaidBy::Plan,
        Some(Some(sign_in)) => PaidBy::Other(sign_in),
        Some(None) => PaidBy::Unknown,
        None if is_claude_code(settings) => PaidBy::Unknown,
        None => PaidBy::Priced,
    }
}

/// The cost part of a usage line for `session`: never "$0" for turns that
/// had no price, and "your Claude plan" only by what was recorded of how
/// Claude Code signed in for it ([`paid_by`]).
pub(crate) fn cost_words_of(
    store: &Store,
    session: &str,
    settings: &crate::config::Settings,
    cost: f64,
    unpriced: u64,
) -> String {
    match paid_by(store, session, settings) {
        PaidBy::Unknown if cost == 0.0 && unpriced > 0 => {
            "cost unknown (no price for these turns; how Claude Code signed in was not recorded)"
                .into()
        }
        paid => cost_words_as(cost, unpriced, paid == PaidBy::Plan),
    }
}

/// [`cost_words_of`]; `plan`: the turns ran on the user's Claude plan.
fn cost_words_as(cost: f64, unpriced: u64, plan: bool) -> String {
    if cost == 0.0 && plan {
        return "no per-token cost (your Claude plan)".into();
    }
    if cost == 0.0 && unpriced > 0 {
        return "cost unknown (no price for these turns)".into();
    }
    format!(
        "cost {}{}",
        oscar_core::format_usd(cost),
        if unpriced > 0 {
            " (some turns have no price)"
        } else {
            ""
        }
    )
}

/// A model's window as the catalogues tell it: the provider's own list,
/// models.dev, then the family (Claude Code's aliases as today's models).
fn window_of(home: &Path, settings: &Settings, model: &str) -> Option<u64> {
    let model = if is_claude_code(settings) {
        oscar_providers::claude_code::canonical(model)
    } else {
        model.to_string()
    };
    settings
        .target()
        .ok()
        .and_then(|t| crate::failover::context_window(settings, &t))
        .or_else(|| crate::catalogue::lookup(home, settings, &model).and_then(|(_, e)| e.context))
        .or_else(|| oscar_providers::limits::known(&model).context)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings_of(provider: &str) -> Settings {
        let dir = oscar_testkit::TempDir::new("usage-settings");
        let flags = crate::config::Flags {
            provider: Some(provider.into()),
            model: Some("m".into()),
            base_url: None,
        };
        let env = |k: &str| (k == "OPENAI_API_KEY").then(|| "x".to_string());
        Settings::resolve(
            &dir,
            &flags,
            &env,
            None,
            &crate::config::Credentials::default(),
        )
        .unwrap()
    }

    #[test]
    fn unpriced_turns_never_cost_nothing() {
        assert_eq!(
            cost_words_as(0.0, 3, false),
            "cost unknown (no price for these turns)"
        );
        assert_eq!(cost_words_as(0.25, 0, false), "cost $0.25");
        assert!(cost_words_as(0.25, 2, false).ends_with("(some turns have no price)"));
        // Claude Code on the subscription: a plan, no price.
        assert_eq!(
            cost_words_as(0.0, 3, true),
            "no per-token cost (your Claude plan)"
        );
        // A session without Claude Code in it, read with any settings
        // but Claude Code's: as for any model.
        let store = Store::in_memory().unwrap();
        store.create_session_with_id("s-api", "m", "/ws").unwrap();
        let api = settings_of("openai-compatible");
        assert_eq!(
            cost_words_of(&store, "s-api", &api, 0.0, 3),
            "cost unknown (no price for these turns)"
        );
        assert_eq!(cost_words_of(&store, "s-api", &api, 0.25, 0), "cost $0.25");
    }

    #[test]
    fn numbers_and_durations_read_well() {
        assert_eq!(thousands(1_234_567), "1,234,567");
        assert_eq!(thousands(12), "12");
        assert_eq!(duration_words(42), "42s");
        assert_eq!(duration_words(200), "3m 20s");
        assert_eq!(duration_words(3_900), "1h 5m");
    }

    #[test]
    fn session_usage_splits_the_cost() {
        let store = Store::in_memory().unwrap();
        store
            .create_session_with_id("s-usage", "claude-sonnet-4-6", "/ws")
            .unwrap();
        let usage = oscar_core::Usage {
            prompt_tokens: 1_000_000,
            completion_tokens: 100_000,
            cached_tokens: 500_000,
            ..Default::default()
        };
        store
            .record_model_usage("s-usage", Some("claude-sonnet-4-6"), usage, Some(1.0))
            .unwrap();
        store
            .record_model_usage(
                "s-usage",
                Some("some-unknown-model-x"),
                oscar_core::Usage {
                    prompt_tokens: 10,
                    completion_tokens: 5,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let lines = session_lines(
            &store,
            "s-usage",
            Some((50_000, Some(200_000))),
            PaidBy::Priced,
        )
        .unwrap();
        let text = lines.join("\n");
        assert!(
            text.contains("Context: about 50,000 of 200,000 tokens (25%)"),
            "{text}"
        );
        assert!(
            text.contains("Tokens: 1,000,010 in (500,000 of them cache reads)"),
            "{text}"
        );
        assert!(text.contains("input $"), "{text}");
        assert!(text.contains("cache reads $"), "{text}");
        assert!(text.contains("unknown for some-unknown-model-x"), "{text}");
        let none = session_lines(&store, "s-usage", None, PaidBy::Priced)
            .unwrap()
            .join("\n");
        assert!(none.contains("Context: unknown"), "{none}");
    }

    /// What paid for a session's Claude Code turns is what was recorded
    /// when they ran: whoever reads the session later, in whatever
    /// environment, is told that, and "unknown" where nothing was
    /// recorded (a session from before the record), never a guess.
    #[test]
    fn a_sessions_cost_goes_by_the_sign_in_recorded_with_it() {
        use oscar_providers::claude_code::Origin;
        let store = Store::in_memory().unwrap();
        let claude = settings_of("claude-code");
        let api = settings_of("openai-compatible");
        let turn = oscar_core::Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            ..Default::default()
        };
        let cost_line = |session: &str, settings: &Settings| {
            let paid = paid_by(&store, session, settings);
            session_lines(&store, session, None, paid)
                .unwrap()
                .into_iter()
                .find(|l| l.starts_with("Cost:"))
                .unwrap()
        };
        for session in ["s-old", "s-plan", "s-key", "s-newer"] {
            store
                .create_session_with_id(session, "sonnet", "/ws")
                .unwrap();
            store
                .record_model_usage(session, Some("sonnet"), turn, None)
                .unwrap();
        }
        // Nothing recorded: unknown on Claude Code, and for any other
        // model the line it always had.
        assert_eq!(paid_by(&store, "s-old", &claude), PaidBy::Unknown);
        let line = cost_line("s-old", &claude);
        assert!(
            line.contains("was not recorded") && !line.contains("included in your Claude plan"),
            "{line}"
        );
        assert_eq!(paid_by(&store, "s-old", &api), PaidBy::Priced);
        assert_eq!(
            cost_line("s-old", &api),
            "Cost: unknown (no price for sonnet)"
        );
        assert_eq!(
            cost_words_of(&store, "s-old", &claude, 0.0, 1),
            "cost unknown (no price for these turns; how Claude Code signed in was not recorded)"
        );

        // Recorded as a turn's usage is: what Claude Code was started
        // with for the session, by name.
        let started = |session: &str, sign_in: SignIn| {
            store
                .set_session_setting(session, SIGN_IN_SETTING, Some(&sign_in.name()))
                .unwrap();
        };
        started("s-plan", SignIn::Subscription);
        started("s-key", SignIn::ApiKey(Origin::Environment));
        for viewer in [&claude, &api] {
            assert_eq!(paid_by(&store, "s-plan", viewer), PaidBy::Plan);
            assert!(
                cost_line("s-plan", viewer).contains("included in your Claude plan"),
                "{}",
                cost_line("s-plan", viewer)
            );
            assert_eq!(
                cost_words_of(&store, "s-plan", viewer, 0.0, 1),
                "no per-token cost (your Claude plan)"
            );
            let line = cost_line("s-key", viewer);
            assert!(
                line.contains("no price for sonnet")
                    && line.contains("ANTHROPIC_API_KEY from the environment")
                    && line.contains("not your Claude plan"),
                "{line}"
            );
            assert_eq!(
                cost_words_of(&store, "s-key", viewer, 0.0, 1),
                "cost unknown (no price for these turns)"
            );
        }
        // A name a newer Oscar wrote: unknown, not a guess.
        store
            .set_session_setting(
                "s-newer",
                SIGN_IN_SETTING,
                Some("something_new/environment"),
            )
            .unwrap();
        assert_eq!(paid_by(&store, "s-newer", &api), PaidBy::Unknown);
        // The setting holds a name, nothing else.
        assert_eq!(
            store
                .session_setting("s-key", SIGN_IN_SETTING)
                .unwrap()
                .as_deref(),
            Some("api_key/environment")
        );
    }
}

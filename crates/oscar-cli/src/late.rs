//! A call nobody answered in time, in a chat: Oscar goes on without it, and
//! the question stays open.
//!
//! When a prompt runs out (`approval_timeout`), the chat gets the question
//! again with ✅ and ❌, and what it is about is kept in `gateway.db`, so it
//! still answers after a restart. A yes within [`OPEN_FOR`] starts a turn in
//! that conversation that makes the call, and allows exactly that call,
//! once:
//!
//! - the same tool, arguments and folder (kept as a digest, never as text);
//!   anything else asks as always;
//! - in the conversation that asked; after `!new` the question answers
//!   nothing;
//! - for [`RUN_WITHIN`] after the yes; then it asks again;
//! - from whoever may answer approvals, like any prompt.
//!
//! What is asked about every time (a payment card, a local file for an
//! untrusted server, a command not read to the end) is not kept open: the
//! same words may mean something else by then.

use crate::decisions::in_room;
use oscar_core::ApprovalPrompt;
use oscar_gateway::chat::{Offer, OfferStyle, Offers, Pick, Press, new_token};
use oscar_gateway::{Choice, Decision, LateCall, Ledger, Transport};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;

/// How long a question nobody answered in time stays open.
pub const OPEN_FOR: Duration = Duration::from_secs(24 * 3600);

/// How long after a late yes the call may still run without a question.
pub const RUN_WITHIN: Duration = Duration::from_secs(3600);

/// How long the platform gets to take the question.
const POST_WITHIN: Duration = Duration::from_secs(60);

/// The most characters of a call the question shows (the prompt above it
/// has all of it, or its file).
const SHOWN: usize = 600;

/// The kind of decision a late question is kept as.
const CALL: &str = "call";
const YES: &str = "yes";
const NO: &str = "no";

/// Exactly this call: its tool, folder and arguments.
pub fn call_id(prompt: &ApprovalPrompt) -> String {
    let mut hash = Sha256::new();
    for part in [
        prompt.tool.as_str(),
        prompt.workspace.as_deref().unwrap_or(""),
        prompt.detail.as_str(),
    ] {
        hash.update((part.len() as u64).to_le_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

fn until(from_now: Duration) -> i64 {
    chrono::Utc::now().timestamp() + from_now.as_secs() as i64
}

/// Keeps the questions of one conversation open.
pub struct LateAnswers {
    pub ledger: Arc<Ledger>,
    pub transport: Arc<dyn Transport>,
    pub platform: String,
    pub room: String,
    pub session: String,
    /// Whose conversation it is.
    pub sender: String,
}

impl LateAnswers {
    /// Whether a late yes covers `prompt` (used up by asking).
    pub fn allowed(&self, prompt: &ApprovalPrompt) -> bool {
        self.ledger.take_late_yes(&self.session, &call_id(prompt))
    }

    /// `prompt` is put before the person now: an older question about the
    /// same call is over.
    pub fn asked_again(&self, prompt: &ApprovalPrompt) {
        self.ledger
            .supersede_late_call(&self.session, &call_id(prompt));
    }

    /// Nobody answered `prompt` (its message is `asked`) within `wait`:
    /// say so with the question, still open. Returns what the model is
    /// told.
    pub async fn keep(
        &self,
        prompt: &ApprovalPrompt,
        name: &str,
        reason: Option<&str>,
        wait: Duration,
        asked: &str,
    ) -> String {
        let wait = oscar_gateway::spoken_wait(wait);
        let not_run = format!("⌛ No answer within {wait}: {name} was not run.");
        let late = LateCall {
            id: new_token('l'),
            platform: self.platform.clone(),
            room: self.room.clone(),
            session: self.session.clone(),
            sender: self.sender.clone(),
            call: call_id(prompt),
            tool: prompt.tool.clone(),
            shown: shown(&prompt.detail),
        };
        let kept = self.ledger.keep_late_call(&late, until(OPEN_FOR));
        let posted = match kept {
            Ok(()) => self.post(&late, &not_run, reason, asked).await,
            Err(e) => Err(e.to_string()),
        };
        match posted {
            Ok(()) => format!(
                "{}: nobody answered within {wait}, so it was not run. The question stays open \
                 in the chat for {}: if the user says yes later, you get a message and make the \
                 call then. Do not make it again now and do not look for a way around it. Go on \
                 with what does not need it, and end by saying what waits for the user's yes",
                oscar_gateway::RAN_OUT,
                oscar_gateway::spoken_wait(OPEN_FOR),
            ),
            Err(e) => {
                tracing::warn!("{}: a question was not kept open: {e}", self.platform);
                self.ledger.drop_late_call(&late.id);
                let _ =
                    tokio::time::timeout(POST_WITHIN, self.transport.notice(&self.room, &not_run))
                        .await;
                oscar_gateway::RAN_OUT.into()
            }
        }
    }

    async fn post(
        &self,
        late: &LateCall,
        not_run: &str,
        reason: Option<&str>,
        asked: &str,
    ) -> Result<(), String> {
        let offers = offers();
        let p = self.transport.command_prefix();
        let how = if self.transport.has_buttons() {
            format!("Press a button, or type {p}approve or {p}deny.")
        } else {
            format!("✅ run it · ❌ leave it (or type {p}approve or {p}deny)")
        };
        let reason = reason.map(|r| format!("{r}\n")).unwrap_or_default();
        let text = format!(
            "{not_run}\n{reason}{}\nYou can still answer for {}. A yes runs exactly this, once.\n\
             {how}",
            fenced(&late.shown),
            oscar_gateway::spoken_wait(OPEN_FOR),
        );
        let posting = self.transport.send_choices(&self.room, &text, &offers);
        let message = match tokio::time::timeout(POST_WITHIN, posting).await {
            Ok(Ok(message)) => message,
            Ok(Err(e)) => return Err(e.to_string()),
            Err(_) => return Err("the chat did not take the question in time".into()),
        };
        let decision = Decision {
            room: self.room.clone(),
            token: offers.token,
            kind: CALL.into(),
            items: vec![late.id.clone()],
        };
        self.ledger
            .remember_decision(&self.platform, &message, &decision)
            .map_err(|e| e.to_string())?;
        // The pills under the prompt itself cannot be taken back (Matrix):
        // they answer the same question. Its buttons are gone.
        if !self.transport.has_buttons() {
            let _ = self
                .ledger
                .remember_decision(&self.platform, asked, &decision);
        }
        Ok(())
    }
}

fn offers() -> Offers {
    let offer = |id: &str, label: &str, emoji: &str, style| Offer {
        id: id.into(),
        label: label.into(),
        emoji: Some(emoji.into()),
        style,
    };
    Offers {
        token: new_token('l'),
        options: vec![
            offer(YES, "✅ Run it", "✅", OfferStyle::Success),
            offer(NO, "❌ Leave it", "❌", OfferStyle::Danger),
        ],
    }
}

/// The call as the question shows it: secrets masked, and cut when long.
fn shown(detail: &str) -> String {
    let masked = oscar_core::redact(detail);
    if masked.chars().count() <= SHOWN {
        return masked;
    }
    let head: String = masked.chars().take(SHOWN).collect();
    format!("{head}\n… (all of it is in the prompt above)")
}

/// `text` in a fence nothing inside it can close.
fn fenced(text: &str) -> String {
    format!("```\n{}\n```", text.replace("```", "'''"))
}

/// What an answer to a late question comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Late {
    /// Answer `call`: allow it, or leave it.
    Answer { call: LateCall, allow: bool },
    /// It waits for no answer any more.
    Gone,
    /// A pill that is none of its choices.
    Ignored,
    /// Not a press on a late question.
    NotOurs,
}

/// What `press` answers, when it is on a late question of `platform`.
pub fn press(ledger: &Ledger, platform: &str, press: &Press) -> Late {
    let Some(decision) = ledger
        .decision(platform, &press.message)
        .filter(|d| d.kind == CALL && in_room(&d.room, &press.room))
    else {
        return Late::NotOurs;
    };
    let allow = match &press.pick {
        Pick::Button { token, option } if *token == decision.token => match option.as_str() {
            YES => true,
            NO => false,
            _ => return Late::Ignored,
        },
        Pick::Button { .. } => return Late::NotOurs,
        Pick::Reaction { key } => match Choice::from_reaction(key) {
            Some(Choice::Once) => true,
            Some(Choice::Deny) => false,
            // Only ever once: 🔁 and 📌 (pills of the prompt that ran out)
            // say more than a late yes gives.
            _ => return Late::Ignored,
        },
    };
    match decision.items.first().and_then(|id| ledger.late_call(id)) {
        Some(call) => Late::Answer { call, allow },
        None => Late::Gone,
    }
}

/// Answer `call`. `Ok`: what the turn a yes starts is told (`None` for a
/// no). `Err`: it was answered already, or ran out of time.
pub fn answer(ledger: &Ledger, call: &LateCall, allow: bool) -> Result<Option<String>, ()> {
    if !allow {
        return if ledger.drop_late_call(&call.id) {
            Ok(None)
        } else {
            Err(())
        };
    }
    if !ledger.allow_late_call(&call.id, until(RUN_WITHIN)) {
        return Err(());
    }
    Ok(Some(format!(
        "[The user's late answer to a call of yours in this conversation that nobody approved in \
         time and that did not run. They now allow it, once: {}\n{}\nMake that call now, exactly \
         as it was (a changed one asks them again), unless what happened since makes it wrong. \
         Then tell them briefly what came of it.]",
        call.tool,
        fenced(&call.shown)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(detail: &str) -> ApprovalPrompt {
        ApprovalPrompt {
            tool: "bash".into(),
            phrase: "dangerous: recursive delete — a human must approve".into(),
            detail: detail.into(),
            depth: 0,
            dangerous: true,
            workspace: Some("/ws".into()),
        }
    }

    #[derive(Default)]
    struct Chat {
        posted: std::sync::Mutex<Vec<String>>,
        refuses: bool,
    }

    #[async_trait::async_trait]
    impl Transport for Chat {
        async fn send(&self, _: &str, text: &str) -> Result<String, oscar_gateway::GatewayError> {
            let mut posted = self.posted.lock().unwrap();
            posted.push(text.to_string());
            Ok(format!("late-{}", posted.len()))
        }
        async fn send_choices(
            &self,
            room: &str,
            text: &str,
            _: &Offers,
        ) -> Result<String, oscar_gateway::GatewayError> {
            if self.refuses {
                return Err(oscar_gateway::GatewayError::Db("no choices".into()));
            }
            self.send(room, text).await
        }
    }

    fn keeper(dir: &std::path::Path, chat: Arc<Chat>) -> LateAnswers {
        LateAnswers {
            ledger: Arc::new(Ledger::open(dir.join("gateway.db")).unwrap()),
            transport: chat,
            platform: "matrix".into(),
            room: "!r".into(),
            session: "s".into(),
            sender: "@alice".into(),
        }
    }

    fn pill(message: &str, key: &str) -> Press {
        Press {
            room: "!r".into(),
            sender: "@alice".into(),
            message: message.into(),
            pick: Pick::Reaction { key: key.into() },
            handle: String::new(),
            roles: Vec::new(),
        }
    }

    #[tokio::test]
    async fn a_late_yes_allows_exactly_that_call_once() {
        let dir = oscar_testkit::TempDir::new("late-yes");
        let chat = Arc::new(Chat::default());
        let late = keeper(&dir, chat.clone());
        let call = prompt("rm -rf old-builds");
        let told = late
            .keep(
                &call,
                "bash",
                Some("⚠️ why"),
                Duration::from_secs(300),
                "asked",
            )
            .await;
        assert!(told.starts_with("approval timed out: "), "{told}");
        let said = chat.posted.lock().unwrap()[0].clone();
        assert!(
            said.starts_with("⌛ No answer within 5 min: bash was not run.\n⚠️ why\n```\nrm -rf"),
            "{said}"
        );
        assert!(said.contains("You can still answer for 24 h."), "{said}");
        assert!(!late.allowed(&call), "nothing is allowed before the yes");

        // It answers from the database alone (after a restart), on the
        // question and on the prompt whose pills stay.
        let ledger = Ledger::open(dir.join("gateway.db")).unwrap();
        assert_eq!(
            press(&ledger, "matrix", &pill("late-1", "🔁")),
            Late::Ignored
        );
        assert_eq!(
            press(&ledger, "matrix", &pill("other", "✅")),
            Late::NotOurs
        );
        assert_eq!(
            press(&ledger, "telegram", &pill("late-1", "✅")),
            Late::NotOurs
        );
        assert_eq!(
            press(&ledger, "matrix", &pill("asked", "✅")),
            press(&ledger, "matrix", &pill("late-1", "✅"))
        );
        let Late::Answer { call: found, allow } = press(&ledger, "matrix", &pill("late-1", "✅"))
        else {
            panic!("it answers");
        };
        assert!(allow);
        let turn = answer(&ledger, &found, true).unwrap().unwrap();
        assert!(turn.contains("rm -rf old-builds"), "{turn}");
        // Answered once.
        assert_eq!(answer(&ledger, &found, true), Err(()));
        assert_eq!(answer(&ledger, &found, false), Err(()));
        assert_eq!(press(&ledger, "matrix", &pill("late-1", "✅")), Late::Gone);

        // Exactly that call, there, once.
        assert!(!late.allowed(&prompt("rm -rf old-builds /srv")));
        let mut elsewhere = call.clone();
        elsewhere.workspace = Some("/other".into());
        assert!(!late.allowed(&elsewhere));
        let other = LateAnswers {
            session: "another".into(),
            ..keeper(&dir, chat.clone())
        };
        assert!(!other.allowed(&call));
        assert!(late.allowed(&call));
        assert!(!late.allowed(&call), "a second run asks again");
    }

    #[tokio::test]
    async fn a_no_a_newer_question_and_time_close_it() {
        let dir = oscar_testkit::TempDir::new("late-no");
        let late = keeper(&dir, Arc::new(Chat::default()));
        let (call, wait) = (prompt("rm -rf a"), Duration::from_secs(300));
        let open = || late.ledger.late_calls("s");

        late.keep(&call, "bash", None, wait, "m").await;
        assert_eq!(answer(&late.ledger, &open()[0], false), Ok(None));
        assert!(open().is_empty() && !late.allowed(&call));

        // Asked again: the older question is over.
        late.keep(&call, "bash", None, wait, "m").await;
        let first = open().remove(0);
        late.asked_again(&call);
        assert_eq!(answer(&late.ledger, &first, true), Err(()));
        late.keep(&call, "bash", None, wait, "m").await;
        late.keep(&call, "bash", None, wait, "m").await;
        assert_eq!(open().len(), 1, "one open question per call");

        // Past its time: neither the question nor the yes counts.
        let now = chrono::Utc::now().timestamp();
        let mut old = open().remove(0);
        old.id = "lold".into();
        late.ledger.keep_late_call(&old, now - 1).unwrap();
        assert!(open().is_empty());
        assert_eq!(answer(&late.ledger, &old, true), Err(()));
        late.ledger.keep_late_call(&old, now + 60).unwrap();
        assert!(late.ledger.allow_late_call("lold", now - 1));
        assert!(!late.allowed(&call));
    }

    #[tokio::test]
    async fn a_chat_that_takes_no_choices_gets_the_plain_note_and_a_denial() {
        let dir = oscar_testkit::TempDir::new("late-refused");
        let chat = Arc::new(Chat {
            refuses: true,
            ..Chat::default()
        });
        let late = keeper(&dir, chat.clone());
        let told = late
            .keep(
                &prompt("rm -rf a"),
                "bash",
                None,
                Duration::from_secs(300),
                "m",
            )
            .await;
        assert_eq!(told, "approval timed out");
        assert_eq!(
            chat.posted.lock().unwrap().as_slice(),
            ["⌛ No answer within 5 min: bash was not run."]
        );
        assert!(late.ledger.late_calls("s").is_empty());
    }

    #[test]
    fn a_question_keeps_no_secret_and_no_way_out_of_its_fence() {
        let long = "x".repeat(SHOWN + 10);
        assert!(shown(&long).ends_with("(all of it is in the prompt above)"));
        assert_eq!(fenced("a ``` b").matches("```").count(), 2);
        let masked = shown("curl -H 'Authorization: Bearer made-up-value'");
        assert!(!masked.contains("made-up"), "{masked}");
    }
}

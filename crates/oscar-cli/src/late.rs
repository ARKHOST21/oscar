//! A call nobody answered in time, in a chat: Oscar goes on without it, and
//! the question stays open.
//!
//! When a prompt runs out (`approval_timeout`), the chat gets the question
//! again with ✅, 🔁 and ❌, and what it is about is kept in `gateway.db`, so it
//! still answers after a restart. A yes within [`OPEN_FOR`] starts a turn in
//! that conversation that makes the call, and allows exactly that call,
//! once (🔁 also allows what the prompt offered "for this session", as an
//! answer in time does; see [`KeptGrants`]):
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
use oscar_gateway::{Choice, Decision, LateCall, Ledger, SessionYes, Transport};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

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
const SESSION: &str = "session";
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
    hex(hash)
}

fn hex(hash: Sha256) -> String {
    hash.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// What a grant's kind is kept as: it can hold a whole command.
fn kind_id(kind: &str) -> String {
    hex(Sha256::new().chain_update(kind))
}

fn millis(at: SystemTime) -> i64 {
    at.duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

fn time(millis: i64) -> SystemTime {
    UNIX_EPOCH + Duration::from_millis(millis.max(0) as u64)
}

/// The grants "for this session" of one conversation, in `gateway.db`: a
/// restart of the gateway does not end the conversation, so it does not end
/// them either.
pub struct KeptGrants {
    pub ledger: Arc<Ledger>,
    pub platform: String,
    /// The lane the conversation belongs to ([`forget_ended`]).
    pub lane: String,
    pub session: String,
}

impl std::fmt::Debug for KeptGrants {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "KeptGrants({})", self.session)
    }
}

impl oscar_approval::session::KeepsGrants for KeptGrants {
    fn keep(&self, kind: &str, given: SystemTime, ends: Option<SystemTime>) {
        let times = (millis(given), ends.map(millis));
        if let Err(e) = self.ledger.keep_grants(
            &self.platform,
            &self.lane,
            &self.session,
            &[kind_id(kind)],
            times,
        ) {
            tracing::warn!(
                "{}: a session approval is not kept over a restart: {e}",
                self.platform
            );
        }
    }

    fn kept(&self, kind: &str) -> Option<(SystemTime, Option<SystemTime>)> {
        let (given, ends) = self.ledger.grant(&self.session, &kind_id(kind))?;
        Some((time(given), ends.map(time)))
    }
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
            session_yes: session_yes(prompt),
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
        let session = late.session_yes.as_ref();
        let offers = offers(session.is_some());
        let p = self.transport.command_prefix();
        let typed = match session {
            Some(_) => format!("type {p}approve, {p}approve session or {p}deny"),
            None => format!("type {p}approve or {p}deny"),
        };
        let how = match (self.transport.has_buttons(), session) {
            (true, _) => format!("Press a button, or {typed}."),
            (false, Some(_)) => {
                format!(
                    "✅ run it · 🔁 run it and allow it for the session · ❌ leave it (or {typed})"
                )
            }
            (false, None) => format!("✅ run it · ❌ leave it (or {typed})"),
        };
        let more = session
            .map(|yes| format!(" 🔁 also allows {}.", yes.covers))
            .unwrap_or_default();
        let reason = reason.map(|r| format!("{r}\n")).unwrap_or_default();
        let text = format!(
            "{not_run}\n{reason}{}\nYou can still answer for {}. A yes runs exactly this, once.{more}\n\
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

/// What "for this session" would allow for `prompt`; `None` where it is not
/// offered.
fn session_yes(prompt: &ApprovalPrompt) -> Option<SessionYes> {
    let offer = oscar_approval::SessionAllows::default().offer(prompt)?;
    let kinds = oscar_approval::SessionAllows::kinds(prompt)?;
    Some(SessionYes {
        kinds: kinds.iter().map(|kind| kind_id(kind)).collect(),
        covers: offer.to_string(),
        minutes: offer.minutes,
    })
}

fn offers(session: bool) -> Offers {
    let offer = |id: &str, label: &str, emoji: &str, style| Offer {
        id: id.into(),
        label: label.into(),
        emoji: Some(emoji.into()),
        style,
    };
    let mut options = vec![offer(YES, "✅ Run it", "✅", OfferStyle::Success)];
    if session {
        options.push(offer(
            SESSION,
            "🔁 Allow for this session",
            "🔁",
            OfferStyle::Primary,
        ));
    }
    options.push(offer(NO, "❌ Leave it", "❌", OfferStyle::Danger));
    Offers {
        token: new_token('l'),
        options,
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
    /// Answer `call`: allow it (once or for the session), or leave it.
    Answer { call: Box<LateCall>, choice: Choice },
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
    let choice = match &press.pick {
        Pick::Button { token, option } if *token == decision.token => match option.as_str() {
            YES => Choice::Once,
            SESSION => Choice::Session,
            NO => Choice::Deny,
            _ => return Late::Ignored,
        },
        Pick::Button { .. } => return Late::NotOurs,
        Pick::Reaction { key } => match Choice::from_reaction(key) {
            Some(choice) => choice,
            None => return Late::Ignored,
        },
    };
    match decision.items.first().and_then(|id| ledger.late_call(id)) {
        Some(call) => Late::Answer {
            call: Box::new(call),
            choice,
        },
        None => Late::Gone,
    }
}

/// Answer `call` of the conversation of `lane`. `Ok`: what the chat is
/// told, and what the turn a yes starts is told (`None` for a no). `Err`:
/// it was answered already, or ran out of time.
///
/// "For this session" gives the grant the question offered. Where it
/// offered none, and for "always" (📌, a pill of the prompt that ran out),
/// a yes allows the call once, as in a prompt that did not offer them.
pub fn answer(
    ledger: &Ledger,
    lane: &str,
    call: &LateCall,
    choice: Choice,
) -> Result<(&'static str, Option<String>), ()> {
    if choice == Choice::Deny {
        return if ledger.drop_late_call(&call.id) {
            Ok(("❌ Not run.", None))
        } else {
            Err(())
        };
    }
    if !ledger.allow_late_call(&call.id, until(RUN_WITHIN)) {
        return Err(());
    }
    let session = call.session_yes.as_ref().filter(|yes| {
        choice == Choice::Session && {
            let given = millis(SystemTime::now());
            let ends = yes.minutes.map(|minutes| given + minutes as i64 * 60_000);
            let kept = ledger.keep_grants(
                &call.platform,
                lane,
                &call.session,
                &yes.kinds,
                (given, ends),
            );
            if let Err(e) = &kept {
                tracing::warn!(
                    "{}: a late yes for the session counts once only: {e}",
                    call.platform
                );
            }
            kept.is_ok()
        }
    });
    let (note, how) = match session {
        Some(yes) => {
            // The grant covers the call: no second yes is left behind.
            ledger.take_late_yes(&call.session, &call.call);
            (
                "🔁 Allowed for this session.",
                format!("it, and {}", yes.covers),
            )
        }
        None => ("✅ Allowed once.", "it, once".to_string()),
    };
    Ok((
        note,
        Some(format!(
            "[The user's late answer to a call of yours in this conversation that nobody approved \
             in time and that did not run. They now allow {how}: {}\n{}\nMake that call now, \
             exactly as it was (a changed one may ask them again), unless what happened since \
             makes it wrong. Then tell them briefly what came of it.]",
            call.tool,
            fenced(&call.shown)
        )),
    ))
}

/// Forget the grants of `platform`'s conversations that ended before this
/// process: `current` is the one a lane is in now.
pub fn forget_ended(ledger: &Ledger, platform: &str, current: impl Fn(&str) -> Option<String>) {
    let goes_on = |lane: &str, session: &str| current(lane).as_deref() == Some(session);
    if let Err(e) = ledger.retain_grants(platform, goes_on) {
        tracing::warn!("{platform}: session approvals of ended conversations stay: {e}");
    }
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
            press(&ledger, "matrix", &pill("late-1", "🎉")),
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
        let Late::Answer {
            call: found,
            choice,
        } = press(&ledger, "matrix", &pill("late-1", "✅"))
        else {
            panic!("it answers");
        };
        assert_eq!(choice, Choice::Once);
        let (note, turn) = answer(&ledger, "!r", &found, choice).unwrap();
        assert_eq!(note, "✅ Allowed once.");
        assert!(turn.unwrap().contains("rm -rf old-builds"));
        // Answered once.
        for again in [Choice::Once, Choice::Session, Choice::Deny] {
            assert_eq!(answer(&ledger, "!r", &found, again), Err(()));
        }
        assert!(!grants(&dir, "s").covers(&call), "once is no grant");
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

    /// The grants of `session`, as a gateway started now has them.
    fn grants(dir: &std::path::Path, session: &str) -> oscar_approval::SessionAllows {
        oscar_approval::SessionAllows::kept_by(Arc::new(KeptGrants {
            ledger: Arc::new(Ledger::open(dir.join("gateway.db")).unwrap()),
            platform: "matrix".into(),
            lane: "!r".into(),
            session: session.into(),
        }))
    }

    #[tokio::test]
    async fn a_late_yes_for_the_session_gives_what_the_prompt_offered() {
        let dir = oscar_testkit::TempDir::new("late-session");
        let chat = Arc::new(Chat::default());
        let late = keeper(&dir, chat.clone());
        let (call, wait) = (prompt("rm -rf old-builds"), Duration::from_secs(300));
        // The conversation runs already: the grant reaches it.
        let running = grants(&dir, "s");
        assert!(!running.covers(&call));
        late.keep(&call, "bash", None, wait, "asked").await;
        let said = chat.posted.lock().unwrap()[0].clone();
        assert!(
            said.contains(
                "A yes runs exactly this, once. 🔁 also allows recursive delete for the rest of \
                 the session.\n"
            ),
            "{said}"
        );
        // On the question, and on the pills of the prompt that ran out.
        let found = press(&late.ledger, "matrix", &pill("late-1", "🔁"));
        assert_eq!(found, press(&late.ledger, "matrix", &pill("asked", "🔁")));
        let Late::Answer {
            call: found,
            choice,
        } = found
        else {
            panic!("it answers");
        };
        let (note, turn) = answer(&late.ledger, "!r", &found, choice).unwrap();
        assert_eq!(note, "🔁 Allowed for this session.");
        let turn = turn.unwrap();
        assert!(
            turn.contains("allow it, and recursive delete for the rest of the session: bash"),
            "{turn}"
        );
        // The danger, in that conversation, after a restart too.
        let other = prompt("rm -rf dist");
        assert!(running.covers(&call) && running.covers(&other));
        assert!(grants(&dir, "s").covers(&other));
        assert!(!grants(&dir, "another").covers(&other));
        let mut another = other.clone();
        another.phrase =
            "dangerous: force push rewrites remote history — a human must approve".into();
        assert!(!running.covers(&another));
        assert!(!late.allowed(&call), "no second yes is left behind");

        // 📌 on a prompt that ran out, and 🔁 on a question kept before it
        // was offered: once.
        for (command, choice, before) in [
            ("rm -rf a", Choice::Always, false),
            ("rm -rf b", Choice::Session, true),
        ] {
            let late = LateAnswers {
                session: "once".into(),
                ..keeper(&dir, chat.clone())
            };
            late.keep(&prompt(command), "bash", None, wait, "m").await;
            let mut found = late.ledger.late_calls("once").remove(0);
            if before {
                found.session_yes = None;
            }
            let (note, _) = answer(&late.ledger, "!r", &found, choice).unwrap();
            assert_eq!(note, "✅ Allowed once.");
            assert!(!grants(&dir, "once").covers(&prompt(command)));
            assert!(late.allowed(&prompt(command)));
        }
    }

    /// A `gateway.db` from before 🔁 was offered: its open questions still
    /// answer, once.
    #[test]
    fn an_older_database_goes_on() {
        let dir = oscar_testkit::TempDir::new("late-older");
        let path = dir.join("gateway.db");
        let old = rusqlite::Connection::open(&path).unwrap();
        old.execute_batch(
            "CREATE TABLE late_calls (
                id TEXT PRIMARY KEY, platform TEXT NOT NULL, room TEXT NOT NULL,
                session TEXT NOT NULL, sender TEXT NOT NULL, call TEXT NOT NULL,
                tool TEXT NOT NULL, shown TEXT NOT NULL,
                allowed INTEGER NOT NULL DEFAULT 0, until INTEGER NOT NULL
             );
             INSERT INTO late_calls VALUES
                ('l1', 'matrix', '!r', 's', '@alice', 'c', 'bash', 'rm -rf a', 0, 99999999999);",
        )
        .unwrap();
        drop(old);
        let ledger = Ledger::open(&path).unwrap();
        let mut call = ledger.late_call("l1").expect("still open");
        assert_eq!(call.session_yes, None);
        let (note, _) = answer(&ledger, "!r", &call, Choice::Session).unwrap();
        assert_eq!(note, "✅ Allowed once.");
        assert!(ledger.take_late_yes("s", "c"));
        // And it keeps the new kind.
        call.id = "l2".into();
        call.session_yes = session_yes(&prompt("rm -rf a"));
        assert!(call.session_yes.is_some());
        ledger.keep_late_call(&call, until(OPEN_FOR)).unwrap();
        assert_eq!(ledger.late_call("l2"), Some(call));
    }

    #[test]
    fn grants_are_kept_until_their_conversation_or_their_time_ends() {
        let dir = oscar_testkit::TempDir::new("kept-grants");
        let call = prompt("rm -rf build");
        assert!(grants(&dir, "s").remember(&call));
        assert!(grants(&dir, "s").covers(&call), "after a restart");
        // No command, and no danger, is in the file.
        let mut routine = prompt("deploy --with a-made-up-secret");
        routine.phrase = "shell command requires approval".into();
        routine.dangerous = false;
        assert!(grants(&dir, "s").remember(&routine));
        assert!(grants(&dir, "s").covers(&routine));
        for file in std::fs::read_dir(dir.path()).unwrap() {
            let bytes = std::fs::read(file.unwrap().path()).unwrap();
            let text = String::from_utf8_lossy(&bytes);
            assert!(!text.contains("made-up-secret") && !text.contains("recursive delete"));
        }

        // Its time: counted from the answer, also over a restart.
        let ledger = Ledger::open(dir.join("gateway.db")).unwrap();
        let kinds: Vec<String> = oscar_approval::SessionAllows::kinds(&call)
            .unwrap()
            .iter()
            .map(|kind| kind_id(kind))
            .collect();
        let now = millis(SystemTime::now());
        for (given, ends, holds) in [
            (now - 60_000, Some(now + 60_000), true),
            (now - 60_000, Some(now - 1), false),
            (now - 60_000, None, true),
            // The clock was set back since.
            (now + 600_000, Some(now + 900_000), false),
        ] {
            ledger
                .keep_grants("matrix", "!r", "s", &kinds, (given, ends))
                .unwrap();
            assert_eq!(grants(&dir, "s").covers(&call), holds, "{given} {ends:?}");
        }

        // The conversation: what its lane is no longer in is forgotten, on
        // this platform.
        for (platform, lane, session) in [
            ("matrix", "!r", "old"),
            ("matrix", "!r", "s"),
            ("matrix", "!gone", "x"),
            ("telegram", "5", "t"),
        ] {
            ledger
                .keep_grants(platform, lane, session, &kinds, (now, None))
                .unwrap();
        }
        forget_ended(&ledger, "matrix", |lane| {
            (lane == "!r").then(|| "s".to_string())
        });
        for (session, stays) in [("old", false), ("s", true), ("x", false), ("t", true)] {
            assert_eq!(grants(&dir, session).covers(&call), stays, "{session}");
        }
    }

    #[tokio::test]
    async fn a_no_a_newer_question_and_time_close_it() {
        let dir = oscar_testkit::TempDir::new("late-no");
        let late = keeper(&dir, Arc::new(Chat::default()));
        let (call, wait) = (prompt("rm -rf a"), Duration::from_secs(300));
        let open = || late.ledger.late_calls("s");

        late.keep(&call, "bash", None, wait, "m").await;
        assert_eq!(
            answer(&late.ledger, "!r", &open()[0], Choice::Deny),
            Ok(("❌ Not run.", None))
        );
        assert!(open().is_empty() && !late.allowed(&call));

        // Asked again: the older question is over.
        late.keep(&call, "bash", None, wait, "m").await;
        let first = open().remove(0);
        late.asked_again(&call);
        assert_eq!(answer(&late.ledger, "!r", &first, Choice::Once), Err(()));
        late.keep(&call, "bash", None, wait, "m").await;
        late.keep(&call, "bash", None, wait, "m").await;
        assert_eq!(open().len(), 1, "one open question per call");

        // Past its time: neither the question nor the yes counts.
        let now = chrono::Utc::now().timestamp();
        let mut old = open().remove(0);
        old.id = "lold".into();
        late.ledger.keep_late_call(&old, now - 1).unwrap();
        assert!(open().is_empty());
        assert_eq!(answer(&late.ledger, "!r", &old, Choice::Session), Err(()));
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

//! Moving a live conversation between the terminal and a chat.
//!
//! `/handoff <platform> [room]` in the full-screen or the line chat hands
//! the session to a chat: a fresh thread where the platform has them (a
//! forum topic in a Telegram group, a thread in a Discord channel, a Matrix
//! thread), else the chat itself (a private chat with the owner, a home
//! channel). The session id stays the same and its history continues: the
//! chat's conversation is bound to it in the session store, so the gateway
//! (`oscar gateway serve`) answers the next message there with the whole
//! conversation so far. The terminal chat ends and says where it went.
//!
//! `!handoff cli` in the chat hands it back: the chat starts a new
//! conversation with its next message, and `oscar -r <id>` on the terminal
//! continues the session. Resuming a session that a chat holds takes it back
//! the same way.
//!
//! Rules that do not bend:
//! - only chats the owner may be reached in: the platform's home channel, a
//!   chat where an allowed user has talked to Oscar, an allowed user's
//!   private chat on Telegram (the same rule as `send_message`);
//! - the session keeps its approval mode (kept in the session's settings,
//!   read by whichever side holds it); dangerous commands still need a
//!   person on that side, in the chat as on the terminal;
//! - nothing about the session leaves except the opening message (its title
//!   and the last thing you asked, redacted like every reply).

use crate::targets::ChatTargets;
use crate::{ApproveMode, Cfg};
use oscar_cron::{Target, Targets};
use oscar_gateway::Transport;
use oscar_state::Store;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

/// The session setting that says where a session is held.
pub const SETTING: &str = "handoff";

/// The platforms a session can be handed to.
pub const PLATFORMS: [&str; 4] = ["telegram", "discord", "slack", "matrix"];

/// Where a session is, as its `handoff` setting records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// `telegram`, `discord`, `slack`, `matrix`, or `cli` (back on a terminal).
    pub platform: String,
    /// The chat (thread) it continues in; empty for `cli`.
    pub room: String,
    /// The conversations of `platform` bound to it (a chat, and the owner's
    /// own conversation there when the chat gives each person theirs).
    pub keys: Vec<String>,
    /// The approval mode it keeps: ask, auto, smart or never.
    pub approve: String,
    /// Where it came from: `tui`, `line`, or `<platform>:<room>`.
    pub from: String,
    /// When (RFC 3339).
    pub at: String,
}

impl Held {
    fn to_json(&self) -> Value {
        json!({
            "platform": self.platform,
            "room": self.room,
            "keys": self.keys,
            "approve": self.approve,
            "from": self.from,
            "at": self.at,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let text = |key: &str| value[key].as_str().map(str::to_string);
        Some(Self {
            platform: text("platform")?,
            room: text("room").unwrap_or_default(),
            keys: value["keys"]
                .as_array()
                .map(|keys| {
                    keys.iter()
                        .filter_map(|k| k.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            approve: text("approve")?,
            from: text("from").unwrap_or_default(),
            at: text("at").unwrap_or_default(),
        })
    }

    pub fn in_chat(&self) -> bool {
        self.platform != "cli"
    }

    /// `telegram chat 5`, `matrix room !r:x.org (a thread)`.
    pub fn place(&self) -> String {
        if !self.in_chat() {
            return "the terminal".into();
        }
        let word = if self.platform == "matrix" {
            "room"
        } else {
            "chat"
        };
        format!("{} {word} {}", self.platform, self.room)
    }
}

/// Where `session` is held, when it was ever handed over.
pub fn held(store: &Store, session: &str) -> Option<Held> {
    store
        .session_setting(session, SETTING)
        .ok()
        .flatten()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .and_then(|value| Held::from_json(&value))
}

fn set_held(store: &Store, session: &str, held: &Held) -> Result<(), String> {
    let raw = held.to_json().to_string();
    store
        .set_session_setting(session, SETTING, Some(&raw))
        .map_err(|e| e.to_string())
}

/// The approval mode a session takes along when it changes hands: its
/// own, except `yolo`. That one stays where a person chose it (a terminal
/// is not a chat room others may talk in), and the session goes on in
/// `auto`: dangerous commands ask again until someone chooses yolo there.
fn carried(mode: ApproveMode) -> ApproveMode {
    match mode {
        ApproveMode::Yolo => ApproveMode::Auto,
        other => other,
    }
}

/// The approval mode a handed-over session keeps (for the side that takes
/// it); `None` for a session never handed over.
pub fn kept_mode(store: &Arc<Mutex<Store>>, session: &str) -> Option<ApproveMode> {
    let store = store.lock().ok()?;
    held(&store, session)
        .and_then(|h| crate::live::parse_mode(&h.approve))
        .map(carried)
}

/// `/handoff`'s words: the platform, and the chat when one is named.
pub fn parse_args(rest: &str) -> Result<(String, Option<String>), String> {
    let mut words = rest.split_whitespace();
    let Some(platform) = words.next() else {
        return Err(usage());
    };
    let platform = platform.to_ascii_lowercase();
    let room = words.next().map(str::to_string);
    if words.next().is_some() {
        return Err(format!(
            "/handoff takes a platform and one chat. {}",
            usage()
        ));
    }
    if matches!(platform.as_str(), "cli" | "terminal") {
        return Err("This conversation is on the terminal already.".into());
    }
    if !PLATFORMS.contains(&platform.as_str()) {
        return Err(format!(
            "`{platform}` is not a chat platform (use {}). {}",
            PLATFORMS.join(", "),
            usage()
        ));
    }
    Ok((platform, room))
}

pub fn usage() -> String {
    "usage: /handoff <telegram|discord|slack|matrix> [chat id] — moves this conversation to the chat \
     (a new thread where the platform has them; without a chat id, the home channel). The \
     session continues there; `!handoff cli` in the chat brings it back."
        .into()
}

/// What `/handoff` alone says: how to use it and where it can go now.
pub fn status(cfg: &Cfg, store: &Arc<Mutex<Store>>) -> String {
    let lookup = crate::connectors::Lookup::load(&cfg.home);
    let targets = ChatTargets::new(&lookup, store.clone());
    let list = targets.list();
    let mut text = usage();
    if list.is_empty() {
        text.push_str(
            "\nNo chat can be reached yet: set a home channel (`<platform>_home_channel`, or \
             `!sethome` in the chat), or talk to Oscar there once.",
        );
    } else {
        text.push_str("\nChats it can go to:");
        for (target, why) in list.iter().take(12) {
            text.push_str(&format!("\n  {} {} ({why})", target.platform, target.room));
        }
    }
    text
}

/// A finished handoff, for the terminal to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Handed {
    pub platform: String,
    /// The chat (or thread) it continues in.
    pub room: String,
    /// A fresh thread or topic was opened for it.
    pub thread: bool,
    /// Things worth knowing (no thread, and why; no gateway running).
    pub notes: Vec<String>,
}

impl Handed {
    /// What the terminal prints as the chat ends.
    pub fn message(&self, session: &str) -> String {
        let place = if self.thread {
            format!("a new thread in {} ({})", self.platform, self.room)
        } else {
            format!("{} chat {}", self.platform, self.room)
        };
        let mut text = format!(
            "↻ Handed off: session {session} continues in {place}. Reply there to carry on; \
             `!handoff cli` there hands it back, or `oscar -r {session}` here takes it back."
        );
        for note in &self.notes {
            text.push_str(&format!("\n  note: {note}"));
        }
        text
    }
}

/// `/handoff <args>` from a terminal chat: checks the chat is one the owner
/// may be reached in, opens a thread where it can, binds the chat to the
/// session and posts the opening message. `from` is `tui` or `line`;
/// `mode` the session's approval mode now.
pub async fn hand_off(
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
    mode: ApproveMode,
    from: &str,
    args: &str,
) -> Result<Handed, String> {
    let (platform, room) = parse_args(args)?;
    let lookup = crate::connectors::Lookup::load(&cfg.home);
    let targets = ChatTargets::new(&lookup, store.clone());
    let spec = match &room {
        Some(room) => format!("{platform}:{room}"),
        None => platform.clone(),
    };
    // Only chats the owner may be reached in (home channel, chats with an
    // allowed user, Telegram private chats of allowed users).
    let target = targets.resolve(&spec)?;
    let (transport, _) = crate::messaging::SendMessage::direct(&lookup, &target.platform)?;
    let transport: Arc<dyn Transport> = Arc::new(oscar_gateway::RedactingTransport::new(transport));
    let mut handed = hand_off_to(store, session, mode, from, &target, transport).await?;
    if crate::ops::running_gateways(&cfg.home).is_empty() {
        handed.notes.push(
            "no gateway seems to run for this home: start `oscar gateway serve` (or its \
             service) so the chat answers"
                .into(),
        );
    }
    Ok(handed)
}

/// The handoff once the target is known to be allowed: the opening message
/// (in a fresh thread when the platform opens one), the chat bound to the
/// session, and the session's `handoff` setting.
pub async fn hand_off_to(
    store: &Arc<Mutex<Store>>,
    session: &str,
    mode: ApproveMode,
    from: &str,
    target: &Target,
    transport: Arc<dyn Transport>,
) -> Result<Handed, String> {
    let mode = carried(mode);
    let (title, last, owner) = {
        let store = store.lock().map_err(|_| "session store poisoned")?;
        if !store.session_exists(session).unwrap_or(false) {
            return Err(format!("no session {session}"));
        }
        let title = store.session_title(session).ok().flatten();
        let last = store
            .messages(session)
            .ok()
            .and_then(|m| {
                m.iter()
                    .rev()
                    .find(|m| m.role == oscar_core::Role::User && !m.content.trim().is_empty())
                    .map(|m| m.content.clone())
            })
            .unwrap_or_default();
        // The allowed user who talks to Oscar in that chat: in a group that
        // gives each person their own conversation, theirs is bound too.
        let owner = store
            .known_chat(&target.platform, &target.room)
            .ok()
            .flatten()
            .map(|c| c.sender);
        (title, last, owner)
    };
    let prefix = transport.command_prefix();
    let opening = opening(session, title.as_deref(), &last, mode, prefix);
    let thread_title = match &title {
        Some(t) => format!("Oscar: {t}"),
        None => format!("Oscar session {}", short(session)),
    };
    let mut notes = Vec::new();
    let (room, thread) = match transport
        .open_thread(&target.room, &thread_title, &opening)
        .await
    {
        Ok(Some(room)) => {
            let thread = room != target.room;
            (room, thread)
        }
        Ok(None) => {
            post(transport.as_ref(), &target.room, &opening).await?;
            (target.room.clone(), false)
        }
        Err(e) => {
            notes.push(format!(
                "no new thread ({e}); the conversation continues in the chat itself"
            ));
            post(transport.as_ref(), &target.room, &opening).await?;
            (target.room.clone(), false)
        }
    };
    let mut keys = vec![room.clone()];
    if let Some(owner) = owner.filter(|o| *o != room) {
        keys.push(format!("{room}~{owner}"));
    }
    let held = Held {
        platform: target.platform.clone(),
        room: room.clone(),
        keys: keys.clone(),
        approve: crate::live::mode_name(mode).into(),
        from: from.to_string(),
        at: chrono::Utc::now().to_rfc3339(),
    };
    {
        let store = store.lock().map_err(|_| "session store poisoned")?;
        for key in &keys {
            store
                .set_room_session(&target.platform, key, session)
                .map_err(|e| e.to_string())?;
        }
        set_held(&store, session, &held)?;
    }
    Ok(Handed {
        platform: target.platform.clone(),
        room,
        thread,
        notes,
    })
}

async fn post(transport: &dyn Transport, room: &str, text: &str) -> Result<(), String> {
    transport
        .send(room, text)
        .await
        .map(|_| ())
        .map_err(|e| format!("could not post in {room}: {e}"))
}

fn short(session: &str) -> String {
    session.chars().take(16).collect()
}

/// The first message in the chat: what the conversation is, the last thing
/// asked, and how to carry on or hand it back.
fn opening(
    session: &str,
    title: Option<&str>,
    last: &str,
    mode: ApproveMode,
    prefix: &str,
) -> String {
    let named = title
        .map(|t| format!("“{}”", crate::visible_inline(t)))
        .unwrap_or_else(|| "a conversation".into());
    let mut text = format!(
        "↻ Continuing {named} from the terminal (session {session}; approvals: {}).",
        crate::live::mode_name(mode)
    );
    let last = last.trim();
    if !last.is_empty() {
        let first = last.lines().next().unwrap_or("");
        let mut preview: String = first.chars().take(200).collect();
        if preview.len() < last.len() {
            preview.push('…');
        }
        text.push_str(&format!(
            "\nLast from you: {}",
            crate::visible_inline(&preview)
        ));
    }
    text.push_str(&format!(
        "\nReply here to carry on. {prefix}handoff cli hands it back to the terminal."
    ));
    text
}

/// `!handoff [word]` (or `/handoff`, `/handoff@bot` on Telegram) in a
/// chat: the word, when one is given; `None` for any other message.
pub fn room_command(text: &str) -> Option<Option<String>> {
    let text = text.trim();
    let rest = text.strip_prefix('!').or_else(|| text.strip_prefix('/'))?;
    let (name, arg) = rest
        .split_once(char::is_whitespace)
        .map(|(n, a)| (n, a.trim()))
        .unwrap_or((rest, ""));
    let name = name.split('@').next().unwrap_or(name);
    if !name.eq_ignore_ascii_case("handoff") || arg.split_whitespace().count() > 1 {
        return None;
    }
    Some((!arg.is_empty()).then(|| arg.to_string()))
}

#[allow(clippy::too_many_arguments)]
/// `!handoff [cli]` in a chat, for the conversation `session` of `lane_key`
/// on `platform`: `cli` hands it to the terminal (the chat starts a new
/// conversation with its next message); alone, where it stands. `mode` is
/// the conversation's approval mode now (it goes with the session).
pub fn chat_command(
    store: &Arc<Mutex<Store>>,
    platform: &str,
    room: &str,
    lane_key: &str,
    session: &str,
    mode: ApproveMode,
    arg: Option<&str>,
    prefix: &str,
) -> Result<String, String> {
    let store = store.lock().map_err(|_| "session store poisoned")?;
    let mode = carried(mode);
    let word = arg
        .map(|a| a.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match word.as_str() {
        "" | "status" => {
            let came = held(&store, session)
                .filter(|h| h.in_chat() && h.platform == platform)
                .map(|h| format!(" It came from the terminal ({}).", h.from))
                .unwrap_or_default();
            Ok(format!(
                "This conversation is session {session}.{came} {prefix}handoff cli hands it to \
                 the terminal: `oscar -r {session}` continues it there. From the terminal, \
                 /handoff {platform} brings a conversation here."
            ))
        }
        "cli" | "terminal" => {
            let mut keys = vec![lane_key.to_string()];
            if let Some(h) = held(&store, session).filter(|h| h.platform == platform) {
                keys.extend(h.keys);
            }
            keys.sort();
            keys.dedup();
            release(&store, platform, &keys, session).map_err(|e| e.to_string())?;
            set_held(
                &store,
                session,
                &Held {
                    platform: "cli".into(),
                    room: String::new(),
                    keys: Vec::new(),
                    approve: crate::live::mode_name(mode).into(),
                    from: format!("{platform}:{room}"),
                    at: chrono::Utc::now().to_rfc3339(),
                },
            )?;
            Ok(format!(
                "↻ Handed to the terminal: run `oscar -r {session}` (or `oscar chat --session \
                 {session}`) to carry on there, approvals {}. This chat starts a new \
                 conversation with your next message.",
                crate::live::mode_name(mode)
            ))
        }
        other if PLATFORMS.contains(&other) => Err(format!(
            "From a chat, only {prefix}handoff cli works; the terminal's /handoff {other} moves a \
             conversation to another chat."
        )),
        other => Err(format!(
            "`{other}`: use {prefix}handoff cli (to the terminal), or {prefix}handoff alone."
        )),
    }
}

/// Every conversation in `keys` still bound to `session` gets a fresh one at
/// its next message.
fn release(
    store: &Store,
    platform: &str,
    keys: &[String],
    session: &str,
) -> Result<(), oscar_state::StateError> {
    let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S");
    for key in keys {
        let (bound, _) = store.room_settings(platform, key)?;
        let default = oscar_gateway::session_for(platform, key);
        if bound.as_deref() == Some(session) || (bound.is_none() && default == session) {
            store.set_room_session(platform, key, &format!("{default}-{stamp}"))?;
        }
    }
    Ok(())
}

/// A terminal chat starts on `session` with approval mode `mode`: the note
/// to show when the session came from (or was in) a chat, and the mode to
/// run with: the one the session kept, unless `--approve` (or `--yolo`)
/// chose one for this chat.
pub fn resumed(
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
    mode: ApproveMode,
) -> (Option<String>, ApproveMode) {
    let (note, kept) = take_back(store, session);
    let chosen = matches!(cfg.approve_source, crate::config::Source::Flag(_));
    match kept {
        Some(kept) if !chosen && kept != mode => (
            note.map(|n| {
                format!(
                    "{n} Approvals: {} (as the session had them).",
                    crate::live::mode_name(kept)
                )
            }),
            kept,
        ),
        _ => (note, mode),
    }
}

/// A terminal resumes `session`: a chat that holds it lets it go (that chat
/// starts a new conversation with its next message). The note to show, and
/// the approval mode the session keeps.
pub fn take_back(
    store: &Arc<Mutex<Store>>,
    session: &str,
) -> (Option<String>, Option<ApproveMode>) {
    let Ok(store) = store.lock() else {
        return (None, None);
    };
    let Some(held) = held(&store, session) else {
        return (None, None);
    };
    let mode = crate::live::parse_mode(&held.approve).map(carried);
    if !held.in_chat() {
        let note = format!(
            "This session came back from {} (approvals: {}).",
            held.from, held.approve
        );
        let _ = store.set_session_setting(session, SETTING, None);
        return (Some(note), mode);
    }
    let note = match release(&store, &held.platform, &held.keys, session) {
        Ok(()) => format!(
            "This session was in {}; it continues here now (that chat starts a new \
             conversation with its next message).",
            held.place()
        ),
        Err(e) => format!(
            "This session is in {} and could not be taken back from it ({e}); both may answer.",
            held.place()
        ),
    };
    let _ = store.set_session_setting(session, SETTING, None);
    (Some(note), mode)
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use oscar_gateway::GatewayError;

    /// A chat platform that records what it is asked.
    #[derive(Default)]
    struct Fake {
        threads: bool,
        fail_thread: bool,
        sent: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl Transport for Fake {
        async fn send(&self, room: &str, text: &str) -> Result<String, GatewayError> {
            self.sent
                .lock()
                .unwrap()
                .push((room.to_string(), text.to_string()));
            Ok("m1".into())
        }

        async fn open_thread(
            &self,
            room: &str,
            _title: &str,
            opening: &str,
        ) -> Result<Option<String>, GatewayError> {
            if self.fail_thread {
                return Err(GatewayError::Transport("not a forum".into()));
            }
            if !self.threads {
                return Ok(None);
            }
            let thread = format!("{room}/77");
            self.sent
                .lock()
                .unwrap()
                .push((thread.clone(), opening.to_string()));
            Ok(Some(thread))
        }
    }

    fn store_with(session: &str) -> Arc<Mutex<Store>> {
        let store = Store::in_memory().unwrap();
        store.create_session_with_id(session, "m", "/w").unwrap();
        store
            .append(
                session,
                &oscar_core::Message::user("deploy the site please"),
            )
            .unwrap();
        store.set_session_title(session, Some("Deploy")).unwrap();
        Arc::new(Mutex::new(store))
    }

    fn target(platform: &str, room: &str) -> Target {
        Target {
            platform: platform.into(),
            room: room.into(),
        }
    }

    #[test]
    fn arguments_name_a_platform_and_maybe_a_chat() {
        assert_eq!(
            parse_args("telegram").unwrap(),
            ("telegram".to_string(), None)
        );
        assert_eq!(
            parse_args("Matrix !r:x.org").unwrap(),
            ("matrix".to_string(), Some("!r:x.org".to_string()))
        );
        assert!(parse_args("").is_err());
        assert!(parse_args("cli").unwrap_err().contains("terminal already"));
        assert!(
            parse_args("irc")
                .unwrap_err()
                .contains("not a chat platform")
        );
        assert!(parse_args("telegram 1 2").is_err());
    }

    #[test]
    fn the_chat_command_is_read_in_every_spelling() {
        assert_eq!(room_command("!handoff"), Some(None));
        assert_eq!(room_command("/handoff cli"), Some(Some("cli".into())));
        assert_eq!(
            room_command("/handoff@oscar_bot cli"),
            Some(Some("cli".into()))
        );
        assert_eq!(room_command("!handoff to the terminal now"), None);
        assert_eq!(room_command("handoff cli"), None);
        assert_eq!(room_command("!handoffs"), None);
    }

    #[tokio::test]
    async fn a_session_moves_to_a_new_thread_with_its_mode() {
        let store = store_with("s-1");
        let fake = Arc::new(Fake {
            threads: true,
            ..Default::default()
        });
        let done = hand_off_to(
            &store,
            "s-1",
            ApproveMode::Ask,
            "tui",
            &target("telegram", "-100"),
            fake.clone(),
        )
        .await
        .unwrap();
        assert_eq!(done.room, "-100/77");
        assert!(done.thread);
        let sent = fake.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0].0, "-100/77");
        assert!(sent[0].1.contains("“Deploy”") && sent[0].1.contains("deploy the site"));
        assert!(sent[0].1.contains("approvals: ask"), "{}", sent[0].1);
        let s = store.lock().unwrap();
        assert_eq!(
            s.room_settings("telegram", "-100/77").unwrap().0.as_deref(),
            Some("s-1")
        );
        // The parent chat keeps its own conversation.
        assert_eq!(s.room_settings("telegram", "-100").unwrap().0, None);
        let held = held(&s, "s-1").unwrap();
        assert_eq!(held.platform, "telegram");
        assert_eq!(held.approve, "ask");
        assert_eq!(held.from, "tui");
        drop(s);
        assert_eq!(kept_mode(&store, "s-1"), Some(ApproveMode::Ask));
        let message = done.message("s-1");
        assert!(
            message.contains("a new thread in telegram (-100/77)"),
            "{message}"
        );
    }

    #[tokio::test]
    async fn without_threads_the_chat_itself_and_the_owners_own_conversation() {
        let store = store_with("s-2");
        store
            .lock()
            .unwrap()
            .note_chat("discord", "c-9", "u-1")
            .unwrap();
        let fake = Arc::new(Fake {
            fail_thread: true,
            ..Default::default()
        });
        let done = hand_off_to(
            &store,
            "s-2",
            ApproveMode::Auto,
            "line",
            &target("discord", "c-9"),
            fake.clone(),
        )
        .await
        .unwrap();
        assert_eq!(done.room, "c-9");
        assert!(!done.thread);
        assert!(done.notes[0].contains("not a forum"), "{:?}", done.notes);
        let sent = fake.sent.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0, "c-9");
        let s = store.lock().unwrap();
        for key in ["c-9", "c-9~u-1"] {
            assert_eq!(
                s.room_settings("discord", key).unwrap().0.as_deref(),
                Some("s-2"),
                "{key}"
            );
        }
    }

    #[tokio::test]
    async fn the_chat_hands_it_back_and_starts_afresh() {
        let store = store_with("s-3");
        let fake = Arc::new(Fake::default());
        hand_off_to(
            &store,
            "s-3",
            ApproveMode::Smart,
            "tui",
            &target("telegram", "5"),
            fake,
        )
        .await
        .unwrap();
        let status = chat_command(
            &store,
            "telegram",
            "5",
            "5",
            "s-3",
            ApproveMode::Smart,
            None,
            "/",
        )
        .unwrap();
        assert!(status.contains("came from the terminal (tui)"), "{status}");
        let refused = chat_command(
            &store,
            "telegram",
            "5",
            "5",
            "s-3",
            ApproveMode::Smart,
            Some("discord"),
            "/",
        )
        .unwrap_err();
        assert!(refused.contains("only /handoff cli"), "{refused}");
        let reply = chat_command(
            &store,
            "telegram",
            "5",
            "5",
            "s-3",
            ApproveMode::Smart,
            Some("cli"),
            "/",
        )
        .unwrap();
        assert!(reply.contains("oscar -r s-3"), "{reply}");
        {
            let s = store.lock().unwrap();
            let bound = s.room_settings("telegram", "5").unwrap().0.unwrap();
            assert_ne!(bound, "s-3", "the chat starts a new conversation");
            let held = held(&s, "s-3").unwrap();
            assert!(!held.in_chat());
            assert_eq!(held.from, "telegram:5");
        }
        // The terminal takes it: the mode comes along, the record goes.
        let (note, mode) = take_back(&store, "s-3");
        assert!(note.unwrap().contains("came back from telegram:5"));
        assert_eq!(mode, Some(ApproveMode::Smart));
        assert_eq!(held(&store.lock().unwrap(), "s-3"), None);
    }

    #[tokio::test]
    async fn resuming_on_the_terminal_takes_it_from_the_chat() {
        let store = store_with("s-4");
        hand_off_to(
            &store,
            "s-4",
            ApproveMode::Never,
            "line",
            &target("matrix", "!r:x.org"),
            Arc::new(Fake::default()),
        )
        .await
        .unwrap();
        let (note, mode) = take_back(&store, "s-4");
        let note = note.unwrap();
        assert!(note.contains("was in matrix room !r:x.org"), "{note}");
        assert_eq!(mode, Some(ApproveMode::Never));
        let s = store.lock().unwrap();
        assert_ne!(
            s.room_settings("matrix", "!r:x.org").unwrap().0.as_deref(),
            Some("s-4")
        );
        // A session never handed over: nothing to say.
        drop(s);
        assert_eq!(take_back(&store, "other"), (None, None));
    }

    /// Yolo stays where a person chose it: a session handed over from a
    /// terminal in yolo goes on in auto in the chat, and comes back in
    /// auto.
    #[tokio::test]
    async fn yolo_does_not_travel_with_a_session() {
        let store = store_with("s-6");
        let fake = Arc::new(Fake::default());
        hand_off_to(
            &store,
            "s-6",
            ApproveMode::Yolo,
            "tui",
            &target("matrix", "!r:x.org"),
            fake.clone(),
        )
        .await
        .unwrap();
        let sent = fake.sent.lock().unwrap().clone();
        assert!(sent[0].1.contains("approvals: auto"), "{}", sent[0].1);
        assert_eq!(kept_mode(&store, "s-6"), Some(ApproveMode::Auto));
        assert_eq!(take_back(&store, "s-6").1, Some(ApproveMode::Auto));
        // The same from a chat to the terminal.
        let said = chat_command(
            &store,
            "matrix",
            "!r:x.org",
            "!r:x.org",
            "s-6",
            ApproveMode::Yolo,
            Some("cli"),
            "!",
        )
        .unwrap();
        assert!(said.contains("approvals auto"), "{said}");
        assert_eq!(take_back(&store, "s-6").1, Some(ApproveMode::Auto));
    }

    #[tokio::test]
    async fn an_unknown_session_is_refused() {
        let store = store_with("s-5");
        let err = hand_off_to(
            &store,
            "nope",
            ApproveMode::Ask,
            "tui",
            &target("telegram", "5"),
            Arc::new(Fake::default()),
        )
        .await
        .unwrap_err();
        assert!(err.contains("no session nope"));
    }

    #[test]
    fn only_chats_the_owner_may_be_reached_in() {
        let home = oscar_testkit::TempDir::new("handoff-targets");
        std::fs::write(
            home.join("credentials.env"),
            "TELEGRAM_BOT_TOKEN=123:fake\nTELEGRAM_ALLOWED_USERS=5\n",
        )
        .unwrap();
        std::fs::write(
            home.join("config.toml"),
            "telegram_home_channel = \"-100777\"\n",
        )
        .unwrap();
        let store = Arc::new(Mutex::new(Store::in_memory().unwrap()));
        let lookup = crate::connectors::Lookup::load(&home);
        let targets = ChatTargets::new(&lookup, store.clone());
        assert_eq!(targets.resolve("telegram").unwrap().room, "-100777");
        assert_eq!(targets.resolve("telegram:5").unwrap().room, "5");
        let refused = targets.resolve("telegram:999").unwrap_err();
        assert!(
            refused.contains("not a chat Oscar may post to"),
            "{refused}"
        );
        assert!(targets.resolve("discord").is_err());
    }
}

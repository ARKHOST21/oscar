//! Matrix as a chat platform for the shared gateway loop
//! ([`oscar_gateway::chat::Platform`]): one `/sync` per batch, with the
//! E2EE layer fed (and, when encrypted rooms are on, asked to decrypt),
//! invites from allowed users joined, a notice for messages Oscar cannot
//! read, and reactions handed over as presses (Matrix has reaction pills
//! where other platforms have buttons).

use crate::crypto::{Crypto, PendingDecryptions, timeline_sync, undecryptable_notice};
use crate::{MatrixClient, MatrixError, parse_sync};
use async_trait::async_trait;
use oscar_gateway::chat::{Incoming, NextError, Pick, Platform, Press, Received};
use oscar_gateway::{Access, Inbound, Transport};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

pub const PLATFORM: &str = "matrix";

/// How long an event waits for its room key before Oscar says it cannot
/// read it.
const KEY_WAIT: Duration = Duration::from_secs(120);

/// Between syncs, so that a homeserver that answers at once every time is
/// not asked continuously.
const PAUSE: Duration = Duration::from_millis(300);

/// How long the homeserver may hold a `/sync` nothing arrives for; it
/// answers at once when something does. Well below the minute after which
/// proxies commonly close a silent connection.
const WAIT: Duration = Duration::from_secs(30);

/// How long telling a room that a message could not be read may take.
const NOTICE_WITHIN: Duration = Duration::from_secs(120);
/// How long one lookup of a replied-to message may take (the event, then
/// its edits); a reply whose message does not come in time goes without.
const REPLY_LOOKUP: Duration = Duration::from_secs(8);

struct State {
    pending: PendingDecryptions,
    /// Invites already acted on (joined, or logged as ignored).
    seen_invites: BTreeSet<String>,
    /// Joined members per room, from the sync summaries: a room of two is a
    /// private chat with the bot.
    members: HashMap<String, u64>,
    /// Display names by (room, user), from member events.
    names: HashMap<(String, String), String>,
    /// Room names, from `m.room.name`.
    room_names: HashMap<String, String>,
}

/// Where the bot answers in group rooms (more than two members), beyond the
/// allowed users (which the gateway checks). Private chats are always
/// answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatrixSettings {
    /// In group rooms, answer only when mentioned (or replied to). Default
    /// on.
    pub require_mention: bool,
    /// Group rooms where every message is addressed to the bot
    /// (`MATRIX_FREE_RESPONSE_ROOMS`).
    pub free_response_rooms: BTreeSet<String>,
    /// When set, the only group rooms the bot answers in
    /// (`MATRIX_ALLOWED_ROOMS`).
    pub allowed_rooms: BTreeSet<String>,
    /// Senders never answered, as patterns with `*` and `?`
    /// (`MATRIX_IGNORE_USER_PATTERNS`; bridge ghosts like
    /// `@telegram_*:example.org`).
    pub ignore_users: Vec<String>,
    /// Per-room `mention` switches.
    pub rules: oscar_gateway::RoomRules,
    /// A mention at the top level of a group room starts a thread on that
    /// message, where the conversation continues (`MATRIX_AUTO_THREAD`;
    /// off by default).
    pub auto_thread: bool,
    /// Rooms answered in place even with `auto_thread`
    /// (`MATRIX_NO_THREAD_ROOMS`).
    pub no_thread_rooms: BTreeSet<String>,
}

impl Default for MatrixSettings {
    fn default() -> Self {
        Self {
            require_mention: true,
            free_response_rooms: BTreeSet::new(),
            allowed_rooms: BTreeSet::new(),
            ignore_users: Vec::new(),
            rules: Default::default(),
            auto_thread: false,
            no_thread_rooms: BTreeSet::new(),
        }
    }
}

/// Whether `text` matches `pattern`, where `*` stands for any run of
/// characters and `?` for one (case-insensitive).
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.to_lowercase().chars().collect();
    let t: Vec<char> = text.to_lowercase().chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

pub struct MatrixPlatform {
    client: MatrixClient,
    /// Our own user id: our messages and reactions are never input.
    bot: String,
    /// Who may invite Oscar and get notices about unreadable messages.
    access: Access,
    crypto: Option<Arc<Crypto>>,
    /// Decrypt into the gateway and answer in encrypted rooms. Without it
    /// encrypted rooms are refused (the crypto layer still keeps its keys
    /// current).
    e2ee: bool,
    /// For the "I couldn't decrypt your last message" notices.
    notices: Arc<dyn Transport>,
    /// Pairing is on: a stranger's invite to a private chat is accepted, so
    /// they can be given a pairing code there.
    pairing: bool,
    state: tokio::sync::Mutex<State>,
    settings: MatrixSettings,
}

impl MatrixPlatform {
    pub fn new(
        client: MatrixClient,
        bot: impl Into<String>,
        access: Access,
        crypto: Option<Arc<Crypto>>,
        e2ee: bool,
        notices: Arc<dyn Transport>,
    ) -> Self {
        Self {
            client,
            bot: bot.into(),
            access,
            // Encrypted rooms need the crypto layer: without one they stay
            // refused whatever was asked.
            e2ee: e2ee && crypto.is_some(),
            crypto,
            notices,
            pairing: false,
            state: tokio::sync::Mutex::new(State {
                pending: PendingDecryptions::new(KEY_WAIT),
                seen_invites: BTreeSet::new(),
                members: HashMap::new(),
                names: HashMap::new(),
                room_names: HashMap::new(),
            }),
            settings: MatrixSettings::default(),
        }
    }

    /// An event as the model may read it: decrypted in an encrypted room
    /// (when encrypted rooms are on and the key is here), as it is
    /// otherwise. `None`: it cannot be read.
    async fn readable(&self, room: &str, event: serde_json::Value) -> Option<serde_json::Value> {
        if event.get("type").and_then(|v| v.as_str()) != Some("m.room.encrypted") {
            return Some(event);
        }
        let crypto = self.crypto.as_ref().filter(|_| self.e2ee)?;
        match crypto.decrypt(room, &event).await {
            crate::crypto::Decryption::Plain(plain) => Some(plain),
            _ => None,
        }
    }

    /// The message a reply answers: clients no longer copy it into the
    /// reply, so it is fetched, decrypted, and read as last edited (Oscar's
    /// own replies stream as edits). `None` when it cannot be read in time.
    async fn replied(
        &self,
        room: &str,
        event_id: &str,
        names: &HashMap<(String, String), String>,
    ) -> Option<oscar_gateway::ReplyQuote> {
        let fetched = self.client.event(room, event_id, REPLY_LOOKUP).await;
        let event = match fetched {
            Ok(event) => self.readable(room, event).await?,
            Err(e) => {
                eprintln!("matrix: the message {event_id} replied to in {room}: {e}");
                return None;
            }
        };
        let sender = event.get("sender").and_then(|v| v.as_str())?.to_string();
        let mut content = event.get("content").cloned()?;
        // The newest edit by its sender, when it has one: the homeserver
        // says so beside the event, and Oscar's own messages are always
        // asked about (a streamed reply is its edits).
        let edited = event.pointer("/unsigned/m.relations/m.replace").is_some();
        if edited || sender == self.bot {
            match self.client.edits(room, event_id, REPLY_LOOKUP).await {
                Ok(edits) => {
                    for edit in edits {
                        if edit.get("sender").and_then(|v| v.as_str()) != Some(sender.as_str()) {
                            continue;
                        }
                        if let Some(new) = self
                            .readable(room, edit)
                            .await
                            .and_then(|e| e.pointer("/content/m.new_content").cloned())
                        {
                            content = new;
                            break;
                        }
                    }
                }
                Err(e) => eprintln!("matrix: the edits of {event_id} in {room}: {e}"),
            }
        }
        let text = crate::quote_text(&content)?;
        Some(oscar_gateway::ReplyQuote {
            text,
            name: names.get(&(room.to_string(), sender.clone())).cloned(),
            own: sender == self.bot,
            sender: Some(sender),
        })
    }

    /// Where to answer in group rooms (default: when mentioned).
    pub fn with_settings(mut self, settings: MatrixSettings) -> Self {
        self.settings = settings;
        self
    }

    pub fn bot(&self) -> &str {
        &self.bot
    }

    /// Accept invites to private chats from strangers, who then get a
    /// pairing code (`pairing` on for Matrix).
    pub fn with_pairing(mut self, on: bool) -> Self {
        self.pairing = on;
        self
    }

    fn allowed(&self, user: &str) -> bool {
        self.access.allows(user)
    }

    /// Join what allowed users invited us to; an encrypted room only when
    /// encrypted rooms are on.
    async fn invites(&self, state: &mut State, invites: &[crate::Invite]) {
        for invite in invites {
            if !state.seen_invites.insert(invite.room.clone()) {
                continue;
            }
            let stranger = !self.allowed(&invite.inviter);
            if stranger && !(self.pairing && invite.direct) {
                eprintln!(
                    "invite to {} from {} ignored: not an allowed user",
                    invite.room, invite.inviter
                );
            } else if invite.encrypted && !self.e2ee {
                eprintln!(
                    "invite to encrypted room {} left pending: MATRIX_E2EE is not on",
                    invite.room
                );
            } else if let Err(e) = self.client.join(&invite.room).await {
                eprintln!("join {}: {e}", invite.room);
                state.seen_invites.remove(&invite.room);
            } else if stranger {
                eprintln!(
                    "joined {} (a private chat from {}, who is not allowed yet: pairing)",
                    invite.room, invite.inviter
                );
            } else {
                eprintln!("joined {} (invited by {})", invite.room, invite.inviter);
            }
        }
    }
}

/// The text without the bot's id where it names the bot (`@oscar:server:
/// hi` → `hi`); a display-name mention ("Oscar: hi") stays as written.
fn strip_mention(text: &str, bot: &str) -> String {
    let stripped = text.replace(bot, "");
    let clean = stripped
        .trim()
        .trim_start_matches([',', ':'])
        .trim()
        .to_string();
    if clean.is_empty() {
        text.to_string()
    } else {
        clean
    }
}

/// Joined-member counts from the rooms' sync summaries (sent when they
/// change).
fn note_members(raw: &serde_json::Value, members: &mut HashMap<String, u64>) {
    let Some(joined) = raw.pointer("/rooms/join").and_then(|v| v.as_object()) else {
        return;
    };
    for (room, value) in joined {
        if let Some(count) = value
            .pointer("/summary/m.joined_member_count")
            .and_then(|v| v.as_u64())
        {
            members.insert(room.clone(), count);
        }
    }
}

#[async_trait]
impl Platform for MatrixPlatform {
    fn name(&self) -> &'static str {
        PLATFORM
    }

    async fn next(&self, cursor: Option<&str>) -> Result<Incoming, NextError> {
        tokio::time::sleep(PAUSE).await;
        // A message that waits for its key, or for the devices behind one,
        // is judged again after each sync: what it waits for may come from
        // elsewhere than the next one, so that is not waited for.
        let waits = !self.state.lock().await.pending.is_empty()
            || self
                .crypto
                .as_ref()
                .is_some_and(|crypto| crypto.devices_outstanding());
        let wait = if waits { Duration::ZERO } else { WAIT };
        let mut raw = match self.client.sync_waiting(cursor, wait).await {
            Ok(raw) => raw,
            Err(e @ MatrixError::Status { status: 401, .. }) => {
                return Err(NextError::Fatal(format!(
                    "sync: {e}; check MATRIX_ACCESS_TOKEN"
                )));
            }
            Err(e) => return Err(NextError::Transient(format!("sync: {e}"))),
        };
        let mut state = self.state.lock().await;
        // To-device messages, device lists and key counts always reach the
        // crypto layer, so keys stay current even while encrypted rooms are
        // refused. What the layer then asks the homeserver for is sent
        // beside this loop (only the devices behind new keys are waited
        // for, a few seconds at most): receiving serves every room and
        // never waits for a send that is talking to the homeserver.
        if let Some(crypto) = &self.crypto
            && let Err(e) = crypto.receive_sync_beside(&raw).await
        {
            eprintln!("e2ee: {e}");
        }
        let mut late = Vec::new();
        let mut unreadable = Vec::new();
        if self.e2ee
            && let Some(crypto) = &self.crypto
        {
            // While the devices behind new keys are still being fetched (a
            // wait for them ran out, or the query failed), a message that
            // looks like it comes from an unverified session may only come
            // from one not known yet: it waits like one whose key is
            // missing and is judged again with the devices here, instead
            // of being refused, and its sender told so, for nothing.
            let fetching = crypto.devices_outstanding();
            let report = crypto.decrypt_sync(&mut raw).await;
            for missing in report.missing {
                state.pending.add(missing);
            }
            for refused in report.refused {
                if fetching && matches!(refused.outcome, crate::crypto::Decryption::Untrusted(_)) {
                    state.pending.add(refused);
                } else {
                    unreadable.push(refused);
                }
            }
            let (decrypted, gave_up) = state.pending.retry(crypto).await;
            late = decrypted;
            unreadable.extend(gave_up);
        }
        let mut batch = parse_sync(&raw);
        if !late.is_empty() {
            let extra = parse_sync(&timeline_sync(&late));
            batch.messages.extend(extra.messages);
            batch.mentions.extend(extra.mentions);
            batch.reactions.extend(extra.reactions);
        }
        note_members(&raw, &mut state.members);
        // A sync after a restart may carry no summary for a room whose
        // members did not change: ask the homeserver once, rather than
        // taking a group room for a private chat (a stranger there would
        // be answered instead of ignored).
        let unknown: BTreeSet<String> = batch
            .messages
            .iter()
            .map(|m| m.room.clone())
            .filter(|room| !state.members.contains_key(room))
            .collect();
        for room in unknown {
            match self.client.room_members(&room).await {
                Ok(members) if !members.is_empty() => {
                    state.members.insert(room, members.len() as u64);
                }
                Ok(_) => {}
                Err(e) => eprintln!("matrix: members of {room}: {e}"),
            }
        }
        for (room, user, name) in &batch.names {
            state
                .names
                .insert((room.clone(), user.clone()), name.clone());
        }
        for (room, name) in &batch.room_names {
            state.room_names.insert(room.clone(), name.clone());
        }
        self.invites(&mut state, &batch.invite_details).await;

        // Messages Oscar cannot read: one notice each, to allowed senders.
        for event in unreadable {
            if event.sender == self.bot || !self.allowed(&event.sender) {
                continue;
            }
            if let Some(text) = undecryptable_notice(&event.outcome) {
                eprintln!("e2ee: cannot read {} in {}", event.event_id, event.room);
                // Said beside this loop: a room that is slow to take the
                // notice does not hold up the others.
                let (notices, room) = (self.notices.clone(), event.room.clone());
                tokio::spawn(async move {
                    match tokio::time::timeout(NOTICE_WITHIN, notices.send(&room, text)).await {
                        Ok(Ok(_)) => {}
                        Ok(Err(e)) => eprintln!("e2ee notice: {e}"),
                        Err(_) => eprintln!("e2ee notice: not sent in time"),
                    }
                });
            }
        }

        let encrypted = &batch.encrypted_rooms;
        let s = &self.settings;
        let display = state
            .names
            .iter()
            .find(|((_, user), _)| *user == self.bot)
            .map(|(_, name)| name.clone());
        let mut messages = Vec::new();
        for (i, m) in batch.messages.iter().enumerate() {
            if m.sender == self.bot || (!self.e2ee && encrypted.contains(&m.room)) {
                continue;
            }
            if s.ignore_users.iter().any(|p| glob_match(p, &m.sender)) {
                continue;
            }
            let signals = batch.mentions.get(i).cloned().unwrap_or_default();
            // An edit changes a message already answered.
            if signals.edit {
                continue;
            }
            // Unknown size: answered like a private chat, as before
            // summaries were read.
            let direct = state.members.get(&m.room).is_none_or(|n| *n <= 2);
            let mentioned = signals.names(&self.bot, display.as_deref());
            if !direct {
                if !s.allowed_rooms.is_empty() && !s.allowed_rooms.contains(&m.room) {
                    continue;
                }
                let required = s
                    .rules
                    .require_mention(&m.room)
                    .unwrap_or(s.require_mention && !s.free_response_rooms.contains(&m.room));
                let command = oscar_gateway::commands::parse(&m.text).is_some();
                if required && !mentioned && !command {
                    continue;
                }
            }
            // A mention at the top level may start a thread on itself.
            let threaded = m.thread.is_none()
                && m.event_id.is_some()
                && oscar_gateway::wants_thread(&oscar_gateway::ThreadAsk {
                    enabled: s.auto_thread,
                    direct,
                    mentioned,
                    in_thread: false,
                    reply: signals.reply_to.is_some() || m.meta.reply_to.is_some(),
                    command: oscar_gateway::commands::parse(&strip_mention(&m.text, &self.bot))
                        .is_some(),
                    room: &m.room,
                    free_response: &s.free_response_rooms,
                    no_thread: &s.no_thread_rooms,
                    rules: &s.rules,
                });
            let mut inbound = Inbound {
                // Named, or a private chat: the gateway can hold a room to
                // needing a mention even when the bot answers every message.
                mentioned: direct || mentioned,
                // A thread is a conversation of its own, answered in it.
                room: match (&m.thread, &m.event_id) {
                    (Some(root), _) => crate::thread_room(&m.room, root),
                    (None, Some(event)) if threaded => crate::thread_room(&m.room, event),
                    _ => m.room.clone(),
                },
                ..m.clone()
            };
            if mentioned {
                inbound.text = strip_mention(&inbound.text, &self.bot);
            }
            // A reply the person chose (not a thread's fallback for clients
            // without threads) carries the message it answers.
            if let Some(target) = signals
                .reply_to
                .as_deref()
                .filter(|_| !signals.falling_back)
            {
                inbound.meta.reply_quote = match self.replied(&m.room, target, &state.names).await {
                    Some(quote) => Some(quote),
                    // It cannot be fetched: the copy the person's client
                    // put in front of the reply, if any, as an earlier
                    // message of no one known (the copy names its sender,
                    // but the client wrote that).
                    None => crate::reply_fallback_text(&signals.body).map(|text| {
                        oscar_gateway::ReplyQuote {
                            text,
                            sender: None,
                            name: None,
                            own: false,
                        }
                    }),
                };
            }
            if !direct {
                inbound.meta.group = true;
                inbound.meta.sender_name = state
                    .names
                    .get(&(m.room.clone(), m.sender.clone()))
                    .cloned();
                inbound.meta.room_name = state.room_names.get(&m.room).cloned();
            }
            messages.push(Received { direct, inbound });
        }
        let presses = batch
            .reactions
            .iter()
            .filter(|r| r.sender != self.bot)
            .map(|r| Press {
                room: r.room.clone(),
                sender: r.sender.clone(),
                message: r.target.clone(),
                pick: Pick::Reaction { key: r.key.clone() },
                handle: String::new(),
                roles: Vec::new(),
            })
            .collect();
        Ok(Incoming {
            messages,
            presses,
            cursor: batch.next_batch,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn threads_are_rooms_of_their_own() {
        let room = crate::thread_room("!r:x.org:8448", "$root-1");
        assert_eq!(room, "!r:x.org:8448/$root-1");
        assert_eq!(
            crate::split_thread(&room),
            ("!r:x.org:8448", Some("$root-1"))
        );
        assert_eq!(crate::split_thread("!r:x.org"), ("!r:x.org", None));
        assert_eq!(crate::split_thread("no-colon"), ("no-colon", None));
        // Old event ids carry a server name too.
        let old = crate::thread_room("!r:x.org", "$abc:x.org");
        assert_eq!(crate::split_thread(&old), ("!r:x.org", Some("$abc:x.org")));
    }

    #[test]
    fn only_a_thread_relation_makes_a_thread_and_direct_invites_are_marked() {
        let raw = serde_json::json!({"rooms": {
            "join": {"!r:x": {"timeline": {"events": [
                {"type": "m.room.message", "sender": "@a:x", "event_id": "$1",
                 "content": {"msgtype": "m.text", "body": "in a thread",
                             "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"}}},
                {"type": "m.room.message", "sender": "@a:x", "event_id": "$2",
                 "content": {"msgtype": "m.text", "body": "* edited",
                             "m.relates_to": {"rel_type": "m.replace", "event_id": "$1"}}},
            ]}}},
            "invite": {
                "!dm:x": {"invite_state": {"events": [{"type": "m.room.member", "sender": "@s:x",
                    "state_key": "@oscar:x", "content": {"membership": "invite", "is_direct": true}}]}},
                "!group:x": {"invite_state": {"events": [{"type": "m.room.member", "sender": "@s:x",
                    "state_key": "@oscar:x", "content": {"membership": "invite"}}]}},
            },
        }});
        let batch = crate::parse_sync(&raw);
        assert_eq!(batch.messages[0].thread.as_deref(), Some("$root"));
        assert_eq!(batch.messages[1].thread, None, "an edit is no thread");
        let direct = |room: &str| {
            batch
                .invite_details
                .iter()
                .find(|i| i.room == room)
                .unwrap()
                .direct
        };
        assert!(direct("!dm:x"));
        assert!(!direct("!group:x"));
    }

    #[test]
    fn summaries_say_how_many_are_in_a_room() {
        let raw = serde_json::json!({"rooms": {"join": {
            "!dm:x": {"summary": {"m.joined_member_count": 2}},
            "!group:x": {"summary": {"m.joined_member_count": 5}},
            "!quiet:x": {"timeline": {"events": []}},
        }}});
        let mut members = HashMap::new();
        note_members(&raw, &mut members);
        assert_eq!(members.get("!dm:x"), Some(&2));
        assert_eq!(members.get("!group:x"), Some(&5));
        assert_eq!(members.get("!quiet:x"), None);
    }

    #[test]
    fn ghost_patterns_match_like_globs() {
        assert!(glob_match(
            "@telegram_*:example.org",
            "@telegram_123:example.org"
        ));
        assert!(glob_match(
            "@TELEGRAM_*:example.org",
            "@telegram_9:example.org"
        ));
        assert!(!glob_match("@telegram_*:example.org", "@alice:example.org"));
        assert!(glob_match("@bot?:x", "@bot1:x"));
        assert!(!glob_match("@bot?:x", "@bot12:x"));
        assert!(glob_match("*", "@anyone:x"));
        assert_eq!(strip_mention("@oscar:x: hi there", "@oscar:x"), "hi there");
        assert_eq!(strip_mention("@oscar:x", "@oscar:x"), "@oscar:x");
    }
}

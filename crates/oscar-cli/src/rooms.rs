//! Rooms in the chat gateways: what each one runs with, and who shares a
//! conversation there.
//!
//! - Settings per room come from `[rooms."<platform>:<room>"]` tables in
//!   config.toml, then `[rooms."<platform>:default"]`, then
//!   `[rooms.default]`, then the flat settings (`group_sessions`,
//!   `voice_replies`, ...). A thread or forum topic falls back to its
//!   room's table. What an admin changes from the chat (`!voice`) is kept in
//!   `gateway.db` and wins over the file.
//! - Lanes: in a group room each person has a conversation of their own
//!   (`group_sessions = "per_user"`, the default) or the room has one
//!   (`shared`). Private chats are unchanged: one conversation per chat. A
//!   lane is what a turn, its queue, its questions and `stop` belong to.

use crate::config::{FileConfig, SettingValue};
use crate::connectors::Lookup;
use oscar_core::BusyMode;
use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::Mutex;

/// Who shares a conversation in a group room.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GroupSessions {
    /// Each person their own (the default).
    PerUser,
    /// One for the whole room.
    Shared,
}

impl GroupSessions {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().replace('-', "_").as_str() {
            "per_user" | "user" | "per_person" => Some(Self::PerUser),
            "shared" | "room" | "per_room" => Some(Self::Shared),
            _ => None,
        }
    }
}

/// When a reply is also spoken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VoiceReplies {
    Off,
    /// A voice note is answered with a voice note (and the text).
    Voice,
    /// Every reply.
    Always,
}

impl VoiceReplies {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" | "never" => Some(Self::Off),
            "voice" | "on" | "yes" | "true" | "1" => Some(Self::Voice),
            "always" | "all" => Some(Self::Always),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Voice => "voice",
            Self::Always => "always",
        }
    }

    /// Whether the reply to a message is spoken (`voice_note`: it came as
    /// one).
    pub fn speaks(self, voice_note: bool) -> bool {
        match self {
            Self::Off => false,
            Self::Voice => voice_note,
            Self::Always => true,
        }
    }
}

/// A room's settings as configured (each may be unset).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Table {
    values: BTreeMap<String, String>,
    flags: BTreeMap<String, bool>,
}

impl Table {
    fn from(settings: &BTreeMap<String, SettingValue>) -> Self {
        let mut table = Self::default();
        for (key, value) in settings {
            match value {
                SettingValue::Flag(b) => {
                    table.flags.insert(key.clone(), *b);
                }
                // `skills = ["a", "b"]`: kept as `a,b`.
                SettingValue::List(items) => {
                    table.values.insert(key.clone(), items.join(","));
                }
                other => {
                    let text = other.to_string();
                    if !text.trim().is_empty() {
                        table.values.insert(key.clone(), text);
                    }
                }
            }
        }
        table
    }
}

/// One setting with where it came from, for `!status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sourced<T> {
    pub value: T,
    pub from: String,
}

/// What a room runs with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Effective {
    pub model: Option<Sourced<String>>,
    pub system_prompt: Option<Sourced<String>>,
    pub tools: Option<Sourced<String>>,
    pub busy: Option<Sourced<BusyMode>>,
    pub require_mention: Option<Sourced<bool>>,
    pub voice: Sourced<VoiceReplies>,
    pub group_sessions: Sourced<GroupSessions>,
    /// Skills loaded for every conversation here (`skills = [...]`; a
    /// topic's own table first, then its chat's).
    pub skills: Option<Sourced<Vec<String>>>,
}

/// The room a thread or forum topic belongs to: Telegram `chat/topic`,
/// Matrix `!room:server/$root`. `None` for a room that is no thread.
pub(crate) fn parent_room<'a>(platform: &str, room: &'a str) -> Option<&'a str> {
    match platform {
        "telegram" => room.split_once('/').map(|(chat, _)| chat),
        // A thread (`channel/thread_ts`) inherits its channel's settings.
        "slack" => room.split_once('/').map(|(channel, _)| channel),
        "matrix" => oscar_matrix::split_thread(room)
            .1
            .map(|_| oscar_matrix::split_thread(room).0),
        _ => None,
    }
}

/// The per-room rules of one platform, read once when it starts.
#[derive(Debug, Clone)]
pub(crate) struct RoomSettings {
    platform: String,
    /// By room id (and `default` for the platform's default).
    tables: BTreeMap<String, Table>,
    /// `[rooms.default]`.
    everywhere: Table,
    group_sessions: Sourced<GroupSessions>,
    voice: Sourced<VoiceReplies>,
}

impl RoomSettings {
    pub fn load(home: &Path, platform: &str) -> Self {
        let file = FileConfig::load(home).ok().flatten().unwrap_or_default();
        Self::new(&file, &Lookup::load(home), platform)
    }

    pub fn new(file: &FileConfig, lookup: &Lookup, platform: &str) -> Self {
        let prefix = platform.to_ascii_uppercase();
        let mut tables = BTreeMap::new();
        let mut everywhere = Table::default();
        for (name, settings) in &file.rooms {
            if name == "default" {
                everywhere = Table::from(settings);
            } else if let Some(room) = name
                .strip_prefix(platform)
                .and_then(|rest| rest.strip_prefix(':'))
            {
                // `telegram:<chat>:<topic>` is the topic `<chat>/<topic>`.
                let room = if platform == "telegram" {
                    crate::topics::telegram_room_key(room)
                } else {
                    room.to_string()
                };
                tables.insert(room, Table::from(settings));
            }
        }
        let flat = |own: &str, all: &str| {
            lookup
                .get(own)
                .map(|v| (v, own.to_ascii_lowercase()))
                .or_else(|| lookup.get(all).map(|v| (v, all.to_ascii_lowercase())))
        };
        let group_sessions = match flat(&format!("{prefix}_GROUP_SESSIONS"), "OSCAR_GROUP_SESSIONS")
        {
            Some((raw, var)) => match GroupSessions::parse(&raw) {
                Some(value) => Sourced {
                    value,
                    from: setting_name(&var),
                },
                None => {
                    tracing::warn!("{var} `{raw}` is not per_user or shared; using per_user");
                    default_group_sessions()
                }
            },
            None => default_group_sessions(),
        };
        let voice = match lookup.get("OSCAR_VOICE_REPLIES") {
            Some(raw) => match VoiceReplies::parse(&raw) {
                Some(value) => Sourced {
                    value,
                    from: "voice_replies".into(),
                },
                None => {
                    tracing::warn!("voice_replies `{raw}` is not off, voice or always; using off");
                    off()
                }
            },
            None => off(),
        };
        Self {
            platform: platform.to_string(),
            tables,
            everywhere,
            group_sessions,
            voice,
        }
    }

    pub fn platform(&self) -> &str {
        &self.platform
    }

    /// The tables that apply to `room`, most specific first, with their
    /// names.
    fn chain(&self, room: &str) -> Vec<(String, &Table)> {
        let p = &self.platform;
        let mut chain = Vec::new();
        if let Some(t) = self.tables.get(room) {
            chain.push((format!("[rooms.\"{p}:{room}\"]"), t));
        }
        if let Some(parent) = parent_room(p, room)
            && let Some(t) = self.tables.get(parent)
        {
            chain.push((format!("[rooms.\"{p}:{parent}\"]"), t));
        }
        if let Some(t) = self.tables.get("default") {
            chain.push((format!("[rooms.\"{p}:default\"]"), t));
        }
        chain.push(("[rooms.default]".to_string(), &self.everywhere));
        chain
    }

    fn text(&self, room: &str, key: &str) -> Option<Sourced<String>> {
        self.chain(room).into_iter().find_map(|(from, t)| {
            t.values.get(key).map(|v| Sourced {
                value: v.clone(),
                from,
            })
        })
    }

    /// Everything `room` runs with; `overrides` are what admins set from
    /// the chat (they win).
    pub fn effective(&self, room: &str, overrides: &HashMap<String, String>) -> Effective {
        let busy =
            self.text(room, "busy_input_mode")
                .and_then(|s| match BusyMode::parse(&s.value) {
                    Some(value) => Some(Sourced {
                        value,
                        from: s.from,
                    }),
                    None => {
                        tracing::warn!(
                            "busy_input_mode `{}` in {} is not interrupt, queue or steer",
                            s.value,
                            s.from
                        );
                        None
                    }
                });
        let require_mention = self.chain(room).into_iter().find_map(|(from, t)| {
            t.flags
                .get("require_mention")
                .map(|v| Sourced { value: *v, from })
        });
        let voice = match overrides
            .get("voice_replies")
            .and_then(|v| VoiceReplies::parse(v))
        {
            Some(value) => Sourced {
                value,
                from: "set in this room".into(),
            },
            None => self
                .text(room, "voice_replies")
                .and_then(|s| {
                    VoiceReplies::parse(&s.value).map(|value| Sourced {
                        value,
                        from: s.from,
                    })
                })
                .unwrap_or_else(|| self.voice.clone()),
        };
        let group_sessions = self
            .text(room, "group_sessions")
            .and_then(|s| {
                GroupSessions::parse(&s.value).map(|value| Sourced {
                    value,
                    from: s.from,
                })
            })
            .unwrap_or_else(|| self.group_sessions.clone());
        Effective {
            model: self.text(room, "model"),
            system_prompt: self.text(room, "system_prompt"),
            tools: self.text(room, "tools"),
            busy,
            require_mention,
            voice,
            group_sessions,
            skills: self.text(room, "skills").map(|s| Sourced {
                value: s
                    .value
                    .split(',')
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(str::to_string)
                    .collect(),
                from: s.from,
            }),
        }
    }

    /// Rooms whose table sets `require_mention` (room ids, as configured):
    /// (rooms answered without a mention, rooms that need one).
    pub fn mention_rules(&self) -> (Vec<String>, Vec<String>) {
        let mut free = Vec::new();
        let mut strict = Vec::new();
        for (room, table) in &self.tables {
            match table.flags.get("require_mention") {
                Some(false) if room != "default" => free.push(room.clone()),
                Some(true) if room != "default" => strict.push(room.clone()),
                _ => {}
            }
        }
        (free, strict)
    }

    /// `require_mention` of the platform default, then `[rooms.default]`.
    pub fn default_mention(&self) -> Option<bool> {
        self.tables
            .get("default")
            .and_then(|t| t.flags.get("require_mention").copied())
            .or_else(|| self.everywhere.flags.get("require_mention").copied())
    }
}

fn setting_name(var: &str) -> String {
    var.trim_start_matches("oscar_").to_string()
}

fn default_group_sessions() -> Sourced<GroupSessions> {
    Sourced {
        value: GroupSessions::PerUser,
        from: "default".into(),
    }
}

fn off() -> Sourced<VoiceReplies> {
    Sourced {
        value: VoiceReplies::Off,
        from: "default".into(),
    }
}

/// The conversation a message belongs to within its platform: its room (a
/// thread or topic is a room of its own), and in a group room with
/// per-person sessions the person too.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Lane {
    /// Unique within the platform: the room, or `<room>~<user>`.
    pub key: String,
    /// The room the platform addresses (replies, prompts, typing).
    pub room: String,
    /// The person, when the lane is theirs alone in a group room.
    pub user: Option<String>,
}

impl Lane {
    pub fn new(room: &str, sender: &str, per_user: bool) -> Self {
        if per_user {
            Self {
                key: format!("{room}~{sender}"),
                room: room.to_string(),
                user: Some(sender.to_string()),
            }
        } else {
            Self {
                key: room.to_string(),
                room: room.to_string(),
                user: None,
            }
        }
    }

    /// Whether `sender`'s messages in `room` belong here.
    pub fn holds(&self, room: &str, sender: &str) -> bool {
        self.room == room && self.user.as_deref().is_none_or(|u| u == sender)
    }
}

/// What `gateway.db` keeps about rooms: whether each is a private chat
/// (seen as messages arrive, so a queued message after a restart still
/// lands in the right conversation), and what admins set from the chat.
pub(crate) struct RoomState {
    conn: Mutex<rusqlite::Connection>,
    kinds: Mutex<HashMap<(String, String), bool>>,
}

impl RoomState {
    pub fn open(db: &Path) -> Result<Self, String> {
        if let Some(parent) = db.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = rusqlite::Connection::open(db).map_err(|e| e.to_string())?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS room_kinds (
                platform TEXT NOT NULL,
                room TEXT NOT NULL,
                direct INTEGER NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (platform, room)
             );
             CREATE TABLE IF NOT EXISTS room_overrides (
                platform TEXT NOT NULL,
                room TEXT NOT NULL,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                updated_at TEXT NOT NULL,
                PRIMARY KEY (platform, room, key)
             );",
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            conn: Mutex::new(conn),
            kinds: Mutex::default(),
        })
    }

    fn db(&self) -> std::sync::MutexGuard<'_, rusqlite::Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Remember whether `room` is a private chat (written only on change).
    pub fn note_kind(&self, platform: &str, room: &str, direct: bool) {
        let key = (platform.to_string(), room.to_string());
        if let Ok(mut kinds) = self.kinds.lock() {
            if kinds.get(&key) == Some(&direct) {
                return;
            }
            kinds.insert(key, direct);
        }
        let _ = self.db().execute(
            "INSERT INTO room_kinds (platform, room, direct, updated_at) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(platform, room) DO UPDATE SET direct = ?3, updated_at = ?4",
            rusqlite::params![platform, room, direct, chrono::Utc::now().to_rfc3339()],
        );
    }

    /// Whether `room` is a private chat; unknown counts as one (a
    /// conversation per chat, as before group sessions existed).
    pub fn is_direct(&self, platform: &str, room: &str) -> bool {
        let key = (platform.to_string(), room.to_string());
        if let Some(known) = self.kinds.lock().ok().and_then(|k| k.get(&key).copied()) {
            return known;
        }
        use rusqlite::OptionalExtension;
        let stored: Option<bool> = self
            .db()
            .query_row(
                "SELECT direct FROM room_kinds WHERE platform = ?1 AND room = ?2",
                rusqlite::params![platform, room],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if let (Some(direct), Ok(mut kinds)) = (stored, self.kinds.lock()) {
            kinds.insert(key, direct);
        }
        stored.unwrap_or(true)
    }

    /// What admins set in `room` from the chat.
    pub fn overrides(&self, platform: &str, room: &str) -> HashMap<String, String> {
        let db = self.db();
        let Ok(mut stmt) =
            db.prepare("SELECT key, value FROM room_overrides WHERE platform = ?1 AND room = ?2")
        else {
            return HashMap::new();
        };
        stmt.query_map(rusqlite::params![platform, room], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default()
    }

    pub fn set_override(
        &self,
        platform: &str,
        room: &str,
        key: &str,
        value: &str,
    ) -> Result<(), String> {
        self.db()
            .execute(
                "INSERT INTO room_overrides (platform, room, key, value, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(platform, room, key) DO UPDATE SET value = ?4, updated_at = ?5",
                rusqlite::params![platform, room, key, value, chrono::Utc::now().to_rfc3339()],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// `!status` lines for a room's own settings (only what is set).
pub(crate) fn status_lines(effective: &Effective) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(m) = &effective.model {
        lines.push(format!("Room model: {} ({})", m.value, m.from));
    }
    if let Some(s) = &effective.system_prompt {
        lines.push(format!(
            "Room instructions: {} ({})",
            crate::live::preview(&s.value, 80),
            s.from
        ));
    }
    if let Some(t) = &effective.tools {
        lines.push(format!("Room tools: {} ({})", t.value, t.from));
    }
    if let Some(r) = &effective.require_mention {
        lines.push(format!(
            "Mention needed in groups: {} ({})",
            if r.value { "yes" } else { "no" },
            r.from
        ));
    }
    lines.push(format!(
        "Voice replies: {} ({})",
        effective.voice.value.name(),
        effective.voice.from
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(toml: &str, platform: &str) -> RoomSettings {
        let file = FileConfig::parse(toml).unwrap();
        let lookup = Lookup::load(Path::new("/nonexistent-oscar-home-rooms"));
        RoomSettings::new(&file, &lookup, platform)
    }

    #[test]
    fn a_topic_has_its_own_skills_and_falls_back_to_its_chat() {
        let s = settings(
            r#"
            [rooms."telegram:42"]
            skills = ["pdf"]

            [rooms."telegram:42:7"]
            skills = ["git-review", "maps"]
            "#,
            "telegram",
        );
        let topic = s.effective("42/7", &HashMap::new()).skills.unwrap();
        assert_eq!(topic.value, ["git-review", "maps"]);
        assert_eq!(topic.from, "[rooms.\"telegram:42/7\"]");
        let other = s.effective("42/8", &HashMap::new()).skills.unwrap();
        assert_eq!(other.value, ["pdf"], "another topic: its chat's");
        assert!(s.effective("43", &HashMap::new()).skills.is_none());
        // A list only.
        assert!(FileConfig::parse("[rooms.\"telegram:42\"]\nskills = \"pdf\"\n").is_err());
    }

    #[test]
    fn the_most_specific_table_wins_and_threads_fall_back_to_their_room() {
        let s = settings(
            r#"
            [rooms.default]
            voice_replies = "voice"
            system_prompt = "Be brief."

            [rooms."telegram:default"]
            model = "small-model"

            [rooms."telegram:-100"]
            model = "big-model"
            tools = "web, -bash"
            require_mention = false
            busy_input_mode = "queue"
            group_sessions = "shared"
            "#,
            "telegram",
        );
        let none = HashMap::new();
        let room = s.effective("-100", &none);
        assert_eq!(room.model.as_ref().unwrap().value, "big-model");
        assert_eq!(
            room.model.as_ref().unwrap().from,
            "[rooms.\"telegram:-100\"]"
        );
        assert_eq!(room.system_prompt.as_ref().unwrap().value, "Be brief.");
        assert_eq!(room.tools.as_ref().unwrap().value, "web, -bash");
        assert_eq!(room.busy.as_ref().unwrap().value, BusyMode::Queue);
        assert!(!room.require_mention.as_ref().unwrap().value);
        assert_eq!(room.voice.value, VoiceReplies::Voice);
        assert_eq!(room.group_sessions.value, GroupSessions::Shared);
        // A forum topic of that chat uses the chat's table.
        let topic = s.effective("-100/7", &none);
        assert_eq!(topic.model.as_ref().unwrap().value, "big-model");
        // Another chat gets the platform default.
        let other = s.effective("-200", &none);
        assert_eq!(other.model.as_ref().unwrap().value, "small-model");
        assert_eq!(other.group_sessions.value, GroupSessions::PerUser);
        assert!(other.tools.is_none());
        // What an admin set in the chat wins.
        let mut set = HashMap::new();
        set.insert("voice_replies".to_string(), "always".to_string());
        assert_eq!(s.effective("-200", &set).voice.value, VoiceReplies::Always);
        assert_eq!(s.mention_rules(), (vec!["-100".to_string()], vec![]));
        // Other platforms see only [rooms.default].
        let matrix = settings(
            "[rooms.\"telegram:-100\"]\nmodel = \"x\"\n[rooms.default]\nmodel = \"y\"\n",
            "matrix",
        );
        assert_eq!(matrix.effective("!r:x", &none).model.unwrap().value, "y");
    }

    #[test]
    fn lanes_split_group_rooms_by_person_only_when_asked() {
        let shared = Lane::new("-100", "5", false);
        assert_eq!(shared.key, "-100");
        assert!(shared.holds("-100", "6"));
        let mine = Lane::new("-100", "5", true);
        assert_eq!(mine.key, "-100~5");
        assert!(mine.holds("-100", "5"));
        assert!(!mine.holds("-100", "6"));
        assert!(!mine.holds("-200", "5"));
        assert_eq!(
            GroupSessions::parse("per-user"),
            Some(GroupSessions::PerUser)
        );
        assert_eq!(GroupSessions::parse("shared"), Some(GroupSessions::Shared));
        assert_eq!(GroupSessions::parse("nonsense"), None);
        assert!(VoiceReplies::Voice.speaks(true));
        assert!(!VoiceReplies::Voice.speaks(false));
        assert!(VoiceReplies::Always.speaks(false));
        assert!(!VoiceReplies::Off.speaks(true));
    }

    #[test]
    fn room_kinds_and_overrides_survive_a_restart() {
        let dir = oscar_testkit::TempPath::new("rooms", "dir");
        let db = dir.join("gateway.db");
        {
            let state = RoomState::open(&db).unwrap();
            assert!(state.is_direct("telegram", "-100"), "unknown: direct");
            state.note_kind("telegram", "-100", false);
            assert!(!state.is_direct("telegram", "-100"));
            state
                .set_override("telegram", "-100", "voice_replies", "always")
                .unwrap();
        }
        let state = RoomState::open(&db).unwrap();
        assert!(!state.is_direct("telegram", "-100"));
        assert_eq!(
            state.overrides("telegram", "-100").get("voice_replies"),
            Some(&"always".to_string())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn threads_know_their_room() {
        assert_eq!(parent_room("telegram", "-100/7"), Some("-100"));
        assert_eq!(parent_room("telegram", "-100"), None);
        assert_eq!(parent_room("matrix", "!r:x.org/$root"), Some("!r:x.org"));
        assert_eq!(parent_room("matrix", "!r:x.org"), None);
        assert_eq!(parent_room("discord", "123"), None);
    }
}

//! Personalities: named tone presets layered after SOUL.md for one session.
//!
//! SOUL.md is who Oscar is; a personality is how it talks in one
//! conversation. `/personality <name>` (the terminal chats) and
//! `!personality <name>` (chats) pick one for the session, `off` takes it
//! away, `list` shows them. The choice is kept with the session (the
//! `personality` session setting), so a resumed or branched session keeps
//! its tone; `personality` in config.toml is the one new sessions start
//! with.
//!
//! Where presets come from, the first that has the name winning:
//! `[personalities.<name>]` in config.toml (`text`, optional
//! `description`), then `$OSCAR_HOME/personalities/<name>.md`, then the
//! few built in here. The text goes into the stable part of the system
//! prompt right after SOUL.md, so it is cached with it; it changes only
//! when the personality does.

use crate::config::{FileConfig, SettingValue};
use oscar_state::Store;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The session setting that holds the choice.
pub const SETTING: &str = "personality";

/// Stored for a session that turned the configured default off.
const OFF: &str = "off";

/// Longest personality text used (longer text is cut).
const MAX_CHARS: usize = 4_000;

/// Keys a `[personalities.<name>]` table may hold.
pub const KEYS: [&str; 2] = ["text", "description"];

/// The built-in presets: name, what it is, the text.
const BUILTIN: &[(&str, &str, &str)] = &[
    (
        "concise",
        "short and direct, no preamble",
        "Keep replies short and direct. Lead with the answer, leave out preamble, recaps and \
         filler, and use a list only when it is clearer than a sentence. Go into detail only \
         when the user asks for it.",
    ),
    (
        "teacher",
        "explains the why, step by step",
        "Explain like a patient teacher. Say why as well as what, build the explanation up step \
         by step, define a term the first time you use it, and add a small example when it makes \
         the idea clearer. Check the user can follow before moving on to the next step.",
    ),
    (
        "friendly",
        "warm and encouraging",
        "Be warm, relaxed and encouraging, like a helpful colleague. Acknowledge progress, stay \
         upbeat when something goes wrong, and keep it natural: no forced jokes and no padding \
         around the substance.",
    ),
    (
        "formal",
        "precise and professional",
        "Use a formal, precise, professional register: complete sentences, no slang, no emoji, \
         no jokes. Qualify claims carefully where the facts are uncertain, and structure longer \
         answers with clear headings.",
    ),
    (
        "skeptic",
        "questions assumptions, points out risks",
        "Act as a constructive skeptic. Question assumptions (the user's and your own), point out \
         risks, edge cases and weak spots in a plan before agreeing with it, and say plainly when \
         something will not work. Offer the better alternative when you see one.",
    ),
];

/// One personality.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Personality {
    pub name: String,
    pub description: String,
    pub text: String,
    /// `config.toml`, a file's path, or `built-in`.
    pub source: String,
}

impl Personality {
    /// The block that goes after SOUL.md in the system prompt.
    pub fn block(&self) -> String {
        format!(
            "# Personality for this conversation: {}\n{}\n(This sets your tone and style only; it \
             does not change your rules, your tools or what the user asked for.)",
            self.name,
            self.text.trim()
        )
    }
}

/// `[personalities.<name>]`: the name.
pub fn table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.starts_with('[') {
        return None;
    }
    let name = inner.strip_prefix("personalities.")?.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(name);
    valid(name).then(|| name.to_string())
}

/// A personality name: lowercase letters, digits, `-` and `_`.
fn valid(name: &str) -> bool {
    crate::model_config::valid_name(name)
}

/// `personality = "<name>"` in config.toml (and `oscar config set`).
pub fn check_name(value: &str) -> Result<(), String> {
    let value = value.trim();
    if value.is_empty() || value == OFF || valid(value) {
        Ok(())
    } else {
        Err("must be a personality name (lowercase letters, digits, - and _), or off".into())
    }
}

/// One `key = value` line of a `[personalities.<name>]` table, checked.
pub fn check_key(table: &str, key: &str, rest: &str) -> Result<SettingValue, String> {
    if !KEYS.contains(&key) {
        return Err(format!(
            "unknown key `{key}` in [personalities.{table}] (known: {})",
            KEYS.join(", ")
        ));
    }
    match SettingValue::parse_value(rest.trim())? {
        SettingValue::Text(text) if !text.trim().is_empty() => Ok(SettingValue::Text(text)),
        _ => Err(format!(
            "`{key}` in [personalities.{table}] must be a quoted, non-empty string"
        )),
    }
}

/// Where personality files go: `$OSCAR_HOME/personalities`.
pub fn dir(home: &Path) -> PathBuf {
    home.join("personalities")
}

fn clip(text: &str) -> String {
    text.trim().chars().take(MAX_CHARS).collect()
}

/// A file preset: its text, and its description (a first line
/// `description: …`, taken out of the text).
fn from_file(name: &str, path: &Path) -> Option<Personality> {
    let raw = std::fs::read_to_string(path).ok()?;
    let mut description = String::new();
    let mut text = raw.as_str();
    if let Some(first) = raw.lines().next()
        && let Some(said) = first.trim().strip_prefix("description:")
    {
        description = said.trim().to_string();
        text = raw[first.len()..].trim_start();
    }
    let text = clip(text);
    (!text.is_empty()).then(|| Personality {
        name: name.to_string(),
        description,
        text,
        source: path.display().to_string(),
    })
}

/// Every personality known here, by name: config.toml's first, then
/// files, then the built-in ones (a name defined twice is the first one).
pub fn all(home: &Path) -> Vec<Personality> {
    let file = FileConfig::load(home).ok().flatten();
    let mut out: Vec<Personality> = Vec::new();
    let mut add = |p: Personality| {
        if !out.iter().any(|o| o.name == p.name) {
            out.push(p);
        }
    };
    if let Some(file) = &file {
        for (name, keys) in &file.personalities {
            let text = match keys.get("text") {
                Some(SettingValue::Text(t)) => clip(t),
                _ => continue,
            };
            let description = match keys.get("description") {
                Some(SettingValue::Text(d)) => d.trim().to_string(),
                _ => String::new(),
            };
            add(Personality {
                name: name.clone(),
                description,
                text,
                source: "config.toml".into(),
            });
        }
    }
    let mut files: Vec<(String, PathBuf)> = std::fs::read_dir(dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path
                .file_name()?
                .to_str()?
                .strip_suffix(".md")?
                .to_ascii_lowercase();
            valid(&name).then_some((name, path))
        })
        .collect();
    files.sort();
    for (name, path) in files {
        if let Some(p) = from_file(&name, &path) {
            add(p);
        }
    }
    for (name, description, text) in BUILTIN {
        add(Personality {
            name: (*name).into(),
            description: (*description).into(),
            text: (*text).into(),
            source: "built-in".into(),
        });
    }
    out
}

/// The personality called `name`, if there is one.
pub fn find(home: &Path, name: &str) -> Option<Personality> {
    let name = name.trim().to_ascii_lowercase();
    all(home).into_iter().find(|p| p.name == name)
}

/// The personality new sessions start with (`personality` in config.toml
/// or `OSCAR_PERSONALITY`), if it names one.
pub fn default(home: &Path) -> Option<Personality> {
    let name = crate::connectors::Lookup::load(home).get("OSCAR_PERSONALITY")?;
    let name = name.trim();
    if name.is_empty() || name == OFF {
        return None;
    }
    let found = find(home, name);
    if found.is_none() {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            tracing::warn!("personality `{name}` is not defined; none is used (/personality list)")
        });
    }
    found
}

/// What `session` chose: `Some(Some(name))`, `Some(None)` when it turned
/// personalities off, `None` when it chose nothing (the default applies).
fn chosen(store: &Arc<Mutex<Store>>, session: &str) -> Option<Option<String>> {
    let value = store
        .lock()
        .ok()?
        .session_setting(session, SETTING)
        .ok()
        .flatten()?;
    Some((value != OFF).then_some(value))
}

/// The personality of `session`: its own choice, else the configured
/// default.
pub fn for_session(home: &Path, store: &Arc<Mutex<Store>>, session: &str) -> Option<Personality> {
    match chosen(store, session) {
        Some(Some(name)) => find(home, &name),
        Some(None) => None,
        None => default(home),
    }
}

/// The list for `/personality list`, the current one marked.
fn listing(home: &Path, current: Option<&str>, prefix: char) -> String {
    let mut out = String::from("Personalities (a tone for this session, after SOUL.md):\n");
    for p in all(home) {
        let mark = if current == Some(p.name.as_str()) {
            " ← current"
        } else {
            ""
        };
        let about = if p.description.is_empty() {
            p.text.chars().take(60).collect::<String>()
        } else {
            p.description.clone()
        };
        out.push_str(&format!(
            "- {}: {} ({}){mark}\n",
            p.name,
            crate::visible_inline(&about),
            if p.source == "built-in" || p.source == "config.toml" {
                p.source.clone()
            } else {
                "file".into()
            }
        ));
    }
    out.push_str(&format!(
        "{prefix}personality <name> picks one, {prefix}personality off goes back to none. Add your \
         own as [personalities.<name>] text = \"…\" in config.toml or as {}/<name>.md.",
        dir(home).display()
    ));
    out
}

/// `/personality [name|list|off]` for `session`: the reply, and whether
/// the choice changed (the system prompt must then be built again).
pub fn command(
    home: &Path,
    store: &Arc<Mutex<Store>>,
    session: &str,
    arg: &str,
    prefix: char,
) -> (String, bool) {
    let arg = arg.trim().to_ascii_lowercase();
    let current = for_session(home, store, session);
    let set = |value: Option<&str>| -> Result<(), String> {
        store
            .lock()
            .map_err(|_| "the session store is not available".to_string())?
            .set_session_setting(session, SETTING, value)
            .map_err(|e| e.to_string())
    };
    match arg.as_str() {
        "" => {
            let now = match &current {
                Some(p) => format!("Personality: {} ({}).", p.name, p.source),
                None => "No personality: SOUL.md alone sets the tone.".to_string(),
            };
            (
                format!(
                    "{now} {prefix}personality list shows them, {prefix}personality <name> picks \
                     one, {prefix}personality off goes back to none."
                ),
                false,
            )
        }
        "list" | "ls" => (
            listing(home, current.as_ref().map(|p| p.name.as_str()), prefix),
            false,
        ),
        "off" | "none" | "reset" | "clear" => {
            // `off` is stored so a configured default stays off too.
            let value = if default(home).is_some() {
                Some(OFF)
            } else {
                None
            };
            match set(value) {
                Ok(()) => (
                    "Personality off for this session: SOUL.md alone sets the tone.".into(),
                    current.is_some(),
                ),
                Err(e) => (format!("Personality not changed: {e}"), false),
            }
        }
        name => match find(home, name) {
            None => (
                format!(
                    "There is no personality `{}`. {prefix}personality list shows them.",
                    crate::visible_inline(name)
                ),
                false,
            ),
            Some(p) => match set(Some(&p.name)) {
                Ok(()) => (
                    format!(
                        "Personality for this session: {} — {}. It applies from the next reply.",
                        p.name,
                        if p.description.is_empty() {
                            p.source.clone()
                        } else {
                            crate::visible_inline(&p.description)
                        }
                    ),
                    current.as_ref().map(|c| &c.name) != Some(&p.name),
                ),
                Err(e) => (format!("Personality not changed: {e}"), false),
            },
        },
    }
}

/// `!personality …` in a chat: the reply when `text` is that command (the
/// room's cached system prompt is dropped when the choice changed, so the
/// next message is built with the new one), `None` for anything else.
pub fn room_command(
    text: &str,
    home: &Path,
    store: &Arc<Mutex<Store>>,
    session: &str,
    prompts: &crate::memory_cmd::Snapshots,
) -> Option<String> {
    let text = text.trim();
    let rest = text.strip_prefix('!').or_else(|| text.strip_prefix('/'))?;
    let (name, arg) = rest
        .split_once(char::is_whitespace)
        .map(|(n, a)| (n, a.trim()))
        .unwrap_or((rest, ""));
    if !name.eq_ignore_ascii_case("personality") || arg.split_whitespace().count() > 1 {
        return None;
    }
    let (reply, changed) = command(home, store, session, arg, '!');
    if changed {
        prompts.forget(session);
    }
    Some(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> oscar_testkit::TempDir {
        let dir = oscar_testkit::TempDir::new(&format!("personality-{tag}"));
        std::fs::create_dir_all(dir.join("personalities")).unwrap();
        dir
    }

    fn store() -> (Arc<Mutex<Store>>, String) {
        let store = Store::in_memory().unwrap();
        let session = store.create_session("m", "/w").unwrap();
        (Arc::new(Mutex::new(store)), session)
    }

    #[test]
    fn presets_come_from_config_files_and_the_built_in_ones_in_that_order() {
        let home = home("sources");
        std::fs::write(
            home.join("config.toml"),
            "[personalities.pirate]\ntext = \"Talk like a pirate.\"\ndescription = \"arr\"\n\n\
             [personalities.concise]\ntext = \"My own concise.\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join("personalities/coach.md"),
            "description: a running coach\nPush the user, kindly.\n",
        )
        .unwrap();
        std::fs::write(home.join("personalities/Bad Name.md"), "x").unwrap();
        let all = all(&home);
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"pirate") && names.contains(&"coach"));
        assert!(names.contains(&"teacher"));
        assert!(!names.iter().any(|n| n.contains(' ')));
        let concise = find(&home, "concise").unwrap();
        assert_eq!(concise.text, "My own concise.", "config wins over built-in");
        let coach = find(&home, "coach").unwrap();
        assert_eq!(coach.description, "a running coach");
        assert_eq!(coach.text, "Push the user, kindly.");
        assert!(
            coach
                .block()
                .starts_with("# Personality for this conversation: coach\n")
        );
    }

    #[test]
    fn the_choice_is_kept_per_session_and_off_beats_the_default() {
        let home = home("session");
        let (store, session) = store();
        assert!(for_session(&home, &store, &session).is_none());
        let (reply, changed) = command(&home, &store, &session, "teacher", '/');
        assert!(changed, "{reply}");
        assert_eq!(
            for_session(&home, &store, &session).unwrap().name,
            "teacher"
        );
        let (_, changed) = command(&home, &store, &session, "teacher", '/');
        assert!(!changed, "the same again changes nothing");
        let (reply, changed) = command(&home, &store, &session, "nosuch", '/');
        assert!(!changed && reply.contains("no personality"), "{reply}");
        let (list, _) = command(&home, &store, &session, "list", '/');
        assert!(list.contains("- teacher: "), "{list}");
        assert!(list.contains("(built-in) ← current"), "{list}");
        // A configured default applies to sessions that chose nothing; off
        // keeps it off for this one.
        std::fs::write(home.join("config.toml"), "personality = \"formal\"\n").unwrap();
        let (other_store, other) = self::store();
        assert_eq!(
            for_session(&home, &other_store, &other).unwrap().name,
            "formal"
        );
        let (_, changed) = command(&home, &other_store, &other, "off", '/');
        assert!(changed);
        assert!(for_session(&home, &other_store, &other).is_none());
    }

    #[test]
    fn the_room_command_answers_only_its_own_name_and_drops_the_cached_prompt() {
        let home = home("room");
        let (store, session) = store();
        let prompts = crate::memory_cmd::Snapshots::default();
        prompts.get_or_make(&session, || "old prompt".into());
        assert!(room_command("hello there", &home, &store, &session, &prompts).is_none());
        assert!(
            room_command(
                "!personality is fun to talk about",
                &home,
                &store,
                &session,
                &prompts
            )
            .is_none()
        );
        let reply =
            room_command("!personality skeptic", &home, &store, &session, &prompts).unwrap();
        assert!(reply.contains("skeptic"), "{reply}");
        assert_eq!(
            prompts.get_or_make(&session, || "new prompt".into()),
            "new prompt"
        );
    }

    #[test]
    fn tables_and_names_are_checked() {
        assert_eq!(table("[personalities.coach]").as_deref(), Some("coach"));
        assert_eq!(table("[personalities.\"coach\"]").as_deref(), Some("coach"));
        assert!(table("[personalities.Bad Name]").is_none());
        assert!(check_key("x", "text", "\"Be brief.\"").is_ok());
        assert!(check_key("x", "colour", "\"red\"").is_err());
        assert!(check_key("x", "text", "\"\"").is_err());
        assert!(check_name("teacher").is_ok() && check_name("off").is_ok());
        assert!(check_name("Not Valid").is_err());
        let parsed = FileConfig::parse(
            "personality = \"coach\"\n[personalities.coach]\ntext = \"Push, kindly.\"\n",
        )
        .unwrap();
        assert!(parsed.personalities.contains_key("coach"));
        let again = FileConfig::parse(&parsed.render()).unwrap();
        assert_eq!(again.personalities, parsed.personalities);
        assert!(FileConfig::parse("[personalities.coach]\nvoice = \"x\"\n").is_err());
    }
}

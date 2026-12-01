//! How the terminal chats look and tell you things, from config.toml (or
//! the environment): the per-turn footer (`footer`), notifications when a
//! long turn ends or a question waits while you look elsewhere (`notify`,
//! `notify_after`), the status line's fields (`status_fields`), times
//! beside messages (`timestamps`), the transcript left in the scrollback
//! on leaving the full screen (`exit_transcript`), copying what the mouse
//! selects in the full screen (`copy_on_select`), and skins of your own
//! (`$OSCAR_HOME/skins/<name>.toml`).

use crate::connectors::Lookup;
use std::path::Path;
use std::time::Duration;

/// How the chats signal, when they do.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum NotifyMode {
    #[default]
    Off,
    /// The terminal bell (BEL).
    Bell,
    /// A desktop notification through the terminal (OSC 9 and OSC 777).
    Osc,
    Both,
}

impl NotifyMode {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" | "none" => Some(Self::Off),
            "bell" | "on" | "yes" | "true" => Some(Self::Bell),
            "osc" | "desktop" => Some(Self::Osc),
            "both" | "all" => Some(Self::Both),
            _ => None,
        }
    }
}

/// Seconds a turn must take before its end notifies, unless set.
pub const NOTIFY_AFTER_SECS: u64 = 30;
/// Exchanges left in the scrollback on leaving the full screen, unless set.
pub const EXIT_TRANSCRIPT_TURNS: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPrefs {
    /// The per-turn footer: time, files edited, read, commands (on unless
    /// `footer = off`, which keeps the token count only).
    pub footer: bool,
    pub notify: NotifyMode,
    /// A turn this long (or longer) notifies when it ends.
    pub notify_after: Duration,
    /// The status line's fields, in order; empty: all.
    pub status_fields: Vec<String>,
    pub timestamps: oscar_tui::Timestamps,
    /// Exchanges printed to the scrollback on leaving; 0: none.
    pub exit_transcript: usize,
    /// Dragging over the full screen's transcript selects text and copies
    /// it (on unless `copy_on_select = off`).
    pub copy_on_select: bool,
    /// The pixel pet and clickable links (see [`crate::tui_extras`]).
    pub extras: crate::tui_extras::Prefs,
}

impl Default for ChatPrefs {
    fn default() -> Self {
        Self {
            footer: true,
            notify: NotifyMode::Off,
            notify_after: Duration::from_secs(NOTIFY_AFTER_SECS),
            status_fields: Vec::new(),
            timestamps: oscar_tui::Timestamps::Off,
            exit_transcript: EXIT_TRANSCRIPT_TURNS,
            copy_on_select: true,
            extras: crate::tui_extras::Prefs::default(),
        }
    }
}

impl ChatPrefs {
    /// As configured in `home` (config.toml, then the environment). A
    /// value that cannot be read keeps the default, with a warning.
    pub fn load(home: &Path) -> Self {
        // The pets of your own, before `pet_kind` names one of them.
        crate::tui_extras::load_pets(home);
        let mut prefs = Self::from_lookup(&|name| Lookup::load(home).get(name));
        // What `/pet` saved last (over config.toml; the environment wins).
        crate::tui_extras::apply_saved(home, &mut prefs.extras);
        prefs
    }

    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut prefs = Self::default();
        let warn = |key: &str, value: &str| {
            tracing::warn!("{key} = `{value}` is not understood; using the default")
        };
        if let Some(v) = get("OSCAR_FOOTER") {
            match oscar_browser::parse_bool(&v) {
                Some(on) => prefs.footer = on,
                None => warn("footer", &v),
            }
        }
        if let Some(v) = get("OSCAR_NOTIFY") {
            match NotifyMode::parse(&v) {
                Some(mode) => prefs.notify = mode,
                None => warn("notify", &v),
            }
        }
        if let Some(v) = get("OSCAR_NOTIFY_AFTER") {
            match v.trim().parse::<u64>() {
                Ok(secs) => prefs.notify_after = Duration::from_secs(secs),
                Err(_) => warn("notify_after", &v),
            }
        }
        if let Some(v) = get("OSCAR_STATUS_FIELDS") {
            let fields = parse_fields(&v);
            match fields {
                Ok(fields) => prefs.status_fields = fields,
                Err(bad) => warn("status_fields", &bad),
            }
        }
        if let Some(v) = get("OSCAR_TIMESTAMPS") {
            match oscar_tui::Timestamps::parse(&v) {
                Some(t) => prefs.timestamps = t,
                None => warn("timestamps", &v),
            }
        }
        if let Some(v) = get("OSCAR_EXIT_TRANSCRIPT") {
            match v.trim().parse::<usize>() {
                Ok(n) => prefs.exit_transcript = n.min(1_000),
                Err(_) => match oscar_browser::parse_bool(&v) {
                    Some(false) => prefs.exit_transcript = 0,
                    Some(true) => prefs.exit_transcript = EXIT_TRANSCRIPT_TURNS,
                    None => warn("exit_transcript", &v),
                },
            }
        }
        if let Some(v) = get("OSCAR_COPY_ON_SELECT") {
            match oscar_browser::parse_bool(&v) {
                Some(on) => prefs.copy_on_select = on,
                None => warn("copy_on_select", &v),
            }
        }
        prefs.extras = crate::tui_extras::Prefs::from_lookup(get);
        prefs
    }
}

/// `model, context, tokens` → the field names (any case, commas or blanks
/// between them); the first unknown one as the error.
pub fn parse_fields(value: &str) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for word in value
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|w| !w.is_empty())
    {
        let lower = word.to_ascii_lowercase();
        if !oscar_tui::STATUS_FIELDS.contains(&lower.as_str()) {
            return Err(word.to_string());
        }
        out.push(lower);
    }
    Ok(out)
}

/// What a notification is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event {
    /// A turn that took this long ended.
    TurnDone(Duration),
    /// An approval, a question or a secret prompt waits.
    Waiting,
}

/// Whether `event` notifies: the mode is on, the terminal is not known to
/// have the focus (a terminal that never says counts as unfocused), and a
/// turn took long enough.
pub fn should_notify(prefs: &ChatPrefs, event: Event, focused: Option<bool>) -> bool {
    if prefs.notify == NotifyMode::Off || focused == Some(true) {
        return false;
    }
    match event {
        Event::TurnDone(took) => took >= prefs.notify_after,
        Event::Waiting => true,
    }
}

/// The bytes that signal `text` to the terminal in `mode`: BEL, and/or an
/// OSC 9 and an OSC 777 desktop notification. The text is made safe
/// (printable characters only, short).
pub fn notification(mode: NotifyMode, text: &str) -> String {
    let clean: String = text
        .chars()
        .filter(|c| !c.is_control() && *c != ';')
        .take(120)
        .collect();
    let osc = format!("\u{1b}]9;{clean}\u{7}\u{1b}]777;notify;Oscar;{clean}\u{7}");
    match mode {
        NotifyMode::Off => String::new(),
        NotifyMode::Bell => "\u{7}".into(),
        NotifyMode::Osc => osc,
        NotifyMode::Both => format!("\u{7}{osc}"),
    }
}

/// Register the skins in `$OSCAR_HOME/skins` (`<name>.toml`, the theme
/// keys; see `oscar_tui::register_skin`). The names registered, and what
/// was wrong with the others.
pub fn load_skins(home: &Path) -> (Vec<String>, Vec<String>) {
    let mut names = Vec::new();
    let mut problems = Vec::new();
    let Ok(entries) = std::fs::read_dir(home.join("skins")) else {
        return (names, problems);
    };
    let mut paths: Vec<std::path::PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .collect();
    paths.sort();
    for path in paths {
        let Some(name) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        // A skin file is small; anything big is not one.
        let text = match std::fs::metadata(&path) {
            Ok(meta) if meta.len() > 16 * 1024 => {
                problems.push(format!("skin `{name}`: larger than 16 KiB"));
                continue;
            }
            _ => match std::fs::read_to_string(&path) {
                Ok(text) => text,
                Err(e) => {
                    problems.push(format!("skin `{name}`: {e}"));
                    continue;
                }
            },
        };
        match oscar_tui::register_skin(name, &text) {
            Ok(theme) => names.push(theme.id().to_string()),
            Err(e) => problems.push(e),
        }
    }
    (names, problems)
}

/// The local time for timestamps: `2026-11-23 14:02:05`.
pub fn local_clock() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<String> {
        move |name: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn preferences_read_their_keys_and_keep_defaults_for_nonsense() {
        let prefs = ChatPrefs::from_lookup(&lookup(&[]));
        assert_eq!(prefs, ChatPrefs::default());
        assert!(prefs.footer);
        assert_eq!(prefs.exit_transcript, 5);
        assert!(prefs.copy_on_select);
        let prefs = ChatPrefs::from_lookup(&lookup(&[
            ("OSCAR_FOOTER", "off"),
            ("OSCAR_NOTIFY", "both"),
            ("OSCAR_NOTIFY_AFTER", "12"),
            ("OSCAR_STATUS_FIELDS", "Model, context  tokens"),
            ("OSCAR_TIMESTAMPS", "time"),
            ("OSCAR_EXIT_TRANSCRIPT", "off"),
            ("OSCAR_COPY_ON_SELECT", "off"),
        ]));
        assert!(!prefs.footer);
        assert!(!prefs.copy_on_select);
        assert_eq!(prefs.notify, NotifyMode::Both);
        assert_eq!(prefs.notify_after, Duration::from_secs(12));
        assert_eq!(prefs.status_fields, ["model", "context", "tokens"]);
        assert_eq!(prefs.timestamps, oscar_tui::Timestamps::Time);
        assert_eq!(prefs.exit_transcript, 0);
        let odd = ChatPrefs::from_lookup(&lookup(&[
            ("OSCAR_NOTIFY", "loudly"),
            ("OSCAR_STATUS_FIELDS", "model,weather"),
            ("OSCAR_EXIT_TRANSCRIPT", "3"),
            ("OSCAR_COPY_ON_SELECT", "sometimes"),
        ]));
        assert!(odd.copy_on_select);
        assert_eq!(odd.notify, NotifyMode::Off);
        assert!(odd.status_fields.is_empty());
        assert_eq!(odd.exit_transcript, 3);
        assert_eq!(parse_fields("model,weather"), Err("weather".into()));
    }

    #[test]
    fn notifications_go_out_only_when_on_unfocused_and_long_enough() {
        let mut prefs = ChatPrefs::default();
        let long = Event::TurnDone(Duration::from_secs(45));
        let short = Event::TurnDone(Duration::from_secs(3));
        assert!(!should_notify(&prefs, long, None), "off by default");
        prefs.notify = NotifyMode::Bell;
        assert!(should_notify(&prefs, long, None), "focus unknown");
        assert!(should_notify(&prefs, long, Some(false)));
        assert!(!should_notify(&prefs, long, Some(true)), "you are looking");
        assert!(!should_notify(&prefs, short, Some(false)));
        assert!(should_notify(&prefs, Event::Waiting, Some(false)));
        assert_eq!(notification(NotifyMode::Bell, "x"), "\u{7}");
        let osc = notification(NotifyMode::Both, "turn done\u{1b}]52;c;evil\u{7}; 4s");
        assert!(osc.starts_with('\u{7}'));
        assert!(
            osc.contains("\u{1b}]9;turn done]52cevil 4s\u{7}"),
            "{osc:?}"
        );
        assert!(osc.contains("\u{1b}]777;notify;Oscar;turn done"));
        assert_eq!(notification(NotifyMode::Off, "x"), "");
    }

    #[test]
    fn skins_are_read_from_the_skins_folder() {
        let dir = oscar_testkit::TempDir::new("skins");
        std::fs::create_dir_all(dir.join("skins")).unwrap();
        std::fs::write(
            dir.join("skins").join("dusk.toml"),
            "base = \"catppuccin\"\nheading = \"#ff9e64\"\n",
        )
        .unwrap();
        std::fs::write(dir.join("skins").join("broken.toml"), "heading = blue\n").unwrap();
        std::fs::write(dir.join("skins").join("notes.txt"), "not a skin").unwrap();
        let (names, problems) = load_skins(&dir);
        assert_eq!(names, ["dusk"]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("broken"));
        let dusk = oscar_tui::ThemeName::parse("dusk").unwrap();
        assert_eq!(dusk.rgb(oscar_tui::Role::Heading), (0xff, 0x9e, 0x64));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

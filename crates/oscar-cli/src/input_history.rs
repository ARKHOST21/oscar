//! The input history both chats share: `$OSCAR_HOME/history`.
//!
//! One entry per line, oldest first; a backslash escapes newlines (`\n`),
//! carriage returns (`\r`) and itself (`\\`), so multi-line messages
//! round-trip. The file is private (0600), keeps the last `history_size`
//! entries (5,000 by default; `0` saves nothing), and holds each line once
//! (sending it again moves it to the end). Lines that look like secrets
//! (API keys, tokens, `export X_TOKEN=…`, private keys) are never written,
//! nor very long ones (a large paste).
//!
//! Writes append, so two chats open at once both keep what they send; the
//! file is rewritten (de-duplicated and capped) when a chat starts.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Entries kept unless `history_size` says otherwise.
pub const DEFAULT_SIZE: usize = 5_000;
/// Longer entries stay in the running chat's memory only.
pub const MAX_ENTRY_CHARS: usize = 4_000;

#[derive(Debug, Clone)]
pub struct History {
    path: PathBuf,
    /// Entries kept; 0: nothing is saved.
    size: usize,
}

impl History {
    /// The history of `home`, sized by `history_size` (config.toml) or
    /// `OSCAR_HISTORY_SIZE`.
    pub fn of(home: &Path) -> Self {
        let size = crate::connectors::Lookup::load(home)
            .get("OSCAR_HISTORY_SIZE")
            .and_then(|v| v.trim().parse::<usize>().ok())
            .unwrap_or(DEFAULT_SIZE);
        Self::at(home.join("history"), size)
    }

    pub fn at(path: PathBuf, size: usize) -> Self {
        Self { path, size }
    }

    /// Entries kept (0: none).
    pub fn size(&self) -> usize {
        self.size
    }

    /// Whether anything is saved at all.
    pub fn enabled(&self) -> bool {
        self.size > 0
    }

    /// The saved entries, oldest first, each once, at most `size`. The
    /// file is tidied on the way (rewritten when it holds duplicates or
    /// too many lines, and made private).
    pub fn load(&self) -> Vec<String> {
        if !self.enabled() {
            return Vec::new();
        }
        let Ok(raw) = std::fs::read_to_string(&self.path) else {
            return Vec::new();
        };
        let lines: Vec<&str> = raw.lines().filter(|l| !l.is_empty()).collect();
        let entries = tidy(lines.iter().map(|l| decode(l)), self.size);
        if entries.len() != lines.len() {
            let _ = self.rewrite(&entries);
        } else {
            private(&self.path);
        }
        entries
    }

    /// Save one sent line (when it is worth keeping).
    pub fn add(&self, entry: &str) {
        if !self.enabled() || !worth_saving(entry) {
            return;
        }
        let _ = append(&self.path, &encode(entry));
    }

    fn rewrite(&self, entries: &[String]) -> std::io::Result<()> {
        let dir = self.path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let tmp = dir.join(format!(".history.{}.tmp", std::process::id()));
        {
            let mut file = open_private(&tmp, false)?;
            for entry in entries {
                writeln!(file, "{}", encode(entry))?;
            }
            file.sync_all()?;
        }
        std::fs::rename(&tmp, &self.path)
    }
}

/// Each entry once (its last occurrence wins the place), the newest `size`.
fn tidy(entries: impl Iterator<Item = String>, size: usize) -> Vec<String> {
    let all: Vec<String> = entries.collect();
    let mut seen = std::collections::HashSet::new();
    let mut kept: Vec<String> = Vec::new();
    for entry in all.into_iter().rev() {
        if entry.trim().is_empty() || !seen.insert(entry.clone()) {
            continue;
        }
        kept.push(entry);
        if kept.len() == size {
            break;
        }
    }
    kept.reverse();
    kept
}

/// Whether a sent line may go to the history file: not empty, not huge,
/// and nothing that looks like a secret.
pub fn worth_saving(entry: &str) -> bool {
    let trimmed = entry.trim();
    if trimmed.is_empty() || entry.chars().count() > MAX_ENTRY_CHARS {
        return false;
    }
    !looks_secret(entry)
}

/// Token shapes (what redaction would mask, keys Oscar was given), and
/// assignments to secret-named variables (`OPENAI_API_KEY=…`,
/// `--password …`).
pub fn looks_secret(entry: &str) -> bool {
    if oscar_core::secret::looks_like_secret(entry).is_some() || oscar_core::redact(entry) != entry
    {
        return true;
    }
    let words: Vec<&str> = entry.split_whitespace().collect();
    // `/config OPENAI_API_KEY sk-…`: a credentials.env value.
    if words.len() >= 3
        && words[0].eq_ignore_ascii_case("/config")
        && (secret_name(words[1]) || crate::config_cmd::credential_name(words[1]))
    {
        return true;
    }
    for (i, word) in words.iter().enumerate() {
        let word = word.trim_start_matches("export");
        if let Some((name, value)) = word.split_once('=') {
            let name = name.trim_start_matches('-');
            if !value.is_empty() && secret_name(name) {
                return true;
            }
        }
        // `--password hunter2`, `-p` style flags with a secret-sounding name.
        let flag = word.trim_start_matches('-');
        if word.starts_with('-')
            && secret_name(flag)
            && words.get(i + 1).is_some_and(|next| !next.starts_with('-'))
        {
            return true;
        }
    }
    false
}

fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase().replace('-', "_");
    if upper.is_empty() {
        return false;
    }
    oscar_tools::host::is_secret(&upper)
        || [
            "SECRET",
            "PASSWORD",
            "PASSWD",
            "TOKEN",
            "API_KEY",
            "APIKEY",
            "PASSPHRASE",
            "PRIVATE_KEY",
            "ACCESS_KEY",
        ]
        .iter()
        .any(|part| upper.contains(part))
}

pub fn encode(entry: &str) -> String {
    let mut out = String::with_capacity(entry.len());
    for c in entry.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

pub fn decode(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn open_private(path: &Path, append: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.create(true);
    if append {
        options.append(true);
    } else {
        options.write(true).truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn private(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path)
            && meta.permissions().mode() & 0o077 != 0
        {
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
    }
}

fn append(path: &Path, line: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut file = open_private(path, true)?;
    private(path);
    // One write per entry: two chats appending at once do not interleave.
    file.write_all(format!("{line}\n").as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new("history-test")
    }

    #[test]
    fn entries_round_trip_with_newlines_and_backslashes() {
        for text in ["plain", "two\nlines", "C:\\dir\\n", "a\\", "\r\n\\n"] {
            assert_eq!(decode(&encode(text)), text);
            assert!(!encode(text).contains('\n'));
        }
    }

    #[test]
    fn the_file_is_private_capped_and_holds_each_line_once() {
        let home = home();
        let path = home.join("history");
        let history = History::at(path.clone(), 3);
        assert!(history.load().is_empty(), "nothing yet");
        for line in ["one", "two", "one", "three\nlines", "four"] {
            history.add(line);
        }
        assert_eq!(history.load(), vec!["one", "three\nlines", "four"]);
        // The file was tidied: de-duplicated and capped.
        let raw = std::fs::read_to_string(&path).unwrap();
        assert_eq!(raw.lines().count(), 3, "{raw}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // Size 0 saves nothing.
        let off = History::at(home.join("off"), 0);
        off.add("hello");
        assert!(!home.join("off").exists());
        assert!(off.load().is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_wider_mode_is_narrowed_on_load() {
        let home = home();
        let path = home.join("history");
        std::fs::write(&path, "a\nb\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(History::at(path.clone(), 10).load(), vec!["a", "b"]);
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn lines_that_look_like_secrets_or_huge_pastes_are_not_saved() {
        for secret in [
            "use sk-abcdefghijklmnopqrstuvwxyz0123 for it",
            "!export OPENAI_API_KEY=abc123",
            "GITHUB_TOKEN=ghx_short",
            "curl -H 'Authorization: Bearer abcdefghijkl' https://x",
            "mysql --password hunter2",
            "login password=hunter2",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "/config OPENAI_API_KEY plain-looking-value",
            "/config MY_SERVICE_PASS hunter2",
        ] {
            assert!(!worth_saving(secret), "{secret}");
        }
        assert!(!worth_saving("   "));
        assert!(!worth_saving(&"x".repeat(MAX_ENTRY_CHARS + 1)));
        for fine in [
            "fix the password reset page",
            "run the tests with --token-limit",
            "explain @src/main.rs",
            "!git status",
            "what does TOKEN= do in this script?",
            "/config theme gruvbox",
        ] {
            assert!(worth_saving(fine), "{fine}");
        }
        let home = home();
        let history = History::at(home.join("history"), 10);
        history.add("export AWS_SECRET_ACCESS_KEY=abcdef");
        history.add("ok line");
        assert_eq!(history.load(), vec!["ok line"]);
        let _ = std::fs::remove_dir_all(&home);
    }
}

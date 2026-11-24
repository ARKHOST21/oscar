//! Credential locations: never written by a tool, never read through the
//! file tools.
//!
//! The built-in list is the places where a stolen or planted file gives
//! someone else a way in: SSH keys and `authorized_keys`, cloud and cluster
//! credentials, sudo rules, `.netrc`, GnuPG keys. Writes there are refused
//! for every tool (file tools by the real path, `bash` by the paths a
//! command names), whatever the approval mode; reads of those files and of
//! project `.env` files are refused for `read_file`, `search_files` and `@`
//! references. `protected_paths` adds more paths (refused for reads and
//! writes alike); `allow_credential_paths` turns the built-in list off,
//! never the user's own additions.

use std::path::{Component, Path, PathBuf};

/// `.env` files that are templates, meant to be shared: readable.
const ENV_TEMPLATES: [&str; 5] = ["example", "sample", "template", "dist", "defaults"];

/// What is guarded, for one agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathGuard {
    /// Home folders whose credential folders are guarded. `/root`,
    /// `/home/<user>` and `/Users/<user>` always are.
    pub homes: Vec<PathBuf>,
    /// `protected_paths`: refused for reads and writes.
    pub extra: Vec<PathBuf>,
    /// `allow_credential_paths`: the built-in list is off (dangerous).
    pub allow_credentials: bool,
}

/// The process's configuration (`protected_paths`, `allow_credential_paths`),
/// set once at start.
static CONFIGURED: std::sync::RwLock<(Vec<PathBuf>, bool)> =
    std::sync::RwLock::new((Vec::new(), false));

/// Apply the configuration to every [`PathGuard::process_default`] made from
/// now on.
pub fn configure(extra: Vec<PathBuf>, allow_credentials: bool) {
    if let Ok(mut c) = CONFIGURED.write() {
        *c = (extra, allow_credentials);
    }
}

impl Default for PathGuard {
    fn default() -> Self {
        Self::process_default()
    }
}

impl PathGuard {
    /// `$HOME`, with the process's configuration.
    pub fn process_default() -> Self {
        let (extra, allow_credentials) = CONFIGURED.read().map(|c| c.clone()).unwrap_or_default();
        Self {
            homes: std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|h| h.is_absolute())
                .into_iter()
                .collect(),
            extra,
            allow_credentials,
        }
    }

    /// For one home folder, nothing added (tests, and callers that know
    /// the home).
    pub fn for_home(home: impl Into<PathBuf>) -> Self {
        Self {
            homes: vec![home.into()],
            extra: Vec::new(),
            allow_credentials: false,
        }
    }

    pub fn with_extra(mut self, extra: Vec<PathBuf>) -> Self {
        self.extra = extra;
        self
    }

    pub fn allowing_credentials(mut self, allow: bool) -> Self {
        self.allow_credentials = allow;
        self
    }

    /// The first home folder (what `~` means in a command).
    fn home(&self) -> Option<&Path> {
        self.homes.first().map(PathBuf::as_path)
    }

    /// What kind of credential location `path` is, if it is one: the
    /// built-in list (unless allowed) and `protected_paths`.
    pub fn credential(&self, path: &Path) -> Option<&'static str> {
        let p = normalize(path);
        if !self.allow_credentials {
            if p.starts_with("/etc")
                && p.file_name().is_some()
                && p.strip_prefix("/etc").ok().is_some_and(|rest| {
                    rest.components().next().is_some_and(
                        |c| matches!(c, Component::Normal(n) if n.to_string_lossy().starts_with("sudoers")),
                    )
                })
            {
                return Some("sudo rules (/etc/sudoers)");
            }
            for home in self.home_candidates(&p) {
                if let Ok(rest) = p.strip_prefix(&home)
                    && let Some(kind) = in_home(rest)
                {
                    return Some(kind);
                }
            }
        }
        for extra in &self.extra {
            let lexical = normalize(extra);
            let real = extra.canonicalize().ok();
            if p.starts_with(&lexical) || real.is_some_and(|r| p.starts_with(r)) {
                return Some("a protected path (protected_paths)");
            }
        }
        None
    }

    /// Why a tool may not write `path`, or `None`.
    pub fn write_block(&self, path: &Path) -> Option<String> {
        self.credential(path)
            .map(|kind| refusal(path, kind, "write"))
    }

    /// Why the file tools may not read `path` (a credential file, a
    /// project `.env` file, a protected path), or `None`.
    pub fn read_block(&self, path: &Path) -> Option<String> {
        if let Some(kind) = self.credential(path) {
            return Some(refusal(path, kind, "read"));
        }
        if !self.allow_credentials && is_env_file(path) {
            return Some(format!(
                "{} holds environment secrets (.env); file tools do not read it. Ask the \
                 user for the values you need, or read the project's .env.example",
                path.display()
            ));
        }
        None
    }

    /// The home folders that may hold `path`: the configured ones, `/root`,
    /// and `/home/<user>` or `/Users/<user>` when `path` is under one.
    fn home_candidates(&self, path: &Path) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.homes.iter().map(|h| normalize(h)).collect();
        for h in &self.homes {
            if let Ok(real) = h.canonicalize() {
                out.push(real);
            }
        }
        out.push(PathBuf::from("/root"));
        let mut parts = path.components();
        if let (
            Some(Component::RootDir),
            Some(Component::Normal(top)),
            Some(Component::Normal(user)),
        ) = (parts.next(), parts.next(), parts.next())
            && (top == "home" || top == "Users")
        {
            out.push(Path::new("/").join(top).join(user));
        }
        out
    }

    /// The credential location a word of a shell command names, if any:
    /// `~/…`, `$HOME/…`, `${HOME}/…`, `~user/…`, an absolute path, or a
    /// relative path that starts with a credential folder (`.ssh/…`, as in
    /// a command run from the home folder).
    pub fn word_credential(&self, word: &str) -> Option<&'static str> {
        let word = word.trim().trim_matches(|c| c == '"' || c == '\'');
        if word.is_empty() {
            return None;
        }
        let expanded: Option<PathBuf> = if word == "~" || word == "$HOME" || word == "${HOME}" {
            self.home().map(Path::to_path_buf)
        } else if let Some(rest) = word
            .strip_prefix("~/")
            .or_else(|| word.strip_prefix("$HOME/"))
            .or_else(|| word.strip_prefix("${HOME}/"))
        {
            self.home().map(|h| h.join(rest))
        } else if let Some(rest) = word.strip_prefix('~') {
            // `~user/…`
            let (user, tail) = rest.split_once('/').unwrap_or((rest, ""));
            if user.is_empty()
                || !user
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
            {
                None
            } else if user == "root" {
                Some(PathBuf::from("/root").join(tail))
            } else {
                Some(PathBuf::from("/home").join(user).join(tail))
            }
        } else if word.starts_with('/') {
            Some(PathBuf::from(word))
        } else {
            None
        };
        match expanded {
            Some(path) => self.credential(&path),
            None if !self.allow_credentials => in_home(Path::new(word)),
            None => None,
        }
    }
}

/// The message for a refused credential path.
fn refusal(path: &Path, kind: &str, verb: &str) -> String {
    if kind.contains("protected_paths") {
        format!("{} is {kind}; tools may not {verb} it", path.display())
    } else {
        format!(
            "{} is {kind}: tools never {verb} credential files, in any approval mode \
             (allow_credential_paths turns this off; dangerous)",
            path.display()
        )
    }
}

/// A credential location relative to a home folder.
fn in_home(rest: &Path) -> Option<&'static str> {
    let parts: Vec<String> = rest
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let first = parts.first()?;
    match first.as_str() {
        ".ssh" => match parts.get(1).map(String::as_str) {
            // The client configuration and known hosts are ordinary files.
            Some("config" | "known_hosts" | "known_hosts.old") if parts.len() == 2 => None,
            _ => Some("SSH keys and authorized_keys (~/.ssh)"),
        },
        ".aws" => Some("cloud credentials (~/.aws)"),
        ".kube" if parts.get(1).map(String::as_str) == Some("config") => {
            Some("cluster credentials (~/.kube/config)")
        }
        ".netrc" if parts.len() == 1 => Some("login credentials (~/.netrc)"),
        ".gnupg" => Some("GnuPG keys (~/.gnupg)"),
        _ => None,
    }
}

/// `.env`, `.envrc` and `.env.<name>` files, except templates
/// (`.env.example`, `.env.sample` …).
pub fn is_env_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name == ".env" || name == ".envrc" {
        return true;
    }
    match name.strip_prefix(".env.") {
        Some(suffix) => {
            let suffix = suffix.to_ascii_lowercase();
            !suffix.is_empty() && !ENV_TEMPLATES.iter().any(|t| suffix == *t)
        }
        None => false,
    }
}

/// `..` and `.` removed without touching the filesystem.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn guard() -> PathGuard {
        PathGuard::for_home("/fake/home")
    }

    #[test]
    fn credential_locations_under_any_home() {
        let g = guard();
        for p in [
            "/fake/home/.ssh/id_ed25519",
            "/fake/home/.ssh/authorized_keys",
            "/fake/home/.ssh",
            "/fake/home/.aws/credentials",
            "/fake/home/.kube/config",
            "/fake/home/.netrc",
            "/fake/home/.gnupg/private-keys-v1.d/x.key",
            "/root/.ssh/authorized_keys",
            "/home/bob/.ssh/id_rsa",
            "/Users/ann/.aws/config",
            "/etc/sudoers",
            "/etc/sudoers.d/oscar",
            "/fake/home/x/../.ssh/id_rsa",
        ] {
            assert!(g.credential(Path::new(p)).is_some(), "{p}");
        }
        for p in [
            "/fake/home/.ssh/config",
            "/fake/home/.ssh/known_hosts",
            "/fake/home/project/.ssh/id_rsa",
            "/fake/home/.kube/cache/x",
            "/etc/hosts",
            "/fake/home/notes.txt",
        ] {
            assert!(g.credential(Path::new(p)).is_none(), "{p}");
        }
    }

    #[test]
    fn extra_paths_and_the_escape_hatch() {
        let g = guard().with_extra(vec![PathBuf::from("/srv/secrets")]);
        assert!(g.write_block(Path::new("/srv/secrets/db.txt")).is_some());
        assert!(g.read_block(Path::new("/srv/secrets")).is_some());
        let open = g.clone().allowing_credentials(true);
        assert!(
            open.write_block(Path::new("/fake/home/.ssh/id_rsa"))
                .is_none()
        );
        assert!(open.read_block(Path::new("/w/.env")).is_none());
        // The user's own additions stay.
        assert!(open.write_block(Path::new("/srv/secrets/x")).is_some());
    }

    #[test]
    fn env_files_are_not_read_templates_are() {
        let g = guard();
        for p in [
            "/w/.env",
            "/w/sub/.env.local",
            "/w/.env.production",
            "/w/.envrc",
        ] {
            assert!(g.read_block(Path::new(p)).is_some(), "{p}");
            assert!(g.write_block(Path::new(p)).is_none(), "{p} stays writable");
        }
        for p in [
            "/w/.env.example",
            "/w/.env.sample",
            "/w/.environment",
            "/w/env",
        ] {
            assert!(g.read_block(Path::new(p)).is_none(), "{p}");
        }
    }

    #[test]
    fn words_of_a_command() {
        let g = guard();
        for w in [
            "~/.ssh/authorized_keys",
            "$HOME/.aws/credentials",
            "${HOME}/.netrc",
            "~root/.ssh/id_rsa",
            "~bob/.gnupg/pubring.kbx",
            "/root/.ssh/authorized_keys",
            ".ssh/authorized_keys",
            "'~/.kube/config'",
        ] {
            assert!(g.word_credential(w).is_some(), "{w}");
        }
        for w in [
            "~/.ssh/config",
            "notes/.ssh",
            "src/main.rs",
            "-f",
            "~/projects",
        ] {
            assert!(g.word_credential(w).is_none(), "{w}");
        }
    }
}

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
//!
//! A second list, the secret stores (`HOME_STORES`, `OSCAR_STORES`), names
//! the files whose contents are keys: other agents' key files, SSH private
//! keys, cloud, registry and database logins, Oscar's own keys (and, for
//! the shell, `.env` files outside the workspace). A shell command that
//! reads, copies or sends one asks a human every time (see `reads`), and
//! the file tools do not read them. `allow_credential_paths` turns this
//! list off too; `protected_paths` stay.

use std::borrow::Cow;
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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
    /// The folders whose `.env` files are the owner's project (the
    /// workspace): reading one there is judged as before. Empty when not
    /// known.
    pub workspaces: Vec<PathBuf>,
    /// Oscar's home folders besides `~/.oscar` and its profiles
    /// (`OSCAR_HOME`), whose key files are secret stores.
    pub oscar_homes: Vec<PathBuf>,
    /// Claude Code's configuration folders besides `~/.claude`
    /// (`CLAUDE_CONFIG_DIR`): its settings and sign-in files there are
    /// guarded like the ones in a home folder.
    pub claude_homes: Vec<PathBuf>,
    /// The home folders of this machine's users (its user list), besides
    /// `homes` and `/root`. Claude Code's settings are guarded in a
    /// user's home only: `/home/work/.claude/settings.json` in a project
    /// kept at `/home/work` is the project's own file. (Keys in `.ssh`
    /// and the like are guarded under any `/home/<name>`, as before.)
    pub user_homes: UserHomes,
    /// The folders temporary files are kept in besides `/tmp` (`TMPDIR`).
    /// The Claude Code provider keeps the sign-in it hands on in a
    /// private folder there: a secret store.
    pub temp_dirs: Vec<PathBuf>,
}

/// The home folders of a machine's users, ready to look a path up in.
/// Each is kept as it is listed and as the folder it really is (symbolic
/// links followed), found once, when it is added: a check then costs the
/// depth of the path, however many users the machine has.
#[derive(Debug, Clone, Default)]
pub struct UserHomes(Arc<HomeSet>);

#[derive(Debug, Clone, Default)]
struct HomeSet {
    /// As listed (`.` and `..` removed), in the order they were added.
    listed: Vec<PathBuf>,
    /// As listed and as they really are.
    forms: HashSet<PathBuf>,
    /// The same, as names (see [`path_segments`]).
    names: HashSet<Vec<String>>,
    /// Every one of them and every folder above one, as paths.
    above: HashSet<PathBuf>,
    /// How many names a home folder has (`/home/bob`: two), each number
    /// once.
    depths: Vec<usize>,
    /// Claude Code's settings in each of them as store patterns, for a
    /// path with a glob in its folders; made when first asked for.
    patterns: OnceLock<Vec<Pattern>>,
}

impl PartialEq for UserHomes {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
            || (self.0.listed == other.0.listed && self.0.forms == other.0.forms)
    }
}

impl Eq for UserHomes {}

impl UserHomes {
    /// These home folders (the absolute ones), each once.
    pub fn of(homes: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut out = Self::default();
        for home in homes {
            out.add(home);
        }
        out
    }

    /// One more home folder, unless it is known already.
    pub fn add(&mut self, home: impl Into<PathBuf>) {
        let home = normalize(&home.into());
        if home.is_absolute() && !self.0.forms.contains(&home) {
            Arc::make_mut(&mut self.0).add(home);
        }
    }

    /// How many home folders were added.
    pub fn len(&self) -> usize {
        self.0.listed.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.listed.is_empty()
    }

    /// The home folders as they were added.
    pub fn iter(&self) -> impl Iterator<Item = &Path> {
        self.0.listed.iter().map(PathBuf::as_path)
    }

    /// Whether `folder` (`.` and `..` removed) is one of them, as listed
    /// or as it really is.
    fn holds(&self, folder: &Path) -> bool {
        self.0.forms.contains(folder)
    }

    /// `path` from each home folder it is in or is: what is left of it
    /// there (`.claude/settings.json`).
    fn below<'a>(&'a self, path: &'a Path) -> impl Iterator<Item = &'a Path> + 'a {
        path.ancestors()
            .filter(|folder| self.0.forms.contains(*folder))
            .filter_map(move |folder| path.strip_prefix(folder).ok())
    }

    /// Whether `folder` (`.` and `..` removed) is one of them or a folder
    /// above one.
    fn at_or_above(&self, folder: &Path) -> bool {
        self.0.above.contains(folder)
    }
}

impl HomeSet {
    /// `home` is absolute, without `.` and `..`, and not known yet.
    fn add(&mut self, home: PathBuf) {
        let real = home.canonicalize().ok();
        for form in std::iter::once(home.clone()).chain(real) {
            if !self.forms.insert(form.clone()) {
                continue;
            }
            for folder in form.ancestors() {
                if !self.above.contains(folder) {
                    self.above.insert(folder.to_path_buf());
                }
            }
            let names = path_segments(&form.to_string_lossy());
            if !self.depths.contains(&names.len()) {
                self.depths.push(names.len());
            }
            self.names.insert(names);
        }
        self.listed.push(home);
        self.patterns = OnceLock::new();
    }

    /// Claude Code's settings in every home folder, as store patterns.
    fn patterns(&self) -> &[Pattern] {
        self.patterns.get_or_init(|| {
            let folders: Vec<Vec<Part>> = self
                .names
                .iter()
                .map(|names| {
                    let mut parts: Vec<Part> = names.iter().cloned().map(Part::Name).collect();
                    parts.push(Part::name(".claude"));
                    parts
                })
                .collect();
            rooted(&folders, CLAUDE_SETTINGS_STORES)
        })
    }
}

/// The home folders of the people in the machine's user list
/// (`/etc/passwd`), read and resolved once. Users known only to a
/// directory service are not in it: their own home is still guarded when
/// one of them runs Oscar (`$HOME`).
fn passwd_homes() -> UserHomes {
    static HOMES: OnceLock<UserHomes> = OnceLock::new();
    HOMES
        .get_or_init(|| {
            let uid_min = std::fs::read_to_string("/etc/login.defs")
                .ok()
                .and_then(|text| uid_min_in(&text))
                .unwrap_or(UID_MIN);
            UserHomes::of(
                std::fs::read_to_string("/etc/passwd")
                    .map(|text| passwd_homes_in(&text, uid_min))
                    .unwrap_or_default(),
            )
        })
        .clone()
}

/// The lowest number an ordinary user has where `/etc/login.defs` does
/// not say (`UID_MIN`).
const UID_MIN: u32 = 1000;

/// `UID_MIN` as `/etc/login.defs` gives it.
fn uid_min_in(text: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        let mut words = line.split_whitespace();
        (words.next() == Some("UID_MIN")).then(|| words.next()?.parse().ok())?
    })
}

/// The shells of accounts nobody signs in to (`/usr/sbin/nologin`,
/// `/bin/false`, and the accounts `sync`, `halt` and `shutdown` are).
const NO_LOGIN: [&str; 5] = ["nologin", "false", "sync", "halt", "shutdown"];

/// The absolute home folders of the people in a user list's `text`, but
/// `/`: of `root` and of every account numbered `uid_min` or higher that
/// has a shell to sign in to. The accounts of services are none: theirs
/// are folders like `/var/www`, `/var/lib/…`, `/usr/sbin` and `/bin`,
/// which hold a site, a database or the system, not a person's settings.
fn passwd_homes_in(text: &str, uid_min: u32) -> Vec<PathBuf> {
    let mut homes: Vec<PathBuf> = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let fields: Vec<&str> = line.split(':').map(str::trim).collect();
        let (Some(uid), Some(home)) = (
            fields.get(2).and_then(|uid| uid.parse::<u32>().ok()),
            fields.get(5),
        ) else {
            continue;
        };
        // No shell named is the system's own (`/bin/sh`).
        let shell = fields.get(6).copied().unwrap_or("");
        let signs_in = !NO_LOGIN.contains(&shell.rsplit('/').next().unwrap_or(shell));
        if !(signs_in && (uid == 0 || uid >= uid_min)) {
            continue;
        }
        let home = normalize(Path::new(home));
        if home.is_absolute() && home.parent().is_some() && seen.insert(home.clone()) {
            homes.push(home);
        }
    }
    homes
}

/// The folders a guard names as they really are (symbolic links
/// followed), found anew for each check: a link made since the last one
/// is seen. One entry for each folder of the guard's list, in its order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Resolved {
    homes: Vec<Option<PathBuf>>,
    extra: Vec<Option<PathBuf>>,
    claude_homes: Vec<Option<PathBuf>>,
    oscar_homes: Vec<Option<PathBuf>>,
    workspaces: Vec<Option<PathBuf>>,
    temp_dirs: Vec<Option<PathBuf>>,
}

fn real(folders: &[PathBuf]) -> Vec<Option<PathBuf>> {
    folders.iter().map(|f| f.canonicalize().ok()).collect()
}

/// Each folder as it is written (`.` and `..` removed) and as it really
/// is, one after the other.
fn both<'a>(
    folders: &'a [PathBuf],
    real: &'a [Option<PathBuf>],
) -> impl Iterator<Item = PathBuf> + 'a {
    folders.iter().enumerate().flat_map(move |(at, folder)| {
        std::iter::once(normalize(folder)).chain(real.get(at).cloned().flatten())
    })
}

/// The stores made for the guards last asked, newest first: making them
/// costs far more than looking a path up in them, and a search asks about
/// every file it meets.
static MADE: Mutex<Vec<(PathGuard, Resolved, Arc<Patterns>)>> = Mutex::new(Vec::new());
/// How many are kept (a process has a few guards: one for each workspace).
const MADE_KEPT: usize = 8;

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
        let absolute = |name: &str| {
            std::env::var_os(name)
                .map(PathBuf::from)
                .filter(|h| h.is_absolute())
                .into_iter()
                .collect::<Vec<_>>()
        };
        Self {
            homes: absolute("HOME"),
            extra,
            allow_credentials,
            workspaces: Vec::new(),
            oscar_homes: absolute("OSCAR_HOME"),
            claude_homes: absolute("CLAUDE_CONFIG_DIR"),
            user_homes: passwd_homes(),
            temp_dirs: Some(std::env::temp_dir())
                .filter(|t| t.is_absolute())
                .into_iter()
                .collect(),
        }
    }

    /// For one home folder, nothing added (tests, and callers that know
    /// the home).
    pub fn for_home(home: impl Into<PathBuf>) -> Self {
        Self {
            homes: vec![home.into()],
            extra: Vec::new(),
            allow_credentials: false,
            workspaces: Vec::new(),
            oscar_homes: Vec::new(),
            claude_homes: Vec::new(),
            user_homes: UserHomes::default(),
            temp_dirs: Vec::new(),
        }
    }

    /// The same guard, knowing that `workspace` is the owner's project
    /// (its `.env` files are judged as before).
    pub fn with_workspace(mut self, workspace: impl Into<PathBuf>) -> Self {
        let workspace = workspace.into();
        if workspace.is_absolute() && !self.workspaces.contains(&workspace) {
            self.workspaces.push(workspace);
        }
        self
    }

    /// The same guard, with `home` as one of Oscar's home folders.
    pub fn with_oscar_home(mut self, home: impl Into<PathBuf>) -> Self {
        let home = home.into();
        if home.is_absolute() && !self.oscar_homes.contains(&home) {
            self.oscar_homes.push(home);
        }
        self
    }

    /// The same guard, with `dir` as one of Claude Code's configuration
    /// folders (`CLAUDE_CONFIG_DIR`).
    pub fn with_claude_home(mut self, dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        if dir.is_absolute() && !self.claude_homes.contains(&dir) {
            self.claude_homes.push(dir);
        }
        self
    }

    /// The same guard, with `home` as the home folder of one of the
    /// machine's users.
    pub fn with_user_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.user_homes.add(home);
        self
    }

    /// The same guard, with `dir` as a folder temporary files are kept
    /// in (`TMPDIR`).
    pub fn with_temp_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        if dir.is_absolute() && !self.temp_dirs.contains(&dir) {
            self.temp_dirs.push(dir);
        }
        self
    }

    /// Whether `home` is a user's home folder, where Claude Code keeps a
    /// user's settings: this user's, `/root`, one in the machine's user
    /// list, or `/Users/<name>` (where a user list is not a file). Not
    /// any `/home/<name>`: a project may be kept there.
    fn is_user_home(&self, home: &Path, real: &Resolved) -> bool {
        let home = normalize(home);
        home == Path::new("/root")
            || both(&self.homes, &real.homes).any(|h| h == home)
            || self.user_homes.holds(&home)
            || (home.starts_with("/Users") && home.components().count() == 3)
    }

    /// The folders this guard names as they really are now: those the
    /// credential list needs, and (`stores`) those the secret stores do.
    fn resolved(&self, stores: bool) -> Resolved {
        let more = |folders: &[PathBuf]| if stores { real(folders) } else { Vec::new() };
        Resolved {
            homes: real(&self.homes),
            extra: real(&self.extra),
            claude_homes: real(&self.claude_homes),
            oscar_homes: more(&self.oscar_homes),
            workspaces: more(&self.workspaces),
            temp_dirs: real(&self.temp_dirs),
        }
    }

    /// Whether a path written without a folder (`.claude/settings.json`)
    /// may be in a home folder: not when the workspace is known and is no
    /// home folder (there it is the project's own file).
    fn relative_may_be_home(&self) -> bool {
        self.homes.is_empty()
            || self.workspaces.is_empty()
            || self
                .workspaces
                .iter()
                .any(|w| self.homes.iter().any(|h| normalize(w) == normalize(h)))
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
        self.credential_with(path, &self.resolved(false))
    }

    fn credential_with(&self, path: &Path, real: &Resolved) -> Option<&'static str> {
        let p = through_root(normalize(path));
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
            for home in self.home_candidates(&p, real) {
                if let Ok(rest) = p.strip_prefix(&home)
                    && let Some(kind) = in_home(rest)
                    && (kind != CLAUDE_SETTINGS || self.is_user_home(&home, real))
                {
                    return Some(kind);
                }
            }
            // What Oscar hands to Claude Code, among the temporary files.
            if self
                .temp_folders(real)
                .any(|dir| p.strip_prefix(&dir).is_ok_and(handed_sign_in))
            {
                return Some(CLAUDE_HANDED);
            }
            // In the home of another user of the machine that is not
            // under `/home`: Claude Code's settings.
            for rest in self.user_homes.below(&p) {
                let kind = in_home(rest).filter(|_| rest.starts_with(".claude"));
                if kind.is_some() {
                    return kind;
                }
            }
            for dir in both(&self.claude_homes, &real.claude_homes) {
                let Ok(rest) = p.strip_prefix(&dir) else {
                    continue;
                };
                if CLAUDE_SETTINGS_FILES.iter().any(|f| rest == Path::new(f)) {
                    return Some(CLAUDE_SETTINGS);
                }
                if rest == Path::new(CLAUDE_SIGN_IN_FILE) {
                    return Some(AGENT_KEYS);
                }
            }
        }
        if both(&self.extra, &real.extra).any(|extra| p.starts_with(extra)) {
            return Some("a protected path (protected_paths)");
        }
        None
    }

    /// Why a tool may not write `path`, or `None`.
    pub fn write_block(&self, path: &Path) -> Option<String> {
        self.credential(path)
            .map(|kind| refusal(path, kind, "write"))
    }

    /// Why the file tools may not read `path` (a credential file, a secret
    /// store such as another agent's key file, a project `.env` file, a
    /// protected path), or `None`.
    pub fn read_block(&self, path: &Path) -> Option<String> {
        let real = self.resolved(true);
        if let Some(kind) = self.credential_with(path, &real)
            && !ssh_client_config(path)
        {
            return Some(refusal(path, kind, "read"));
        }
        let stores = Stores {
            patterns: self.patterns(&real),
            dotglob: false,
            literal: true,
        };
        if let Some(StoreHit::File(kind)) = stores.absolute(&path_segments(&path.to_string_lossy()))
        {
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

    /// The folders temporary files are kept in: `/tmp`, and `TMPDIR` as
    /// it is written and as it really is.
    fn temp_folders<'a>(&'a self, real: &'a Resolved) -> impl Iterator<Item = PathBuf> + 'a {
        std::iter::once(PathBuf::from("/tmp")).chain(both(&self.temp_dirs, &real.temp_dirs))
    }

    /// What `$TMPDIR` is in a command: the first of the guard's, or `/tmp`.
    fn temp_dir(&self) -> PathBuf {
        self.temp_dirs
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
    }

    /// Whether `path` is a user's home folder or a folder above one (`/`,
    /// `/home`): this user's, `/root`, any `/home/<name>` or
    /// `/Users/<name>`, one in the machine's user list. Deleting it
    /// deletes a home.
    pub fn home_or_above(&self, path: &Path) -> bool {
        let p = normalize(path);
        if !p.is_absolute() {
            return false;
        }
        let real = self.resolved(false);
        let under = |top: &str| p.starts_with(top) && p.components().count() <= 3;
        p.parent().is_none()
            || p == Path::new("/root")
            || under("/home")
            || under("/Users")
            || both(&self.homes, &real.homes).any(|home| home.starts_with(&p))
            || self.user_homes.at_or_above(&p)
    }

    /// [`home_or_above`](Self::home_or_above) for a word of a shell
    /// command, read like [`word_credential`](Self::word_credential).
    pub fn word_home_or_above(&self, word: &str) -> bool {
        let word = word.trim().trim_matches(|c| c == '"' || c == '\'');
        self.expand_word(word)
            .is_some_and(|path| self.home_or_above(&path))
    }

    /// What the path a word of a shell command names is to the secret
    /// stores: a credential file (or a glob that may match one), or a
    /// folder that holds some. Only for a path that is written out from
    /// its start (`~/…`, `$HOME/…`, `$TMPDIR/…`, `/…`): a name alone
    /// (`.npmrc`) is a file of the folder the command runs in.
    pub fn word_store(&self, word: &str) -> Option<StoreHit> {
        let word = word.trim().trim_matches(|c| c == '"' || c == '\'');
        let path = self.expand_word(word)?;
        self.stores(false)
            .absolute(&path_segments(&path.to_string_lossy()))
    }

    /// The home folders that may hold `path`: the configured ones, `/root`,
    /// and `/home/<user>` or `/Users/<user>` when `path` is under one.
    fn home_candidates(&self, path: &Path, real: &Resolved) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = self.homes.iter().map(|h| normalize(h)).collect();
        out.extend(real.homes.iter().flatten().cloned());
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
        match self.expand_word(word) {
            Some(path) => self.credential(&path),
            // A project has a `.claude/settings.json` of its own.
            None if !self.allow_credentials => in_home(Path::new(word))
                .filter(|kind| *kind != CLAUDE_SETTINGS || self.relative_may_be_home()),
            None => None,
        }
    }

    /// What kind of credentials the folder `path` is kept for, if it is
    /// such a folder: one in which every file is a credential location
    /// (`~/.ssh`, `~/.aws`, `~/.gnupg`, a protected path), or one that
    /// holds credential files beside others (`~/.kube` with its `config`;
    /// `~/.claude` in a user's home and a `CLAUDE_CONFIG_DIR`, with Claude
    /// Code's settings and sign-in; `~/.config/anthropic/credentials`).
    /// A home folder is none, whatever lies in it (`~/.netrc`), and
    /// neither is a project's own `.claude`.
    ///
    /// What is put into such a folder under a name the caller cannot see
    /// (an archive unpacked there, a folder copied into it or put in its
    /// place) may be one of those files.
    pub fn credential_folder(&self, path: &Path) -> Option<&'static str> {
        let real = self.resolved(false);
        if let Some(kind) = self.credential_with(path, &real) {
            return Some(kind);
        }
        if self.allow_credentials {
            return None;
        }
        let p = normalize(path);
        for home in self.home_candidates(&p, &real) {
            if let Ok(rest) = p.strip_prefix(&home)
                && let Some(kind) = folder_in_home(rest)
                && (kind != CLAUDE_SETTINGS || self.is_user_home(&home, &real))
            {
                return Some(kind);
            }
        }
        if self
            .user_homes
            .below(&p)
            .any(|rest| folder_in_home(rest) == Some(CLAUDE_SETTINGS))
            || both(&self.claude_homes, &real.claude_homes).any(|dir| p == dir)
        {
            return Some(CLAUDE_SETTINGS);
        }
        None
    }

    /// Whether the folder a word of a shell command names is one that
    /// holds credential files beside ordinary ones a user or an agent
    /// writes (`~/.claude` with `CLAUDE.md`, `commands/`, `agents/` next
    /// to its settings and sign-in; a `CLAUDE_CONFIG_DIR`): a file put
    /// there under a name that is shown is judged by that name. Every
    /// other [`credential_folder`](Self::credential_folder) takes nothing.
    pub fn word_mixed_credential_folder(&self, word: &str) -> bool {
        self.word_credential(word).is_none()
            && self.word_credential_folder(word) == Some(CLAUDE_SETTINGS)
    }

    /// [`credential_folder`](Self::credential_folder) for a word of a
    /// shell command, read like [`word_credential`](Self::word_credential)
    /// (`~/.kube`, `$HOME/.claude/`, `.ssh` as in a command run from the
    /// home folder).
    pub fn word_credential_folder(&self, word: &str) -> Option<&'static str> {
        let word = word.trim().trim_matches(|c| c == '"' || c == '\'');
        if word.is_empty() {
            return None;
        }
        match self.expand_word(word) {
            Some(path) => self.credential_folder(&path),
            None if !self.allow_credentials => {
                let relative = normalize(Path::new(word));
                in_home(&relative)
                    .or_else(|| folder_in_home(&relative))
                    .filter(|kind| *kind != CLAUDE_SETTINGS || self.relative_may_be_home())
            }
            None => None,
        }
    }

    /// The credential file (a secret store) a word of a shell command
    /// names, read like [`word_credential`](Self::word_credential): its
    /// kind, in plain words. A folder that holds one is not named.
    pub fn word_secret_store(&self, word: &str) -> Option<&'static str> {
        let word = word.trim().trim_matches(|c| c == '"' || c == '\'');
        if word.is_empty() {
            return None;
        }
        let stores = self.stores(false);
        let hit = match self.expand_word(word) {
            Some(path) => stores.absolute(&path_segments(&path.to_string_lossy())),
            None => stores.home_relative(&relative_segments(word)),
        };
        match hit {
            Some(StoreHit::File(kind)) => Some(kind),
            _ => None,
        }
    }

    /// A shell word as a path: `~`, `~/…`, `$HOME/…`, `${HOME}/…`,
    /// `~user/…`, `$TMPDIR/…` (also `${TMPDIR}`, `${TMPDIR:-/tmp}`) or an
    /// absolute path; `None` for anything else.
    pub(crate) fn expand_word(&self, word: &str) -> Option<PathBuf> {
        if let Some(rest) = temp_rest(word) {
            return Some(self.temp_dir().join(rest));
        }
        if word == "~" || word == "$HOME" || word == "${HOME}" {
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
        }
    }

    /// The secret store `path` is: a credential file, or a folder that
    /// holds some. Read literally (a `*` in it is a name, not a glob).
    pub fn secret_store(&self, path: &Path) -> Option<StoreHit> {
        let mut stores = self.stores(false);
        stores.literal = true;
        stores.absolute(&path_segments(&path.to_string_lossy()))
    }

    /// The secret stores this guard knows, ready to match paths against.
    /// `dotglob`: a glob's `*` also matches names that start with a dot.
    pub fn stores(&self, dotglob: bool) -> Stores {
        Stores {
            patterns: self.patterns(&self.resolved(true)),
            dotglob,
            literal: false,
        }
    }

    /// The store patterns of this guard with its folders as they really
    /// are now (`real`): those made the last time it was asked, if nothing
    /// changed since.
    fn patterns(&self, real: &Resolved) -> Arc<Patterns> {
        if let Ok(made) = MADE.lock()
            && let Some((_, _, patterns)) = made
                .iter()
                .find(|(guard, resolved, _)| guard == self && resolved == real)
        {
            return patterns.clone();
        }
        let patterns = Arc::new(self.patterns_for(real));
        if let Ok(mut made) = MADE.lock() {
            made.insert(0, (self.clone(), real.clone(), patterns.clone()));
            made.truncate(MADE_KEPT);
        }
        patterns
    }

    fn patterns_for(&self, real: &Resolved) -> Patterns {
        fn named(p: &Path) -> Vec<Part> {
            path_segments(&p.to_string_lossy())
                .into_iter()
                .map(Part::Name)
                .collect()
        }
        let builtin = !self.allow_credentials;
        let mut homes = Unique::default();
        for home in both(&self.homes, &real.homes) {
            homes.add(named(&home));
        }
        homes.add(vec![Part::name("root")]);
        homes.add(vec![Part::name("home"), Part::Any]);
        homes.add(vec![Part::name("Users"), Part::Any]);
        // Oscar's homes: `~/.oscar`, its profiles, and `OSCAR_HOME`.
        let oscar_in_home = [
            vec![Part::name(".oscar")],
            vec![Part::name(".oscar"), Part::name("profiles"), Part::Any],
        ];
        let mut oscar = Unique::default();
        for home in &homes.list {
            for tail in &oscar_in_home {
                let mut full = home.clone();
                full.extend(tail.iter().cloned());
                oscar.add(full);
            }
        }
        for home in both(&self.oscar_homes, &real.oscar_homes) {
            oscar.add(named(&home));
        }
        let mut made = Patterns {
            absolute: Vec::new(),
            temporary: Vec::new(),
            protected: Vec::new(),
            home_relative: Vec::new(),
            oscar_relative: Vec::new(),
            workspaces: Vec::new(),
            home: self.home().map(|h| path_segments(&h.to_string_lossy())),
            builtin,
            users: UserHomes::default(),
        };
        if builtin {
            made.absolute.extend(rooted(&homes.list, HOME_STORES));
            made.absolute.extend(rooted(&oscar.list, OSCAR_STORES));
            // Claude Code's own files, in `~/.claude` and `CLAUDE_CONFIG_DIR`:
            // in a user's home (see `is_user_home`), not under any
            // `/home/<name>`. The homes of the machine's other users are
            // looked up, not listed (`Stores::in_a_users_home`).
            let mut users = Unique::default();
            for home in both(&self.homes, &real.homes) {
                users.add(named(&home));
            }
            users.add(vec![Part::name("root")]);
            users.add(vec![Part::name("Users"), Part::Any]);
            let mut claude = Unique::default();
            for home in &users.list {
                let mut full = home.clone();
                full.push(Part::name(".claude"));
                claude.add(full);
            }
            made.absolute
                .extend(rooted(&claude.list, CLAUDE_SETTINGS_STORES));
            made.users = self.user_homes.clone();
            for at in 0..self.claude_homes.len() {
                let mut forms = Unique::default();
                let real = real.claude_homes.get(at..).unwrap_or_default();
                for dir in both(&self.claude_homes[at..=at], real) {
                    forms.add(named(&dir));
                }
                made.absolute.extend(rooted(&forms.list, CLAUDE_DIR_STORES));
                made.absolute
                    .extend(rooted(&forms.list, CLAUDE_SETTINGS_STORES));
            }
            // What the Claude Code provider hands on, in its private
            // folder among the temporary files.
            let mut temps = Unique::default();
            temps.add(vec![Part::name("tmp")]);
            for dir in both(&self.temp_dirs, &real.temp_dirs) {
                temps.add(named(&dir));
            }
            made.temporary = rooted(&temps.list, TEMP_STORES);
            made.home_relative
                .extend(rooted(&[Vec::new()], HOME_STORES));
            if self.relative_may_be_home() {
                made.home_relative.extend(rooted(
                    &[vec![Part::name(".claude")]],
                    CLAUDE_SETTINGS_STORES,
                ));
            }
            made.home_relative
                .extend(rooted(&oscar_in_home, OSCAR_STORES));
            made.oscar_relative
                .extend(rooted(&[Vec::new()], OSCAR_STORES));
        }
        for extra in both(&self.extra, &real.extra) {
            let form = named(&extra);
            let mut below = form.clone();
            below.push(Part::Below);
            made.protected.push((form, PROTECTED));
            made.protected.push((below, PROTECTED));
        }
        for workspace in both(&self.workspaces, &real.workspaces) {
            let form = path_segments(&workspace.to_string_lossy());
            if !form.is_empty() && !made.workspaces.contains(&form) {
                made.workspaces.push(form);
            }
        }
        made
    }
}

/// Folders as patterns, each once, in the order they were added.
#[derive(Default)]
struct Unique {
    list: Vec<Vec<Part>>,
    seen: HashSet<Vec<Part>>,
}

impl Unique {
    fn add(&mut self, parts: Vec<Part>) {
        if self.seen.insert(parts.clone()) {
            self.list.push(parts);
        }
    }
}

/// Every pattern of `list` under every folder of `roots`.
fn rooted(roots: &[Vec<Part>], list: &[(&[S], &'static str)]) -> Vec<Pattern> {
    let mut out = Vec::new();
    for root in roots {
        for (parts, kind) in list {
            let mut full = root.clone();
            full.extend(parts.iter().map(S::part));
            out.push((full, *kind));
        }
    }
    out
}

/// Claude Code's settings from a home folder on (`.claude/settings.json`).
fn claude_in_home() -> &'static [Pattern] {
    static PATTERNS: OnceLock<Vec<Pattern>> = OnceLock::new();
    PATTERNS.get_or_init(|| rooted(&[vec![Part::name(".claude")]], CLAUDE_SETTINGS_STORES))
}

/// What reading a secret store gives away, in plain words (approval
/// prompts and refusals name it).
const AGENT_KEYS: &str = "another agent's keys";
const SSH_KEY: &str = "an SSH private key";
const OSCAR_KEYS: &str = "Oscar's own keys";
const OSCAR_SIGN_INS: &str = "Oscar's sign-ins";
const OSCAR_VAULT: &str = "Oscar's credential vault";
/// Claude Code's own settings: since Oscar hands their sign-in part to
/// Claude Code (`apiKeyHelper` is a command it runs when it starts, the
/// `env` block can hold a key or send its traffic elsewhere), whoever
/// writes them runs commands as the user, and reading them can read keys.
const CLAUDE_SETTINGS: &str = "Claude Code's settings, which hold its sign-in commands and keys";
/// Those settings files, in `~/.claude` or `CLAUDE_CONFIG_DIR`.
const CLAUDE_SETTINGS_FILES: [&str; 2] = ["settings.json", "settings.local.json"];
/// Its sign-in file, beside them.
const CLAUDE_SIGN_IN_FILE: &str = ".credentials.json";
const PROTECTED: &str = "a protected path (protected_paths)";
/// The sign-in settings Oscar hands to Claude Code when it starts it (the
/// `claude-code` provider): the user's key helper and keys, in a private
/// folder among the temporary files until Claude Code has read them.
const CLAUDE_HANDED: &str = "the sign-in Oscar hands to Claude Code";
/// How that provider names its private folders
/// (`oscar-claude-code-<pid>-<random>`) and the file in them; a test
/// of the provider holds the two crates to the same names.
const CLAUDE_CODE_DIR_PREFIX: &str = "oscar-claude-code-";
const CLAUDE_HANDED_FILE: &str = "sign-in.json";
/// `/proc/<pid>/environ`: the variables a process was started with.
const PROCESS_ENVIRONMENT: &str = "a process's environment, which holds the keys it was given";
/// `/proc/<pid>/cwd/…`, `/proc/<pid>/fd/<n>`: a file that is not named by
/// its own path.
const PROCESS_FILE: &str = "a file named by way of a process, not by its own path";

/// Whether `rest`, a path from a folder of temporary files, is the
/// sign-in file in a private folder of the Claude Code provider
/// (`oscar-claude-code-<pid>-<random>/sign-in.json`).
fn handed_sign_in(rest: &Path) -> bool {
    let mut parts = rest.components();
    let (Some(Component::Normal(folder)), Some(Component::Normal(file)), None) =
        (parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    let folder = folder.to_string_lossy();
    folder.len() > CLAUDE_CODE_DIR_PREFIX.len()
        && folder.starts_with(CLAUDE_CODE_DIR_PREFIX)
        && file == CLAUDE_HANDED_FILE
}

/// `$TMPDIR`, `${TMPDIR}`, `${TMPDIR:-/tmp}` at the start of a word: the
/// path after it (`$TMPDIR/x` → `x`); `None` for any other word.
pub(crate) fn temp_rest(word: &str) -> Option<&str> {
    let rest = if let Some(rest) = word.strip_prefix("${TMPDIR:-") {
        &rest[rest.find('}')? + 1..]
    } else {
        word.strip_prefix("${TMPDIR}")
            .or_else(|| word.strip_prefix("$TMPDIR"))?
    };
    match rest.strip_prefix('/') {
        Some(rest) => Some(rest.trim_start_matches('/')),
        None if rest.is_empty() => Some(""),
        None => None,
    }
}

/// Whether a store kind is Oscar's own (keys, sign-ins, vault).
pub fn is_oscars_own(kind: &str) -> bool {
    matches!(kind, OSCAR_KEYS | OSCAR_SIGN_INS | OSCAR_VAULT)
}
const ENV_OUTSIDE: &str = "environment secrets outside the workspace";

/// One name in a secret store's path, as the tables write it.
#[derive(Debug, Clone, Copy)]
enum S {
    /// This name.
    N(&'static str),
    /// Any one name (a profile, an agent).
    Any,
    /// Everything below: one name or more.
    Below,
    /// A private key's name in `~/.ssh`: anything but public keys
    /// (`*.pub`), client configuration (`config`, `config.d`, `*.conf`),
    /// `known_hosts` and `authorized_keys`.
    SshKey,
    /// `*.env` (`credentials.env`, `matrix.env` …).
    EnvName,
    /// `*-secret` (`telegram-webhook-secret` …).
    SecretName,
    /// A private folder of the Claude Code provider
    /// (`oscar-claude-code-<pid>-<random>`).
    ClaudeCodeDir,
}

impl S {
    fn part(&self) -> Part {
        match *self {
            S::N(name) => Part::name(name),
            S::Any => Part::Any,
            S::Below => Part::Below,
            S::SshKey => Part::SshKey,
            S::EnvName => Part::EnvName,
            S::SecretName => Part::SecretName,
            S::ClaudeCodeDir => Part::ClaudeCodeDir,
        }
    }
}

use S::{Any as AnyName, Below, ClaudeCodeDir, EnvName, N, SecretName, SshKey};

/// Secret stores in a home folder (`~`, `/root`, `/home/<user>`,
/// `/Users/<user>`): files whose contents are keys, so reading one hands
/// them over. The one list both the shell check and the file tools use.
const HOME_STORES: &[(&[S], &str)] = &[
    // Other agents' homes.
    (&[N(".hermes"), N(".env")], AGENT_KEYS),
    (&[N(".hermes"), N("auth.json")], AGENT_KEYS),
    (&[N(".hermes"), N("auth.lock")], AGENT_KEYS),
    (&[N(".hermes"), N(".anthropic_oauth.json")], AGENT_KEYS),
    (&[N(".hermes"), N("credentials"), Below], AGENT_KEYS),
    (
        &[N(".hermes"), N("profiles"), AnyName, N(".env")],
        AGENT_KEYS,
    ),
    (
        &[N(".hermes"), N("profiles"), AnyName, N("auth.json")],
        AGENT_KEYS,
    ),
    (&[N(".claude"), N(".credentials.json")], AGENT_KEYS),
    (&[N(".claude.json")], AGENT_KEYS),
    (&[N(".codex"), N("auth.json")], AGENT_KEYS),
    (&[N(".openclaw"), N(".env")], AGENT_KEYS),
    (&[N(".openclaw"), N("openclaw.json")], AGENT_KEYS),
    (&[N(".openclaw"), N("credentials"), Below], AGENT_KEYS),
    (
        &[
            N(".openclaw"),
            N("agents"),
            AnyName,
            N("agent"),
            N("auth-profiles.json"),
        ],
        AGENT_KEYS,
    ),
    (
        &[
            N(".openclaw"),
            N("agents"),
            AnyName,
            N("agent"),
            N("auth.json"),
        ],
        AGENT_KEYS,
    ),
    (
        &[N(".config"), N("gh"), N("hosts.yml")],
        "GitHub CLI sign-in (~/.config/gh/hosts.yml)",
    ),
    // Anthropic profiles (`ant auth login`), which Claude Code signs in
    // with when `ANTHROPIC_PROFILE` names one.
    (
        &[N(".config"), N("anthropic"), N("credentials"), Below],
        AGENT_KEYS,
    ),
    // Personal credentials.
    (&[N(".ssh"), SshKey], SSH_KEY),
    (
        &[N(".aws"), N("credentials")],
        "cloud credentials (~/.aws/credentials)",
    ),
    (&[N(".netrc")], "login credentials (~/.netrc)"),
    (
        &[N(".docker"), N("config.json")],
        "registry logins (~/.docker/config.json)",
    ),
    (
        &[N(".kube"), N("config")],
        "cluster credentials (~/.kube/config)",
    ),
    (
        &[N(".git-credentials")],
        "saved git passwords (~/.git-credentials)",
    ),
    (&[N(".pgpass")], "database passwords (~/.pgpass)"),
    (&[N(".npmrc")], "package registry tokens (~/.npmrc)"),
    (&[N(".pypirc")], "package registry tokens (~/.pypirc)"),
    (
        &[N(".gnupg"), N("private-keys-v1.d"), Below],
        "GnuPG private keys",
    ),
    (&[N(".gnupg"), N("secring.gpg")], "GnuPG private keys"),
];

/// Claude Code's settings files in its configuration folder: secret
/// stores (and write-protected, see [`PathGuard::credential`]). Matched
/// under a home folder's `.claude` and under `CLAUDE_CONFIG_DIR`; a
/// project's own `.claude/settings.json` is an ordinary file.
const CLAUDE_SETTINGS_STORES: &[(&[S], &str)] = &[
    (&[N("settings.json")], CLAUDE_SETTINGS),
    (&[N("settings.local.json")], CLAUDE_SETTINGS),
];

/// Claude Code's sign-in files as they are named in `CLAUDE_CONFIG_DIR`
/// (in a home folder they are in [`HOME_STORES`]).
const CLAUDE_DIR_STORES: &[(&[S], &str)] = &[
    (&[N(".credentials.json")], AGENT_KEYS),
    (&[N(".claude.json")], AGENT_KEYS),
];

/// Secret stores among the temporary files (`/tmp`, `TMPDIR`).
const TEMP_STORES: &[(&[S], &str)] = &[(&[ClaudeCodeDir, N(CLAUDE_HANDED_FILE)], CLAUDE_HANDED)];

/// Secret stores in one of Oscar's home folders (any `OSCAR_HOME`,
/// `~/.oscar` and its profiles).
const OSCAR_STORES: &[(&[S], &str)] = &[
    (&[EnvName], OSCAR_KEYS),
    (&[SecretName], OSCAR_KEYS),
    (&[N("dashboard.token")], OSCAR_KEYS),
    (&[N("auth"), Below], OSCAR_SIGN_INS),
    (&[N("mcp"), N("tokens"), Below], OSCAR_SIGN_INS),
    (&[N("vault"), Below], OSCAR_VAULT),
];

/// One name in a full store pattern.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Part {
    Name(String),
    Any,
    Below,
    SshKey,
    EnvName,
    SecretName,
    ClaudeCodeDir,
}

impl Part {
    fn name(name: &str) -> Self {
        Part::Name(name.to_string())
    }
}

type Pattern = (Vec<Part>, &'static str);

/// What a path is to the secret store list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreHit {
    /// A credential file (or a glob that could match one), and its kind.
    File(&'static str),
    /// A folder that holds credential files; their kind when they are all
    /// of one kind.
    Folder(Option<&'static str>),
}

/// How a path fits a pattern.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    No,
    /// The path is a folder above it.
    Above,
    Exact,
}

/// The secret stores of one guard, as patterns (see [`PathGuard::stores`]).
/// Paths are given as names (see [`path_segments`]); a name may hold a
/// shell glob (`*`, `?`, `[…]`, and `**` for any depth).
#[derive(Debug, Clone)]
pub struct Stores {
    /// Shared with every other `Stores` of the same guard.
    patterns: Arc<Patterns>,
    dotglob: bool,
    /// Names are names, never globs.
    literal: bool,
}

#[derive(Debug)]
struct Patterns {
    absolute: Vec<Pattern>,
    /// Among the temporary files (`TEMP_STORES`): absolute too.
    temporary: Vec<Pattern>,
    /// `protected_paths`: absolute too, looked at last.
    protected: Vec<Pattern>,
    home_relative: Vec<Pattern>,
    oscar_relative: Vec<Pattern>,
    workspaces: Vec<Vec<String>>,
    home: Option<Vec<String>>,
    builtin: bool,
    /// The homes of the machine's users, for Claude Code's settings in
    /// them: looked up, not listed among `absolute`.
    users: UserHomes,
}

/// What a path was found to be so far, one pattern after another.
#[derive(Default)]
struct Found {
    file: Option<&'static str>,
    folder: Option<Option<&'static str>>,
}

impl Found {
    /// Take in how the path fits a pattern of `kind`; whether it is a
    /// credential file (there is nothing more to look for).
    fn see(&mut self, fit: Fit, kind: &'static str) -> bool {
        match fit {
            Fit::Exact => {
                self.file = Some(kind);
                return true;
            }
            Fit::Above => {
                self.folder = Some(match self.folder {
                    None => Some(kind),
                    Some(Some(k)) if k == kind => Some(k),
                    Some(Some(k)) if is_oscars_own(k) && is_oscars_own(kind) => Some(OSCAR_KEYS),
                    Some(_) => None,
                })
            }
            Fit::No => {}
        }
        false
    }

    /// [`see`](Self::see) for each of `patterns`, to the first file.
    fn among(&mut self, stores: &Stores, patterns: &[Pattern], names: &[String]) -> bool {
        patterns
            .iter()
            .any(|(pattern, kind)| self.see(stores.fit(names, pattern), kind))
    }

    fn hit(self) -> Option<StoreHit> {
        match self.file {
            Some(kind) => Some(StoreHit::File(kind)),
            None => self.folder.map(StoreHit::Folder),
        }
    }
}

impl Stores {
    /// Nothing to look for (`allow_credential_paths` on, no
    /// `protected_paths`).
    pub fn is_empty(&self) -> bool {
        !self.patterns.builtin
            && self.patterns.absolute.is_empty()
            && self.patterns.temporary.is_empty()
            && self.patterns.protected.is_empty()
    }

    /// What an absolute path (its names) is.
    pub fn absolute(&self, names: &[String]) -> Option<StoreHit> {
        let names = self.tidied(names);
        if self.patterns.builtin
            && let Some(hit) = self.through_a_process(&names)
        {
            return hit;
        }
        let mut found = Found::default();
        let _ = found.among(self, &self.patterns.absolute, &names)
            || self.in_a_users_home(&names, &mut found)
            || self.among_temporary_files(&names, &mut found)
            || found.among(self, &self.patterns.protected, &names);
        found.hit()
    }

    /// What a path relative to a home folder is (`.ssh/id_rsa`).
    pub fn home_relative(&self, names: &[String]) -> Option<StoreHit> {
        self.best(&self.patterns.home_relative, names)
    }

    /// What a path relative to Oscar's home is (`$OSCAR_HOME/…`).
    pub fn oscar_relative(&self, names: &[String]) -> Option<StoreHit> {
        self.best(&self.patterns.oscar_relative, names)
    }

    fn best(&self, patterns: &[Pattern], names: &[String]) -> Option<StoreHit> {
        let names = self.tidied(names);
        let mut found = Found::default();
        found.among(self, patterns, &names);
        found.hit()
    }

    /// `**/**` is `**`; past a few, another `**` is taken as `*` (each
    /// one multiplies the ways to match).
    fn tidied<'a>(&self, names: &'a [String]) -> Cow<'a, [String]> {
        if self.literal || !names.iter().any(|name| name == "**") {
            return Cow::Borrowed(names);
        }
        let mut names: Vec<String> = names.to_vec();
        names.dedup_by(|a, b| a == "**" && b == "**");
        let mut deep = 0;
        for name in &mut names {
            if name == "**" {
                deep += 1;
                if deep > 3 {
                    *name = "*".into();
                }
            }
        }
        Cow::Owned(names)
    }

    /// What a path under `/proc/<pid>` is, if it is one that gives away
    /// what the path itself does not say: `environ` holds the variables
    /// the process was started with, its keys among them; `root/…` is the
    /// same file as `/…`, and is judged as that; what `cwd/…` and `fd/<n>`
    /// lead to is not in the path at all, so a read through them is taken
    /// for a credential file's. `None`: no such path (`/proc/cpuinfo`,
    /// `/proc/<pid>/status`).
    fn through_a_process(&self, names: &[String]) -> Option<Option<StoreHit>> {
        let is = |name: &String, what: &str| match self.literal {
            true => name == what,
            false => self.glob(name, what),
        };
        let (first, rest) = names.split_first()?;
        if first != "proc" {
            return None;
        }
        let folder = Some(Some(StoreHit::Folder(Some(PROCESS_FILE))));
        let Some((process, mut rest)) = rest.split_first() else {
            return folder;
        };
        let numbered = !process.is_empty() && process.chars().all(|c| c.is_ascii_digit());
        if !(numbered
            || process == "self"
            || process == "thread-self"
            || (!self.literal && has_glob(process)))
        {
            return None;
        }
        // `/proc/<pid>/task/<tid>/…` is the same once more.
        if let [task, after @ ..] = rest
            && task == "task"
        {
            match after.split_first() {
                Some((_, after)) => rest = after,
                None => return folder,
            }
        }
        let Some((what, more)) = rest.split_first() else {
            return folder;
        };
        if is(what, "environ") && more.is_empty() {
            Some(Some(StoreHit::File(PROCESS_ENVIRONMENT)))
        } else if is(what, "cwd") || is(what, "fd") {
            Some(Some(match more.is_empty() {
                true => StoreHit::Folder(Some(PROCESS_FILE)),
                false => StoreHit::File(PROCESS_FILE),
            }))
        } else if is(what, "root") {
            Some(self.absolute(more))
        } else {
            None
        }
    }

    /// [`Found::among`], for stores that are files in a folder of their
    /// own under a folder that is kept for other things: only the folder
    /// the file is in holds it. The folders above that one are no folders
    /// of credentials for it (`/tmp` with all that is temporary, a user's
    /// home with all that is theirs, `/var` above the home of a service).
    fn among_set_apart(&self, patterns: &[Pattern], names: &[String], found: &mut Found) -> bool {
        patterns.iter().any(|(pattern, kind)| {
            let fit = self.fit(names, pattern);
            (fit != Fit::Above || names.len() + 1 >= pattern.len()) && found.see(fit, kind)
        })
    }

    /// Take in what an absolute path is to the stores among the temporary
    /// files, each a file in a private folder there; whether it is one
    /// of those files.
    fn among_temporary_files(&self, names: &[String], found: &mut Found) -> bool {
        self.among_set_apart(&self.patterns.temporary, names, found)
    }

    /// Take in what an absolute path is to Claude Code's settings in the
    /// homes of the machine's users; whether it is one of those files.
    /// The home is looked up, so this costs the depth of the path, not
    /// the number of users; only a glob among the path's folders
    /// (`/home/*/.claude/settings.json`) is tried against every home.
    /// The `.claude` of such a home is a folder of credentials; the home
    /// itself and the folders above it are not (a home under `/home` is
    /// one for the keys in it, as it always was: see `HOME_STORES`).
    fn in_a_users_home(&self, names: &[String], found: &mut Found) -> bool {
        let homes = &*self.patterns.users.0;
        let Some(deepest) = homes.depths.iter().copied().max() else {
            return false;
        };
        if !self.literal && names.iter().take(deepest).any(|name| has_glob(name)) {
            return self.among_set_apart(homes.patterns(), names, found);
        }
        for depth in &homes.depths {
            if names.len() > *depth
                && homes.names.contains(&names[..*depth])
                && found.among(self, claude_in_home(), &names[*depth..])
            {
                return true;
            }
        }
        false
    }

    /// Whether an absolute path is (or a glob could match) an environment
    /// file (`.env`, `.env.<name>`, `.envrc`) outside the workspace.
    pub fn env_outside(&self, names: &[String]) -> bool {
        let Some((last, dirs)) = names.split_last() else {
            return false;
        };
        self.env_name(last) && !self.in_workspace(dirs)
    }

    /// Whether a name is (or a glob could match) an environment file.
    pub fn env_name(&self, name: &str) -> bool {
        if !self.patterns.builtin {
            return false;
        }
        if self.literal || !has_glob(name) {
            return is_env_file(Path::new(name));
        }
        [".env", ".env.local", ".env.production", ".envrc"]
            .iter()
            .any(|n| self.glob(name, n))
    }

    /// Whether a folder (its names) is in the workspace (literally: a glob
    /// is never taken for the workspace).
    fn in_workspace(&self, dirs: &[String]) -> bool {
        self.patterns
            .workspaces
            .iter()
            .any(|w| dirs.len() >= w.len() && dirs[..w.len()] == w[..])
    }

    /// An absolute path for a person to read: `~/…` under the home folder.
    pub fn display(&self, names: &[String]) -> String {
        if let Some(home) = &self.patterns.home
            && !home.is_empty()
            && names.len() >= home.len()
            && names[..home.len()] == home[..]
        {
            let rest = &names[home.len()..];
            return if rest.is_empty() {
                "~".into()
            } else {
                format!("~/{}", rest.join("/"))
            };
        }
        format!("/{}", names.join("/"))
    }

    fn fit(&self, names: &[String], pattern: &[Part]) -> Fit {
        let Some((name, rest)) = names.split_first() else {
            return if pattern.is_empty() {
                Fit::Exact
            } else {
                Fit::Above
            };
        };
        if !self.literal && name == "**" {
            // Any depth: no names, or one more and still any depth.
            let mut best = self.fit(rest, pattern);
            if let Some((first, after)) = pattern.split_first() {
                best = best.max(if *first == Part::Below {
                    Fit::Exact
                } else {
                    self.fit(names, after)
                });
            }
            return best;
        }
        let Some((part, after)) = pattern.split_first() else {
            return Fit::No;
        };
        if !self.part_fits(name, part) {
            return Fit::No;
        }
        if *part == Part::Below {
            return Fit::Exact;
        }
        self.fit(rest, after)
    }

    fn part_fits(&self, name: &str, part: &Part) -> bool {
        match part {
            Part::Name(n) => self.glob(name, n),
            Part::Any | Part::Below => !name.is_empty(),
            Part::SshKey => self.could_be(name, ssh_private_key, &["id_rsa", "id_ed25519"]),
            Part::EnvName => self.could_be(
                name,
                |n| n.len() > 4 && n.ends_with(".env"),
                &["credentials.env", "matrix.env"],
            ),
            Part::SecretName => self.could_be(
                name,
                |n| n.len() > 7 && n.ends_with("-secret"),
                &["telegram-webhook-secret"],
            ),
            Part::ClaudeCodeDir => self.could_be(
                name,
                |n| n.len() > CLAUDE_CODE_DIR_PREFIX.len() && n.starts_with(CLAUDE_CODE_DIR_PREFIX),
                &["oscar-claude-code-1-0123456789abcdef"],
            ),
        }
    }

    /// Whether `name` (a glob) could match a name `test` accepts: one of
    /// `examples`, or a name made from the glob itself.
    fn could_be(&self, name: &str, test: fn(&str) -> bool, examples: &[&str]) -> bool {
        if self.literal || !has_glob(name) {
            return test(name);
        }
        examples.iter().any(|e| self.glob(name, e))
            || witnesses(name)
                .iter()
                .any(|w| test(w) && self.glob(name, w))
    }

    /// Whether glob `pattern` matches `name` (a name of a store pattern).
    fn glob(&self, pattern: &str, name: &str) -> bool {
        if self.literal || !has_glob(pattern) {
            return pattern == name;
        }
        // A leading dot is matched only by a dot, unless `dotglob` is on.
        if name.starts_with('.') && !self.dotglob && !pattern.starts_with('.') {
            return false;
        }
        let p: Vec<char> = pattern.chars().collect();
        let t: Vec<char> = name.chars().collect();
        glob_match(&p, &t)
    }
}

/// An SSH client configuration file other than `~/.ssh/config` itself: one
/// `Include`d from it (`~/.ssh/work.conf`, `~/.ssh/config.d/hosts`). It
/// names hosts, users and key paths, so it may be read; writing it stays
/// guarded like the rest of `~/.ssh`.
fn ssh_client_config(path: &Path) -> bool {
    let names: Vec<String> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    match names.as_slice() {
        [.., ssh, name] if ssh == ".ssh" => name.ends_with(".conf") || name.ends_with(".config"),
        [.., ssh, dir, _] if ssh == ".ssh" => dir == "config.d",
        _ => false,
    }
}

/// A private key's file name in `~/.ssh`. Client configuration (`config`,
/// `config.d/`, a file `Include`d from it such as `work.conf`) names hosts,
/// users and key paths, not keys.
fn ssh_private_key(name: &str) -> bool {
    !(name.ends_with(".pub")
        || name.starts_with("known_hosts")
        || name.starts_with("authorized_keys")
        || name.starts_with("config")
        || name.ends_with(".conf")
        || name.ends_with(".config")
        || matches!(name, "environment" | "rc"))
}

/// Whether a name holds a shell glob.
pub fn has_glob(name: &str) -> bool {
    name.contains(['*', '?', '['])
}

/// Names a glob matches, made from the glob: each `*` as nothing and as
/// `x`, each `?` as `x`, each `[…]` as a character it allows.
fn witnesses(pattern: &str) -> Vec<String> {
    let mut out = Vec::new();
    for star in ["", "x"] {
        let mut s = String::new();
        let mut chars = pattern.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '*' => s.push_str(star),
                '?' => s.push('x'),
                '\\' => {
                    if let Some(n) = chars.next() {
                        s.push(n);
                    }
                }
                '[' => {
                    let mut class = String::new();
                    for d in chars.by_ref() {
                        if d == ']' && !class.is_empty() {
                            break;
                        }
                        class.push(d);
                    }
                    let negated = class.starts_with(['!', '^']);
                    let pick = if negated {
                        ['x', 'y', 'z', '0']
                            .into_iter()
                            .find(|c| !class[1..].contains(*c))
                            .unwrap_or('x')
                    } else {
                        class.chars().next().unwrap_or('x')
                    };
                    s.push(pick);
                }
                _ => s.push(c),
            }
        }
        out.push(s);
    }
    out
}

/// Shell pattern matching of one name: `*`, `?`, `[…]` (`!` or `^`
/// negates, ranges), `\` escapes.
/// Iterative, so a pattern full of stars costs no more than its length
/// times the name's.
fn glob_match(p: &[char], t: &[char]) -> bool {
    let (mut pi, mut ti) = (0usize, 0usize);
    // Where the last star was, and where in the name it started matching.
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
            continue;
        }
        if pi < p.len()
            && let Some(len) = one_char(&p[pi..], t[ti])
        {
            pi += len;
            ti += 1;
            continue;
        }
        match star {
            Some((sp, st)) => {
                pi = sp + 1;
                ti = st + 1;
                star = Some((sp, st + 1));
            }
            None => return false,
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

/// How much of the pattern its first element (`?`, `\x`, `[…]`, a
/// character) takes, when it matches `c`.
fn one_char(p: &[char], c: char) -> Option<usize> {
    match p[0] {
        '?' => Some(1),
        '\\' if p.len() > 1 => (p[1] == c).then_some(2),
        '[' => {
            let negated = matches!(p.get(1), Some('!' | '^'));
            let start = if negated { 2 } else { 1 };
            let mut i = start;
            let mut hit = false;
            while i < p.len() && (p[i] != ']' || i == start) {
                if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
                    hit |= p[i] <= c && c <= p[i + 2];
                    i += 3;
                } else {
                    hit |= p[i] == c;
                    i += 1;
                }
            }
            if i >= p.len() {
                // No closing bracket: a literal `[`.
                return (c == '[').then_some(1);
            }
            (hit != negated).then_some(i + 1)
        }
        x => (x == c).then_some(1),
    }
}

/// The names of an absolute path, with `.` and `..` resolved without
/// touching the filesystem. Behind `/proc/<pid>/cwd` and `/proc/<pid>/root`
/// a `..` does not lead back into `/proc`: it is the folder above the one
/// the link leads to (above `/`, that is `/`), so it is left where it
/// was, behind the link.
pub fn path_segments(path: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                let link = out.len() >= 3
                    && out[0] == "proc"
                    && matches!(out[out.len() - 1].as_str(), "cwd" | "root");
                if !link {
                    out.pop();
                }
            }
            name => out.push(name.to_string()),
        }
    }
    out
}

/// `path` (`.` and `..` removed) without the `/proc/<pid>/root` it is
/// written through, which is `/`.
fn through_root(path: PathBuf) -> PathBuf {
    let mut path = path;
    loop {
        let mut parts = path.components();
        let through = matches!(
            (parts.next(), parts.next(), parts.next(), parts.next()),
            (
                Some(Component::RootDir),
                Some(Component::Normal(proc)),
                Some(Component::Normal(_)),
                Some(Component::Normal(root)),
            ) if proc == "proc" && root == "root"
        );
        if !through {
            return path;
        }
        path = Path::new("/").join(parts.as_path());
    }
}

/// The names of a relative path: `.` dropped, `..` resolved where it can
/// be and kept at the start where it cannot.
pub fn relative_segments(path: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." if out.last().is_some_and(|l| l != "..") => {
                out.pop();
            }
            name => out.push(name.to_string()),
        }
    }
    out
}

/// What an environment file outside the workspace is, for a reason.
pub(crate) fn env_outside_kind() -> &'static str {
    ENV_OUTSIDE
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
        ".claude" if parts.len() == 2 && CLAUDE_SETTINGS_FILES.contains(&parts[1].as_str()) => {
            Some(CLAUDE_SETTINGS)
        }
        // Claude Code's sign-in, and the Anthropic profiles it may sign
        // in with: whoever writes them chooses the account, or the place
        // the keys go.
        ".claude" if parts.len() == 2 && parts[1] == CLAUDE_SIGN_IN_FILE => Some(AGENT_KEYS),
        ".config"
            if parts.get(1).map(String::as_str) == Some("anthropic")
                && parts.get(2).map(String::as_str) == Some("credentials") =>
        {
            Some(AGENT_KEYS)
        }
        _ => None,
    }
}

/// What kind of credentials a folder under a home folder holds beside
/// other files, `rest` being its path from that home: the folders of the
/// files [`in_home`] names singly (`.kube` for `.kube/config`, `.claude`
/// for Claude Code's settings and its sign-in file), and the one Anthropic
/// profiles are kept in. Keep it in step with [`in_home`] and the secret
/// stores: a new credential file in a folder of its own belongs here too.
fn folder_in_home(rest: &Path) -> Option<&'static str> {
    let parts: Vec<String> = rest
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let names: Vec<&str> = parts.iter().map(String::as_str).collect();
    match names.as_slice() {
        [".kube"] => Some("cluster credentials (~/.kube/config)"),
        [".claude"] => Some(CLAUDE_SETTINGS),
        [".config", "anthropic", "credentials", ..] => Some(AGENT_KEYS),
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
    fn the_user_list_names_the_users_home_folders() {
        let homes = passwd_homes_in(SYNTHETIC_USERS, 1000);
        assert_eq!(
            homes,
            [
                PathBuf::from("/root"),
                PathBuf::from("/home/bob"),
                PathBuf::from("/data/people/ann"),
                PathBuf::from("/home/noshell"),
            ]
        );
        // Where ordinary users start at another number.
        assert_eq!(
            passwd_homes_in(SYNTHETIC_USERS, 100),
            [
                PathBuf::from("/root"),
                PathBuf::from("/var/lib/postgresql"),
                PathBuf::from("/home/bob"),
                PathBuf::from("/data/people/ann"),
                PathBuf::from("/home/noshell"),
            ]
        );
        assert_eq!(
            uid_min_in("# comment\nUID_MAX 60000\nUID_MIN\t\t 500\n"),
            Some(500)
        );
        assert_eq!(uid_min_in("#UID_MIN 500\nSYS_UID_MIN 100\n"), None);
    }

    /// A user list as a server has it: people, and the accounts of the
    /// system and its services.
    const SYNTHETIC_USERS: &str = "root:x:0:0:root:/root:/bin/bash\n\
        # a comment\n\
        daemon:x:1:1:daemon:/usr/sbin:/usr/sbin/nologin\n\
        bin:x:2:2:bin:/bin:/usr/sbin/nologin\n\
        sys:x:3:3:sys:/dev:/usr/sbin/nologin\n\
        sync:x:4:65534:sync:/bin:/bin/sync\n\
        games:x:5:60:games:/usr/games:/usr/sbin/nologin\n\
        mail:x:8:8:mail:/var/mail:/usr/sbin/nologin\n\
        www-data:x:33:33:www-data:/var/www:/usr/sbin/nologin\n\
        backup:x:34:34:backup:/var/backups:/usr/sbin/nologin\n\
        _apt:x:42:65534::/nonexistent:/usr/sbin/nologin\n\
        postgres:x:113:120:PostgreSQL:/var/lib/postgresql:/bin/bash\n\
        bob:x:1000:1000:Bob,,,:/home/bob/:/bin/zsh\n\
        again:x:1001:1001::/home/bob:/bin/sh\n\
        ann:x:1002:1002::/data/people/ann:/usr/bin/fish\n\
        deploy:x:1003:1003::/srv/deploy:/bin/false\n\
        ftp:x:1004:1004::/srv/ftp:/sbin/nologin\n\
        noshell:x:1005:1005::/home/noshell\n\
        nobody:x:65534:65534:nobody:/:/usr/sbin/nologin\n\
        slash:x:1006:1006::/:/bin/sh\n\
        broken line\n\
        rel:x:1007:1007::home/rel:/bin/sh\n";

    /// The accounts of services do not make the folders they are kept in
    /// folders of credentials: a site in `/var/www` is read, packed and
    /// copied like any folder. Neither does a person's home outside
    /// `/home` make the folders above it one: only its `.claude` is.
    #[test]
    fn the_accounts_of_services_guard_nothing() {
        let mut g = PathGuard::for_home("/home/yuri").with_workspace("/home/yuri/project");
        for home in passwd_homes_in(SYNTHETIC_USERS, 1000) {
            g = g.with_user_home(home);
        }
        let policy = crate::Policy::default().with_guard(g.clone());
        for command in [
            "grep -r foo /var/www",
            "tar czf site.tgz /var/www",
            "rsync -a /var/www/ backup/",
            "cp -r /var/www /srv/backup/www",
            "grep -r listen /var/lib/postgresql",
            "grep -r foo /var",
            "du -sh /usr /bin /var/backups",
            "cat /var/www/.claude/settings.json",
            "grep -r foo /srv/deploy /srv/ftp",
            "cat /srv/deploy/.claude/settings.json",
            // Above a person's home that is not under /home.
            "grep -r foo /data",
            "grep -r foo /data/people",
            "tar czf ann.tgz /data/people/ann",
        ] {
            let verdict = policy.evaluate(command);
            assert!(
                verdict.tier < crate::Tier::Confirm,
                "{command}: {:?} ({})",
                verdict.tier,
                verdict.reason
            );
        }
        for path in [
            "/var/www",
            "/var",
            "/usr",
            "/bin",
            "/dev",
            "/data",
            "/data/people/ann",
        ] {
            assert_eq!(g.secret_store(Path::new(path)), None, "{path}");
        }
        assert!(
            g.write_block(Path::new("/var/www/.claude/settings.json"))
                .is_none()
        );
        // A person's settings are still theirs, wherever their home is.
        for command in [
            "cat /data/people/ann/.claude/settings.json",
            "grep -r hook /data/people/ann/.claude",
            "cat /home/bob/.claude/settings.json",
            "cat /root/.claude/settings.json",
        ] {
            let verdict = policy.evaluate(command);
            assert_eq!(
                verdict.tier,
                crate::Tier::Confirm,
                "{command}: {}",
                verdict.reason
            );
        }
        assert!(
            g.write_block(Path::new("/data/people/ann/.claude/settings.json"))
                .is_some()
        );
        // A home folder holds its owner's keys, as it always did.
        for command in [
            "grep -r x ~",
            "grep -r x /home/yuri",
            "grep -r x /home/bob",
            "grep -r foo /home",
        ] {
            let verdict = policy.evaluate(command);
            assert_eq!(
                verdict.tier,
                crate::Tier::Confirm,
                "{command}: {}",
                verdict.reason
            );
            assert!(
                verdict.reason.contains("holds credential files"),
                "{command}"
            );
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

    fn glob(p: &str, t: &str) -> bool {
        let p: Vec<char> = p.chars().collect();
        let t: Vec<char> = t.chars().collect();
        glob_match(&p, &t)
    }

    #[test]
    fn shell_globs_one_name_at_a_time() {
        assert!(glob("*", "auth.json"));
        assert!(glob("id_*", "id_ed25519"));
        assert!(glob("a?c", "abc"));
        assert!(glob("[a-c]x", "bx"));
        assert!(glob("[!a]x", "bx"));
        assert!(!glob("[!b]x", "bx"));
        assert!(glob("\\*", "*"));
        assert!(!glob("\\*", "a"));
        assert!(glob("[x", "[x"));
        assert!(!glob("*.pub", "id_rsa"));
        // A pattern full of stars costs its length, not an explosion.
        let started = std::time::Instant::now();
        let stars = "*a".repeat(200);
        assert!(!glob(&stars, &"a".repeat(150)));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        let stores = PathGuard::for_home("/fake/home").stores(false);
        let started = std::time::Instant::now();
        let deep: Vec<String> = std::iter::repeat_n("**", 60)
            .chain(["*", "**", "x"])
            .flat_map(|w| [w.to_string(), "**".to_string(), "a".to_string()])
            .collect();
        let _ = stores.absolute(&deep);
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn store_patterns_and_dotfiles() {
        let stores = PathGuard::for_home("/fake/home").stores(false);
        let names = |p: &str| path_segments(p);
        assert_eq!(
            stores.absolute(&names("/fake/home/.hermes/*")),
            Some(StoreHit::File(AGENT_KEYS))
        );
        // `*` does not match a leading dot.
        assert_eq!(stores.absolute(&names("/fake/home/*/.env")), None);
        assert!(!stores.env_outside(&names("/srv/*")));
        let dotglob = PathGuard::for_home("/fake/home").stores(true);
        assert!(dotglob.env_outside(&names("/srv/*")));
        assert_eq!(
            stores.absolute(&names("/fake/home/**/auth.json")),
            Some(StoreHit::File(AGENT_KEYS))
        );
        assert_eq!(
            stores.absolute(&names("/fake/home/.ssh/id_ed25519.pub")),
            None
        );
        assert_eq!(stores.absolute(&names("/fake/home/.ssh/*.pub")), None);
        assert_eq!(
            stores.absolute(&names("/fake/home/.ssh/*_key")),
            Some(StoreHit::File(SSH_KEY))
        );
        assert_eq!(stores.display(&names("/fake/home/.netrc")), "~/.netrc");
        assert_eq!(stores.display(&names("/srv/a")), "/srv/a");
    }

    /// A machine with thousands of users: what a check costs is the depth
    /// of the path, not the number of users (a search asks about every
    /// file it meets). Each user's home was resolved and matched for
    /// every path once: 53 ms a file with 2,000 users.
    #[test]
    fn a_check_costs_the_same_however_many_users_the_machine_has() {
        let started = std::time::Instant::now();
        let mut g = PathGuard::for_home("/fake/home").with_workspace("/fake/home/project");
        for n in 0..2000 {
            g = g.with_user_home(format!("/synthetic/users/u{n}"));
            // Listed twice is listed once.
            g = g.with_user_home(format!("/synthetic/users/u{n}/"));
        }
        g = g.with_user_home("/srv/service");
        assert_eq!(g.user_homes.len(), 2001);
        assert_eq!(
            g.user_homes.iter().next(),
            Some(Path::new("/synthetic/users/u0"))
        );
        // Every one of them is known.
        for path in [
            "/synthetic/users/u0/.claude/settings.json",
            "/synthetic/users/u1234/.claude/settings.json",
            "/synthetic/users/u1999/.claude/settings.local.json",
            "/synthetic/users/u1999/.claude/.credentials.json",
            "/srv/service/.claude/settings.json",
            "/synthetic/users/u7/x/../.claude/settings.json",
        ] {
            assert!(g.write_block(Path::new(path)).is_some(), "{path}");
        }
        for path in [
            "/synthetic/users/u1234/.claude/settings.json",
            "/srv/service/.claude/settings.local.json",
        ] {
            assert!(g.read_block(Path::new(path)).is_some(), "{path}");
            assert_eq!(
                g.secret_store(Path::new(path)),
                Some(StoreHit::File(CLAUDE_SETTINGS)),
                "{path}"
            );
        }
        // No user's home, a project in a user's home, another file.
        for path in [
            "/synthetic/users/u2000/.claude/settings.json",
            "/synthetic/users/.claude/settings.json",
            "/synthetic/users/u7/project/.claude/settings.json",
            "/synthetic/users/u7/.claude/CLAUDE.md",
            "/srv/.claude/settings.json",
        ] {
            assert!(g.write_block(Path::new(path)).is_none(), "{path}");
            assert!(g.read_block(Path::new(path)).is_none(), "{path}");
        }
        // The folder that holds the settings: not the home it is in, and
        // no folder above that.
        assert_eq!(
            g.secret_store(Path::new("/synthetic/users/u7/.claude")),
            Some(StoreHit::Folder(Some(CLAUDE_SETTINGS)))
        );
        for path in [
            "/synthetic/users/u7",
            "/synthetic/users",
            "/synthetic",
            "/srv",
            "/srv/service",
            "/synthetic/other",
        ] {
            assert_eq!(g.secret_store(Path::new(path)), None, "{path}");
        }
        assert_eq!(
            g.stores(false)
                .absolute(&path_segments("/synthetic/users/*/.claude")),
            Some(StoreHit::Folder(Some(CLAUDE_SETTINGS)))
        );
        assert_eq!(
            g.stores(false)
                .absolute(&path_segments("/synthetic/users/*")),
            None
        );
        // A home, and what is above one.
        for path in [
            "/synthetic/users/u7",
            "/synthetic/users",
            "/synthetic",
            "/srv/service",
            "/",
            "/home/x",
        ] {
            assert!(g.home_or_above(Path::new(path)), "{path}");
        }
        for path in [
            "/synthetic/users/u7/project",
            "/synthetic/other",
            "/srv/www",
            "/home/x/y",
        ] {
            assert!(!g.home_or_above(Path::new(path)), "{path}");
        }
        assert_eq!(
            g.credential_folder(Path::new("/synthetic/users/u1500/.claude")),
            Some(CLAUDE_SETTINGS)
        );
        assert_eq!(
            g.credential_folder(Path::new("/synthetic/users/u2000/.claude")),
            None
        );
        // A glob among the folders is tried against every home.
        let stores = g.stores(false);
        let names = |p: &str| path_segments(p);
        for path in [
            "/synthetic/users/*/.claude/settings.json",
            "/synthetic/*/u7/.claude/settings.json",
            "/synthetic/users/u19?9/.claude/settings.json",
            "/synthetic/**/settings.json",
            "/s*/service/.claude/settings.local.json",
            "/synthetic/users/u7/.claude/*.json",
        ] {
            assert_eq!(
                stores.absolute(&names(path)),
                Some(StoreHit::File(CLAUDE_SETTINGS)),
                "{path}"
            );
        }
        // `*` matches no leading dot, unless the shell is told so.
        let hidden = names("/synthetic/users/u7/*/settings.json");
        assert_eq!(stores.absolute(&hidden), None);
        assert_eq!(
            g.stores(true).absolute(&hidden),
            Some(StoreHit::File(CLAUDE_SETTINGS))
        );
        for path in [
            "/synthetic/users/*/.claude/CLAUDE.md",
            "/synthetic/users/*/project/.claude/settings.json",
            "/other/*/.claude/settings.json",
        ] {
            assert_eq!(stores.absolute(&names(path)), None, "{path}");
        }
        let made = started.elapsed();

        // The search: every file of a project, read and written.
        let files: Vec<PathBuf> = (0..2000)
            .map(|n| PathBuf::from(format!("/fake/home/project/src/dir{}/file{n}.rs", n % 13)))
            .collect();
        let started = std::time::Instant::now();
        for file in &files {
            assert!(g.read_block(file).is_none());
            assert!(g.write_block(file).is_none());
            assert!(g.secret_store(file).is_none());
        }
        let took = started.elapsed();
        // Far below a millisecond a file even unoptimised; it was minutes.
        let budget = std::time::Duration::from_secs(20);
        assert!(made < budget, "{made:?} to list 2,001 users");
        assert!(
            took < budget,
            "{took:?} for {} files with 2,001 users",
            files.len()
        );
    }

    /// The stores of a guard are kept from one check to the next; the
    /// folders it names are still looked at each time, so a link made
    /// since the last check is seen.
    #[cfg(unix)]
    #[test]
    fn a_link_made_after_the_first_check_is_seen() {
        let base = std::env::temp_dir().join(format!("oscar-guard-links-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let Ok(base) = std::fs::create_dir_all(&base).and_then(|()| base.canonicalize()) else {
            return;
        };
        let real = base.join("real");
        std::fs::create_dir_all(&real).unwrap();
        let g = PathGuard::for_home(base.join("home"))
            .with_extra(vec![base.join("protected")])
            .with_oscar_home(base.join("oscar"));
        let key = real.join(".ssh/id_ed25519");
        let settings = real.join(".claude/settings.json");
        let secret = real.join("data.txt");
        let own = real.join("credentials.env");
        for _ in 0..2 {
            assert!(g.read_block(&key).is_none());
            assert!(g.write_block(&settings).is_none());
            assert!(g.read_block(&secret).is_none());
            assert!(g.secret_store(&own).is_none());
        }
        for name in ["home", "protected", "oscar"] {
            std::os::unix::fs::symlink(&real, base.join(name)).unwrap();
        }
        assert!(g.read_block(&key).is_some());
        assert!(g.write_block(&settings).is_some());
        assert!(g.read_block(&settings).is_some());
        assert!(g.read_block(&secret).is_some());
        assert_eq!(g.secret_store(&own), Some(StoreHit::File(OSCAR_KEYS)));
        // And one taken away.
        std::fs::remove_file(base.join("protected")).unwrap();
        assert!(g.read_block(&secret).is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The sign-in the Claude Code provider hands on, in its private
    /// folder among the temporary files: a secret store while it is there.
    #[test]
    fn the_sign_in_handed_to_claude_code_is_a_secret_store() {
        let g = guard().with_temp_dir("/var/tmp/oscar");
        for path in [
            "/tmp/oscar-claude-code-4242-0123456789abcdef/sign-in.json",
            "/var/tmp/oscar/oscar-claude-code-1-ffffffffffffffff/sign-in.json",
        ] {
            assert_eq!(
                g.secret_store(Path::new(path)),
                Some(StoreHit::File(CLAUDE_HANDED)),
                "{path}"
            );
            let refusal = g.read_block(Path::new(path)).expect(path);
            assert!(refusal.contains(CLAUDE_HANDED), "{refusal}");
        }
        assert_eq!(
            g.secret_store(Path::new("/tmp/oscar-claude-code-4242-0123456789abcdef")),
            Some(StoreHit::Folder(Some(CLAUDE_HANDED)))
        );
        // Where everything temporary is kept is no folder of credentials.
        assert_eq!(g.secret_store(Path::new("/tmp")), None);
        assert_eq!(g.secret_store(Path::new("/var/tmp/oscar")), None);
        assert_eq!(g.secret_store(Path::new("/var/tmp")), None);
        // What else is in the folder, a folder of another name, another
        // folder of temporary files.
        for path in [
            "/tmp/oscar-claude-code-4242-0123456789abcdef/system.md",
            "/tmp/oscar-claude-code-4242-0123456789abcdef/mcp.json",
            "/tmp/oscar-claude-code-/sign-in.json",
            "/tmp/notes/sign-in.json",
            "/tmp/sign-in.json",
            "/var/tmp/oscar-claude-code-1-ffffffffffffffff/sign-in.json",
            "/fake/home/oscar-claude-code-1-ffffffffffffffff/sign-in.json",
        ] {
            assert!(g.read_block(Path::new(path)).is_none(), "{path}");
        }
        let stores = g.stores(false);
        for path in [
            "/tmp/oscar-claude-code-*/sign-in.json",
            "/tmp/oscar-*/*.json",
            "/tmp/*/sign-in.json",
        ] {
            assert_eq!(
                stores.absolute(&path_segments(path)),
                Some(StoreHit::File(CLAUDE_HANDED)),
                "{path}"
            );
        }
        // Written by Oscar alone: refused for a tool like any credential
        // file, also where `TMPDIR` is written as the variable.
        for path in [
            "/tmp/oscar-claude-code-4242-0123456789abcdef/sign-in.json",
            "/var/tmp/oscar/oscar-claude-code-1-ffffffffffffffff/sign-in.json",
        ] {
            assert_eq!(g.credential(Path::new(path)), Some(CLAUDE_HANDED), "{path}");
            assert!(g.write_block(Path::new(path)).is_some(), "{path}");
        }
        for word in [
            "$TMPDIR/oscar-claude-code-1-ffffffffffffffff/sign-in.json",
            "${TMPDIR}/oscar-claude-code-1-ffffffffffffffff/sign-in.json",
            "\"${TMPDIR:-/tmp}/oscar-claude-code-1-ffffffffffffffff/sign-in.json\"",
            "$TMPDIR//oscar-claude-code-*/sign-in.json",
        ] {
            assert_eq!(g.word_credential(word), Some(CLAUDE_HANDED), "{word}");
            assert_eq!(
                g.word_store(word),
                Some(StoreHit::File(CLAUDE_HANDED)),
                "{word}"
            );
        }
        for word in [
            "$TMPDIR/oscar-claude-code-1-ffffffffffffffff/system.md",
            "$TMPDIRX/oscar-claude-code-1-ffffffffffffffff/sign-in.json",
            "$TMPDIR/notes/sign-in.json",
            "$TMPDIR",
        ] {
            assert_eq!(g.word_credential(word), None, "{word}");
        }
        // With the built-in list off, nothing.
        let open = g.allowing_credentials(true);
        assert!(
            open.read_block(Path::new(
                "/tmp/oscar-claude-code-4242-0123456789abcdef/sign-in.json"
            ))
            .is_none()
        );
    }

    /// A process's environment holds the keys it was given; its `root`
    /// is the machine's own, and what its `cwd` and its descriptors lead
    /// to is not in the path.
    #[test]
    fn a_file_named_by_way_of_a_process() {
        let g = guard();
        let hit = |path: &str| g.secret_store(Path::new(path));
        for path in [
            "/proc/123/environ",
            "/proc/self/environ",
            "/proc/thread-self/environ",
            "/proc/1/task/1/environ",
        ] {
            assert_eq!(
                hit(path),
                Some(StoreHit::File(PROCESS_ENVIRONMENT)),
                "{path}"
            );
            assert!(g.read_block(Path::new(path)).is_some(), "{path}");
        }
        for path in [
            "/proc/123/cwd/sign-in.json",
            "/proc/self/cwd/.env",
            "/proc/123/fd/5",
            "/proc/self/task/77/fd/3",
        ] {
            assert_eq!(hit(path), Some(StoreHit::File(PROCESS_FILE)), "{path}");
        }
        // `root/…` is `/…`.
        assert_eq!(
            hit("/proc/123/root/fake/home/.ssh/id_ed25519"),
            Some(StoreHit::File(SSH_KEY))
        );
        assert_eq!(
            hit("/proc/self/root/tmp/oscar-claude-code-1-ab/sign-in.json"),
            Some(StoreHit::File(CLAUDE_HANDED))
        );
        assert_eq!(
            hit("/proc/1/root/proc/1/root/fake/home/.netrc")
                .map(|hit| matches!(hit, StoreHit::File(_))),
            Some(true)
        );
        assert_eq!(hit("/proc/123/root/etc/hostname"), None);
        // `..` behind such a link is not `/proc/<pid>`.
        for path in ["/proc/self/cwd/../.ssh/id_ed25519", "/proc/7/cwd/a/../../b"] {
            assert_eq!(
                g.stores(false).absolute(&path_segments(path)),
                Some(StoreHit::File(PROCESS_FILE)),
                "{path}"
            );
        }
        assert_eq!(
            g.stores(false)
                .absolute(&path_segments("/proc/1/root/../fake/home/.netrc"))
                .map(|hit| matches!(hit, StoreHit::File(_))),
            Some(true)
        );
        // A write through `root` is a write of the file.
        for path in [
            "/proc/1/root/fake/home/.ssh/authorized_keys",
            "/proc/self/root/proc/self/root/etc/sudoers",
        ] {
            assert!(g.write_block(Path::new(path)).is_some(), "{path}");
        }
        assert!(
            g.write_block(Path::new("/proc/1/root/fake/home/notes.txt"))
                .is_none()
        );
        // A folder that leads to them.
        for path in [
            "/proc",
            "/proc/123",
            "/proc/self/fd",
            "/proc/123/cwd",
            "/proc/1/task",
        ] {
            assert_eq!(
                hit(path),
                Some(StoreHit::Folder(Some(PROCESS_FILE))),
                "{path}"
            );
        }
        // What the kernel says about itself and about a process.
        for path in [
            "/proc/cpuinfo",
            "/proc/meminfo",
            "/proc/sys/kernel/hostname",
            "/proc/123/status",
            "/proc/123/cmdline",
            "/proc/self/maps",
            "/proc/net/dev",
            "/process/123/environ",
        ] {
            assert_eq!(hit(path), None, "{path}");
            assert!(g.read_block(Path::new(path)).is_none(), "{path}");
        }
        // A glob that may match one.
        let stores = g.stores(false);
        for path in [
            "/proc/*/environ",
            "/proc/[0-9]*/environ",
            "/proc/1/env*",
            "/proc/self/*",
        ] {
            assert_eq!(
                stores.absolute(&path_segments(path)),
                Some(StoreHit::File(PROCESS_ENVIRONMENT)),
                "{path}"
            );
        }
        assert_eq!(stores.absolute(&path_segments("/proc/*/status")), None);
        assert_eq!(
            g.clone()
                .allowing_credentials(true)
                .secret_store(Path::new("/proc/1/environ")),
            None
        );
    }

    #[test]
    fn a_long_user_list_is_read_in_one_pass() {
        let mut text = String::new();
        for n in 0..20_000 {
            text.push_str(&format!("u{n}:x:{n}:{n}::/home/u{}:/bin/sh\n", n % 10_000));
        }
        let started = std::time::Instant::now();
        assert_eq!(passwd_homes_in(&text, 0).len(), 10_000);
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
    }
}

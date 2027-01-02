//! Command policy.
//!
//! Approval decides *whether* a command runs. It is not a sandbox; confinement
//! is a separate mechanism (`oscar-tools::jail`). This module only answers:
//! allow silently, ask the human, or refuse.
//!
//! Parsing is deliberately conservative and conservative in one direction: an
//! unparseable or unrecognised command becomes `Ask`, never `Allow`.

#![forbid(unsafe_code)]

pub mod aliases;
pub mod content;
pub mod mail;
pub mod oscar_self;
mod outputs;
pub mod paths;
mod reads;
pub mod rules;
pub mod session;

pub use paths::{PathGuard, StoreHit};
pub use rules::{Rule, Rules};
pub use session::SessionAllows;

use std::collections::BTreeSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    Allow,
    Ask,
    /// Dangerous but recoverable (recursive deletes, `git reset --hard`,
    /// force pushes, recursive permission changes): always needs a human.
    /// `--approve auto` does not approve it, and with nobody to ask it is
    /// refused. Ordered between Ask and Deny so the worst segment wins.
    Confirm,
    Deny,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
    pub tier: Tier,
    pub reason: String,
    /// For a dangerous ([`Tier::Confirm`]) command: every danger in it is
    /// one of [`SESSION_DANGERS`], work in a folder of the kind a task
    /// repeats. What a grant for a session covers is [`Verdict::kinds`]
    /// (see [`session`]); this says nothing about it.
    pub session: bool,
    /// For a dangerous command: each kind of danger in it, what "allow
    /// for this session" grants and a later command must be all of (see
    /// [`kind_of`]). A command not read to the end has [`UNREADABLE`],
    /// which is never granted.
    pub kinds: Vec<String>,
    /// For a dangerous command: what a person is told, when it is shorter
    /// than `reason` (see [`Verdict::told`]).
    told: Option<String>,
}

impl Verdict {
    fn new(tier: Tier, reason: impl Into<String>) -> Self {
        let reason = reason.into();
        let kinds = match tier {
            Tier::Confirm => vec![kind_of(&reason)],
            _ => Vec::new(),
        };
        Self {
            tier,
            reason,
            session: false,
            kinds,
            told: None,
        }
    }

    /// What a person is told a command does that makes it dangerous: its
    /// dangers alone, without what else in it needs approval (`mkdir can
    /// modify state`, a `cd`), which would bury them. Only the words
    /// differ from [`Verdict::reason`]: what a grant covers is the
    /// verdict's [`kinds`](Verdict::kinds), and the audit keeps the reason.
    pub fn told(&self) -> &str {
        self.told.as_deref().unwrap_or(&self.reason)
    }

    /// The kinds of danger in this one as part of a line: its kinds when it
    /// is dangerous, its reason when it is refused and names none.
    fn danger_kinds(&self) -> Vec<String> {
        match self.tier {
            Tier::Confirm => self.kinds.clone(),
            Tier::Deny if self.kinds.is_empty() => vec![kind_of(&self.reason)],
            Tier::Deny => self.kinds.clone(),
            _ => Vec::new(),
        }
    }

    /// The kinds of `inner`, the dangerous or refused verdict this one
    /// says again around what runs it (`ssh … 'rm -rf x'`, `sudo rm -rf
    /// x`, `ssh … 'printf x > /etc/x'`): the danger is the inner one.
    fn carrying(mut self, inner: &Verdict) -> Self {
        if self.tier == Tier::Confirm && inner.tier >= Tier::Confirm && !inner.kinds.is_empty() {
            self.kinds = inner.kinds.clone();
        }
        // `ssh host: <the inner reason>` tells `ssh host: <what it tells>`.
        if self.tier == Tier::Confirm
            && let Some(told) = &inner.told
            && let Some(around) = self.reason.strip_suffix(inner.reason.as_str())
        {
            self.told = Some(format!("{around}{told}"));
        }
        self
    }

    /// [`carrying`](Verdict::carrying) the line `inner` another program is
    /// given, unless that line was not read to the end: then the whole
    /// reason is told, and it is asked every time.
    fn carrying_read(self, inner: &Verdict) -> Self {
        if kind_of(&inner.reason) == UNREADABLE {
            self
        } else {
            self.carrying(inner)
        }
    }

    /// Of the kind of `why`, the danger this one says may run (`ansible
    /// may run a dangerous command: recursive delete`).
    fn of_kind(mut self, why: &str) -> Self {
        if self.tier == Tier::Confirm {
            self.kinds = vec![kind_of(why)];
        }
        self
    }

    /// The kinds of `more` added: a verdict that says one danger for two.
    fn with_kinds_of(mut self, more: &Verdict) -> Self {
        if self.tier == Tier::Confirm && more.tier == Tier::Confirm {
            for kind in &more.kinds {
                if !self.kinds.contains(kind) {
                    self.kinds.push(kind.clone());
                }
            }
        }
        self
    }

    /// Mark it as one a human may allow for a session (`yes`), when it is
    /// dangerous at all.
    fn for_a_session(mut self, yes: bool) -> Self {
        self.session = yes && self.tier == Tier::Confirm;
        self
    }
}

/// The kind of a command not read to the end (too long, too deeply
/// nested, too much work, a quote or here-document that does not end):
/// what it does is not known, so no grant covers it.
pub const UNREADABLE: &str = "a command not read to the end";

/// The kind of danger a reason names: the reason itself, so a grant is for
/// what a person was shown, except a read of a secret store, which is the
/// kind of store (`reads a credential file: /srv/app/.env (environment
/// secrets outside the workspace)` is reading environment secrets outside
/// the workspace). Never shorter than the reason in any other way: a
/// reason that stands for others (`ssh runs a dangerous command …: …`)
/// keeps them in its kind.
pub fn kind_of(reason: &str) -> String {
    let unread = [
        TOO_DEEP,
        TOO_MUCH,
        "too long to judge",
        "not read for sure",
        "which files it reads is not known",
    ];
    if unread.iter().any(|marker| reason.contains(marker)) {
        return UNREADABLE.to_string();
    }
    // `<what it does> a credential file: <path> (<the store>)`, the store
    // in words that may hold parentheses of their own.
    let store = [
        ("reads a credential file: ", "reading"),
        ("reads a folder of credential files: ", "reading"),
        ("writes a credential file: ", "writing"),
        ("changes a credential file: ", "changing"),
    ]
    .iter()
    .find_map(|(said, kind)| Some((reason.strip_prefix(said)?, kind)))
    .filter(|(rest, _)| !rest.contains("; ") && !rest.contains(": "))
    .and_then(|(rest, kind)| {
        let store = rest.split_once(" (")?.1.strip_suffix(')')?;
        Some(format!("{kind} {store}"))
    });
    store.unwrap_or_else(|| reason.to_string())
}

/// The dangers that are work in a folder or a repository: something there
/// is deleted, rewritten or re-owned, the kind of step a task repeats
/// (cleaning a build folder, resetting a checkout, pushing a rebased
/// branch, making one folder of this machine the copy of another with
/// `rsync --delete`).
///
/// Everything else that is dangerous is marked [`EVERY_TIME`]: reading
/// credential stores, Oscar's own settings, overwriting or shredding data
/// in place (`dd`, `shred`, `wipefs`), a danger behind `sudo`, `eval` or a
/// substitution, anything behind `xargs` (its targets come from a list
/// that can change), a command on another machine or in a container,
/// what a shell is given that is not in the command, a command an option
/// names, deleting cloud resources, buckets and databases, dangerous
/// input to a background process, and whatever is added later without
/// being listed here.
pub const SESSION_DANGERS: &[&str] = &[
    "recursive delete",
    "find deletes files",
    "fd runs rm on every result",
    "recursive permission or ownership change",
    "truncate discards file contents",
    "git reset --hard discards uncommitted work",
    "git clean deletes untracked files",
    "force push rewrites remote history",
    "git branch -D deletes an unmerged branch",
    "git stash drop/clear discards work",
    "discards local changes to every file",
    RSYNC_HERE,
];

/// The longest command the policy reads, in bytes: 8 MiB. A longer one is
/// dangerous as it stands (see [`Policy::evaluate_from`]).
///
/// The policy reads a command in a time that grows with its length, so
/// this is a net and not a fence: no text, however long, keeps the gate
/// busy without end. It is far above what runs. Linux starts no program
/// with an argument over 128 KiB (`MAX_ARG_STRLEN`), which is what `sh -c
/// COMMAND` is given; macOS takes 1 MiB for all of them; and the longest
/// commands this crate's own tests judge are files written with a
/// here-document, 4 MiB of them (`captured_heredocs.rs`), which stay
/// what they were.
pub const MAX_COMMAND_BYTES: usize = 8 << 20;

/// How the reason of a dangerous command ends when one of its dangers is
/// not in [`SESSION_DANGERS`]; one that is only work in a folder ends in
/// [`MUST_APPROVE`] alone. `oscar_core::gate` leaves these words out of
/// what a person is shown: every dangerous command may be allowed for a
/// session, as [`session`] says.
pub const EVERY_TIME: &str = ", every time";

/// How the reason of every dangerous command reads after the danger.
pub const MUST_APPROVE: &str = " — a human must approve";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    Program { program: String, args: Vec<String> },
    Redirect { operator: String, target: String },
}

#[derive(Debug, Clone, Default)]
pub struct ParsedCommand {
    pub segments: Vec<Segment>,
    pub has_pipe: bool,
    /// The line cannot be read for sure: a quote that never closes, a
    /// backslash at the very end, or a here-document (its lines are among
    /// the segments, read as commands). Never a line to allow silently.
    pub unsure: bool,
}

pub struct Policy {
    allow: BTreeSet<&'static str>,
    ask: BTreeSet<&'static str>,
    deny: BTreeSet<&'static str>,
    /// Credential locations a command may not write.
    guard: PathGuard,
    /// Mail that is sent or deleted for good is a danger too (see
    /// [`mail`]).
    mail: bool,
}

impl Default for Policy {
    fn default() -> Self {
        let allow: BTreeSet<&'static str> = [
            "ls",
            "cat",
            "head",
            "tail",
            "wc",
            "pwd",
            "echo",
            "printf",
            "true",
            "test",
            "date",
            "whoami",
            "basename",
            "dirname",
            "realpath",
            "stat",
            "file",
            "du",
            "df",
            "grep",
            "diff",
            "cmp",
            "md5sum",
            "sha256sum",
            "cut",
            "tr",
            "jq",
        ]
        .into_iter()
        .collect();

        let ask: BTreeSet<&'static str> = [
            "uniq",
            "hexdump",
            "xxd",
            "fd",
            "rg",
            "tree",
            "sort",
            "find",
            "awk",
            "sed",
            "rm",
            "rmdir",
            "mv",
            "cp",
            "mkdir",
            "touch",
            "ln",
            "chmod",
            "chown",
            "chgrp",
            "truncate",
            "tee",
            "dd",
            "install",
            "patch",
            "tar",
            "zip",
            "unzip",
            "gzip",
            "gunzip",
            "git",
            "cargo",
            "rustc",
            "make",
            "cmake",
            "npm",
            "pnpm",
            "yarn",
            "bun",
            "pip",
            "uv",
            "poetry",
            "go",
            "rustup",
            "curl",
            "wget",
            "ssh",
            "scp",
            "rsync",
            "kill",
            "pkill",
            "systemctl",
            "service",
            "docker",
            "podman",
            "kubectl",
            "mount",
            "umount",
            "crontab",
            "useradd",
            "usermod",
            "passwd",
            "sudo",
            "su",
            "doas",
        ]
        .into_iter()
        .collect();

        let deny: BTreeSet<&'static str> = [
            "mkfs",
            "mkfs.ext4",
            "mkfs.xfs",
            "fdisk",
            "parted",
            "wipefs",
            "shred",
            "shutdown",
            "reboot",
            "halt",
            "poweroff",
            "init",
            "telinit",
        ]
        .into_iter()
        .collect();

        Self {
            allow,
            ask,
            deny,
            guard: PathGuard::process_default(),
            mail: false,
        }
    }
}

/// Programs that change the files named in their arguments.
const WRITERS: [&str; 16] = [
    "tee",
    "mv",
    "rm",
    "rmdir",
    "unlink",
    "shred",
    "truncate",
    "touch",
    "chmod",
    "chown",
    "chgrp",
    "mkdir",
    "sed",
    "perl",
    "ssh-keygen",
    "chattr",
];

/// Programs that put what they are given into the folder that is their
/// last argument (or their `-t` folder), under the name it had.
const INTO_FOLDERS: [&str; 6] = ["cp", "mv", "install", "ln", "rsync", "scp"];

/// Programs whose last argument (or `-t` folder, or `of=`) is where they
/// write.
const COPIERS: [&str; 6] = ["cp", "install", "ln", "rsync", "scp", "dd"];

impl Policy {
    /// The same policy, guarding these credential locations.
    pub fn with_guard(mut self, guard: PathGuard) -> Self {
        self.guard = guard;
        self
    }

    /// This policy, where what a command does with mail is a danger: read
    /// for that alone, beside the answer of the policy without it.
    fn looking_for_mail(mut self) -> Self {
        self.mail = true;
        self
    }

    /// The credential file, the secret store or the folder of either that
    /// `program args` deletes or empties, if any: refused like a write of
    /// it, by `~/…` as by its whole path. Who deletes a key file or a
    /// sign-in takes away what cannot be made again from the command.
    ///
    /// A file is one by its name, also where a glob may match it; a
    /// folder that holds some only where it is named itself and deleted
    /// with all that is in it (`rm -rf ~/.config`). A path that is
    /// written without its folder (`.npmrc`) is the project's own.
    fn guarded_delete(&self, base: &str, args: &[String]) -> Option<String> {
        let closed = without_closing(args);
        let args = closed.as_deref().unwrap_or(args);
        let plain = |arg: &&String| !arg.starts_with('-');
        let short = |c: char| {
            args.iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
        };
        let (targets, recursive): (Vec<&String>, bool) = match base {
            "rm" => (
                args.iter().filter(plain).collect(),
                short('r') || short('R') || args.iter().any(|a| a == "--recursive"),
            ),
            "rmdir" | "unlink" | "shred" | "truncate" => {
                (args.iter().filter(plain).collect(), false)
            }
            // The folders it starts from, in front of what it looks for.
            "find" if dangerous(base, args) == Some("find deletes files") => (
                args.iter()
                    .take_while(|arg| plain(arg) && !matches!(arg.as_str(), "(" | "!" | "\\("))
                    .collect(),
                true,
            ),
            _ => return None,
        };
        let narrowed = base == "find"
            && args.iter().any(|arg| {
                matches!(
                    arg.as_str(),
                    "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-regex" | "-iregex"
                )
            });
        for target in targets {
            let shown = target.trim();
            if let Some(kind) = self.guard.word_credential_folder(target) {
                return Some(format!("{base} deletes {shown}, {kind}"));
            }
            match self.guard.word_store(target) {
                Some(paths::StoreHit::File(kind)) => {
                    return Some(format!("{base} deletes {shown}, {kind}"));
                }
                Some(paths::StoreHit::Folder(kind))
                    if recursive
                        && !paths::has_glob(target)
                        && !self.guard.word_home_or_above(target) =>
                {
                    return Some(match kind {
                        Some(kind) => {
                            format!("{base} deletes {shown}, a folder of credential files ({kind})")
                        }
                        None => {
                            format!("{base} deletes {shown}, a folder that holds credential files")
                        }
                    });
                }
                _ => {}
            }
            // All there is in a home folder: `find ~ -delete` is `rm -rf
            // ~`. With a name to look for, a person answers as before.
            if base == "find" && !narrowed && self.names_a_home(target) {
                let whole = deleted_whole(target);
                let kind = match whole.as_deref() {
                    _ if home_itself(target) => "a home directory",
                    Some("/") => "the filesystem root",
                    Some(folder) if self.guard.word_is_home(folder) => "a home directory",
                    _ => "a folder that holds home directories",
                };
                return Some(format!("{base} deletes all there is in {shown}, {kind}"));
            }
        }
        None
    }

    /// Whether a word names a home folder or all there is in one, by `~`
    /// or by its path (see [`home_itself`], [`deleted_whole`]).
    fn names_a_home(&self, target: &str) -> bool {
        home_itself(target)
            || deleted_whole(target).is_some_and(|folder| self.guard.word_home_or_above(&folder))
    }

    /// Why `rm` with these arguments is refused outright, if it is: the
    /// filesystem root, a system folder or a home folder is among what
    /// it deletes, itself or all there is in it.
    fn catastrophic_rm(&self, args: &[String]) -> Option<String> {
        let flags: String = args
            .iter()
            .filter(|a| a.starts_with('-'))
            .cloned()
            .collect();
        let targets: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
        let recursive =
            flags.contains('r') || flags.contains('R') || args.iter().any(|a| a == "--recursive");
        for t in &targets {
            if t.trim_end_matches('/').is_empty() {
                return Some("recursive delete of the filesystem root".into());
            }
            if home_itself(t) {
                return Some("recursive delete of a home directory".into());
            }
            // By its path: `.`, `..` and `//` read as the shell reads
            // them, and the folder taken for all there is in it.
            let Some(folder) = deleted_whole(t) else {
                continue;
            };
            if folder == "/" {
                return Some("recursive delete of the filesystem root".into());
            }
            if matches!(folder.as_str(), "/usr" | "/etc" | "/var" | "/boot" | "/bin") {
                return Some(format!("recursive delete of system path {folder}"));
            }
            if self.guard.word_home_or_above(&folder) {
                return Some("recursive delete of a home directory".into());
            }
        }
        if recursive && targets.is_empty() {
            return Some("recursive delete with no explicit target".into());
        }
        None
    }

    /// The credential location `program args` writes, if any.
    fn credential_write(&self, base: &str, args: &[String]) -> Option<String> {
        // The parenthesis that closes a shell around the command is no
        // part of its last word (`(cp x ~/.ssh/config)`).
        let closed = without_closing(args);
        let args = closed.as_deref().unwrap_or(args);
        // Also where the last name is a glob that may match one (`tee
        // ~/.netr?`), for a program that writes through the word. What
        // a delete or a move takes away is judged as it was (see
        // `guarded_delete` and `catastrophic_rm`).
        let through = COPIERS.contains(&base)
            || matches!(
                base,
                "tee" | "touch" | "chmod" | "chown" | "chgrp" | "sed" | "perl"
            );
        let named = |word: &str| {
            self.guard.word_credential(word).or_else(|| {
                through
                    .then(|| self.guard.word_credential_matched(word))
                    .flatten()
            })
        };
        let short = |c: char| {
            args.iter()
                .any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
        };
        // Only some modes of these write: in-place edits, generating a key.
        let writes = match base {
            "sed" | "perl" => short('i') || args.iter().any(|a| a.starts_with("--in-place")),
            "ssh-keygen" => !(short('l') || short('y') || short('F') || short('L')),
            _ => true,
        };
        if WRITERS.contains(&base) && writes {
            for arg in args {
                let value = arg
                    .split_once('=')
                    .filter(|(k, _)| k.starts_with("--"))
                    .map_or(arg.as_str(), |(_, v)| v);
                if value.starts_with('-') {
                    continue;
                }
                if let Some(kind) = named(value) {
                    return Some(format!("{base} writes {value}, {kind}"));
                }
            }
        }
        if COPIERS.contains(&base) {
            for (i, arg) in args.iter().enumerate() {
                let target = if let Some(of) = arg.strip_prefix("of=") {
                    Some(of)
                } else if let Some(t) = arg.strip_prefix("--target-directory=") {
                    Some(t)
                } else if arg == "-t" || arg == "--target-directory" {
                    args.get(i + 1).map(String::as_str)
                } else {
                    None
                };
                if let Some(target) = target
                    && let Some(kind) = named(target)
                {
                    return Some(format!("{base} writes {target}, {kind}"));
                }
            }
            if base != "dd"
                && let Some(last) = args.iter().rev().find(|a| !a.starts_with('-'))
                && let Some(kind) = named(last)
            {
                return Some(format!("{base} writes {last}, {kind}"));
            }
        }
        // A copy, a move or a link into a folder makes a file there under
        // the name it had (`cp settings.json ~/.claude/`, `mv .netrc ~`,
        // `install -t ~/.aws credentials`): judged as writing that file.
        // Every other word that is no option counts as something that is
        // put there; the contents of a folder `rsync` is given with `/`
        // at its end have names that are not in the command.
        if INTO_FOLDERS.contains(&base) {
            let operands: Vec<&str> = args
                .iter()
                .map(String::as_str)
                .filter(|arg| !arg.starts_with('-'))
                .collect();
            let named_folder = args.iter().enumerate().find_map(|(i, arg)| {
                match arg.strip_prefix("--target-directory=") {
                    Some(folder) => Some(folder),
                    None if arg == "-t" || arg == "--target-directory" => {
                        args.get(i + 1).map(String::as_str)
                    }
                    None => None,
                }
            });
            let folder = named_folder.or_else(|| operands.last().copied());
            if let Some(folder) = folder {
                let into = folder.trim_end_matches('/');
                for source in &operands {
                    if *source == folder || (base == "rsync" && source.ends_with('/')) {
                        continue;
                    }
                    // `host:dir/name` and `dir/name` leave `name`.
                    let name = source
                        .trim_end_matches('/')
                        .rsplit(['/', ':'])
                        .next()
                        .unwrap_or_default();
                    if name.is_empty() || name == "." || name == ".." {
                        continue;
                    }
                    let made = format!("{into}/{name}");
                    if let Some(kind) = named(&made) {
                        return Some(format!("{base} writes {made}, {kind}"));
                    }
                }
                // Whatever it is called, it goes into a folder that is
                // kept for credentials, or takes that folder's place
                // (`cp -r dir ~/.kube`, `ln -sfn /tmp/c ~/.kube`). A
                // folder that holds ordinary files too (`~/.claude`)
                // takes a file under a name that is shown, judged above;
                // not a move, a copy of a whole folder, or a name the
                // command does not show.
                if let Some(kind) = self.credential_folder(folder)
                    && (!self.guard.word_mixed_credential_folder(into)
                        || names_unseen(base, args, &operands, folder))
                {
                    return Some(format!("{base} writes into {folder}, a folder of {kind}"));
                }
            }
        }
        // The file an option of its own names, and the folder it puts
        // files into (`curl -o`, `wget -O`, `wget -P`, `sort -o`,
        // `sponge`, `git clone`).
        if outputs::fetches(base)
            && let Some(why) = self.output_write(base, args, None)
        {
            return Some(why);
        }
        // An archive unpacked into such a folder: the names in it are
        // not in the command (`tar -C ~/.kube -xf x.tar`, `unzip -d`).
        // Each `-C` of a `tar` (it goes into one after the other, and a
        // later one written from the root or the home folder is where it
        // unpacks: `tar xzf a.tgz -C build -C ~/.ssh`).
        let unpacked: Vec<&str> = match base {
            "tar" | "gtar" | "bsdtar" => {
                // `-x`, `-xzf`, `--extract`, and `xzf` as the first word.
                let extracts = args.iter().any(|arg| {
                    matches!(arg.as_str(), "--extract" | "--get")
                        || (arg.starts_with('-') && !arg.starts_with("--") && arg.contains('x'))
                }) || args
                    .first()
                    .is_some_and(|mode| !mode.starts_with('-') && mode.contains('x'));
                let folders = args.iter().enumerate().filter_map(|(i, arg)| {
                    match arg.strip_prefix("--directory=") {
                        Some(folder) => Some(folder),
                        None if arg == "--directory" => args.get(i + 1).map(String::as_str),
                        None => short_value(args, i, 'C'),
                    }
                });
                match extracts {
                    true => folders.collect(),
                    false => Vec::new(),
                }
            }
            "unzip" => (0..args.len())
                .find_map(|i| short_value(args, i, 'd'))
                .into_iter()
                .collect(),
            _ => Vec::new(),
        };
        for folder in unpacked {
            crate::work(reads::PATH_STEPS);
            let kind = named(folder).or_else(|| self.credential_folder(folder));
            if let Some(kind) = kind {
                return Some(format!("{base} unpacks into {folder}, {kind}"));
            }
        }
        None
    }

    /// The kind of credential a folder is kept for, as the guard knows
    /// it (`PathGuard::credential_folder`): `~/.ssh`, `~/.aws`, `~/.kube`,
    /// `~/.claude` in a user's home. What is put into such a folder, or
    /// in its place, may be one of the files it is kept for.
    fn credential_folder(&self, folder: &str) -> Option<&'static str> {
        // The work for the command is used up (see `work_for`): nothing
        // more is looked up, and `evaluate_from` says so. Nor where only
        // the words of the command are judged ([`as_written`]).
        if out_of_work() || as_written() {
            return None;
        }
        work(FOLDER_STEPS);
        let folder = folder.trim().trim_end_matches('/');
        let folder = folder.strip_suffix("/.").unwrap_or(folder);
        // A folder the shell works out is none this knows; one under a
        // home variable is written out (`$HOME/.kube`).
        if folder.is_empty()
            || folder.contains(['*', '?', '[', '`'])
            || (folder.contains('$') && !under_home_variable(folder))
        {
            return None;
        }
        self.guard
            .word_credential_folder(folder)
            .or_else(|| self.guard.word_credential(folder))
    }

    /// The credential location `base args` writes through an option of
    /// its own, for the programs [`outputs::outputs`] knows: the file it
    /// names (`curl -o ~/.ssh/authorized_keys`, `wget -O`, `sort -o`,
    /// `sponge`), a file it puts into a folder under a name the command
    /// shows (`wget -P ~ https://…/.netrc`), and a folder kept for
    /// credentials it puts files into, judged like a copy there (see
    /// [`credential_write`](Self::credential_write)): refused whatever
    /// the names, or, where the folder holds ordinary files too
    /// (`~/.claude`), for names the command does not show (`git clone …
    /// ~/.claude`).
    ///
    /// `folder`: where the command stands, after `cd` (see
    /// [`written_from`](Self::written_from)). A name alone is a name
    /// there, and so is what `curl -O` and `wget` save under the last
    /// name of a URL.
    fn output_write(&self, base: &str, args: &[String], folder: Option<&str>) -> Option<String> {
        let closed = without_closing(args);
        let args = closed.as_deref().unwrap_or(args);
        let written = outputs::outputs(base, args)?;
        let named = |word: &str| {
            self.guard
                .word_credential(word)
                .or_else(|| self.guard.word_credential_matched(word))
        };
        let here = |word: &str| match folder {
            Some(folder) if !word.starts_with(['/', '~', '$']) => format!(
                "{}/{}",
                folder.trim_end_matches('/'),
                word.trim_start_matches("./")
            ),
            _ => word.to_string(),
        };
        for file in &written.files {
            let made = here(file);
            if let Some(kind) = named(&made) {
                return Some(format!("{base} writes {made}, {kind}"));
            }
            // A name the command does not show, in a folder that is
            // kept for credentials (`cd ~/.claude && curl -o "$name"`).
            if let Some(folder) = folder
                && !file.starts_with(['/', '~', '-'])
                && file.contains(['$', '`', '*', '?'])
                && let Some(kind) = self.credential_folder(folder)
            {
                return Some(format!(
                    "{base} writes {} in {folder}, a folder of {kind}: which file is not in \
                     the command",
                    shown(file)
                ));
            }
        }
        for into in &written.folders {
            let dir = match (&into.folder, folder) {
                (Some(dir), _) => here(dir),
                (None, Some(folder)) => folder.to_string(),
                // Where the command stands, which is not known here: a
                // name it shows is read like any word with no folder
                // (`curl -O https://…/.netrc` like `tee .netrc`).
                (None, None) => {
                    if let Some((name, kind)) = into
                        .names
                        .iter()
                        .find_map(|name| Some((name, named(name)?)))
                    {
                        return Some(format!("{base} writes {name}, {kind}"));
                    }
                    continue;
                }
            };
            let kept = match dir.trim_end_matches('/') {
                "" => "/",
                kept => kept,
            };
            for name in &into.names {
                let made = format!("{}/{name}", kept.trim_end_matches('/'));
                if let Some(kind) = named(&made) {
                    return Some(format!("{base} writes {made}, {kind}"));
                }
            }
            if let Some(kind) = named(kept).or_else(|| self.credential_folder(kept))
                && (into.unseen
                    || into.names.is_empty()
                    || !self.guard.word_mixed_credential_folder(kept))
            {
                return Some(format!("{base} writes into {dir}, a folder of {kind}"));
            }
        }
        None
    }

    /// Why a recursive delete that follows `cd folder` on its line is
    /// refused: what it names is all there is in the folder the line has
    /// moved to, and `rm` or `find` is refused for that folder when it is
    /// named (`cd ~ && rm -rf *` is `rm -rf ~/*`, `cd / && rm -rf .` is
    /// `rm -rf /`, `cd ~ && find . -delete` is `find ~ -delete`). The
    /// names are read from that folder and judged by the rules for a path
    /// that is written out ([`catastrophic_rm`](Self::catastrophic_rm),
    /// [`guarded_delete`](Self::guarded_delete)): a folder or a file
    /// named there is judged as it was (`cd ~ && rm -rf projects/old` is
    /// `rm -rf ~/projects/old`), and so is a delete in any other folder
    /// (`cd /tmp/x && rm -rf *`).
    fn deleted_from(&self, folder: &str, program: &str, args: &[String]) -> Option<String> {
        // Also as the first command of a function (`f() { rm -rf *`).
        let body = behind_headers(program, args);
        let (base, rest) = match &body {
            Some(body) => {
                let (first, rest) = body.split_first()?;
                wrapped_command(first, rest)?
            }
            None => wrapped_command(program, args)?,
        };
        let from = folder.trim_end_matches('/');
        let here = |word: &String| -> String {
            // `$PWD/*`, `"$(pwd)"/*`: where the line stands.
            let stands = ["${PWD}", "$PWD", "$(pwd)", "`pwd`"]
                .iter()
                .find_map(|pwd| word.strip_prefix(pwd))
                .filter(|rest| rest.is_empty() || rest.starts_with('/'));
            // `.` is the folder itself, `./x` a name in it.
            let mut name = word.as_str();
            while let Some(rest) = name.strip_prefix("./") {
                name = rest.trim_start_matches('/');
            }
            match stands {
                Some("") if from.is_empty() => "/".to_string(),
                Some(rest) => format!("{from}{rest}"),
                None if word.starts_with(['/', '~', '$', '`', '-']) => word.clone(),
                None if (name.is_empty() || name == ".") && from.is_empty() => "/".to_string(),
                None if name.is_empty() || name == "." => from.to_string(),
                None => format!("{from}/{name}"),
            }
        };
        let after = |why: String| format!("{why}: the command runs after cd {folder}");
        match base.as_str() {
            "rm" if dangerous("rm", &rest) == Some("recursive delete") => {
                let moved: Vec<String> = rest.iter().map(here).collect();
                if moved == rest {
                    return None;
                }
                self.catastrophic_rm(&moved).map(after)
            }
            "find" if dangerous("find", &rest) == Some("find deletes files") => {
                // The folders it starts from stand behind `-H`, `-L`,
                // `-P`, `-O<n>` and `-D <what>`; with none, it starts
                // from where it runs.
                let mut at = 0usize;
                while let Some(option) = rest.get(at) {
                    at += match option.as_str() {
                        "-H" | "-L" | "-P" => 1,
                        "-D" => 2,
                        option if option.starts_with("-O") => 1,
                        _ => break,
                    };
                }
                let at = at.min(rest.len());
                let starts = rest[at..]
                    .iter()
                    .take_while(|word| {
                        !word.starts_with('-') && !matches!(word.as_str(), "(" | "!" | "\\(")
                    })
                    .count();
                let named = &rest[at..at + starts];
                let mut moved: Vec<String> = named.iter().map(here).collect();
                if moved.is_empty() {
                    moved.push(folder.to_string());
                } else if moved == named {
                    return None;
                }
                moved.extend(rest[at + starts..].iter().cloned());
                self.guarded_delete("find", &moved).map(after)
            }
            _ => None,
        }
    }

    /// [`deleted_from`](Self::deleted_from) for a command that calls a
    /// function of the line: the body of a function runs where it is
    /// called, not where it is written, so what it deletes is judged
    /// here (`clean() { rm -rf *; }; cd ~; clean`), and nowhere else
    /// (`cd ~; clean() { rm -rf *; }; cd /tmp/x; clean`). Only a function
    /// the line defined before the call, and only what its own commands
    /// delete, not what the functions it calls do.
    ///
    /// `called`: the calls judged so far. The same function in the same
    /// folder is judged once, and a line with more calls than a person
    /// writes is not followed further: its deletes are judged as they are
    /// written, as they were before.
    fn deleted_by_call(
        &self,
        line: &Line<'_>,
        folder: &str,
        program: &str,
        args: &[String],
        called: &mut Vec<(String, String)>,
    ) -> Option<String> {
        /// How many calls of a line are followed.
        const CALLS: usize = 16;
        let functions = line.functions;
        if functions.defined.is_empty() || functions.headers.binary_search(&line.at).is_ok() {
            return None;
        }
        let (name, ..) = command_of(program, args)?;
        let bodies = functions.defined.get(name)?;
        if called.len() >= CALLS || called.iter().any(|(n, f)| n == name && f == folder) {
            return None;
        }
        called.push((name.to_string(), folder.to_string()));
        let segments = &line.read.parsed.segments;
        bodies
            .iter()
            .filter(|body| body.start < line.at)
            .flat_map(|body| {
                &segments[body.start.min(segments.len())..body.end.min(segments.len())]
            })
            .find_map(|segment| match segment {
                Segment::Program { program, args } => self.deleted_from(folder, program, args),
                Segment::Redirect { .. } => None,
            })
            .map(|why| format!("{why}, where the line calls {name}"))
    }

    /// Why a command that follows `cd folder` on its line writes a
    /// credential location: a name it writes is one once it is read from
    /// that folder (`cd ~/.kube && echo … > config`, `cp /tmp/c config`),
    /// or it unpacks an archive there (`tar -xf`, `unzip`).
    fn written_from(&self, folder: &str, program: &str, args: &[String]) -> Option<String> {
        let here = |word: &str| match word {
            "." | "./" => folder.to_string(),
            word if word.starts_with(['/', '~', '$', '-']) || word.contains("://") => {
                word.to_string()
            }
            word => format!(
                "{}/{}",
                folder.trim_end_matches('/'),
                word.trim_start_matches("./")
            ),
        };
        let words: Vec<&str> = std::iter::once(program)
            .chain(args.iter().map(String::as_str))
            .collect();
        // The file an option of its own names, and what `curl -O`, `wget`
        // and `git clone` put where the command stands. Each word that
        // names such a program is tried: the name of another may stand
        // among the words of the one that runs (`sudo -u git curl -O …`,
        // `curl -o config https://…/install`).
        if let Some(why) = fetchers_among(&words).find_map(|(at, base)| {
            self.output_write(base, &args[at.min(args.len())..], Some(folder))
        }) {
            return Some(why);
        }
        let (at, base) = writer_among(&words)?;
        let base = base.to_string();
        let mut moved: Vec<String> = words[at + 1..]
            .iter()
            .map(|word| match word.split_once('=') {
                Some((key, value)) if key == "of" || key == "--target-directory" => {
                    format!("{key}={}", here(value))
                }
                _ => here(word),
            })
            .collect();
        // With no folder named, an archive is unpacked where the
        // command stands.
        let named_folder = |letter: char, long: &str| {
            (0..moved.len())
                .any(|i| short_value(&moved, i, letter).is_some() || moved[i].starts_with(long))
        };
        match base.as_str() {
            "tar" | "gtar" | "bsdtar" if !named_folder('C', "--directory") => {
                moved.extend(["-C".to_string(), folder.to_string()]);
            }
            "unzip" if !named_folder('d', "--never") => {
                moved.extend(["-d".to_string(), folder.to_string()]);
            }
            _ => {}
        }
        if let Some(why) = self
            .credential_write(&base, &moved)
            .or_else(|| self.guarded_delete(&base, &moved))
        {
            return Some(why);
        }
        // A name the command does not show, written in a folder that is
        // kept for credentials (`cd ~/.claude && tee "$name"`).
        let kind = self.credential_folder(folder)?;
        let computed = |word: &&&str| {
            !word.starts_with(['/', '~', '-']) && word.contains(['$', '`', '*', '?'])
        };
        let operands = || words[at + 1..].iter().filter(|word| !word.starts_with('-'));
        let unseen = match base.as_str() {
            "tee" | "touch" | "truncate" => operands().find(computed),
            "cp" | "mv" | "install" | "ln" | "rsync" | "scp" => {
                operands().next_back().filter(computed)
            }
            _ => None,
        }?;
        Some(format!(
            "{base} writes {} in {folder}, a folder of {kind}: which file is not in the command",
            shown(unseen)
        ))
    }

    pub fn evaluate(&self, command: &str) -> Verdict {
        self.evaluate_from(command, None)
    }

    /// [`evaluate`](Self::evaluate) for a command that starts in `workdir`
    /// (relative to the workspace, or absolute) instead of the workspace.
    ///
    /// A command that reads a secret store (another agent's key file, an
    /// SSH private key, a `.env` file outside the workspace; see `reads`)
    /// is dangerous: a human answers every time. Oscar's own keys are out
    /// of reach for tools, like the rest of its home: refused.
    ///
    /// A command longer than [`MAX_COMMAND_BYTES`] is not read at all: it
    /// is dangerous as it stands, and a person decides.
    pub fn evaluate_from(&self, command: &str, workdir: Option<&str>) -> Verdict {
        if command.len() > MAX_COMMAND_BYTES {
            if let Some(word) = reads::oscars_own_spelled(&self.guard, command) {
                return Verdict::new(Tier::Deny, not_read_and_oscars_own(&word));
            }
            return Verdict::new(
                Tier::Confirm,
                format!(
                    "the command is {} bytes long, more than the {MAX_COMMAND_BYTES} this \
                     policy reads: too long to judge, so a person decides",
                    command.len()
                ),
            );
        }
        budget(Some(command.len()));
        WHOLE.with(|whole| *whole.borrow_mut() = command.to_string());
        let mut verdict = self.judge(command, workdir, Reading::FULL);
        // Judging took more work than a command may (see `work_for`):
        // what was found is not all there is to find, so a person
        // decides. A refusal found on the way stands, and so does one
        // the words of the command spell out as they stand.
        if out_of_work() && verdict.tier != Tier::Deny {
            verdict = match reads::oscars_own_named(&self.guard, command, workdir) {
                // Never Oscar's own keys, read to the end or not.
                Some(read) => Verdict::new(
                    Tier::Deny,
                    format!(
                        "{}: Oscar's own data is out of reach for tools, in every approval mode",
                        read.reason
                    ),
                ),
                None => self
                    .refused_as_written(command)
                    .unwrap_or_else(|| Verdict::new(Tier::Confirm, TOO_MUCH)),
            };
        }
        // Not read to its end, for whichever reason (more work than a
        // command may take, nested too deep, more folders or variables
        // than are followed): a word that may name Oscar's own keys,
        // however it is written, is refused all the same.
        let unread = out_of_work()
            || [
                TOO_DEEP,
                TOO_MUCH,
                reads::TOO_MANY_FOLDERS,
                reads::TOO_MANY_VARIABLES,
            ]
            .iter()
            .any(|why| verdict.reason.contains(why));
        if unread
            && verdict.tier != Tier::Deny
            && let Some(word) = reads::oscars_own_spelled(&self.guard, command)
        {
            verdict = Verdict::new(Tier::Deny, not_read_and_oscars_own(&word));
        }
        WHOLE.with(|whole| whole.borrow_mut().clear());
        budget(None);
        // What the command writes or deletes it writes or deletes in the
        // folder it starts in: judged once more as the line it amounts
        // to, `cd workdir && command`, and refused where that is (`tee
        // config` started in `~/.kube`, `rm -rf *` started in `~`).
        let started = workdir
            .map(str::trim)
            .filter(|dir| !dir.is_empty() && *dir != ".");
        if verdict.tier < Tier::Deny
            && let Some(dir) = started
        {
            let line = format!("cd {} && {command}", shell_word(dir));
            if line.len() <= MAX_COMMAND_BYTES {
                budget(Some(line.len()));
                WHOLE.with(|whole| *whole.borrow_mut() = line.clone());
                let there = self.judge(&line, None, Reading::FULL);
                WHOLE.with(|whole| whole.borrow_mut().clear());
                budget(None);
                if there.tier == Tier::Deny {
                    return there;
                }
            }
        }
        verdict
    }

    /// The refusal the words of `command` spell out as they stand, for a
    /// command that took more work to judge than a command may (see
    /// `work_for`): `rm -rf /` and a write into `~/.ssh` are refused in
    /// front of a megabyte of substitutions that never close as they are
    /// alone. The command is read once more for its words only (what it
    /// substitutes is not followed, which is what took the work: one
    /// pass, with the steps one pass takes), and each of its commands is
    /// then judged as it is written, from the first on, with an eighth
    /// of the work a command may take: a refusal found that way stands,
    /// and nothing else that is found does. Where the line stands is not
    /// followed for this (see [`as_written`]): the folders of a thousand
    /// `cd`s would take the work before the first command is judged.
    fn refused_as_written(&self, command: &str) -> Option<Verdict> {
        budget(Some(command.len()));
        let one_pass = 100_000 + (TURN_STEPS as u64 + 1) * command.len() as u64;
        WORK_LIMIT.with(|limit| limit.set(one_pass));
        AS_WRITTEN.with(|only| only.set(true));
        let read = read_text(command, Shell::Bash, Way::Exact, false, 0, true);
        WORK.with(|work| work.set(0));
        WORK_LIMIT.with(|limit| limit.set(work_for(command.len()) / 8));
        let verdict = Reading::FULL
            .deeper()
            .map(|how| self.evaluate_read(command, &read, how));
        AS_WRITTEN.with(|only| only.set(false));
        verdict.filter(|verdict| verdict.tier == Tier::Deny)
    }

    /// [`evaluate_from`](Self::evaluate_from), read as `how` says (see
    /// [`Reading`]).
    ///
    /// A line with commands nested deeper than [`MAX_DEPTH`], or in so
    /// many ways that reading them takes more than the command's budget
    /// (see `LIMIT`), is not read to its end: it is dangerous as it
    /// stands, and a human answers every time.
    ///
    /// The same text inside a command is judged once (see `JUDGED`),
    /// however many ways the line around it is read.
    fn judge(&self, command: &str, workdir: Option<&str>, how: Reading) -> Verdict {
        // Only for the command being evaluated, and only text that is
        // judged where the command runs.
        let counted = LIMIT.with(std::cell::Cell::get) != u64::MAX;
        let key = (counted && workdir.is_none()).then(|| (command.to_string(), how));
        if let Some(key) = &key
            && let Some(known) = JUDGED.with(|judged| judged.borrow().get(key).cloned())
        {
            return known;
        }
        let verdict = self.judge_text(command, workdir, how);
        if let Some(key) = key {
            JUDGED.with(|judged| judged.borrow_mut().insert(key, verdict.clone()));
        }
        verdict
    }

    /// Why `command` reads a secret store (see `reads::store_read`). The
    /// same text is looked through once for the command being evaluated,
    /// however it is read otherwise (see `STORE_READS`).
    fn store_read(
        &self,
        command: &str,
        workdir: Option<&str>,
        captured: bool,
    ) -> Option<reads::StoreRead> {
        let counted = LIMIT.with(std::cell::Cell::get) != u64::MAX;
        if !counted || workdir.is_some() {
            return reads::store_read(&self.guard, command, workdir, captured);
        }
        let key = (command.to_string(), captured);
        if let Some(known) = STORE_READS.with(|known| known.borrow().get(&key).cloned()) {
            return known;
        }
        let read = reads::store_read(&self.guard, command, None, captured);
        STORE_READS.with(|known| known.borrow_mut().insert(key, read.clone()));
        read
    }

    /// [`judge`](Self::judge), for a text not judged before.
    fn judge_text(&self, command: &str, workdir: Option<&str>, how: Reading) -> Verdict {
        // The work for the command is used up (see `work_for`): no text
        // in it is judged any more. (Never the command itself, which is
        // the first to be judged: what it reads is still looked for
        // below.)
        if out_of_work() {
            return Verdict::new(Tier::Confirm, TOO_MUCH);
        }
        work(TEXT_STEPS);
        spend(command.len());
        let Some(how) = how.deeper().filter(|_| !overspent()) else {
            return Verdict::new(Tier::Confirm, TOO_DEEP);
        };
        // Text of its own: whoever scans the words around it reads it as
        // one word, not as these.
        let how = Reading {
            covered: false,
            ..how
        };
        let verdict = self.evaluate_command(command, how);
        if verdict.tier == Tier::Deny {
            return verdict;
        }
        let Some(read) = self.store_read(command, workdir, how.captured) else {
            return verdict;
        };
        if read.oscars_own {
            return Verdict::new(
                Tier::Deny,
                format!(
                    "{}: Oscar's own data is out of reach for tools, in every approval mode",
                    read.reason
                ),
            );
        }
        let read = read.reason;
        // The same read seen again inside a substitution or `sh -c` is not
        // repeated; other dangers are.
        let mut reasons = vec![read.clone()];
        if verdict.tier == Tier::Confirm {
            reasons.extend(
                verdict
                    .reason
                    .split("; ")
                    .filter(|r| !r.contains(&read))
                    .map(str::to_string),
            );
        }
        let told = (verdict.tier == Tier::Confirm && verdict.told.is_some()).then(|| {
            let mut told = vec![read.clone()];
            told.extend(
                verdict
                    .told()
                    .split("; ")
                    .filter(|r| !r.contains(&read))
                    .map(str::to_string),
            );
            told.join("; ")
        });
        Verdict {
            reason: reasons.join("; "),
            told,
            ..Verdict::new(Tier::Confirm, read).with_kinds_of(&verdict)
        }
    }

    fn evaluate_command(&self, command: &str, how: Reading) -> Verdict {
        // What a human reads must be what runs.
        if let Some(what) = content::invisible(command) {
            return Verdict::new(
                Tier::Deny,
                format!(
                    "the command contains an invisible or direction-changing character {what}; \
                     what you would approve is not what would run"
                ),
            );
        }
        if fork_bomb(command) {
            return Verdict::new(
                Tier::Deny,
                "a fork bomb: a function that starts itself twice in the background, \
                 over and over, until the machine stops answering",
            );
        }
        let (verdict, sh_differs) = self.evaluate_as(command, Shell::Bash, how);
        // `sh` has no `$'…'` and ends that quote elsewhere: what it would
        // run counts as well, and the stricter reading decides.
        if sh_differs && verdict.tier < Tier::Deny {
            return stricter(verdict, self.evaluate_as(command, Shell::Sh, how).0);
        }
        verdict
    }

    /// The verdict for `command` as `shell` reads it, and whether the
    /// other shell reads it otherwise.
    ///
    /// The line is judged as the shell reads it ([`Way::Exact`]), and the
    /// strictest of up to three readings decides, so that a place where
    /// this reading is wrong hides no command:
    ///
    /// - `<<` is a shift inside arithmetic and a here-document elsewhere,
    ///   and the two are not read alike: the lines after a here-document
    ///   are its text, where a quote is a character. A line with a shift
    ///   and lines after it is also judged with every `<<` a
    ///   here-document ([`Way::HereDocuments`]): `sh` has no `(( … ))`
    ///   and no `$[ … ]`, and text may only look like arithmetic.
    /// - Where quotes, comments or `<<` are read otherwise than this
    ///   policy read them before, the line is also judged as it was then
    ///   ([`Way::AsBefore`]): nothing that was dangerous or refused is
    ///   less than that now. A `<<` is read otherwise only where it may
    ///   be a shift: with `((` or `$[` in front of it on its line.
    ///
    /// What stands in the lines of a here-document that are only text
    /// (`cat > file <<'EOF'`, see `Heredoc::text`) asks for no other
    /// reading: a quote, a backtick or `((` in a file that is written is a
    /// character of that file.
    fn evaluate_as(&self, command: &str, shell: Shell, how: Reading) -> (Verdict, bool) {
        // What a substitution prints is used by the command around it:
        // no here-document in it is only text.
        let texts = !how.captured;
        let exact = read(command, shell, Way::Exact, texts);
        let mut sh_differs = exact.sh_differs;
        let mut verdict = self.evaluate_read(command, &exact, how);
        let mut also = |way: Way, verdict: Verdict| {
            if verdict.tier == Tier::Deny {
                return verdict;
            }
            let other = read(command, shell, way, texts);
            sh_differs |= other.sh_differs;
            stricter(verdict, self.evaluate_read(command, &other, how))
        };
        if exact.shift {
            verdict = also(Way::HereDocuments, verdict);
        }
        if exact.renewed || exact.doubt {
            verdict = also(Way::AsBefore, verdict);
        }
        (verdict, sh_differs)
    }

    /// The verdict for `command`, read as `read` has it.
    fn evaluate_read(&self, command: &str, read: &Read, how: Reading) -> Verdict {
        let parsed = &read.parsed;
        // No words at all: asked about, unless what it substitutes is
        // worse than that.
        if parsed.segments.is_empty() && read.bodies.is_empty() && !read.too_deep {
            return Verdict::new(Tier::Ask, "could not parse the command");
        }

        let mut worst = Tier::Allow;
        let mut reasons: Vec<String> = Vec::new();
        // The kind of each danger among them (see `kind_of`).
        let mut kinds: Vec<String> = Vec::new();
        // Which of the reasons are dangers, and what each of them tells
        // where that is shorter than the reason (see `Verdict::told`).
        let mut dangers: Vec<usize> = Vec::new();
        let mut tells: std::collections::HashMap<usize, String> = Default::default();
        // Whether every danger found is one a human may allow for a
        // session (see `SESSION_DANGERS`).
        let mut session = true;

        // Substitutions nested deeper than the reader follows them: what
        // such a line runs is not known.
        if read.too_deep {
            session = false;
            worst = Tier::Confirm;
            reasons.push(TOO_DEEP.to_string());
            kinds.push(kind_of(&reasons[reasons.len() - 1]));
            dangers.push(reasons.len() - 1);
        }

        // The marker that makes the oscar binary refuse security changes
        // in a tool shell: changing or removing it is for a human.
        if command.contains(oscar_self::TOOL_SHELL_VAR) {
            session = false;
            worst = Tier::Confirm;
            reasons.push(format!(
                "the command touches {}, the marker that keeps Oscar's own settings out of \
                 the agent's reach",
                oscar_self::TOOL_SHELL_VAR
            ));
            kinds.push(kind_of(&reasons[reasons.len() - 1]));
            dangers.push(reasons.len() - 1);
        }

        // What runs inside `$( )`, backticks and `<( )` is judged too: a
        // refusal or a dangerous command there counts for the whole line.
        // The reader found them, quotes read as the shell reads them; in
        // the lines of a here-document a quote is a character, and the
        // shell runs a substitution after an apostrophe there too.
        // Its output goes to whatever uses it (`sh -c "$(cat <<EOF …)"`).
        let captured = Reading {
            captured: true,
            ..how
        };
        for body in &read.bodies {
            if body.trim().is_empty() || body.len() >= command.len() {
                continue;
            }
            // More was read for the command than may be: what is left is
            // not read, each of them would be told so, and the line is
            // dangerous as it stands.
            if overspent() || out_of_work() {
                session = false;
                worst = worst.max(Tier::Confirm);
                reasons.push(format!("inside a substitution: {TOO_DEEP}"));
                kinds.push(kind_of(&reasons[reasons.len() - 1]));
                dangers.push(reasons.len() - 1);
                break;
            }
            let inner = self.judge(body, None, captured);
            if inner.tier >= Tier::Confirm {
                session = false;
                worst = worst.max(inner.tier);
                reasons.push(format!("inside a substitution: {}", inner.reason));
                kinds.extend(inner.kinds.iter().cloned());
                dangers.push(reasons.len() - 1);
                if inner.told.is_some() {
                    tells.insert(
                        reasons.len() - 1,
                        format!("inside a substitution: {}", inner.told()),
                    );
                }
            }
        }
        if worst == Tier::Deny {
            return Verdict::new(Tier::Deny, reasons.join("; "));
        }

        // Command substitution, process substitution and eval are execution
        // sites in their own right. They start at Ask; parsing may still find a
        // Deny inside.
        for (needle, reason) in [
            ("$(", "command substitution"),
            ("`", "backtick substitution"),
            ("<(", "process substitution"),
            (">(", "process substitution"),
            ("eval ", "eval"),
            ("$IFS", "IFS expansion"),
        ] {
            if command.contains(needle) && worst < Tier::Ask {
                worst = Tier::Ask;
                reasons.push(reason.to_string());
            }
        }
        // One the text spells across two lines (`$`, backslash, newline,
        // `(`) is one all the same.
        if !read.bodies.is_empty() && worst < Tier::Ask {
            worst = Tier::Ask;
            reasons.push("command substitution".to_string());
        }

        // A line that cannot be read for sure is never allowed silently.
        if parsed.unsure && worst < Tier::Ask {
            worst = Tier::Ask;
            reasons.push(
                "a here-document, or a quote or backslash that does not end: not read for sure"
                    .to_string(),
            );
        }

        // A here-document is input, decided outside the words of the
        // command: never for a session. One that `cat` or `tee` only
        // prints or writes to a file is text: its lines are not commands,
        // and the reader left them out (see `Heredoc::text`; not when the
        // line may make `cat` something else, or uses what it prints).
        // So is the message `git` reads from one (`git commit -F -
        // <<'EOF'`, see `Heredoc::message`), and the one `cat` prints
        // into the value of `git commit -m` or `gh … --body` (`"$(cat
        // <<'EOF' … EOF)"`, see `posts_text`): that one stands in the
        // word like the same message in plain quotes, and is no
        // substitution to judge.
        // Anything else may run them (`bash <<EOF`, `ssh host <<EOF`, `cat
        // <<EOF | sh`), so they are judged as the commands they read as.
        // The functions the line defines.
        let functions = Functions::of(command, &parsed.segments);
        // What the program a here-document feeds is, found once for each
        // program: a command may have many of them (`cmd <<A <<B …`).
        struct Fed<'a> {
            /// An interpreter among its words (`python3 <<EOF`).
            interpreter: Option<&'a str>,
            /// A database client among them (`psql <<EOF`).
            client: bool,
            /// It runs its input as commands, or as code.
            shell: bool,
            code: bool,
        }
        let mut feeds: std::collections::HashMap<usize, Fed<'_>> = std::collections::HashMap::new();
        for heredoc in &read.heredocs {
            session = false;
            if heredoc.text {
                continue;
            }
            let fed = heredoc.program.and_then(|at| match &parsed.segments[at] {
                Segment::Program { program, args } => Some((at, program, args)),
                Segment::Redirect { .. } => None,
            });
            let known = fed.map(|(at, program, args)| {
                &*feeds.entry(at).or_insert_with(|| {
                    let bases = || {
                        std::iter::once(program)
                            .chain(args)
                            .map(|word| word.rsplit('/').next().unwrap_or(word))
                    };
                    let client =
                        bases().any(|base| SQL_CLIENTS.iter().any(|(client, ..)| *client == base));
                    let (plain, _) = here_strings(args);
                    let plain = plain.as_deref().unwrap_or(args);
                    let function = command_of(program, plain)
                        .and_then(|(name, ..)| functions.called(name, at, false));
                    Fed {
                        interpreter: bases().find(|base| interpreter_options(base).is_some()),
                        client,
                        shell: runs_its_input(program, plain, 0)
                            || function.is_some_and(|f| f.feeds),
                        code: reads_input(program, plain, true, 0)
                            || function.is_some_and(|f| f.code)
                            || client,
                    }
                })
            });
            // Code for an interpreter (`python3 <<EOF`).
            if let Some(base) = known.and_then(|known| known.interpreter)
                && let Some(why) = self.code_danger(&heredoc.body)
            {
                worst = worst.max(Tier::Confirm);
                reasons.push(format!("{base} is given code that {why}"));
                kinds.push(kind_of(&reasons[reasons.len() - 1]));
                dangers.push(reasons.len() - 1);
            }
            // SQL for a database client (`psql <<EOF`).
            if known.is_some_and(|known| known.client)
                && let Some(why) = destructive_sql(&heredoc.body)
            {
                worst = worst.max(Tier::Confirm);
                reasons.push(why.to_string());
                kinds.push(kind_of(&reasons[reasons.len() - 1]));
                dangers.push(reasons.len() - 1);
            }
            // With no quoted word after `<<` this shell expands the lines
            // before the other side reads them: a line that starts with
            // what is expanded is a command (code, SQL) that is not in
            // the command line (`sh <<EOF` with `$cmd` in it, `ssh host
            // <<EOF` with `$(cat script)`), like `sh -c "$cmd"`.
            if !heredoc.literal
                && let (Some((_, program, _)), Some(known)) = (fed, known)
            {
                let unseen = match (known.shell, known.code) {
                    (true, _) => unseen_command(&heredoc.body, false),
                    (false, true) => expanded_line(&heredoc.body).map(str::to_string),
                    (false, false) => None,
                };
                if let Some(word) = unseen {
                    worst = worst.max(Tier::Confirm);
                    reasons.push(format!(
                        "what the here-document feeds {} is run there, and {} is not in the \
                         command",
                        program.rsplit('/').next().unwrap_or(program),
                        shown(&word)
                    ));
                    kinds.push(kind_of(&reasons[reasons.len() - 1]));
                    dangers.push(reasons.len() - 1);
                }
            }
        }

        // What the line itself assigned to a variable, written out.
        let mut assigned: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        // And what it set to a path under a home variable, which the
        // shell computes (`f=$HOME/.ssh/authorized_keys`): for what the
        // line writes through the variable.
        let mut held: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        // The variables among them whose value is certain where the line
        // uses them, once that is asked for.
        let mut certain: Option<Certain> = None;
        // What the line sets the variables it runs as a program to.
        let mut programs = Programs::default();
        // The line says how the shell splits what it expands into words.
        let splits = command.contains("IFS");
        // The folder the line has moved to with `cd`, where that is
        // written out: what it writes after that, it writes there. As
        // the last `cd` in front of a command says it; used only where
        // the line stands in more folders than are followed (below).
        let mut folder: Option<String> = None;
        // The line has set what `$1` and `"$@"` hold (`set -- …`).
        let mut reset = false;
        // Where the line stands for what it deletes there (`cd ~ && rm
        // -rf *`): `folder` as the shell that runs each command has it
        // (see [`Standing`]). A `cd` in a function of the line moves the
        // line whenever that is called: nothing is known of such a line.
        // Followed only in a line that moves at all, which most do not.
        // (`popd` alone leads nowhere that is written.)
        let moves = parsed.segments.iter().any(|segment| match segment {
            Segment::Program { program, args } => std::iter::once(program)
                .chain(args)
                .any(|word| matches!(word.trim_start_matches('('), "cd" | "pushd")),
            Segment::Redirect { .. } => false,
        });
        let mut stands =
            (moves && !functions.moves(&parsed.segments)).then(|| Standing::new(read, &functions));
        // Where the line may stand at each of its commands, for what it
        // writes there (`cd ~/.kube && echo … > config`): followed as the
        // shell runs the line (see `reads::Scan::folders`), so a `cd` in
        // a shell of its own that has ended, or one a later `cd &&` has
        // left, counts no more, and one that may have failed leaves both
        // folders. Each segment of the line with the folders it writes
        // in.
        //
        // The text of an `eval` moves the line as well (`eval 'cd
        // ~/.ssh'; touch x`).
        let evaluated = || {
            parsed.segments.iter().any(|segment| match segment {
                Segment::Program { program, args } => {
                    let mut words = std::iter::once(program).chain(args);
                    words
                        .clone()
                        .any(|word| word.trim_start_matches(['(', '{', '\\']) == "eval")
                        && words.any(|word| {
                            let said = reads::spelled(word, &[]);
                            said.contains("cd") || said.contains("pushd") || word.contains("$'")
                        })
                }
                Segment::Redirect { .. } => false,
            })
        };
        // A program whose name the shell works out may be `cd`, and a
        // variable whose name it works out `CDPATH` (`{cd,} ~/.ssh`,
        // `export CD$x=…`): the line is followed.
        let odd = || {
            parsed.segments.iter().any(|segment| match segment {
                Segment::Program { program, args } => {
                    odd_program(program, args)
                        || std::iter::once(program).chain(args).any(|word| {
                            word.split_once('=')
                                .is_some_and(|(name, _)| name.contains(['$', '`', '{', '*', '?']))
                        })
                }
                Segment::Redirect { .. } => false,
            })
        };
        let follows = moves || may_move(command, &parsed.segments) || evaluated() || odd();
        let stood: Option<std::collections::HashMap<usize, FolderNames>> = follows
            .then(|| {
                let placing = placing(read.clone(), command);
                let stood = reads::stood(&self.guard, command, &placing)?;
                let mut by_segment = std::collections::HashMap::new();
                for (index, placed) in placing.commands.iter().enumerate() {
                    by_segment.insert(placed.segment, stood.commands[index][0].clone());
                }
                for (segment, owner, bare) in &placing.owners {
                    let folders = match stood.commands.get(*owner) {
                        Some(places) => places[1 + usize::from(*bare)].clone(),
                        None => stood.last.clone(),
                    };
                    by_segment.insert(*segment, folders);
                }
                Some(by_segment)
            })
            .flatten();
        // Each write is judged in each of those folders, which costs the
        // one times the other: a line with more of that than is followed
        // ([`WRITES_FOLLOWED`]) is judged by its last `cd`, as before, and
        // in the folders of credentials and the home folders among
        // those it may stand in.
        //
        // A line that may stand in more folders than are followed at all
        // is judged by its last `cd` and in the folders of that kind its
        // `cd`s name as they are written ([`named_folders`]): the ones in
        // front of the write, or all of them where the line runs
        // something later than it is written (a loop, a function, a
        // trap).
        let is_hot = |folder: &str| {
            self.credential_folder(folder).is_some()
                || self.guard.word_home_or_above(folder)
                || system_path(folder).is_some()
        };
        let mut stood = WriteFolders {
            stood,
            hot: None,
            named: Vec::new(),
            ordered: true,
        };
        if follows && stood.stood.is_none() {
            stood.named = named_folders(&parsed.segments)
                .into_iter()
                .filter(|(_, folder)| is_hot(folder))
                .collect();
            let later = |word: &str| {
                word.split(|c: char| c.is_whitespace() || c == ';')
                    .any(|word| {
                        let word = word.trim_start_matches(['(', '{']);
                        matches!(
                            word,
                            "for" | "while" | "until" | "select" | "function" | "trap" | "coproc"
                        ) || word.contains("()")
                    })
            };
            stood.ordered = functions.known.is_empty()
                && !parsed.segments.iter().any(|segment| match segment {
                    Segment::Program { program, args } => {
                        std::iter::once(program).chain(args).any(|word| later(word))
                    }
                    Segment::Redirect { .. } => false,
                });
        }
        if let Some(by_segment) = &stood.stood {
            let mut judged = 0usize;
            for (at, segment) in parsed.segments.iter().enumerate() {
                let writes = match segment {
                    Segment::Redirect { .. } => true,
                    Segment::Program { program, args } => {
                        let words: Vec<&str> = std::iter::once(program.as_str())
                            .chain(args.iter().map(String::as_str))
                            .collect();
                        writer_among(&words).is_some()
                    }
                };
                if writes {
                    judged += by_segment.get(&at).map_or(0, |folders| folders.len());
                }
            }
            if judged > WRITES_FOLLOWED {
                let mut seen = std::collections::HashSet::new();
                let mut hot = std::collections::HashSet::new();
                for folder in by_segment.values().flat_map(|folders| folders.iter()) {
                    if seen.insert(&**folder) && is_hot(folder) {
                        hot.insert(folder.clone());
                    }
                }
                stood.hot = Some(hot);
            }
        }
        let stood = stood;
        // The functions of the line it has called so far, each with where
        // the line stood (see `deleted_by_call`).
        let mut called: Vec<(String, String)> = Vec::new();
        // What the dangers after a refusal tell (see the end of the loop).
        let mut told_after: Vec<String> = Vec::new();
        for (at, segment) in parsed.segments.iter().enumerate() {
            // The work for the command is used up (see `work_for`): the
            // rest is not judged, and `evaluate_from` says so.
            if out_of_work() {
                break;
            }
            work(COMMAND_STEPS);
            let verdict = match segment {
                Segment::Redirect { operator, target } => {
                    // The folders it may be opened in, or the folder the
                    // last `cd` named where those are not followed; with
                    // none of them, the target as it is written.
                    let folders: Vec<Option<&str>> = stood
                        .at(at, folder.as_deref())
                        .into_iter()
                        .map(Some)
                        .collect();
                    // Each is held against the folders of credentials
                    // as long as it is (`cd d1; cd d2; …` makes a path of
                    // thousands of names where the line is not followed).
                    work(
                        folders
                            .iter()
                            .flatten()
                            .map(|folder| folder.len())
                            .sum::<usize>()
                            / 2,
                    );
                    let folders = match folders.is_empty() {
                        true => vec![None],
                        false => folders,
                    };
                    let redirect = |target: &str, folder: Option<&str>| {
                        if target.trim().is_empty() {
                            Verdict::new(Tier::Ask, format!("redirect {operator} has no target"))
                        } else if writes_no_file(target) {
                            Verdict::new(Tier::Allow, "discarded or duplicated output")
                        } else if network_path(target) {
                            Verdict::new(
                                Tier::Ask,
                                format!(
                                    "redirect {operator} opens a network connection ({})",
                                    target.trim()
                                ),
                            )
                        } else if let Some(kind) = self.guard.word_credential(target) {
                            Verdict::new(
                                Tier::Deny,
                                format!("redirect {operator} writes {}, {kind}", target.trim()),
                            )
                        } else if let Some((made, kind)) = folder
                            .filter(|_| !target.trim().starts_with(['/', '~', '$', '&']))
                            .map(|folder| {
                                format!("{}/{}", folder.trim_end_matches('/'), target.trim())
                            })
                            .and_then(|made| {
                                let kind = self.guard.word_credential(&made)?;
                                Some((made, kind))
                            })
                        {
                            Verdict::new(
                                Tier::Deny,
                                format!("redirect {operator} writes {made}, {kind}"),
                            )
                        } else if let Some((folder, kind)) = folder
                            .filter(|_| {
                                let target = target.trim();
                                !target.starts_with(['/', '~', '&'])
                                    && !target.starts_with("$HOME")
                                    && !target.starts_with("${HOME}")
                                    && target.contains(['$', '`'])
                            })
                            .and_then(|folder| Some((folder, self.credential_folder(folder)?)))
                        {
                            Verdict::new(
                                Tier::Deny,
                                format!(
                                    "redirect {operator} writes {} in {folder}, a folder of {kind}: \
                                 which file is not in the command",
                                    shown(target.trim())
                                ),
                            )
                        } else if let Some((tier, what)) = system_write(target) {
                            // In a system folder: what `tee` to the same
                            // file gets, by one name for every operator,
                            // so a grant for a session covers the next.
                            Verdict::new(tier, format!("a redirect {what}"))
                        } else if target.starts_with(".git/") || target.contains("/.git/") {
                            Verdict::new(
                                Tier::Ask,
                                format!(
                                    "redirect {operator} writes into .git/ (hooks are executable)"
                                ),
                            )
                        } else if is_outside_or_absolute(target) {
                            Verdict::new(
                                Tier::Ask,
                                format!(
                                    "redirect {operator} writes to an absolute or outside path"
                                ),
                            )
                        } else {
                            // Writing a file is a mutation even inside the
                            // workspace; `write_file` asks for the same thing.
                            Verdict::new(Tier::Ask, "redirect writes a file")
                        }
                    };
                    // `> "${HOME:-/root}/.bashrc"`: also the file it is
                    // with the word, and with the variable (see
                    // `paths::respelled`). The strictest counts.
                    let mut verdict = redirect(target, folders[0]);
                    let mut spellings = paths::respelled(target.trim());
                    // `f=~/.ssh/authorized_keys; echo k >> "$f"`: also the
                    // file it is with what the line assigned in place of
                    // the variable.
                    if let Some(words) = with_assigned(target.trim(), &[], &assigned) {
                        spellings.extend(words);
                    }
                    for folder in &folders {
                        for spelling in std::iter::once(target.as_str())
                            .chain(spellings.iter().map(String::as_str))
                        {
                            let other = redirect(spelling, *folder);
                            if other.tier > verdict.tier {
                                verdict = other;
                            }
                        }
                    }
                    // `> ~/.netr?`: a glob that may match a credential
                    // file is put in its place by the shell.
                    if verdict.tier < Tier::Deny
                        && paths::has_glob(target)
                        && let Some((made, kind)) = folders.iter().find_map(|folder| {
                            let target = target.trim();
                            let made = match folder {
                                Some(folder) if !target.starts_with(['/', '~', '$', '&']) => {
                                    format!("{}/{target}", folder.trim_end_matches('/'))
                                }
                                _ => target.to_string(),
                            };
                            let kind = self.guard.word_credential_matched(&made)?;
                            Some((made, kind))
                        })
                    {
                        verdict = Verdict::new(
                            Tier::Deny,
                            format!("redirect {operator} writes {made}, {kind}"),
                        );
                    }
                    // `f=~/.ssh/authorized_keys; echo k >> "$f"`: also
                    // the file the line set the variable to. Only a
                    // refusal counts: the redirect is a write as it is.
                    if verdict.tier < Tier::Deny
                        && target.contains('$')
                        && let Some(words) =
                            with_held("", std::slice::from_ref(target), &assigned, &held)
                        && let Some(value) = words.get(1)
                        && let Some(refused) = folders
                            .iter()
                            .map(|folder| redirect(value, *folder))
                            .find(|other| other.tier == Tier::Deny)
                    {
                        verdict = refused;
                    }
                    verdict
                }
                Segment::Program { program, args } => {
                    // Whatever the reading of the words below makes of it:
                    // nothing next to sudo or su is for a session. What
                    // `rm` and the like are given are names of files, a
                    // folder called `su` among them.
                    let names_files = matches!(
                        program.as_str(),
                        "rm" | "chmod" | "chown" | "chgrp" | "truncate"
                    );
                    if escalates(program) || (!names_files && args.iter().any(|w| escalates(w))) {
                        session = false;
                    }
                    let line = Line {
                        read,
                        functions: &functions,
                        at,
                        splits,
                        reset,
                    };
                    let closed = stands
                        .as_mut()
                        .map_or(0, |stands| stands.enter(at, program, args));
                    // `S="ssh $host sh x.sh"; $S setup`: not `oscar setup`.
                    let how = Reading {
                        not_oscar: programs.known(command, &line, program, args),
                        ..how
                    };
                    let mut verdict = self.simple_command(&line, program, args, true, how);
                    // `a=rm; $a -rf x`: also read with what the line
                    // assigned in place of the variable. Never for a
                    // session, and never milder than the words as written,
                    // unless what each variable in them holds is certain
                    // (see `certain_variables`): then the words with the
                    // values in them are the command.
                    if verdict.tier < Tier::Deny
                        && let Some(words) = with_assigned(program, args, &assigned)
                        && let Some((program_now, args_now)) = words.split_first()
                    {
                        let with_values = self
                            .simple_command(&line, program_now, args_now, false, how)
                            .for_a_session(false);
                        let certain =
                            certain.get_or_insert_with(|| certain_variables(command, read));
                        let known =
                            |name: &str| certain.holds(name, at) && assigned.contains_key(name);
                        verdict = match uses_only(program, args, known) {
                            true => with_values,
                            false => stricter(verdict, with_values),
                        };
                    }
                    // `rm -rf "${HOME:-/root}"`: a word that names a
                    // variable with a word to use in its place is also
                    // read with that word, and with the variable alone
                    // (see `paths::respelled`): which of them the shell
                    // takes is decided when the command runs. Never
                    // milder than the words as written.
                    if verdict.tier < Tier::Deny {
                        for words in respelled_words(program, args) {
                            let Some((program_now, args_now)) = words.split_first() else {
                                continue;
                            };
                            let other = self
                                .simple_command(&line, program_now, args_now, false, how)
                                .for_a_session(false);
                            verdict = stricter(verdict, other);
                        }
                    }
                    // `f=$HOME/.ssh/authorized_keys; cp new "$f"`: what
                    // the line set to a path under a home variable
                    // stands in for the variable too. Only a refusal
                    // counts.
                    if verdict.tier < Tier::Deny
                        && !held.is_empty()
                        && let Some(words) = with_held(program, args, &assigned, &held)
                        && let Some((program_now, args_now)) = words.split_first()
                    {
                        let other = self.simple_command(&line, program_now, args_now, false, how);
                        if other.tier == Tier::Deny {
                            verdict = other;
                        }
                    }
                    // `l\s`: a name written with an escape inside was not
                    // a program this policy knew, and is still asked about.
                    if noted(&read.escaped, &at) && verdict.tier < Tier::Ask {
                        verdict =
                            Verdict::new(Tier::Ask, "the program name is written with an escape");
                    }
                    // After `cd folder`: a name it writes is a name there,
                    // in each folder the line may stand in.
                    if verdict.tier < Tier::Deny {
                        let here = stood.at(at, folder.as_deref());
                        // Held against the folders of credentials as
                        // long as each is, where the command writes at
                        // all.
                        let words: Vec<&str> = std::iter::once(program.as_str())
                            .chain(args.iter().map(String::as_str))
                            .collect();
                        if writer_among(&words).is_some() || fetchers_among(&words).next().is_some()
                        {
                            work(here.iter().map(|folder| folder.len()).sum::<usize>() / 2);
                        }
                        if let Some(why) = here
                            .iter()
                            .find_map(|folder| self.written_from(folder, program, args))
                        {
                            verdict = Verdict::new(Tier::Deny, why);
                        }
                    }
                    // And all there is in that folder is the folder's:
                    // `cd ~ && rm -rf *` is `rm -rf ~/*`.
                    if verdict.tier < Tier::Deny
                        && let Some(folder) = stands.as_ref().and_then(|stands| stands.folder())
                        && let Some(why) = self.deleted_from(folder, program, args).or_else(|| {
                            self.deleted_by_call(&line, folder, program, args, &mut called)
                        })
                    {
                        verdict = Verdict::new(Tier::Deny, why);
                    }
                    // `set` and `cd` as the line runs them, also as the
                    // first command of a function (`f(){ set -- …`).
                    let body = behind_headers(program, args);
                    let ran = match &body {
                        Some(body) => body
                            .split_first()
                            .and_then(|(first, rest)| command_of(first, rest)),
                        None => command_of(program, args),
                    };
                    if let Some(("set", rest, _)) = ran {
                        reset |= rest
                            .iter()
                            .any(|arg| arg == "--" || !arg.starts_with(['-', '+']));
                    }
                    if let Some((word @ ("cd" | "pushd" | "popd"), rest, _)) = ran {
                        folder = folder_after(word, rest, folder.as_deref());
                        if let Some(stands) = stands.as_mut() {
                            stands.moved(word, rest);
                        }
                    }
                    if let Some(stands) = stands.as_mut() {
                        stands.leave(closed);
                    }
                    let set = set_in(program, args, |word| noted(&read.literal, &(at, word)));
                    // A value the shell computes from a home variable
                    // alone is kept as it is written.
                    let computed = set.iter().any(|(_, value)| value.is_none());
                    for (name, value) in set {
                        assigned.remove(&name);
                        held.remove(&name);
                        assigned.extend(value.map(|value| (name, value)));
                    }
                    if computed {
                        held.extend(set_in(program, args, |_| true).into_iter().filter_map(
                            |(name, value)| {
                                let value = value.filter(|value| under_home_variable(value))?;
                                (!assigned.contains_key(&name)).then_some((name, value))
                            },
                        ));
                    }
                    verdict
                }
            };
            // Refused already: the reason stays what it was up to the
            // first refusal, and the rest of the line is read on for the
            // kinds of its dangers alone. The same text run elsewhere
            // (`ssh host '…'`) is dangerous instead of refused, and a
            // grant for it covers each of its dangers, not one reason
            // that lists everything in it.
            if worst == Tier::Deny {
                kinds.extend(verdict.danger_kinds());
                if verdict.tier >= Tier::Confirm {
                    told_after.push(verdict.told().to_string());
                }
                continue;
            }
            if verdict.tier > worst {
                worst = verdict.tier;
            }
            if verdict.tier == Tier::Confirm && !verdict.session {
                session = false;
            }
            kinds.extend(verdict.danger_kinds());
            if verdict.tier >= Tier::Confirm {
                dangers.push(reasons.len());
                if let Some(told) = &verdict.told {
                    tells.insert(reasons.len(), told.clone());
                }
            }
            if verdict.tier != Tier::Allow {
                reasons.push(verdict.reason);
            }
        }

        if parsed.segments.is_empty() && worst < Tier::Ask {
            return Verdict::new(Tier::Ask, "could not parse the command");
        }
        if parsed.has_pipe && worst < Tier::Ask {
            return Verdict::new(Tier::Ask, "pipeline: output feeds another command");
        }

        let reason = if reasons.is_empty() {
            "read-only command".to_string()
        } else {
            reasons.join("; ")
        };
        // A grant for a session is for the exact text. Text that leaves
        // what is deleted or rewritten to a variable or a substitution is
        // another command the next time it runs.
        // Each danger once: three `rsync --delete` say it once.
        let told = (worst >= Tier::Confirm && !dangers.is_empty()).then(|| {
            let mut told: Vec<&str> = Vec::new();
            for part in dangers
                .iter()
                .map(|i| tells.get(i).unwrap_or(&reasons[*i]).as_str())
                .chain(told_after.iter().map(String::as_str))
            {
                if !told.contains(&part) {
                    told.push(part);
                }
            }
            told.join("; ")
        });
        let mut verdict =
            Verdict::new(worst, reason).for_a_session(session && !decided_elsewhere(command));
        verdict.told = told.filter(|told| *told != verdict.reason);
        // Each danger's kind, once: a grant must cover all of them. A
        // refused line keeps them too, for where it is carried elsewhere
        // (see `Verdict::carrying`).
        if verdict.tier >= Tier::Confirm && !kinds.is_empty() {
            verdict.kinds.clear();
            for kind in kinds {
                if !verdict.kinds.contains(&kind) {
                    verdict.kinds.push(kind);
                }
            }
        }
        verdict
    }

    /// One simple command of a line, with what the line around it says
    /// of it: the variables it only sets, a function of the line it
    /// calls, a here-string or a pipe that feeds it.
    ///
    /// `written`: the words are as the line has them, so what the reader
    /// noted of them counts ([`Read::literal`]); not for words that have
    /// the values of variables in them.
    fn simple_command(
        &self,
        line: &Line<'_>,
        program: &str,
        args: &[String],
        written: bool,
        how: Reading,
    ) -> Verdict {
        let Line {
            read,
            functions,
            at,
            splits,
            reset,
        } = *line;
        // A `$` or a backtick in this word (the program counted) is one
        // the shell expands when the command runs.
        let live = |word: usize| !(written && noted(&read.literal, &(at, word)));
        // Inside a function whose every call is judged where it is made:
        // not once the line has set `$1` and `"$@"` itself.
        let how = Reading {
            given: (how.given || functions.given(at)) && !reset,
            ..how
        };
        // `x='…'`, `export A=1 B=2`: nothing runs, and what each variable
        // holds is written out. The line is read with it wherever it uses
        // the variable; a substitution is a line of its own, so a value
        // one of them uses is judged here, as a command it may run
        // (`x='rm -rf y'; z=$($x)`).
        let set = assignments(program, args, |word| !live(word));
        let only_sets = !set.is_empty() && set.iter().all(|(_, value)| value.is_some());
        let mut verdict = match only_sets {
            true => {
                let used = set.iter().find_map(|(name, value)| {
                    let value = value.as_deref().filter(|value| {
                        !value.trim().is_empty()
                            && read.bodies.iter().any(|body| mentions(body, name))
                    })?;
                    let inner = self.judge(value, None, Reading::KNOWN);
                    (inner.tier >= Tier::Confirm).then(|| {
                        Verdict::new(
                            Tier::Confirm,
                            format!(
                                "a substitution uses ${name}, which is set to a dangerous \
                                 command: {}",
                                inner.reason
                            ),
                        )
                        .carrying(&inner)
                    })
                });
                used.unwrap_or_else(|| Verdict::new(Tier::Ask, "sets a variable"))
            }
            false => self.classify(program, args, how),
        };
        if verdict.tier == Tier::Deny {
            return verdict;
        }
        // `f(){ cmd`, `f() { g() { cmd`: the first command of a function,
        // behind its header and what opens its body. What the line calls
        // and feeds there is that command.
        let mut header = function_header(program, args);
        let mut body: Option<Vec<String>> = None;
        for _ in 0..8 {
            let Some((_, inline)) = header.take() else {
                break;
            };
            if let Some((first, rest)) = inline.split_first() {
                verdict = stricter(verdict, self.classify(first, rest, how));
                header = function_header(first, rest);
            }
            body = Some(inline);
        }
        let inside = body.is_some();
        let (program, args): (&str, &[String]) = match &body {
            Some(inline) => match inline.split_first() {
                Some((first, rest)) => (first, rest),
                None => return verdict,
            },
            None => (program, args),
        };
        // The words of a body are not those the reader noted.
        let live = |word: usize| inside || live(word);
        // A variable whose value another program runs as a command
        // (`GIT_SSH_COMMAND=… git fetch`, `export EDITOR=…`).
        if let Some(set) = self.variable_commands(program, args, how) {
            verdict = stricter(verdict, set);
            if verdict.tier == Tier::Deny {
                return verdict;
            }
        }
        // `set -- rm -rf x; "$@"`: the command is what the line put
        // there, which this policy does not follow.
        if reset
            && let Some((word, ..)) = command_of(program, args)
            && has_parameter(word)
        {
            let run = Verdict::new(
                Tier::Confirm,
                format!(
                    "the line sets what {} holds with `set` and runs it as a command",
                    shown(word)
                ),
            );
            verdict = stricter(verdict, run);
        }
        // `bash <(curl …)`, `source <(curl …)`: a script that is what a
        // command brings from the network, or one that is not shown.
        if let Some(fetched) = self.fetched_script(program, args, how) {
            verdict = stricter(verdict, fetched);
        }
        // `curl … | psql`, `psql < <(curl …)`: statements from the network
        // or from what is not shown, for a database client.
        if let Some(fed) = self.fed_client(line, program, args) {
            verdict = stricter(verdict, fed);
        }
        // `IFS=X; $CMD`: the program is a part of what the variable
        // holds, and which part is for `IFS` to say.
        if splits
            && let Some((word, ..)) = command_of(program, args)
            && word.contains(['$', '`'])
        {
            let split = Verdict::new(
                Tier::Confirm,
                format!(
                    "the shell works out which program {} runs, and the line sets IFS, which \
                     decides how it is split into words",
                    shown(word)
                ),
            );
            verdict = stricter(verdict, split);
        }
        // A function of the line: `f() { eval "$1"; }; f "$x"` runs what
        // it is called with, and `f() { sh; }; … | f` what it is fed.
        let call = command_of(program, args).and_then(|(name, rest, _)| {
            let function = functions.called(name, at, inside)?;
            Some((name, function, rest))
        });
        if let Some((name, function, rest)) = call
            && let Some(run) = self.called_with(name, function, rest, how)
        {
            verdict = stricter(verdict, run);
        }
        // An alias of the line: the command is its text with the words of
        // the call behind it.
        let mut alias_feeds = false;
        let mut alias_code = false;
        if let Some((name, rest, _)) = command_of(program, args)
            && let Some(text) = functions.alias(name, at, inside)
        {
            let mut line = text.to_string();
            for word in rest {
                line.push(' ');
                line.push_str(&shell_word(word));
            }
            for segment in &parse(&line).segments {
                if let Segment::Program { program, args } = segment {
                    alias_feeds |= runs_its_input(program, args, 0);
                    alias_code |= reads_input(program, args, true, 0);
                }
            }
            let apart = Reading {
                given: false,
                ..how
            };
            let inner = self.judge(&line, None, apart);
            if inner.tier >= Tier::Confirm {
                let run = Verdict::new(
                    inner.tier,
                    format!("{name} is an alias of this line: {}", inner.reason),
                )
                .carrying(&inner);
                verdict = stricter(verdict, run);
            }
        }
        // What reads its input as commands: a shell with no script, a
        // runner whose command is one, such a function. With a
        // here-string, the command it feeds is looked at without the
        // shell's own words in front of it and the parentheses that close
        // a subshell around it (`( sh <<<"…" )`, `then sh <<<"…"`).
        let (plain, strings) = here_strings(args);
        let fed: Option<(String, Vec<String>)> = plain.as_ref().and_then(|plain| {
            let (word, rest, _) = command_of(program, plain)?;
            let rest = without_closing(rest).unwrap_or_else(|| rest.to_vec());
            let word = match rest.is_empty() {
                true => word.trim_end_matches(')'),
                false => word,
            };
            Some((word.to_string(), rest))
        });
        let (fed_program, fed_args): (&str, &[String]) = match &fed {
            Some((program, args)) => (program, args),
            None => (program, args),
        };
        let shell = runs_its_input(program, plain.as_deref().unwrap_or(args), 0)
            || (fed.is_some() && runs_its_input(fed_program, fed_args, 0))
            || alias_feeds
            || call.is_some_and(|(_, function, _)| function.feeds);
        if verdict.tier < Tier::Deny
            && let Some(fed) = self.fed_strings(
                fed_program,
                fed_args,
                &strings,
                shell,
                |arg| live(arg + 1),
                how,
            )
        {
            verdict = stricter(verdict, fed);
        }
        // `curl … | sh`, `… | ssh host`: what the shell runs is whatever
        // comes down the pipe, not in the words of the command. Never for
        // a session. A co-process is fed by a pipe as well. So is an
        // interpreter that is given no script (`curl … | python3`): what
        // it is fed is its program. And so is either with its input
        // taken from what a command prints or the network sends (`sh <
        // <(curl …)`, `python3 < /dev/tcp/host/80`).
        let piped = read.fed.binary_search(&at).is_ok() || program == "coproc";
        let unfed = plain.as_deref().unwrap_or(args);
        let code = reads_input(program, unfed, true, 0)
            || (fed.is_some() && reads_input(fed_program, fed_args, true, 0))
            || alias_code
            || call.is_some_and(|(_, function, _)| function.code);
        // `… | python3 - <<'EOF'`: the here-document takes the place of
        // the pipe, and its lines are judged as what runs. In the line
        // itself, which bash runs; text inside a command (`zsh -c '…'`)
        // is one further in, or not scanned.
        let piped = piped
            && !(how.depth == 1
                && how.scan
                && call.is_none()
                && !alias_feeds
                && !alias_code
                && read.takes_its_document(at, program, args));
        let sent = input_from_elsewhere(unfed);
        let (sent_shell, sent_code) = match &sent {
            Some(rest) => (
                runs_its_input(program, rest, 0),
                reads_input(program, rest, true, 0),
            ),
            None => (false, false),
        };
        let fed_how = match () {
            _ if verdict.tier >= Tier::Deny => None,
            _ if piped && shell => Some("a shell runs whatever the pipe feeds it"),
            _ if piped && code => Some("an interpreter runs whatever the pipe feeds it"),
            _ if sent_shell => Some("a shell runs whatever its input brings from elsewhere"),
            _ if sent_code => Some("an interpreter runs whatever its input brings from elsewhere"),
            _ => None,
        };
        if let Some(fed) = fed_how {
            verdict = match verdict.tier {
                Tier::Confirm => Verdict {
                    reason: format!("{fed}; {}", verdict.reason),
                    ..Verdict::new(Tier::Confirm, fed).with_kinds_of(&verdict)
                },
                _ => Verdict::new(Tier::Confirm, fed),
            };
        }
        verdict
    }

    /// The variables a simple command sets whose value another program
    /// runs as a command ([`COMMAND_VARIABLES`]): `GIT_SSH_COMMAND='…' git
    /// fetch`, `env EDITOR=… crontab -e`, `export PAGER=…`. The value is
    /// judged as the command it is, so `GIT_SSH_COMMAND='ssh -i key'` is
    /// `ssh`; `Some` when it is dangerous, or not in the command. And the
    /// file a shell runs when it starts ([`STARTUP_VARIABLES`]), when the
    /// shell only works out which when the line runs.
    fn variable_commands(&self, program: &str, args: &[String], how: Reading) -> Option<Verdict> {
        if !std::iter::once(program)
            .chain(args.iter().map(String::as_str))
            .any(|word| word.contains('='))
        {
            return None;
        }
        // It runs in a shell of its own.
        let apart = Reading {
            given: false,
            ..how
        };
        for (name, value) in variables_set(program, args) {
            if STARTUP_VARIABLES.contains(&name) {
                if value.contains("$(") || value.contains('`') || value.contains("<(") {
                    return Some(Verdict::new(
                        Tier::Confirm,
                        format!(
                            "{name} names a file a shell runs when it starts, and which one is \
                             not in the command"
                        ),
                    ));
                }
                continue;
            }
            if !COMMAND_VARIABLES.contains(&name) {
                continue;
            }
            // `LESSOPEN='|cmd %s'`: a pipe from the command.
            let text = match name.starts_with("LESS") {
                true => value.trim_start_matches(['|', '-', ' ']),
                false => value,
            };
            if text.trim().is_empty() {
                continue;
            }
            if let Some(word) = unseen_command(text, how.given) {
                return Some(Verdict::new(
                    Tier::Confirm,
                    format!(
                        "{name} is a command another program runs, and {} is not in the command",
                        shown(&word)
                    ),
                ));
            }
            let inner = self.judge(text, None, apart);
            if inner.tier >= Tier::Confirm {
                return Some(
                    Verdict::new(
                        inner.tier,
                        format!("{name} is set to a dangerous command: {}", inner.reason),
                    )
                    .carrying(&inner),
                );
            }
        }
        None
    }

    /// A script that is what a command prints, run by a shell, `source`
    /// or an interpreter (`bash <(curl …)`, `. <(wget -qO- …)`, `python3
    /// <(curl …)`): `Some` when that command brings it from the network
    /// ([`FETCHERS`]) or is one the shell works out. What a program on
    /// this machine prints is its own (`source <(kubectl completion
    /// bash)`): the command in the substitution is judged like any
    /// other, and nothing more.
    fn fetched_script(&self, program: &str, args: &[String], how: Reading) -> Option<Verdict> {
        let (word, rest) = innermost(program, args, 0)?;
        let base = word.rsplit('/').next().unwrap_or(word);
        let runs = matches!(base, "." | "source")
            || SHELLS.contains(&base)
            || interpreter_options(base).is_some();
        if !runs {
            return None;
        }
        // The script: the first word that is no option.
        let at = rest
            .iter()
            .position(|arg| !arg.starts_with(['-', '+']) || arg.starts_with("<("))?;
        let (inner, _) = substitution_at(rest, at)?;
        if let Some(word) = unseen_command(&inner, how.given) {
            return Some(Verdict::new(
                Tier::Confirm,
                format!(
                    "{base} runs as a script what {} prints, and that is not in the command",
                    shown(&word)
                ),
            ));
        }
        fetches_text(&inner).then(|| {
            Verdict::new(
                Tier::Confirm,
                format!("{base} runs as a script whatever `{inner}` brings from the network"),
            )
        })
    }

    /// A database client that a pipe or a redirect feeds from the network
    /// or from what is not shown (`curl … | psql`, `wget -O- … | mysql`,
    /// `psql < <(curl …)`, `"$FETCH" url | psql`, `echo "$sql" | psql`):
    /// `Some` then. A dump from a program on this machine or from a file
    /// is as it was (`pg_dump … | psql`, `zcat x.sql.gz | psql`, `psql <
    /// dump.sql`).
    fn fed_client(&self, line: &Line<'_>, program: &str, args: &[String]) -> Option<Verdict> {
        let base_of = |word: &str| {
            let word = word.trim_start_matches(['(', '\\']);
            word.rsplit('/').next().unwrap_or(word).to_string()
        };
        let (at, client) = std::iter::once(program)
            .chain(args.iter().map(String::as_str))
            .map(base_of)
            .enumerate()
            .find(|(_, base)| FED_CLIENTS.contains(&base.as_str()))?;
        // With its statements on the command line or in a file, its
        // input is data for them (`… | psql -c '\copy t from stdin'`).
        if statements_given(&client, args.get(at..).unwrap_or_default()) {
            return None;
        }
        let fed = |what: String| {
            Some(Verdict::new(
                Tier::Confirm,
                format!(
                    "{client} runs the statements {what} feeds it, which are not in the command"
                ),
            ))
        };
        // `< <(curl …)`.
        for inner in input_substitutions(args) {
            if let Some(word) = unseen_command(&inner, false) {
                return fed(shown(&word));
            }
            let brought = parse(&inner)
                .segments
                .iter()
                .find_map(|segment| match segment {
                    Segment::Program { program, args } => brought(program, args),
                    Segment::Redirect { .. } => None,
                });
            if let Some(what) = brought {
                return fed(what);
            }
        }
        // The command in front of the pipe.
        let segments = &line.read.parsed.segments;
        if line.read.fed.binary_search(&line.at).is_err() {
            return None;
        }
        let (from, given) = segments[..line.at.min(segments.len())]
            .iter()
            .rev()
            .find_map(|segment| match segment {
                Segment::Program { program, args } => Some((program, args)),
                Segment::Redirect { .. } => None,
            })?;
        if let Some(what) = brought(from, given) {
            return fed(what);
        }
        // `echo "$sql" | psql`: nothing but what the shell expands.
        let (word, rest) = innermost(from, given, 0)?;
        if matches!(base_of(word).as_str(), "echo" | "printf")
            && let Some(expanded) = rest.iter().find_map(|arg| expanded_line(arg))
        {
            return fed(shown(expanded));
        }
        None
    }

    /// A function of the line that runs what it is called with, called
    /// with `rest`: `Some` when that is dangerous, or not in the command.
    ///
    /// One that runs its words (`run() { "$@"; }`) runs them as the
    /// command they are: `run ls "$dir"` is `ls "$dir"`. One that runs a
    /// word as text (`f() { eval "$1"; }`) runs each of them as a command
    /// line, and all of them as one: judged like the string of `sh -c`,
    /// and one whose command the shell works out is not in the command.
    fn called_with(
        &self,
        name: &str,
        function: Function,
        rest: &[String],
        how: Reading,
    ) -> Option<Verdict> {
        let runs = |tier: Tier, why: &str| {
            Some(Verdict::new(
                tier,
                format!(
                    "{name} is a function of this line that runs what it is called with: {why}"
                ),
            ))
        };
        // What it is called with is its own, whatever function the call
        // stands in.
        let apart = Reading {
            given: false,
            ..how
        };
        if function.words
            && let Some((program, args)) = rest.split_first()
        {
            if let Some(word) = unseen_command(&rest.join(" "), how.given) {
                return runs(
                    Tier::Confirm,
                    &format!("{} is not in the command", shown(&word)),
                );
            }
            let inner = self.classify(program, args, apart);
            if inner.tier >= Tier::Confirm {
                return runs(inner.tier, &inner.reason).map(|run| run.carrying(&inner));
            }
        }
        if function.text {
            let all = rest.join(" ");
            for text in std::iter::once(&all).chain(rest) {
                if text.trim().is_empty() {
                    continue;
                }
                if let Some(word) = unseen_command(text, how.given) {
                    return runs(
                        Tier::Confirm,
                        &format!("{} is not in the command", shown(&word)),
                    );
                }
                let inner = self.judge(text, None, apart);
                if inner.tier >= Tier::Confirm {
                    return runs(inner.tier, &inner.reason).map(|run| run.carrying(&inner));
                }
            }
        }
        None
    }

    /// The here-strings a command is given (`sh <<<"…"`, `python3 <<<
    /// "…"`): what a shell reads from one are commands, judged like the
    /// string of `sh -c`, and what an interpreter with no script reads is
    /// its code. `Some` when that is dangerous, or not in the command.
    /// `shell`: the command runs its input as commands; `live`: whether a
    /// `$` in this argument is expanded when the command runs.
    fn fed_strings(
        &self,
        program: &str,
        plain: &[String],
        strings: &[(usize, String)],
        shell: bool,
        live: impl Fn(usize) -> bool,
        how: Reading,
    ) -> Option<Verdict> {
        if strings.is_empty() {
            return None;
        }
        let base = program
            .rsplit('/')
            .next()
            .unwrap_or(program)
            .trim_start_matches('\\');
        if shell {
            for (_, text) in strings {
                if let Some(word) = unseen_command(text, how.given) {
                    return Some(Verdict::new(
                        Tier::Confirm,
                        format!(
                            "a shell runs the here-string it is fed, and {} is not in the \
                             command",
                            shown(&word)
                        ),
                    ));
                }
                // Another shell: what it is called with is its own.
                let apart = Reading {
                    given: false,
                    ..how
                };
                let inner = self.judge(text, None, apart);
                if inner.tier >= Tier::Confirm {
                    // On this machine what is refused stays refused; a
                    // runner in front of the shell takes it elsewhere.
                    let tier = match SHELLS.contains(&base) {
                        true => inner.tier,
                        false => Tier::Confirm,
                    };
                    return Some(
                        Verdict::new(
                            tier,
                            format!("a shell runs the here-string it is fed: {}", inner.reason),
                        )
                        .carrying(&inner),
                    );
                }
            }
            return None;
        }
        // Code for an interpreter that is given no script (`python3 <<<
        // "…"`, `python3 - <<< "…"`).
        let sql = SQL_CLIENTS.iter().any(|(client, ..)| *client == base);
        if sql {
            for (arg, text) in strings {
                if live(*arg) && expanded_line(text).is_some() {
                    return Some(Verdict::new(
                        Tier::Confirm,
                        format!(
                            "{base} runs the here-string it is fed as SQL, and that is not in \
                             the command"
                        ),
                    ));
                }
            }
        }
        if reads_code(base, plain) {
            for (arg, text) in strings {
                if live(*arg) && text.trim_start().starts_with(['$', '`']) {
                    return Some(Verdict::new(
                        Tier::Confirm,
                        format!(
                            "{base} runs the here-string it is fed as code, and that is not in \
                             the command"
                        ),
                    ));
                }
                if let Some(why) = self.code_danger(text) {
                    return Some(Verdict::new(
                        Tier::Confirm,
                        format!("{base} is given code that {why}"),
                    ));
                }
            }
        }
        None
    }

    /// One simple command of a line: its program and arguments.
    fn classify_program(&self, program: &str, args: &[String]) -> Verdict {
        self.classify(program, args, Reading::FULL)
    }

    /// [`classify_program`](Self::classify_program), read twice when the
    /// words may not be what the shell makes of them (a backslash that
    /// came out of quotes, the `)` that ends a subshell): as they are,
    /// and as [`as_the_shell_reads`] has them. The stricter reading
    /// decides, so an escape never hides a program or an option, and never
    /// makes a command milder than it was. Once for a simple command: what
    /// it wraps is read from the same words.
    ///
    /// The same words are judged once for the command being evaluated
    /// (see `CLASSIFIED`): each way its line is read finds them again.
    fn classify(&self, program: &str, args: &[String], how: Reading) -> Verdict {
        if LIMIT.with(std::cell::Cell::get) == u64::MAX {
            return self.classify_readings(program, args, how);
        }
        let key = (program.to_string(), args.to_vec(), how);
        if let Some(known) = CLASSIFIED.with(|known| known.borrow().get(&key).cloned()) {
            return known;
        }
        let verdict = self.classify_readings(program, args, how);
        CLASSIFIED.with(|known| known.borrow_mut().insert(key, verdict.clone()));
        verdict
    }

    /// [`classify`](Self::classify), for words not judged before.
    fn classify_readings(&self, program: &str, args: &[String], how: Reading) -> Verdict {
        let how = Reading {
            reread: false,
            ..how
        };
        let mut verdict = self.classify_words(program, args, how);
        let read = as_the_shell_reads(program, args);
        if verdict.tier < Tier::Deny
            && let Some((program, args)) = read.as_deref().and_then(<[String]>::split_first)
        {
            let how = Reading {
                reread: true,
                ..how
            };
            verdict = stricter(verdict, self.classify_words(program, args, how));
        }
        // Where this policy took the command of `sudo` to start before it
        // knew every option still counts: nothing refused then is merely
        // asked now.
        if verdict.tier < Tier::Deny
            && !how.sudo_as_before
            && sudo_was_read_otherwise(program, args)
        {
            let how = Reading {
                sudo_as_before: true,
                ..how
            };
            verdict = stricter(verdict, self.classify_words(program, args, how));
        }
        verdict
    }

    /// The words of one simple command, as they are.
    fn classify_words(&self, program: &str, args: &[String], how: Reading) -> Verdict {
        // The work for the command is used up (see `work_for`).
        if out_of_work() {
            return Verdict::new(Tier::Confirm, TOO_MUCH);
        }
        work(WORD_STEPS * (1 + args.len()));
        // `env env env …`: a command inside a command, one level each.
        let not_oscar = how.not_oscar;
        let Some(how) = how.deeper() else {
            return Verdict::new(Tier::Confirm, TOO_DEEP);
        };
        if let Some(verdict) = self.shell_syntax(program, args, how) {
            return verdict;
        }
        if self.mail {
            let base = program.rsplit('/').next().unwrap_or(program);
            // `command -v mail` only says where it is.
            if base == "command" && args.first().is_some_and(|arg| arg == "-v" || arg == "-V") {
                return Verdict::new(Tier::Ask, "command -v runs nothing");
            }
            if let Some(what) = mail::danger(base.trim_start_matches('\\'), args) {
                return Verdict::new(Tier::Confirm, what);
            }
        }
        let verdict = self.classify_as_written(program, args, not_oscar, how);
        if verdict.tier == Tier::Deny {
            return verdict;
        }
        // What the words run without naming it as their program: a command
        // for another machine or a container, a program the shell names, a
        // one-liner for an interpreter. Never milder than the words alone.
        match self.unseen_danger(program, args, how) {
            Some(unseen) => stricter(verdict, unseen),
            None => verdict,
        }
    }

    /// The words of one simple command, for what they name themselves.
    /// `not_oscar`: see [`Reading::not_oscar`].
    fn classify_as_written(
        &self,
        program: &str,
        args: &[String],
        not_oscar: bool,
        how: Reading,
    ) -> Verdict {
        let verdict = self.classify_program_inner(program, args, how);
        if verdict.tier == Tier::Deny {
            return verdict;
        }
        let base = program
            .rsplit('/')
            .next()
            .unwrap_or(program)
            .trim_start_matches('\\');
        if let Some(why) = dangerous(base, args) {
            // What the program runs may ask every time on its own (`xargs
            // sudo rm`, `xargs sh -c 'dd …' rm`): naming the outer danger
            // does not make it one for a session.
            let inner_asks = verdict.tier == Tier::Confirm && !verdict.session;
            let from_file = base == "xargs" && xargs_reads_a_file(args);
            let reason = if from_file {
                format!("{why}; its input is read from a file")
            } else if inner_asks {
                format!("{why}; {}", verdict.reason)
            } else {
                why.to_string()
            };
            // What `xargs` deletes is its input, a file or the output of
            // another command: not in the text a grant would be for.
            // Its kinds: this danger, and what the program runs.
            return Verdict {
                reason,
                ..Verdict::new(Tier::Confirm, why).with_kinds_of(&verdict)
            }
            .for_a_session(SESSION_DANGERS.contains(&why) && !inner_asks && base != "xargs");
        }
        // Oscar's own command line, changing its security posture.
        let mut words = Vec::with_capacity(args.len() + 1);
        words.push(program.to_string());
        words.extend(args.iter().cloned());
        if let Some(why) = oscar_self::in_words(&words, not_oscar) {
            return Verdict::new(Tier::Confirm, why);
        }
        // A program the tables do not know may run what follows it. The
        // text `gh` and `glab` post for people to read is not run, and an
        // interpreter's own code (`php -r '…'`, `perl -e '…'`) is no shell
        // line: the one-liner check above judges it as code, and read as
        // shell its `=>` would be a redirect.
        if how.scans()
            && verdict.tier == Tier::Ask
            && !self.allow.contains(base)
            && !self.ask.contains(base)
            && !RUNS_NO_WORDS.contains(&base)
            && let Some(inner) =
                self.hidden_danger(&without_code(base, without_posted_text(base, words)))
        {
            return Verdict::new(
                Tier::Confirm,
                format!("{base} may run a dangerous command: {}", inner.reason),
            )
            .of_kind(&inner.reason)
            .carrying_read(&inner);
        }
        verdict
    }

    /// Shell syntax in front of a command: variable assignments, a subshell
    /// or group, the keywords of `if`, `while`, `for` and `case`, a case
    /// arm, a function body. The command is judged as it is alone; with
    /// nothing dangerous in it the line asks, as it did before.
    fn shell_syntax<'a>(
        &self,
        program: &'a str,
        args: &'a [String],
        how: Reading,
    ) -> Option<Verdict> {
        // The command that follows the syntax: its program and arguments.
        let command = |words: &'a [String]| words.split_first().map(|(p, rest)| (p.as_str(), rest));
        let inner = if let Some(open) = program.strip_prefix('(') {
            // `(cmd`, `( cmd`, `((cmd`.
            match open.trim_start_matches('(') {
                "" => command(args),
                open => Some((open, args)),
            }
        } else if is_assignment(program) {
            // `A=1 B=2 cmd`; assignments alone are not a command.
            let apart = args.iter().position(|a| !is_assignment(a));
            // A value that opens a substitution goes on to where it closes
            // (`PW=$(grep KEY f)` is one assignment over three words): those
            // words are the substitution's, judged as a line of its own.
            let whole = past_assignments(program, args);
            if Some(whole) != apart {
                return Some(self.past_substitutions(program, args, whole, apart, how));
            }
            command(&args[apart?..])
        } else if KEYWORDS.contains(&program) {
            command(args)
        } else if program == "case" {
            // `case WORD in PATTERN) cmd`.
            let at = args.iter().position(|a| a.ends_with(')'))?;
            command(&args[at + 1..])
        } else if program.ends_with(')') && !program.contains(['$', '`']) && !args.is_empty() {
            // A case arm (`pattern) cmd`) or a function (`name() { cmd`).
            command(args)
        } else {
            return None;
        };
        let Some((inner_program, inner_args)) = inner else {
            return Some(Verdict::new(
                Tier::Ask,
                format!("{program} is shell syntax with no command"),
            ));
        };
        let mut inner = self.classify_words(inner_program, inner_args, how);
        // `case $(x) in a) cmd`: the word of the `case` has a `)` of its
        // own, and the arm starts after the pattern that follows `in`.
        if program == "case"
            && inner.tier < Tier::Deny
            && let Some(word) = args.iter().position(|a| a == "in")
            && args[..word].iter().any(|a| a.ends_with(')'))
            && let Some(pattern) = args[word + 1..].iter().position(|a| a.ends_with(')'))
            && let Some((arm, rest)) = args[word + pattern + 2..].split_first()
        {
            inner = stricter(inner, self.classify_words(arm, rest, how));
        }
        Some(match inner.tier {
            Tier::Allow => Verdict::new(
                Tier::Ask,
                format!("{program} is shell syntax around a program"),
            ),
            _ => inner,
        })
    }

    /// `A=$(x y) cmd` with the substitution's words taken as its own:
    /// `whole` is where the command starts in `args` (`args.len()`: none
    /// does). Never milder than the words read one by one (`apart`): the
    /// words no longer show their quotes, and a quoted parenthesis can make
    /// that the true reading (`X='(' rm -rf ~ ')'` runs `rm`).
    fn past_substitutions(
        &self,
        program: &str,
        args: &[String],
        whole: usize,
        apart: Option<usize>,
        how: Reading,
    ) -> Verdict {
        let read_whole = match args[whole..].split_first() {
            Some((inner, rest)) => match self.classify_words(inner, rest, how) {
                v if v.tier == Tier::Allow => Verdict::new(
                    Tier::Ask,
                    format!("{program} is shell syntax around a program"),
                ),
                v => v,
            },
            None => Verdict::new(Tier::Ask, "sets a variable"),
        };
        let read_apart = apart
            .and_then(|at| args[at..].split_first())
            .map(|(inner, rest)| self.classify_words(inner, rest, how));
        match read_apart {
            Some(apart) if apart.tier >= Tier::Confirm => stricter(read_whole, apart),
            _ => read_whole,
        }
    }

    /// Why words that follow a program the policy does not know read like
    /// a dangerous command: some word starts one (`mytool rm -rf x`,
    /// `$SUDO rm -rf x`, an option value taken for the program), or one
    /// word is a whole command (`tmux new 'rm -rf x'`, `su root -c '…'`).
    /// Such a line asks a human every time. The verdict is that danger,
    /// or the whole command's: its dangers alone are what a person is
    /// told and what a grant covers (see [`Verdict::carrying`]).
    fn hidden_danger(&self, words: &[String]) -> Option<Verdict> {
        // The words without the `)` that close a subshell behind them,
        // made once, when a word first opens one.
        let mut closed: Option<Vec<String>> = None;
        for (i, word) in words.iter().enumerate() {
            let base = word.rsplit('/').next().unwrap_or(word);
            let mail = || {
                self.mail
                    .then(|| mail::named(base, &words[i + 1..]))
                    .flatten()
            };
            if let Some(why) = mail().or_else(|| dangerous(base, &words[i + 1..])) {
                return Some(Verdict::new(Tier::Confirm, why));
            }
            // A subshell where a command starts (`f () { (rm -rf x); }`,
            // `function f { (rm -rf x); }`, an arm of a `case`): the
            // command in it, without the parentheses around it.
            let inside = word.trim_start_matches('(');
            if inside.is_empty() || inside.len() == word.len() {
                continue;
            }
            let closed = closed.get_or_insert_with(|| {
                words
                    .iter()
                    .map(|arg| arg[..arg.len() - unmatched_closes(arg)].to_string())
                    .collect()
            });
            let base = inside.rsplit('/').next().unwrap_or(inside);
            if let Some(why) = dangerous(base, &closed[i + 1..]) {
                return Some(Verdict::new(Tier::Confirm, why));
            }
        }
        for word in words {
            if !word.contains(|c: char| c.is_whitespace() || ";&|".contains(c)) {
                continue;
            }
            // Prose that mentions a command is not that command: only
            // what the text is known to run counts. `!command` is how an
            // alias of `git` or `gh` names a shell command.
            let text = word.strip_prefix('!').unwrap_or(word);
            let inner = self.judge(text, None, Reading::KNOWN);
            if inner.tier >= Tier::Confirm {
                return Some(inner);
            }
        }
        None
    }

    /// A danger the words of a simple command do not name as their program:
    /// a list in braces that forms the command (`{rm,-rf,x}`), a program
    /// the shell names (`$RM -rf x`, `/bin/r? -rf x`), a `git` alias that
    /// is a shell command, a one-liner for an interpreter that deletes a
    /// tree, a command for another machine or a container (see
    /// [`runs_elsewhere`](Self::runs_elsewhere)). A human answers for each
    /// of these every time.
    fn unseen_danger(&self, program: &str, args: &[String], how: Reading) -> Option<Verdict> {
        let every_time = |reason: String| Some(Verdict::new(Tier::Confirm, reason));
        // The body of a function whose header is more than one word
        // (`f () { cmd`, `f ( ) { cmd`, `function f { cmd`): judged as the
        // command it is, like the body after `f()`.
        let parentheses = |words: &[String]| match words {
            [both, ..] if both == "()" => 1,
            [open, close, ..] if open == "(" && close == ")" => 2,
            _ => 0,
        };
        let body = match program {
            "function" => args.get(1..).map(|rest| &rest[parentheses(rest)..]),
            _ => Some(&args[parentheses(args)..]).filter(|body| body.len() < args.len()),
        };
        if let Some((inner, rest)) = body.and_then(<[String]>::split_first) {
            let verdict = self.classify_words(inner, rest, how);
            if verdict.tier >= Tier::Confirm {
                return Some(verdict.for_a_session(false));
            }
        }
        if let Some(words) = brace_expanded(program, args)
            && let Some((expanded, rest)) = words.split_first()
        {
            let verdict = self.classify_words(expanded, rest, how);
            if verdict.tier >= Tier::Confirm {
                // Only the arguments were a list: the command it always
                // was, with the session grant it has.
                if expanded == program {
                    return Some(verdict);
                }
                return Some(Verdict::new(
                    verdict.tier,
                    format!("brace expansion forms a command: {}", verdict.reason),
                ));
            }
        }
        let base = program
            .rsplit('/')
            .next()
            .unwrap_or(program)
            .trim_start_matches('\\');
        if is_computed(base)
            && let Some(why) = looks_destructive(args)
        {
            return every_time(format!(
                "the shell works out which program this runs, and its arguments read like a \
                 destructive command: {why}"
            ));
        }
        // `git -c alias.x='!rm -rf y' x`: the alias is a shell command. Other
        // settings name commands too (`core.pager`, `core.sshCommand`):
        // a value that is a dangerous command counts, as text that may
        // be prose.
        if base == "git" {
            for pair in args.windows(2) {
                let Some((_, value)) = pair[1].split_once('=').filter(|_| pair[0] == "-c") else {
                    continue;
                };
                let inner = match value.strip_prefix('!') {
                    Some(command) => self.judge(command, None, how),
                    None => self.judge(value, None, Reading::KNOWN),
                };
                if inner.tier >= Tier::Confirm {
                    return Some(
                        Verdict::new(
                            inner.tier,
                            format!("git is set to run a dangerous command: {}", inner.reason),
                        )
                        .carrying(&inner),
                    );
                }
            }
        }
        for code in one_liners(base, args) {
            if let Some(why) = self.code_danger(code) {
                return every_time(format!("{base} one-liner {why}"));
            }
        }
        // A command the program is told to run by an option of its own
        // (`ssh -o ProxyCommand=…`, `rsync -e`, `tar --to-command`, `git
        // rebase -x`), or in the program `awk` is given: judged as that
        // command, and one the shell works out when the line runs is not
        // in the command. It runs in a shell of its own, where `$1` is
        // not what a function of this line is called with.
        let apart = Reading {
            given: false,
            ..how
        };
        let mut told: Vec<(String, bool)> = told_to_run(base, args)
            .into_iter()
            .map(|text| (text, true))
            .collect();
        let mut unseen = None;
        if matches!(base, "awk" | "gawk" | "mawk" | "nawk") {
            for program in awk_programs(args) {
                let (commands, fed, more) = awk_runs(program);
                // `print "rm -rf x" | "sh"`: a shell fed by a pipe.
                let runs = |text: &String| {
                    parse(text).segments.iter().any(|segment| match segment {
                        Segment::Program { program, args } => reads_input(program, args, true, 0),
                        Segment::Redirect { .. } => false,
                    })
                };
                if fed.iter().any(runs) {
                    return every_time(
                        "awk feeds what it prints to a shell or an interpreter, which runs it"
                            .to_string(),
                    );
                }
                told.extend(commands);
                if more {
                    unseen = Some(
                        "awk runs a command it puts together itself: it is not in the command",
                    );
                }
            }
        }
        for (text, whole) in &told {
            if let Some(word) = unseen_command(text, how.given) {
                return every_time(format!(
                    "{base} is told to run whatever {} turns out to be: it is not in the command",
                    shown(&word)
                ));
            }
            let inner = self.judge(text, None, apart);
            if inner.tier >= Tier::Confirm {
                // The start of a command that goes on with what the
                // program reads is for a person, whatever it starts with.
                let tier = match whole {
                    true => inner.tier,
                    false => Tier::Confirm,
                };
                return Some(
                    Verdict::new(
                        tier,
                        format!(
                            "{base} is told to run a dangerous command: {}",
                            inner.reason
                        ),
                    )
                    .carrying(&inner),
                );
            }
        }
        if let Some(unseen) = unseen {
            return every_time(unseen.to_string());
        }
        self.runs_elsewhere(base, args, how)
    }

    /// Why code for an interpreter is dangerous: it calls what deletes a
    /// folder and everything in it, or a string in it is a dangerous shell
    /// command (`os.system("rm -rf x")`, backticks), or its strings spell
    /// one out word by word (`subprocess.run(["rm", "-rf", "x"])`).
    fn code_danger(&self, code: &str) -> Option<String> {
        const DELETES_A_TREE: [&str; 14] = [
            "shutil.rmtree",
            "rmtree(",
            "os.removedirs",
            "FileUtils.rm_rf",
            "FileUtils.rm_r",
            "rm_rf(",
            "fs.rmSync",
            "fs.rmdirSync",
            "fs.rm(",
            "rmSync(",
            "rmdirSync(",
            "rimraf",
            "remove_tree",
            "File::Path::rmtree",
        ];
        if self.mail
            && let Some(what) = mail::code(code)
        {
            return Some(format!("runs a dangerous command: {what}"));
        }
        if let Some(call) = DELETES_A_TREE.iter().find(|call| code.contains(**call)) {
            return Some(format!(
                "deletes a folder and everything in it ({})",
                call.trim_end_matches('(')
            ));
        }
        let quoted = quoted_strings(code);
        for (i, text) in quoted.iter().enumerate() {
            let base = text.rsplit('/').next().unwrap_or(text);
            if self.mail
                && let Some(what) = mail::named(base, &quoted[i + 1..])
            {
                return Some(format!("runs a dangerous command: {what}"));
            }
            if let Some(why) = dangerous(base, &quoted[i + 1..]) {
                return Some(format!("runs a dangerous command: {why}"));
            }
            // A string with arguments in it: only what it is known to
            // run counts, as for any text that may be prose.
            if text.contains(char::is_whitespace) {
                let inner = self.judge(text, None, Reading::KNOWN);
                if inner.tier >= Tier::Confirm {
                    return Some(format!("runs a dangerous command: {}", inner.reason));
                }
            }
        }
        None
    }

    /// A program that runs a command on another machine, in a container,
    /// under another root, later or under a lock: judged by that command,
    /// with the same policy.
    ///
    /// `Some` when that command is dangerous or refused: a human answers
    /// every time. What is refused here (writing under `/etc`, `rm -rf /`)
    /// is for a human to decide when it happens somewhere else, so it is
    /// asked, not refused. `None` for a command that is neither: the
    /// runner keeps the tier it has without this. When where the command
    /// starts is not known for sure (an option this policy does not know,
    /// the image of `docker run`), any later word that starts a dangerous
    /// command counts (see [`hidden_danger`](Self::hidden_danger)).
    fn runs_elsewhere(&self, base: &str, args: &[String], how: Reading) -> Option<Verdict> {
        // `ansible -m file -a "… state=absent"` deletes what it names,
        // folders with everything in them.
        if base == "ansible" {
            let call = ansible_call(args);
            let absent = call.args.iter().any(|text| {
                let plain: String = text
                    .chars()
                    .filter(|c| !matches!(c, '\'' | '"') && !c.is_whitespace())
                    .collect();
                plain.contains("state=absent") || plain.contains("state:absent")
            });
            if call.runs(&["file"]) && absent {
                return Some(Verdict::new(
                    Tier::Confirm,
                    "ansible file state=absent deletes it",
                ));
            }
        }
        let carried = carried(base, args)?;
        let found = |how_sure: &str, why: &str| {
            Some(Verdict::new(
                Tier::Confirm,
                format!("{} {how_sure}{}: {why}", carried.runner, carried.place),
            ))
        };
        for given in &carried.given {
            let inner = match given {
                Given::Text(text) => self.judge(text, None, how),
                Given::Words(words) => match words.split_first() {
                    Some((program, rest)) => self.classify_words(program, rest, how),
                    None => continue,
                },
            };
            if inner.tier >= Tier::Confirm {
                return found("runs a dangerous command", &inner.reason)
                    .map(|v| v.carrying(&inner));
            }
        }
        if !carried.sure
            && let Some(inner) = self.hidden_danger(carried.scan)
        {
            return found("may run a dangerous command", &inner.reason)
                .map(|v| v.of_kind(&inner.reason).carrying_read(&inner));
        }
        None
    }

    /// `what` in front of the command `words`: judged by that command.
    fn wrapped(&self, what: &str, words: &[String], how: Reading) -> Verdict {
        let Some((program, args)) = words.split_first() else {
            return Verdict::new(Tier::Ask, format!("{what} with no command"));
        };
        // The wrapper looks for a hidden danger in all its words when it
        // comes out as ask-tier. `xargs` with `rm` among its words does
        // not come out so, so what it wraps is scanned on its own.
        let nested_how = if what == "xargs" { how } else { how.covered() };
        let nested = self.classify_words(program, args, nested_how);
        match nested.tier {
            Tier::Deny => Verdict::new(
                Tier::Deny,
                format!("{what} wraps a denied command: {}", nested.reason),
            ),
            // What `xargs` runs the command on is its input: never the
            // same command twice, so never for a session.
            Tier::Confirm => Verdict::new(
                Tier::Confirm,
                format!("{what} wraps a dangerous command: {}", nested.reason),
            )
            .carrying(&nested)
            .for_a_session(nested.session && what != "xargs"),
            _ => Verdict::new(Tier::Ask, format!("{what} wraps another program")),
        }
    }

    fn classify_program_inner(&self, program: &str, args: &[String], how: Reading) -> Verdict {
        let base = program.rsplit('/').next().unwrap_or(program);

        if self.deny.contains(base) {
            return Verdict::new(
                Tier::Deny,
                format!("{base} is destructive at the system level"),
            );
        }
        // Every file system maker (`mkfs.btrfs`, `mkfs.vfat`, `mke2fs`), not
        // only those in the list, and the service manager's own way to
        // reboot or power off the machine.
        // (A script named so, `./mkfs.sh`, is no file system maker.)
        if base.strip_prefix("mkfs.").is_some_and(|fs| {
            !fs.is_empty() && !matches!(fs, "sh" | "bash" | "py" | "pl" | "rb" | "js")
        }) || base == "mke2fs"
        {
            return Verdict::new(
                Tier::Deny,
                format!("{base} is destructive at the system level"),
            );
        }
        if base == "systemctl"
            && let Some(verb) = systemctl_verb(args)
            && matches!(
                verb,
                "reboot" | "poweroff" | "halt" | "kexec" | "soft-reboot"
            )
            && !systemctl_only_tells(args)
        {
            return Verdict::new(
                Tier::Deny,
                format!("systemctl {verb} is destructive at the system level"),
            );
        }
        if base == "kill" && signals_every_process(args) {
            return Verdict::new(
                Tier::Deny,
                "kill -1 signals every process it may (every process, for root)",
            );
        }

        // Hard denies regardless of the program table.
        // A leading backslash only changes shell lookup, not intent.
        let base = base.trim_start_matches('\\');

        // Credentials: never written, never deleted, never sent away.
        if let Some(why) = self.credential_write(base, args) {
            return Verdict::new(Tier::Deny, why);
        }
        // What a program writes in the system's folders, as `> /etc/x`
        // and `> /dev/sda` do.
        if let Some((tier, why)) = system_write_by(base, args) {
            return Verdict::new(tier, why);
        }
        if base == "rm"
            && let Some(why) = self.catastrophic_rm(args)
        {
            return Verdict::new(Tier::Deny, why);
        }
        if let Some(why) = self.guarded_delete(base, args) {
            return Verdict::new(Tier::Deny, why);
        }
        if let Some(why) = content::exfiltration(base, args, &self.guard) {
            return Verdict::new(
                Tier::Deny,
                format!("{why}: refused as exfiltration of a secret"),
            );
        }

        // Programs that run the command after their options. An option
        // whose value is taken for the program is caught by `hidden_danger`.
        if WRAPPERS.contains(&base) {
            return self.wrapped(base, &args[wrapped_start(args)..], how);
        }

        // `find -exec` and `fd -x` run a command on every result: judged
        // by that command (`find . -exec sudo rm -rf {} +`).
        let runs_per_result: &[&str] = match base {
            "find" => &["-exec", "-execdir", "-ok", "-okdir"],
            "fd" | "fdfind" => &["-x", "-X", "--exec", "--exec-batch"],
            _ => &[],
        };
        let mut at = 0usize;
        while let Some(found) = args[at..]
            .iter()
            .position(|a| runs_per_result.contains(&a.as_str()))
        {
            let rest = &args[at + found + 1..];
            // Up to `;` (written `\;` or `';'`, which the tokenizer reads
            // as the word `;`) or `+`. The next `-exec` is looked for after
            // it, so each word is read as part of one command only.
            let end = rest
                .iter()
                .position(|a| matches!(a.as_str(), ";" | "\\" | "\\;" | "+"))
                .unwrap_or(rest.len());
            at += found + 1 + end;
            let mut words = rest[..end].to_vec();
            // `fd -x rm -rf` runs `rm -rf <result>`.
            if base != "find" && !words.iter().any(|w| w.contains('{')) {
                words.push("{}".to_string());
            }
            let Some((inner_program, inner_args)) = words.split_first() else {
                continue;
            };
            let nested = self.classify_words(inner_program, inner_args, how);
            if nested.tier == Tier::Deny {
                return Verdict::new(
                    Tier::Deny,
                    format!(
                        "{base} runs a denied command on every result: {}",
                        nested.reason
                    ),
                );
            }
            if nested.tier == Tier::Confirm {
                return Verdict::new(
                    Tier::Confirm,
                    format!(
                        "{base} runs a dangerous command on every result: {}",
                        nested.reason
                    ),
                )
                .carrying(&nested)
                .for_a_session(nested.session);
            }
        }

        if matches!(base, "sh" | "bash" | "dash" | "zsh")
            && let Some(pos) = args.iter().position(|a| {
                a == "-c" || (!a.starts_with("--") && a.starts_with('-') && a.contains('c'))
            })
            && let Some(inner) = args.get(pos + 1)
        {
            // What it is called with (`$1`) is its own, whatever function
            // the command stands in.
            let apart = Reading {
                given: false,
                ..how
            };
            let verdict = self.judge(inner, None, apart);
            if verdict.tier == Tier::Deny {
                return Verdict::new(
                    Tier::Deny,
                    format!("shell -c runs a denied command: {}", verdict.reason),
                );
            }
            if verdict.tier == Tier::Confirm {
                return Verdict::new(
                    Tier::Confirm,
                    format!("shell -c runs a dangerous command: {}", verdict.reason),
                )
                .carrying(&verdict)
                .for_a_session(verdict.session);
            }
            // `sh -c "$x"`, `bash -c "$(curl …)"`: what it runs is worked
            // out when the command runs, like what a pipe feeds a shell.
            if let Some(word) = unseen_command(inner, how.given) {
                return Verdict::new(
                    Tier::Confirm,
                    format!(
                        "shell -c runs whatever {} turns out to be: it is not in the command",
                        shown(&word)
                    ),
                );
            }
            return Verdict::new(Tier::Ask, "shell -c runs a program string");
        }
        if base == "eval" && !args.is_empty() {
            let text = args.join(" ");
            let verdict = self.judge(&text, None, how);
            if verdict.tier >= Tier::Confirm {
                return Verdict::new(verdict.tier, format!("eval runs: {}", verdict.reason))
                    .carrying(&verdict);
            }
            // `eval "$x"`, `eval "$(curl …)"`: the same. What a few tools
            // print for the shell they are started from is the exception
            // (`eval "$(ssh-agent -s)"`, see `EVAL_IDIOMS`): as it is
            // written, whole. Words that end where a `;`, `&&`, `|` or a
            // new line cuts the substitution (`eval $(ssh-agent -s; …)`)
            // are no such form, whatever they start with. Only the words
            // read once more without the `)` behind them (see
            // `as_the_shell_reads`) have lost it and get it back: the
            // same words with it are judged as well.
            let lost = how.reread && text.matches('(').count() > text.matches(')').count();
            let closed = match lost {
                true => format!("{})", text.trim()),
                false => text.trim().to_string(),
            };
            if !(eval_idiom(&closed) && idiom_stands(&closed))
                && let Some(word) = unseen_command(&text, how.given)
            {
                return Verdict::new(
                    Tier::Confirm,
                    format!(
                        "eval runs whatever {} turns out to be: it is not in the command",
                        shown(&word)
                    ),
                );
            }
            return Verdict::new(Tier::Ask, "eval runs a program string");
        }

        if base == "sed" && sed_script_executes(args) {
            return Verdict::new(
                Tier::Ask,
                "sed script has an e/w command (executes or writes)",
            );
        }
        if base == "awk"
            && args
                .iter()
                .any(|a| a == "-f" || a.starts_with("-f") && !a.starts_with("--"))
        {
            return Verdict::new(Tier::Ask, "awk runs a script file");
        }
        if base == "sort"
            && args.iter().any(|a| {
                a == "-o"
                    || a.starts_with("-o")
                    || a == "--output"
                    || a.starts_with("--output=")
                    || a.starts_with("--compress-program")
            })
        {
            return Verdict::new(Tier::Ask, "sort can write or execute a program");
        }
        if base == "find"
            && args.iter().any(|a| {
                a.starts_with("-fprint") || a.starts_with("-fls") || a.starts_with("-fprintf")
            })
        {
            return Verdict::new(Tier::Ask, "find writes files");
        }
        const GIT_WRITERS: [&str; 8] = ["find", "awk", "sort", "sed", "tee", "cp", "mv", "ln"];
        if GIT_WRITERS.contains(&base) && args.iter().any(|a| a.contains(".git/")) {
            return Verdict::new(Tier::Ask, format!("{base} writes into .git/"));
        }

        if base == "rg" && args.iter().any(|a| a.starts_with("--pre")) {
            return Verdict::new(Tier::Ask, "rg --pre executes a command per file");
        }
        if base == "fd"
            && args
                .iter()
                .any(|a| a == "-x" || a == "-X" || a.starts_with("--exec"))
        {
            return Verdict::new(Tier::Ask, "fd executes a command per result");
        }
        if base == "awk"
            && args
                .iter()
                .any(|a| a.contains("system(") || a.contains("|"))
        {
            return Verdict::new(Tier::Ask, "awk can execute a command");
        }

        // Any device, however its path is spelled (`//dev/sda`, a volume
        // group's `/dev/vg0/root`), but not what writes no file
        // (`of=/dev/null`) or a file in the shared-memory folder.
        if base == "dd"
            && let Some(target) = args.iter().filter_map(|a| a.strip_prefix("of=")).find(|t| {
                let t = single_slashes(t);
                t.starts_with("/dev/") && !writes_no_file(&t) && !t.starts_with("/dev/shm/")
            })
        {
            return Verdict::new(
                Tier::Deny,
                format!(
                    "dd writes directly to a device ({})",
                    single_slashes(target)
                ),
            );
        }
        if base == "chmod" && args.iter().any(|a| a == "777") && args.iter().any(|a| a == "/") {
            return Verdict::new(Tier::Deny, "chmod 777 /");
        }
        if base == "sudo" || base == "su" || base == "doas" {
            // Classify the wrapped program too: `sudo rm -rf /` is a deny,
            // not merely an ask. Options, their values and the variables
            // sudo sets for the command are skipped; `su -c` names the
            // command as one word. The stricter of the two decides.
            let mut nested: Option<Verdict> = None;
            let mut consider = |verdict: Verdict| {
                nested = Some(match nested.take() {
                    Some(worst) => stricter(worst, verdict),
                    None => verdict,
                });
            };
            if base == "su" {
                for command in su_commands(args) {
                    consider(self.judge(command, None, how));
                }
            }
            // The words are scanned for a hidden danger once, below.
            let scans = how.scans();
            let how = how.covered();
            if let Some(start) = escalated_command_start(args, how.sudo_as_before) {
                consider(self.classify_words(&args[start], &args[start + 1..], how));
            }
            // Never for a session: what runs as another user asks every
            // time.
            match nested {
                Some(nested) if nested.tier == Tier::Deny => {
                    return Verdict::new(
                        Tier::Deny,
                        format!(
                            "privilege escalation wrapping a denied command: {}",
                            nested.reason
                        ),
                    );
                }
                Some(nested) if nested.tier == Tier::Confirm => {
                    return Verdict::new(
                        Tier::Confirm,
                        format!(
                            "privilege escalation wrapping a dangerous command: {}",
                            nested.reason
                        ),
                    )
                    .carrying(&nested);
                }
                _ => {}
            }
            if scans && let Some(inner) = self.hidden_danger(args) {
                return Verdict::new(
                    Tier::Confirm,
                    format!(
                        "privilege escalation wrapping a dangerous command: {}",
                        inner.reason
                    ),
                )
                .of_kind(&inner.reason)
                .carrying_read(&inner);
            }
            return Verdict::new(Tier::Ask, "privilege escalation");
        }
        if (base == "curl" || base == "wget")
            && args.iter().any(|a| a == "|" || a == "sh" || a == "bash")
        {
            return Verdict::new(Tier::Ask, "download piped into a shell");
        }
        if base == "sed"
            && args.iter().any(|a| {
                a.starts_with("-i")
                    || a.starts_with("--in-place")
                    || (!a.starts_with("--") && a.starts_with('-') && a.contains('i'))
            })
        {
            return Verdict::new(Tier::Ask, "sed edits files in place");
        }
        if base == "find"
            && args
                .iter()
                .any(|a| a == "-delete" || a.starts_with("-exec"))
        {
            return Verdict::new(Tier::Ask, "find can delete or execute");
        }
        if base == "git" && args.iter().any(|a| a == "push") {
            if args.iter().any(|a| a == "--force" || a == "-f") {
                return Verdict::new(Tier::Ask, "force push");
            }
            return Verdict::new(Tier::Ask, "git push");
        }
        if base == "cargo" {
            return Verdict::new(Tier::Ask, "build tool writes to disk");
        }
        if self.allow.contains(base) {
            return Verdict::new(Tier::Allow, format!("{base} is read-only"));
        }
        if self.ask.contains(base) {
            return Verdict::new(Tier::Ask, format!("{base} can modify state"));
        }
        // Without what closes a shell around it: a parenthesis (`ls)`),
        // the backtick of a substitution that opened in front of the
        // word.
        let name = &base[..base.len() - unmatched_closes(base)];
        let name = match name.strip_suffix('`') {
            Some(open) if !open.contains('`') => open,
            _ => name,
        };
        Verdict::new(Tier::Ask, format!("unrecognised program '{name}'"))
    }
}

/// Programs the tables do not list that never run what follows them: they
/// search for it, so `pgrep -af 'bun|node'` is a pattern and no pipe.
const RUNS_NO_WORDS: [&str; 6] = ["pgrep", "pidof", "ps", "egrep", "fgrep", "zgrep"];

/// Programs that run the command after their options.
const WRAPPERS: [&str; 14] = [
    "env", "nice", "nohup", "timeout", "xargs", "stdbuf", "setsid", "exec", "time", "command",
    "builtin", "ionice", "chronic", "unbuffer",
];

/// Where the command of one of the [`WRAPPERS`] starts in its arguments:
/// after its options, the variables it sets and a duration.
fn wrapped_start(args: &[String]) -> usize {
    args.iter()
        .position(|arg| {
            !(arg.starts_with('-')
                || (arg.contains('=') && !arg.starts_with('/'))
                || is_duration(arg))
        })
        .unwrap_or(args.len())
}

/// The shells that read their commands from their input when they are
/// given no script.
const SHELLS: [&str; 8] = [
    "sh", "bash", "dash", "zsh", "ksh", "ash", "$SHELL", "${SHELL}",
];

/// The input of a command, named as a file.
const INPUT_FILES: [&str; 3] = ["/dev/stdin", "/dev/fd/0", "/proc/self/fd/0"];

/// Whether a shell with these arguments reads its commands from its input:
/// it is given no script and no `-c` string, or `-s`, or its input as the
/// script (`sh /dev/stdin`).
fn reads_commands(args: &[String]) -> bool {
    let mut from_input = false;
    let mut i = 0usize;
    while let Some(arg) = args.get(i) {
        i += 1;
        match arg.as_str() {
            // What follows is the script and its arguments.
            "-" | "--" => {
                let script = args.get(i).map(String::as_str);
                return from_input || script.is_none_or(|script| INPUT_FILES.contains(&script));
            }
            "-o" | "+o" | "-O" | "+O" | "--rcfile" | "--init-file" => i += 1,
            _ if arg.starts_with("--") => {}
            _ if arg.starts_with(['-', '+']) => {
                if arg[1..].contains('c') {
                    return false;
                }
                from_input |= arg.starts_with('-') && arg[1..].contains('s');
            }
            _ => return from_input || INPUT_FILES.contains(&arg.as_str()),
        }
    }
    true
}

/// Whether a command that a pipe feeds runs what it is fed: a shell with
/// no script (`sh`, `bash -s`; also behind `sudo`, `env`, `nohup` and the
/// like, or in a group), `ssh host` with no command (the shell on the
/// other side reads the pipe), a runner whose command is such a shell
/// (`ssh host bash`, `docker exec -i c sh`), and `xargs sh -c` (each line
/// of the input is the script).
fn runs_its_input(program: &str, args: &[String], depth: u8) -> bool {
    reads_input(program, args, false, depth)
}

/// The arguments of a command without the parentheses that close a
/// subshell around it (`sh )`, `sh -s)`): `None` when none closes there.
fn without_closing(args: &[String]) -> Option<Vec<String>> {
    let closes = |word: &String| word.ends_with(')') && !word.contains('(');
    if !args.last().is_some_and(closes) {
        return None;
    }
    let mut rest = args.to_vec();
    while rest
        .last()
        .is_some_and(|word| word.chars().all(|c| c == ')'))
    {
        rest.pop();
    }
    if let Some(last) = rest.last_mut().filter(|last| closes(last)) {
        last.truncate(last.trim_end_matches(')').len());
    }
    Some(rest)
}

/// [`runs_its_input`]; `code`: an interpreter that is given no script
/// counts as well (`python3`, `perl -`, `node`, also behind `sudo`, `ssh
/// host` and the like): what it is fed is its program (see
/// [`reads_code`]).
fn reads_input(program: &str, args: &[String], code: bool, depth: u8) -> bool {
    if depth > 4 {
        return false;
    }
    let command = |words: &[String]| {
        words
            .split_first()
            .is_some_and(|(program, args)| reads_input(program, args, code, depth + 1))
    };
    let text = |text: &str| {
        parse(text).segments.iter().any(|segment| match segment {
            Segment::Program { program, args } => reads_input(program, args, code, depth + 1),
            Segment::Redirect { .. } => false,
        })
    };
    let rest = |from: usize| args.get(from..).unwrap_or_default();
    // Shell syntax in front of the command: `(sh)`, `{ sh; }`, `A=1 sh`.
    if let Some(open) = program.strip_prefix('(') {
        let mut words = vec![open.trim_start_matches('(').to_string()];
        words.extend(args.iter().cloned());
        // The `)` that closes the group is no word of the command.
        while let Some(last) = words.last_mut() {
            let closed = last.trim_end_matches(')').len();
            last.truncate(closed);
            if closed > 0 {
                break;
            }
            words.pop();
        }
        words.retain(|word| !word.is_empty());
        return command(&words);
    }
    if KEYWORDS.contains(&program) || is_assignment(program) {
        return command(args);
    }
    // `coproc sh`, `coproc NAME { sh; }`.
    if program == "coproc" {
        return command(args) || command(rest(1));
    }
    // `case x in a) sh`, and a later arm of it: `b) sh`.
    if program == "case" {
        let arm = args.iter().position(|arg| arg.ends_with(')'));
        return arm.is_some_and(|arm| command(rest(arm + 1)));
    }
    // The `)` that closes a group opened earlier (`(cat; sh)`).
    if program.ends_with(')') && !program.contains(['$', '`', '(']) {
        let closed = program.trim_end_matches(')');
        return (!closed.is_empty() && reads_input(closed, args, code, depth + 1)) || command(args);
    }
    // `( … | sh )`: the `)` that closes a subshell is no word of the
    // command.
    let unclosed = without_closing(args);
    let args = unclosed.as_deref().unwrap_or(args);
    // `sh <&3`, `sh 3<&0`: the reader ends the command at the `&`, and the
    // `<` is no script of the shell.
    let cut = |word: &String| {
        word.strip_suffix('<')
            .is_some_and(|number| number.chars().all(|c| c.is_ascii_digit()))
    };
    let args = match args {
        [words @ .., last] if cut(last) => words,
        _ => args,
    };
    let rest = |from: usize| args.get(from..).unwrap_or_default();
    let base = program
        .rsplit('/')
        .next()
        .unwrap_or(program)
        .trim_start_matches('\\');
    let is_shell = |word: &String| SHELLS.contains(&word.rsplit('/').next().unwrap_or(word));
    match base {
        _ if SHELLS.contains(&base) => reads_commands(args),
        "busybox" => args.split_first().is_some_and(|(applet, args)| {
            matches!(applet.as_str(), "sh" | "ash") && reads_commands(args)
        }),
        // `. /dev/stdin`: the shell itself runs its input.
        "." | "source" => args
            .first()
            .is_some_and(|file| INPUT_FILES.contains(&file.as_str())),
        "sudo" | "doas" => {
            escalated_command_start(args, false).is_some_and(|start| command(rest(start)))
        }
        "xargs" => {
            let words = rest(wrapped_start(args));
            let string_from_input = |last: &String| {
                last.starts_with('-') && !last.starts_with("--") && last.ends_with('c')
            };
            words.len() > 1 && is_shell(&words[0]) && words.last().is_some_and(string_from_input)
        }
        _ if WRAPPERS.contains(&base) => command(rest(wrapped_start(args))),
        _ if code && reads_code(base, args) => true,
        _ => {
            if base == "ssh" {
                let mut sure = true;
                let host = after_options(args, 0, &SSH, &mut sure);
                let start = after_options(args, host + 1, &SSH, &mut sure);
                if host < args.len() && start >= args.len() {
                    return true;
                }
            }
            carried(base, args).is_some_and(|carried| {
                carried.given.iter().any(|given| match given {
                    Given::Text(given) => text(given),
                    Given::Words(words) => command(words),
                })
            })
        }
    }
}

/// `text` with every expansion in it written as `*` (`$x`, `${x:-…}`,
/// `$(…)`, backticks): what one gives is not in the command, and may be
/// nothing at all.
fn expansions_faded(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    // The index behind the `close` that matches the `open` at `from`.
    let closing = |from: usize, open: char, close: char| {
        let mut depth = 0usize;
        for (at, c) in chars.iter().enumerate().skip(from) {
            if *c == open {
                depth += 1;
            } else if *c == close {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
        }
        chars.len()
    };
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        let next = chars.get(at + 1).copied();
        at = match (c, next) {
            ('$', Some('{')) => closing(at + 1, '{', '}'),
            ('$', Some('(')) => closing(at + 1, '(', ')'),
            ('$', Some(n)) if n.is_ascii_alphanumeric() || "_@*#?$!-".contains(n) => {
                let named = n.is_ascii_alphabetic() || n == '_';
                let mut end = at + 2;
                while named
                    && chars
                        .get(end)
                        .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
                {
                    end += 1;
                }
                end
            }
            ('`', _) => chars[at + 1..]
                .iter()
                .position(|c| *c == '`')
                .map_or(chars.len(), |end| at + end + 2),
            _ => {
                out.push(c);
                at += 1;
                continue;
            }
        };
        out.push('*');
    }
    out
}

/// Whether a name of a path may be nothing, or anything: only globs,
/// dots and what an expansion gives (see [`expansions_faded`]).
fn any_name(name: &str) -> bool {
    name.chars().all(|c| "*?.[]!^{},".contains(c))
}

/// Whether a target of `rm` is a home folder itself, all there is in it,
/// or what is beside or above it: `~`, `$HOME`, `${HOME}`, `~user`, and
/// behind one of them nothing but globs, dots and expansions that may be
/// empty (`~/*`, `~/.*`, `~/.[!.]*`, `~/*/*`, `~/$DIR`, `"$HOME/$X"`,
/// `${HOME}*`), read as the shell reads `.`, `..` and `//` (`~/x/../*` is
/// `~/*`; `~/..` is the folder all homes are in, and `~/../name` another
/// home, or this one). A file or a folder named there (`~/x.txt`,
/// `~/notes/*.bak`, `~/$DIR/build`) is none: deleting it is judged like
/// any other delete.
fn home_itself(target: &str) -> bool {
    let rest = if let Some(rest) = target.strip_prefix("${HOME}") {
        rest
    } else if let Some(rest) = target.strip_prefix("$HOME") {
        // `$HOMEDIR` is another variable.
        if rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
            return false;
        }
        rest
    } else if let Some(rest) = target.strip_prefix('~') {
        // `~user`: the name ends at the first `/`.
        &rest[rest.find('/').unwrap_or(rest.len())..]
    } else {
        return false;
    };
    let rest = expansions_faded(rest);
    // What is written right behind the home's own name: `${HOME}*` may be
    // the home, `${HOME}2` is another folder.
    let (glued, rest) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    if !any_name(glued) {
        return false;
    }
    let mut names: Vec<&str> = Vec::new();
    let mut above = 0usize;
    for name in rest.split('/') {
        match name {
            "" | "." => {}
            ".." if names.pop().is_none() => above += 1,
            ".." => {}
            name => names.push(name),
        }
    }
    match above {
        0 => names.iter().all(|name| any_name(name)),
        // Beside the home: `~/..`, `~/../name`, `~/../$USER`.
        1 => names.len() <= 1 || names.iter().all(|name| any_name(name)),
        // Above where homes are kept.
        _ => true,
    }
}

/// The folder a target of `rm` deletes all of, for a target written
/// from the root: `.`, `..` and `//` read as the shell reads them, an
/// expansion taken for what may be nothing, and the globs and expansions
/// at its end taken off (`/home/x/y/../*` and `/home/$USER` delete what
/// is in `/home/x` and in `/home`; `/$DIR` may be `/`). `None` for any
/// other target, and for one that names more than that.
fn deleted_whole(target: &str) -> Option<String> {
    let target = target.trim();
    if !target.starts_with('/') {
        return None;
    }
    let faded = expansions_faded(target);
    let mut names: Vec<&str> = Vec::new();
    for name in faded.split('/') {
        match name {
            "" | "." => {}
            ".." => {
                names.pop();
            }
            name => names.push(name),
        }
    }
    while names.last().is_some_and(|name| any_name(name)) {
        names.pop();
    }
    Some(format!("/{}", names.join("/")))
}

fn is_outside_or_absolute(target: &str) -> bool {
    let t = target.trim();
    t.starts_with('/') || t.starts_with('~') || t == "/dev/null"
}

/// How what `program args` writes in the system's folders is judged, and
/// why, as a redirect to the same file is (see [`system_write`]; upstream
/// asks for a write into `/etc` too): the files `tee` writes, what `mv`
/// takes from there or puts there, where `cp` or `install` puts a copy,
/// and the files `sed -i` edits. The strictest of them counts.
fn system_write_by(base: &str, args: &[String]) -> Option<(Tier, String)> {
    let closed = without_closing(args);
    let args = closed.as_deref().unwrap_or(args);
    // Not options, and not a redirect or the file it names (`< /etc/x`).
    let mut operands: Vec<&str> = Vec::new();
    let mut redirected = false;
    for arg in args.iter().map(String::as_str) {
        let redirect = arg.trim_start_matches(|c: char| c.is_ascii_digit() || c == '&');
        if std::mem::take(&mut redirected) || arg.starts_with('-') {
            continue;
        }
        if redirect.starts_with(['<', '>']) {
            redirected = redirect.trim_start_matches(['<', '>', '&', '|']).is_empty();
            continue;
        }
        operands.push(arg);
    }
    let given = |names: &[&str]| {
        args.iter().any(|arg| {
            names
                .iter()
                .any(|name| arg == name || arg.starts_with(&format!("{name}=")))
        })
    };
    let written: Vec<&str> = match base {
        "tee" | "mv" => operands,
        "cp" | "install" => {
            let named = args
                .iter()
                .enumerate()
                .find_map(|(i, arg)| match arg.as_str() {
                    "-t" | "--target-directory" => args.get(i + 1).map(String::as_str),
                    _ => arg.strip_prefix("--target-directory="),
                });
            named.or(operands.last().copied()).into_iter().collect()
        }
        "sed" if given(&["-i", "--in-place"]) || args.iter().any(|a| a.starts_with("-i")) => {
            // The script is the first word unless an option gives it.
            let script = !given(&["-e", "-f", "--expression", "--file"]);
            operands.into_iter().skip(usize::from(script)).collect()
        }
        _ => return None,
    };
    let mut worst: Option<(Tier, String)> = None;
    for (tier, what) in written.iter().filter_map(|word| system_write(word)) {
        if worst.as_ref().is_none_or(|(so_far, _)| tier > *so_far) {
            worst = Some((tier, format!("{base} {what}")));
        }
    }
    worst
}

/// How a write to `target` is judged by where in the system's folders it
/// lands, whatever writes it (a redirect, `tee`, a copy), and what it
/// does there, to be said after the name of what writes:
///
/// - a disk or the machine's memory, by its name in `/dev`: refused. A
///   write there goes past every file system.
/// - `/proc/sysrq-trigger`: refused, as `reboot` is. It restarts or halts
///   the machine at once.
/// - a file in `/etc`: dangerous. It is system configuration.
///
/// `None` anywhere else, the other system folders included: a write there
/// is asked about like any write outside the project.
fn system_write(target: &str) -> Option<(Tier, String)> {
    /// How the names of disks start in `/dev`.
    const DISKS: [&str; 15] = [
        "sd", "hd", "vd", "xvd", "nvme", "mmcblk", "loop", "dm-", "md", "sr", "nbd", "mapper/",
        "disk/", "zram", "ram",
    ];
    let t = single_slashes(target);
    if let Some(device) = t.strip_prefix("/dev/")
        && (matches!(device, "mem" | "kmem" | "port")
            || DISKS.iter().any(|disk| device.starts_with(disk)))
    {
        return Some((
            Tier::Deny,
            format!("writes directly to a block device or raw memory ({t})"),
        ));
    }
    if t == "/proc/sysrq-trigger" {
        let what = "writes /proc/sysrq-trigger, which restarts or halts the machine at once";
        return Some((Tier::Deny, what.to_string()));
    }
    let what = "writes system configuration in /etc";
    (system_path(&t).as_deref() == Some("/etc")).then(|| (Tier::Confirm, what.to_string()))
}

/// The command `systemctl` is given (`reboot` in `systemctl -i reboot`):
/// its first word that is neither an option nor an option's value.
fn systemctl_verb(args: &[String]) -> Option<&str> {
    /// Options whose value is the next word.
    const VALUED: [&str; 21] = [
        "-H",
        "-M",
        "-t",
        "-p",
        "-P",
        "-n",
        "-o",
        "-s",
        "--host",
        "--machine",
        "--type",
        "--property",
        "--lines",
        "--output",
        "--signal",
        "--kill-whom",
        "--root",
        "--message",
        "--state",
        "--job-mode",
        "--when",
    ];
    let mut value_next = false;
    for arg in args {
        if std::mem::take(&mut value_next) || arg == "--" {
            continue;
        }
        if arg.starts_with('-') {
            value_next = VALUED.contains(&arg.as_str());
            continue;
        }
        return Some(arg);
    }
    None
}

/// `systemctl` options that make it only say what it would do, or cancel
/// a planned shutdown: `--dry-run`, `--help`, `--when=cancel|show`.
fn systemctl_only_tells(args: &[String]) -> bool {
    args.iter().any(|a| {
        matches!(
            a.as_str(),
            "--dry-run" | "--help" | "-h" | "--when=cancel" | "--when=show"
        )
    }) || args
        .windows(2)
        .any(|w| w[0] == "--when" && matches!(w[1].as_str(), "cancel" | "show"))
}

/// `kill … -1`: the signal goes to every process the user may signal.
/// The first option names the signal (`-1` there is SIGHUP, and `kill -1`
/// alone signals nothing); `-s` and `-n` name it in the next word.
fn signals_every_process(args: &[String]) -> bool {
    let mut rest = args;
    if let Some(first) = rest.first()
        && first.starts_with('-')
        && first != "--"
    {
        let (signal, taken) = if matches!(first.as_str(), "-s" | "-n" | "--signal") {
            (rest.get(1).map_or("", String::as_str), 2)
        } else {
            (&first[1..], 1)
        };
        // Signal 0 only asks whether the processes exist.
        if matches!(signal, "0" | "SIG0") {
            return false;
        }
        rest = rest.get(taken..).unwrap_or_default();
    }
    rest.iter().any(|a| a == "-1")
}

/// The classic fork bomb, `:(){ :|:& };:`, however it is spaced or the
/// function is named: a function, defined outside quotes, whose own body
/// pipes it into itself in the background (`NAME | NAME &`). One pass over
/// the words, however many functions the line opens.
fn fork_bomb(command: &str) -> bool {
    let tokens = shell_tokens(command);
    let op = |i: usize, s: &str| tokens.get(i).is_some_and(|(t, is_op)| *is_op && t == s);
    let word = |i: usize, s: &str| tokens.get(i).is_some_and(|(t, is_op)| !is_op && t == s);
    // The functions open here: the index of each name, and the depth of
    // braces inside its body.
    let mut open: Vec<(usize, usize)> = Vec::new();
    let mut depth = 0usize;
    for (i, (text, is_op)) in tokens.iter().enumerate() {
        if *is_op && text == "{" {
            if i >= 3 && op(i - 1, ")") && op(i - 2, "(") && !tokens[i - 3].1 {
                open.push((i - 3, depth + 1));
            }
            depth += 1;
        } else if *is_op && text == "}" {
            depth = depth.saturating_sub(1);
            while open.last().is_some_and(|&(_, body)| body > depth) {
                open.pop();
            }
        } else if let Some(&(at, _)) = open.last() {
            let name = tokens[at].0.as_str();
            if word(i, name) && op(i + 1, "|") && word(i + 2, name) && op(i + 3, "&") {
                return true;
            }
        }
    }
    false
}

/// The words and operators of `command` as [`fork_bomb`] reads them, each
/// with whether it is an operator: `;`, `&`, `|`, `(`, `)`, `{`, `}` outside
/// quotes (`||` and `&&` one each). A quoted part stays in its word, quotes
/// included, so it never reads as a name or an operator.
fn shell_tokens(command: &str) -> Vec<(String, bool)> {
    let mut tokens: Vec<(String, bool)> = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                word.push(c);
                if c == q {
                    quote = None;
                } else if c == '\\'
                    && q == '"'
                    && let Some(next) = chars.next()
                {
                    word.push(next);
                }
            }
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.push(c);
            }
            None if c == '\\' => {
                word.push(c);
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            None if c.is_whitespace() || ";&|(){}".contains(c) => {
                if !word.is_empty() {
                    tokens.push((std::mem::take(&mut word), false));
                }
                if c.is_whitespace() {
                    continue;
                }
                match tokens.last_mut() {
                    Some((last, true)) if (c == '|' || c == '&') && *last == c.to_string() => {
                        last.push(c)
                    }
                    _ => tokens.push((c.to_string(), true)),
                }
            }
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        tokens.push((word, false));
    }
    tokens
}

/// A path with each run of slashes as one: `//etc/x` and `/etc//x` are
/// `/etc/x`.
fn single_slashes(target: &str) -> String {
    let mut t = String::with_capacity(target.len());
    for c in target.trim().chars() {
        if c != '/' || !t.ends_with('/') {
            t.push(c);
        }
    }
    t
}

/// The system folder `target` lies in.
fn system_path(target: &str) -> Option<String> {
    let t = single_slashes(target);
    const SYSTEM: [&str; 9] = [
        "/etc", "/usr", "/bin", "/sbin", "/boot", "/lib", "/var", "/dev", "/proc",
    ];
    for p in SYSTEM {
        if t == p || t.starts_with(&format!("{p}/")) {
            return Some(p.to_string());
        }
    }
    None
}

/// The rest of a `$'…'` word after its opening quote, added to `buf` as
/// the shell reads it: `\n`, `\x72`, `\162` and the like decoded, up to
/// the closing quote (`\'` is not one). `false` when the quote never
/// closes.
fn ansi_c_quoted(chars: &mut Cursor<'_>, buf: &mut String) -> bool {
    // Up to `max` digits in `radix`; `None` when there is none.
    fn number(chars: &mut Cursor<'_>, radix: u32, max: usize) -> Option<u32> {
        let mut value = 0u32;
        let mut digits = 0usize;
        while digits < max
            && let Some(digit) = chars.peek().and_then(|c| c.to_digit(radix))
        {
            value = value.saturating_mul(radix).saturating_add(digit);
            chars.next();
            digits += 1;
        }
        (digits > 0).then_some(value)
    }
    // A NUL ends the word for the shell: what follows it inside the quotes
    // is dropped (`$'rm\0x'` is `rm`).
    let mut ended = false;
    while let Some(c) = chars.next() {
        let decoded = match c {
            '\'' => return true,
            '\\' => match chars.peek().copied() {
                None => return false,
                Some('0'..='7') => number(chars, 8, 3),
                Some(escape) => {
                    chars.next();
                    match escape {
                        'n' => Some(0x0a),
                        't' => Some(0x09),
                        'r' => Some(0x0d),
                        'a' => Some(0x07),
                        'b' => Some(0x08),
                        'e' | 'E' => Some(0x1b),
                        'f' => Some(0x0c),
                        'v' => Some(0x0b),
                        'x' => number(chars, 16, 2),
                        'u' => number(chars, 16, 4),
                        'U' => number(chars, 16, 8),
                        // `\cX`: a control character.
                        'c' => chars.next().map(|x| x as u32 & 0x1f),
                        // `\\`, `\'`, `\"`, `\?`.
                        other => Some(other as u32),
                    }
                }
            },
            _ => Some(c as u32),
        };
        match decoded {
            Some(0) => ended = true,
            Some(code) if !ended => buf.extend(char::from_u32(code)),
            _ => {}
        }
    }
    false
}

/// `text` with each `$'…'` in it as bash reads one (`$'\x2eoscar'` is
/// `.oscar`), whatever stands around it: for a text that is searched for
/// a name with no trust in its quotes, not read as a line. One that never
/// closes is the characters it is.
pub(crate) fn ansi_c_decoded(text: &str) -> String {
    let all: Vec<char> = text.chars().collect();
    let mut chars = Cursor::new(&all);
    let mut out = String::with_capacity(text.len());
    while let Some(c) = chars.next() {
        if c != '$' || chars.peek() != Some(&'\'') {
            out.push(c);
            continue;
        }
        let from = chars.at;
        chars.next();
        let mut word = String::new();
        match ansi_c_quoted(&mut chars, &mut word) {
            true => out.push_str(&word),
            false => {
                chars.rewind(from);
                out.push(c);
            }
        }
    }
    out
}

/// Which shell reads a line. They differ in one quote: bash decodes
/// `$'…'`, and `sh` (dash, where commands sent to a container or another
/// machine often run) has no such thing: there the `$` is a character and
/// an ordinary `'…'` follows, which ends at the first `'`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shell {
    Bash,
    Sh,
}

/// The way a line is read (see `Policy::evaluate_as`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// As the shell reads it. A substitution inside double quotes and one
    /// in backticks has quotes of its own; `<<` is a here-document, and a
    /// shift inside arithmetic (`$(( … ))`, `(( … ))`, `$[ … ]`) and
    /// `${ … }`.
    Exact,
    /// The same, with `<<` a here-document wherever it stands: `sh` has
    /// no `(( … ))` and no `$[ … ]`, and where arithmetic ends is not
    /// always what it looks.
    HereDocuments,
    /// As this policy read lines before it read them as the shell does: a
    /// `"` ends at the next `"` whatever stands between them, a backtick
    /// is a character, a `#` starts a comment wherever a word starts, and
    /// a `<<` with `((` or `$[` in front of it on its line is no
    /// here-document. (Then, a `((` or `$[` anywhere in the text meant no
    /// here-document at all; one that stands in the lines of a document,
    /// or on another line, says nothing about a `<<`.) Wrong in places,
    /// and kept as a second reading: what it found dangerous stays so.
    AsBefore,
}

/// The characters of a line, and how far the reader has come.
#[derive(Clone)]
struct Cursor<'a> {
    all: &'a [char],
    at: usize,
    /// How often the end of something was looked for in vain, to the end
    /// of the text. After [`DOUBTS`] of those such an opening is read as
    /// the characters it is, so a text of nothing but openings is not
    /// read once for each of them.
    doubts: usize,
    /// How many substitutions and `${…}` inside double quotes the reader
    /// is in, one inside the other.
    depth: usize,
    /// The lines of a here-document that `cat` or `tee` only prints may
    /// be left as the text they are (see [`Heredoc::text`]). Off for a
    /// text whose output is used as a command, and for one where `cat`
    /// may be something else.
    texts: bool,
    /// Where `((` and `$[` stand in the text (the second character of
    /// each), and where its lines end, once that was asked for (see
    /// [`arithmetic_before`](Self::arithmetic_before)). Every reader of
    /// the same text shares what was found, the ones that read ahead in
    /// it included.
    openers: std::rc::Rc<std::cell::OnceCell<(Vec<usize>, Vec<usize>)>>,
}

/// How many openings that never close are followed to the end of the text.
const DOUBTS: usize = 32;

/// How deep substitutions inside double quotes are read, one inside the
/// other. Deeper than a person writes: such a line is dangerous as it
/// stands (see [`Read::too_deep`]).
const NESTING: usize = 48;

impl Iterator for Cursor<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        let c = self.all.get(self.at).copied()?;
        self.at += 1;
        Some(c)
    }
}

impl<'a> Cursor<'a> {
    fn new(all: &'a [char]) -> Self {
        Self {
            all,
            at: 0,
            doubts: 0,
            depth: 0,
            texts: false,
            openers: std::rc::Rc::default(),
        }
    }

    /// Whether `((` or `$[` stands in front of `at` on its line: a `<<`
    /// there may be a shift, whatever this reader took it for. The text
    /// is searched once, wherever in it this is asked, and in whatever
    /// order.
    fn arithmetic_before(&mut self, at: usize) -> bool {
        let at = at.min(self.all.len());
        let all = self.all;
        let (openers, line_ends) = self.openers.get_or_init(|| {
            let mut openers = Vec::new();
            let mut line_ends = Vec::new();
            for (i, c) in all.iter().enumerate() {
                match (i.checked_sub(1).map(|prev| all[prev]), c) {
                    (_, '\n') => line_ends.push(i),
                    (Some('('), '(') | (Some('$'), '[') => openers.push(i),
                    _ => {}
                }
            }
            (openers, line_ends)
        });
        // The last of them in front of `at`, and whether a line ends
        // between it and `at`.
        let Some(opener) = openers[..openers.partition_point(|i| *i < at)].last() else {
            return false;
        };
        line_ends[..line_ends.partition_point(|i| *i < at)]
            .last()
            .is_none_or(|line_end| line_end < opener)
    }

    fn peek(&self) -> Option<&char> {
        self.all.get(self.at)
    }

    fn next_if(&mut self, wanted: impl FnOnce(&char) -> bool) -> Option<char> {
        let c = self.peek().copied().filter(wanted)?;
        self.at += 1;
        Some(c)
    }

    fn next_if_eq(&mut self, wanted: &char) -> Option<char> {
        self.next_if(|c| c == wanted)
    }

    /// Step over a backslash at the end of a line, and the end of that
    /// line: outside single quotes and comments the shell takes both
    /// away before it reads anything else, so what follows a character is
    /// what follows it on the next line (`$`, backslash, newline, `(` is
    /// `$(`).
    fn join_lines(&mut self) {
        while self.all.get(self.at) == Some(&'\\') && self.all.get(self.at + 1) == Some(&'\n') {
            self.at += 2;
        }
    }

    /// The text from `from` up to `to`.
    fn text(&self, from: usize, to: usize) -> String {
        let to = to.min(self.all.len());
        work(1 + (to - from.min(to)) / PER_STEP);
        self.all[from.min(to)..to].iter().collect()
    }

    /// [`matching`] in this text, as long as there is doubt to spare.
    fn matching(&mut self, from: usize, open: char, close: char) -> Option<usize> {
        if self.doubts >= DOUBTS || out_of_work() {
            return None;
        }
        let found = matching(self.all, from, open, close);
        work(1 + found.unwrap_or(self.all.len()).saturating_sub(from) / PER_STEP);
        self.doubts += usize::from(found.is_none());
        found
    }

    /// Go back to `to`, to read on from there what was taken for the
    /// inside of something that never closes. Not when that happened too
    /// often: the reader then stays at the end of the text.
    fn rewind(&mut self, to: usize) {
        if self.doubts < DOUBTS {
            self.doubts += 1;
            // What is read once more.
            work(self.at.saturating_sub(to) / PER_STEP);
            self.at = to;
        }
    }
}

/// Where the `open` in front of `from` closes: the place of its `close`,
/// with pairs inside it counted and quotes, backticks and backslashes read
/// as the shell reads them. `None` when it never closes.
fn matching(all: &[char], from: usize, open: char, close: char) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = from;
    while i < all.len() {
        let c = all[i];
        match c {
            '\\' => i += 1,
            '\'' | '"' | '`' => {
                // Up to the same character again; inside `"…"` and
                // backticks a backslash takes the next one.
                i += 1;
                loop {
                    match all.get(i) {
                        None => return None,
                        Some(d) if *d == c => break,
                        Some('\\') if c != '\'' => i += 2,
                        Some(_) => i += 1,
                    }
                }
            }
            // A `${…}` ends at the first `}`: only another `${` opens one
            // inside it.
            _ if c == open && (open != '{' || (i > 0 && all[i - 1] == '$')) => depth += 1,
            _ if c == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Whether the `(` at `at` opens a substitution: `$(`, `<(` or `>(`, the
/// character in front of it not taken by a backslash.
fn substitution_opens(all: &[char], at: usize) -> bool {
    at.checked_sub(1)
        .is_some_and(|prev| matches!(all[prev], '$' | '<' | '>'))
        && !at.checked_sub(2).is_some_and(|prev| all[prev] == '\\')
}

/// How many `)` after the end of a substitution with `case` in it are
/// tried as its end (see [`case_ends`]).
const CASE_ENDS: usize = 8;

/// A net under the reader of `case … esac`: the `)` after a pattern closes
/// nothing, and where a `case` is one is not always certain (it is read as
/// none where that is in doubt). So a substitution with the word `case` in
/// it, taken to end at `end`, is also read as ending at each of the next
/// `)` of the text, and at the end of the line the last of them stands in:
/// what it would run then is judged as well, and the strictest counts.
/// Nothing for a substitution without that word.
fn case_ends(chars: &Cursor<'_>, start: usize, end: usize) -> Vec<String> {
    let all = chars.all;
    let end = end.min(all.len());
    let body = &all[start.min(end)..end];
    let letter = |c: &char| c.is_alphanumeric() || *c == '_';
    let named = body.windows(4).enumerate().any(|(at, word)| {
        word == ['c', 'a', 's', 'e']
            && at.checked_sub(1).is_none_or(|prev| !letter(&body[prev]))
            && body.get(at + 4).is_none_or(|next| !letter(next))
    });
    if !named || out_of_work() {
        return Vec::new();
    }
    let mut ends: Vec<usize> = all
        .iter()
        .enumerate()
        .skip(end + 1)
        .filter(|(_, c)| **c == ')')
        .map(|(at, _)| at)
        .take(CASE_ENDS)
        .collect();
    let last = ends.last().copied().unwrap_or(end);
    let line = all
        .iter()
        .enumerate()
        .skip(last + 1)
        .find(|(_, c)| **c == '\n')
        .map_or(all.len(), |(at, _)| at);
    if line > last + 1 {
        ends.push(line);
    }
    work(line.saturating_sub(end) / PER_STEP);
    ends.into_iter().map(|to| chars.text(start, to)).collect()
}

/// The text between backticks as the shell runs it: one backslash comes
/// off in front of `` ` ``, `\` and `$` (and of `"`, for backticks inside
/// double quotes), so backticks nested with `` \` `` are read too.
fn backtick_body(raw: &str, in_double: bool) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        let escapes = |next: &char| matches!(next, '`' | '\\' | '$') || (in_double && *next == '"');
        match c {
            '\\' => match chars.next_if(escapes) {
                Some(next) => out.push(next),
                None => out.push(c),
            },
            _ => out.push(c),
        }
    }
    out
}

/// A here-document: `<<EOF` and the lines up to `EOF`.
#[derive(Debug, Clone)]
struct Heredoc {
    /// The segment of the program it is the input of.
    program: Option<usize>,
    /// It is the standard input: no other number stands in front of the
    /// `<<` (`3<<EOF`).
    input: bool,
    /// The segments its lines make, read as commands.
    lines: std::ops::Range<usize>,
    body: String,
    /// The word after `<<` was quoted: the shell expands nothing in the
    /// lines.
    literal: bool,
    /// That word is written plainly: where the document ends is certain.
    plain: bool,
    /// The line that ends it was found.
    ended: bool,
    /// `((` or `$[` stands in front of the `<<` on its line, or the reader
    /// no longer looks for where arithmetic ends: this may be a shift, and
    /// its lines commands.
    doubtful: bool,
    /// Its lines are text and nothing else: `cat` or `tee` prints them or
    /// writes them to a file, where it ends is certain, and nothing in the
    /// command makes `cat` another program or runs what it prints. They
    /// are not read as commands; with a quoted word after `<<` nothing in
    /// them is read at all, with a plain one only what the shell
    /// substitutes (`$( … )`, backticks). Or `git` reads them as a
    /// message ([`message`](Self::message)).
    text: bool,
    /// Its lines are text because `git` reads them as a message (`git
    /// commit -F - <<'EOF'`, see [`message_from_input`]): the word after
    /// `<<` is quoted, and no pipe feeds `git`. Where what `git` prints
    /// goes makes no command of them.
    message: bool,
    /// Where its lines stand in the command, in characters.
    at: std::ops::Range<usize>,
}

/// What stands between a command and the one in front of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Link {
    /// Nothing that ties them: the start of the text, `;`, a new line,
    /// the `&` that puts a list in the background.
    Start,
    /// `&&`.
    And,
    /// `||`.
    Or,
    /// `|`, `|&`.
    Pipe,
}

/// A command line as a shell reads it.
#[derive(Debug, Clone, Default)]
struct Read {
    parsed: ParsedCommand,
    /// A `$'…'` was read, or a `'` inside `"${…}"`: `sh` reads the line
    /// otherwise (see [`Shell`]).
    sh_differs: bool,
    /// The program segments a pipe feeds (`… | sh`).
    fed: Vec<usize>,
    /// A command takes its input from a descriptor with the other sign
    /// (`0>&3`).
    input_replaced: bool,
    heredocs: Vec<Heredoc>,
    /// The program segments whose name has a backslash inside (`l\s`).
    escaped: Vec<usize>,
    /// What runs inside `$( … )`, backticks, `<( … )` and `>( … )`: each a
    /// command line of its own, outermost only (the ones inside are found
    /// when it is read).
    bodies: Vec<String>,
    /// Where those stand in the line, in characters.
    spans: Vec<std::ops::Range<usize>>,
    /// A `<<` inside arithmetic was read as a shift, with lines after it:
    /// were it a here-document, they would be its text.
    shift: bool,
    /// Reading a substitution to its end: the `)` that closes it was found.
    closed: bool,
    /// Substitutions inside double quotes are nested deeper than the
    /// reader follows them ([`NESTING`]): not a line this policy reads.
    too_deep: bool,
    /// Something in the line is read otherwise than before
    /// ([`Way::AsBefore`]): a substitution inside double quotes, backticks,
    /// a `#` that is or is not a comment, a shift, the end of a
    /// here-document. Not for what stands in the lines of a here-document
    /// that are text ([`Heredoc::text`]).
    renewed: bool,
    /// A `<<` read as a here-document may be a shift
    /// ([`Heredoc::doubtful`]).
    doubt: bool,
    /// The words that hold the text a `$(cat <<'EOF' … EOF)` prints,
    /// read as that text (`git commit -m "$(cat <<'EOF' … EOF)"`, `x=$(cat
    /// <<'EOF' … EOF)`, see `Reader::substituted`): the program segment,
    /// and which of its words, the program counted.
    posted: Vec<(usize, usize)>,
    /// The words with a `$` or a backtick in them that the shell leaves
    /// as it is: every one of them stands in single quotes, behind a
    /// backslash, or in such a text. What the word says is what the
    /// command gets (`x='echo $HOME'`). Counted like
    /// [`posted`](Self::posted).
    literal: Vec<(usize, usize)>,
    /// A parenthesis opens inside a word, outside quotes: an array
    /// (`x=(`), a pattern (`@(a|b)`), a function (`f()`). The words up to
    /// where it closes are a list, whatever commands they read as, and
    /// what is made of a list is not known (`eval "${x[@]}"`): no message
    /// in such a line is read as text.
    listed: bool,
    /// The value of a variable was read as the text a `$(cat <<'EOF' …
    /// EOF)` prints, and a command follows it (`x=… cmd`): no such value
    /// is read as text.
    valued: bool,
    /// The program segments that a `|`, `&&`, `||` or `&` joins to
    /// another: whether such a command runs, and in which shell, is for
    /// the line to decide when it runs (`test -f x && a=1`, `a=1 | cat`,
    /// `a=1 &`).
    joined: Vec<usize>,
    /// The parentheses that stand outside quotes in the words of the
    /// program segments, in the order they are written (see [`Parens`]):
    /// those are the shell's own, where `echo ")"` and `grep '(a|b'` have
    /// characters.
    parens: Vec<Parens>,
    /// The runs of program segments that a shell of their own runs,
    /// start to end: a command that feeds a pipe (`a | …`, with the
    /// compound command it ends when it ends one), and the commands a
    /// `&` puts in the background (`a && b &`). Where such a run moves
    /// to is over when it ends.
    apart: Vec<std::ops::Range<usize>>,
    /// The program segments that stand right behind a `|`: the command
    /// that starts there, simple or compound, runs in a shell of its own.
    piped: Vec<usize>,
    /// The segments the lines of each here-document make, the ones in the
    /// lines of another included: whatever runs them is not the shell
    /// that runs the line.
    documents: Vec<std::ops::Range<usize>>,
    /// The segments that are lines of a here-document of
    /// [`heredocs`](Self::heredocs), as runs that do not meet, in order
    /// (see [`settle`](Self::settle)).
    lines: Vec<std::ops::Range<usize>>,
    /// The program segments that stand right behind a `&&`, with nothing
    /// but that between them and the command before: such a command runs
    /// only when the one before it did what it was asked (`cd a && make`).
    after_and: Vec<usize>,
    /// The program segments that stand right behind a `||`: such a
    /// command is passed over when the one before it did what it was
    /// asked, and what follows it runs all the same (`a || cd x && b`).
    after_or: Vec<usize>,
    /// The redirect segments that stand behind `&>` or `&>>`: each is
    /// the redirect of the command in front of it, whose words the `&`
    /// ended (`make &> log`). Every other redirect segment stands in
    /// front of the command it belongs to.
    behind: Vec<usize>,
    /// The redirect segments of commands that are a redirect and no
    /// program (`> file`, which empties the file), each with whether the
    /// command stands right behind a `&&`.
    bare: Vec<(usize, bool)>,
}

/// The parentheses outside quotes in one word of a program segment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Parens {
    segment: usize,
    /// Which word, the program counted; `usize::MAX` for the target of a
    /// redirect, which is no word of the command.
    word: usize,
    opens: u32,
    closes: u32,
}

impl Parens {
    /// How many parentheses the word opens and how many it closes, beyond
    /// those it closes or opens itself (`$(date)` none, `(cd` one, `x)`
    /// one).
    fn net(&self) -> (usize, usize) {
        (
            self.opens.saturating_sub(self.closes) as usize,
            self.closes.saturating_sub(self.opens) as usize,
        )
    }
}

/// A compound command of the shell, as far as where a line stands goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Compound {
    /// `{ …; }`.
    Group,
    /// `if`, `while`, `until`, `for`, `select`: what is in it may or may
    /// not run.
    Branch,
    /// `case`: the same, and the `)` after each pattern closes nothing.
    Case,
}

/// What one of the shell's own words at the start of a simple command
/// does to the compound commands around it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Open(Compound),
    /// `else`, `elif`: another branch of the same `if`.
    Other,
    /// The pattern of a `case` arm (`a)`, `(a)`): its parentheses are no
    /// shell's, and another arm begins.
    Arm,
    Close(Compound),
}

/// Whether `word` may be the name in the header of a function, as far as
/// telling a header from a command goes.
fn function_name(word: &str) -> bool {
    !word.is_empty() && !word.contains(['$', '`', '=', '(', ')', '{', '}', '"', '\''])
}

/// The [`Step`]s of a simple command, each with the word that makes it:
/// the shell's own words in front of what the command runs (`{`, `if`,
/// `then`, `!`, `(`, the header of a function), also one behind the other
/// (`{ if x`, `then if y`, `( while z`), and the word that ends a compound
/// command where a command starts (`fi`, `done`, `esac`, `}`, with the `)`
/// of a subshell behind it or without: `esac)`).
///
/// `parens`: the parentheses outside quotes in these words. `in_case`: the
/// command stands where a pattern of a `case` may (`b) cmd`, `done) cmd`).
fn compound_steps(
    program: &str,
    args: &[String],
    parens: &[Parens],
    in_case: bool,
) -> Vec<(usize, Step)> {
    compound_walk(program, args, parens, in_case).0
}

/// [`compound_steps`], and the word the command starts at behind the
/// shell's own words: the one a program's name stands at (`cd` in `{ cd
/// x`, in `a) cd x`, in `f() { cd x`), or the shell's word that is all
/// there is (`for`, `fi`, `}`). The number of words where there is none
/// (`then`, `{`).
fn compound_walk(
    program: &str,
    args: &[String],
    parens: &[Parens],
    in_case: bool,
) -> (Vec<(usize, Step)>, usize) {
    let word = |at: usize| match at {
        0 => Some(program),
        _ => args.get(at - 1).map(String::as_str),
    };
    // A `)` at the end of a word is the shell's when it stands outside
    // quotes. The parentheses of a word are looked up: they come in the
    // order of the words.
    let of = |at: usize| {
        parens[parens.partition_point(|known| known.word < at)..]
            .iter()
            .take_while(move |known| known.word == at)
    };
    let closes = |at: usize| of(at).map(|known| known.closes).sum::<u32>();
    let opens = |at: usize| of(at).map(|known| known.opens).sum::<u32>();
    let mut out = Vec::new();
    let mut at = 0usize;
    // The pattern of a later arm, in front of its first command.
    if in_case {
        let bare = program.trim_start_matches('(');
        let lead = (program.len() - bare.len()) as u32;
        if bare.ends_with(')')
            && bare.trim_end_matches(')') != "esac"
            && !bare.contains(['$', '`'])
            && closes(0) >= 1
            && lead <= 1
            && opens(0) == lead
        {
            out.push((0, Step::Arm));
            at = 1;
        }
    }
    while let Some(raw) = word(at) {
        // Behind the parenthesis that opens a subshell or a substitution
        // (`(if`, `x=$(case`), a command starts.
        let bare = match opens(at) > closes(at) {
            true => raw.rsplit('(').next().unwrap_or(raw),
            false => raw.trim_start_matches('('),
        };
        match bare {
            "" | "!" | "then" | "do" => at += 1,
            "{" => {
                out.push((at, Step::Open(Compound::Group)));
                at += 1;
            }
            "time" => {
                at += 1;
                while word(at).is_some_and(|option| option == "-p" || option == "--") {
                    at += 1;
                }
            }
            "else" | "elif" => {
                out.push((at, Step::Other));
                at += 1;
            }
            "if" | "while" | "until" => {
                out.push((at, Step::Open(Compound::Branch)));
                at += 1;
            }
            "for" | "select" => {
                out.push((at, Step::Open(Compound::Branch)));
                break;
            }
            "case" => {
                out.push((at, Step::Open(Compound::Case)));
                // The pattern of its first arm stands behind `in`, and
                // the first command of that arm behind the pattern.
                let Some(after) = (at + 1..=args.len()).find(|i| word(*i) == Some("in")) else {
                    break;
                };
                let Some(pattern) = (after + 1..=args.len())
                    .find(|i| word(*i).is_some_and(|w| w.ends_with(')')) && closes(*i) >= 1)
                else {
                    break;
                };
                out.push((pattern, Step::Arm));
                at = pattern + 1;
            }
            // The header of a function: its body follows.
            "function" => {
                at += 2;
                at += header_parentheses(&args[(at - 1).min(args.len())..]);
            }
            _ if bare
                .split_once("()")
                .is_some_and(|(name, glued)| function_name(name) && matches!(glued, "" | "{")) =>
            {
                if bare.ends_with('{') {
                    out.push((at, Step::Open(Compound::Group)));
                }
                at += 1;
            }
            _ if function_name(bare) && header_parentheses(&args[at.min(args.len())..]) > 0 => {
                at += 1 + header_parentheses(&args[at.min(args.len())..]);
            }
            _ => {
                // What ends a compound command, where a command starts.
                let ended = bare.trim_end_matches(')');
                if ended.len() == bare.len() || closes(at) >= 1 {
                    match ended {
                        "fi" | "done" => out.push((at, Step::Close(Compound::Branch))),
                        "esac" => out.push((at, Step::Close(Compound::Case))),
                        "}" => out.push((at, Step::Close(Compound::Group))),
                        _ => {}
                    }
                }
                break;
            }
        }
    }
    (out, at.min(args.len() + 1))
}

/// A parenthesis or a `case` around the simple commands of a line, for
/// which shell runs each of them (see [`placed`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mark {
    /// A parenthesis opens. `true`: one that stands where a command
    /// starts (`(cd x`, `( `, `((`), so what it holds runs in a shell of
    /// its own, or is arithmetic, and moves the shell around it nowhere.
    /// `false`: one inside a word (`x=(a`, `@(a|b)`, `$((`): the words up
    /// to where it closes are a list and no commands.
    Opens(bool),
    /// One closes.
    Closes,
    /// A `case` opens: a `)` in it may end a pattern and close nothing.
    Case,
    /// `esac`.
    Esac,
    /// A loop opens (`while`, `until`, `for`, `select`): what is in it
    /// may run again, behind what follows it in the loop.
    Loop,
    /// `done`.
    Done,
    /// An `if` opens: what is in it may not run.
    If,
    /// `fi`.
    Fi,
}

/// One simple command of a line, with what the line says of the shell
/// that runs it (see [`placed`]).
#[derive(Debug, Clone, Default)]
pub(crate) struct Placed {
    /// Its words, the program first.
    pub words: Vec<String>,
    /// Which segment of the line it is.
    pub segment: usize,
    /// The word the command starts at, behind the shell's own words
    /// ([`compound_walk`]).
    pub start: usize,
    /// What its words open and close, in the order they stand: the ones
    /// in front of where the command starts, and the ones behind.
    pub before: Vec<Mark>,
    pub after: Vec<Mark>,
    /// It stands right behind a `&&`, a `||`, a `|`.
    pub after_and: bool,
    pub after_or: bool,
    pub piped: bool,
    /// It is a line of a here-document: whatever that feeds runs it.
    pub document: bool,
    /// A here-document whose lines are read as commands feeds it.
    pub feeds: bool,
    /// It stands in a function of the line: it runs where that is
    /// called.
    pub in_function: bool,
    /// The name of that function, where the line says it: `"$@"` and
    /// `$1` in there are what the line calls it with.
    pub function: Option<std::rc::Rc<str>>,
    /// The files its redirects write (`> file`, `2>> file`, `&> file`):
    /// not `/dev/null`, not a descriptor (`>&2`).
    pub redirects: Vec<String>,
    /// The files that the redirects with no program behind it write (`cd
    /// x && > file`), each with whether it stands right behind a `&&`:
    /// they run where this command leaves the line, inside whatever its
    /// words close.
    pub bare: Vec<(String, bool)>,
    /// Its words, or the redirects in front of it, have parentheses that
    /// are not among [`before`](Self::before) and [`after`](Self::after):
    /// quoted ones, those of arithmetic (`(( … ))`), any the reader did
    /// not take for the shell's own. Whether one of them opens or closes
    /// a shell is then not known.
    pub unsure: bool,
    /// A parenthesis that closes stands behind one of its words
    /// (`make)`): a redirect written behind that is the redirect of the
    /// shell that closes (`(cd a && make) > log`), not the command's.
    pub closes_behind_word: bool,
}

/// The simple commands of a line with what is around them.
#[derive(Debug, Clone, Default)]
pub(crate) struct Placing {
    pub commands: Vec<Placed>,
    /// The files the redirects of a line with no program at all write
    /// (`> file`).
    pub redirects: Vec<String>,
    /// Each redirect segment of the line with the command (by its place
    /// in [`commands`](Self::commands)) whose it is, and whether it is
    /// one with no program behind that command (see [`Placed::bare`]).
    /// The number of commands for one with no command behind it.
    pub owners: Vec<(usize, usize, bool)>,
    /// A function of the line has a `cd`, `pushd` or `popd` in it, or the
    /// line gives one of those names another meaning (a function, an
    /// alias): where a command of the line stands is not what the `cd`s
    /// in front of it say.
    pub moved_otherwise: bool,
    /// The text of each here-document of a line that reads its input
    /// into a variable (`read`, `mapfile`, `readarray`), with the
    /// segment of the command it feeds: what such a variable holds.
    pub bodies: Vec<(usize, String)>,
}

/// How much of a here-document is kept as what a variable may hold (see
/// [`Placing::bodies`]).
const BODY_BYTES: usize = 16 * 1024;

/// The simple commands of `command` as [`parse_lines`] reads them, each
/// with what `reads` needs to follow the folder the line stands in: the
/// parentheses outside quotes around it, what ties it to the command in
/// front of it, and whether it is a line of a here-document. `captured`
/// as for [`parse_lines`].
pub(crate) fn placed(command: &str, captured: bool) -> Placing {
    placing(read(command, Shell::Bash, Way::Exact, !captured), command)
}

/// Whether a line may move to another folder at all, which most do not:
/// by what it says as the shell reads it (`c''d`, `c\d`, `c$""d`), and by
/// its words as the reader took them (`$'c\x64'`, a `cd` in a text the
/// shell runs: `eval 'cd x'`, `source /dev/stdin <<< 'cd x'`), never by
/// its characters alone. A program whose name the shell works out may be
/// `cd` (`{cd,} x`, `$go x`, `builtin c{d,} x`).
fn may_move(command: &str, segments: &[Segment]) -> bool {
    let said = reads::spelled(command, &[]);
    ["cd", "pushd", "popd"]
        .iter()
        .any(|name| said.contains(name))
        || segments.iter().any(|segment| match segment {
            Segment::Program { program, args } => {
                odd_program(program, args)
                    || std::iter::once(program).chain(args).any(|word| {
                        word.contains("cd") || word.contains("pushd") || word.contains("popd")
                    })
            }
            Segment::Redirect { .. } => false,
        })
}

/// [`placed`] for a line that is read already.
fn placing(read: Read, command: &str) -> Placing {
    // Where a line stands is followed only where it moves at all, which
    // most lines do not: what that needs is not worked out for the rest.
    // By what the line says as the shell reads it (`c''d`, `c\d`).
    // And by its words as the reader took them: never by its characters
    // alone. A program whose name the shell works out may be `cd`.
    let moves = may_move(command, &read.parsed.segments);
    let functions = match moves {
        true => Functions::of(command, &read.parsed.segments),
        false => Functions::default(),
    };
    let renamed = ["cd", "pushd", "popd"]
        .iter()
        .any(|name| functions.known.contains_key(*name) || functions.aliases.contains_key(*name));
    let moved_otherwise = renamed || functions.moves(&read.parsed.segments);
    let feeds: std::collections::HashSet<usize> = read
        .heredocs
        .iter()
        .filter(|heredoc| !heredoc.lines.is_empty())
        .filter_map(|heredoc| heredoc.program)
        .collect();
    let reads_input = ["read", "mapfile", "readarray"]
        .iter()
        .any(|name| command.contains(name));
    let bodies: Vec<(usize, String)> = match reads_input {
        true => read
            .heredocs
            .iter()
            .filter_map(|heredoc| {
                let mut end = heredoc.body.len().min(BODY_BYTES);
                while !heredoc.body.is_char_boundary(end) {
                    end -= 1;
                }
                Some((heredoc.program?, heredoc.body[..end].to_string()))
            })
            .collect(),
        false => Vec::new(),
    };
    // Each function of the line by where it stands, for the commands in
    // it.
    let mut bodies_of: Vec<(std::ops::Range<usize>, std::rc::Rc<str>)> = functions
        .defined
        .iter()
        .flat_map(|(name, runs)| {
            let name: std::rc::Rc<str> = std::rc::Rc::from(name.as_str());
            runs.iter().map(move |run| (run.clone(), name.clone()))
        })
        .collect();
    bodies_of.sort_by_key(|(run, _)| run.start);
    let mut region = 0usize;
    let mut paren = 0usize;
    // The compound commands that are open, and whether each is a `case`:
    // followed as `Reader::note_levels` follows them, for the patterns
    // of a `case`.
    let mut levels: Vec<bool> = Vec::new();
    let mut unkept = 0usize;
    let mut commands: Vec<Placed> = Vec::new();
    let mut redirects = Vec::new();
    let mut owners: Vec<(usize, usize, bool)> = Vec::new();
    // What a word opens and closes by its characters alone: the
    // parentheses it has more of one kind than of the other.
    let written = |word: &str| {
        let net = word.bytes().fold(0i64, |net, byte| match byte {
            b'(' => net + 1,
            b')' => net - 1,
            _ => net,
        });
        (net.max(0) as usize, (-net).max(0) as usize)
    };
    // Those of the redirects in front of the command being read.
    let mut front = (0usize, 0usize);
    let Read {
        parsed,
        parens: all,
        piped,
        after_and,
        after_or,
        lines,
        behind,
        bare,
        ..
    } = read;
    for (at, segment) in parsed.segments.into_iter().enumerate() {
        let (program, args) = match segment {
            Segment::Program { program, args } => (program, args),
            Segment::Redirect { target, .. } => {
                let (opens, closes) = written(&target);
                let file = target.trim();
                let writes = !file.is_empty() && !writes_no_file(file);
                let alone = bare
                    .binary_search_by_key(&at, |(at, _)| *at)
                    .ok()
                    .map(|found| bare[found].1);
                // Behind `&>`: the redirect of the command before it.
                // With no program: a command of its own behind that one.
                let last = commands.len();
                match commands
                    .last_mut()
                    .filter(|_| noted(&behind, &at) || alone.is_some())
                {
                    Some(before) => {
                        owners.push((at, last - 1, alone.is_some()));
                        before.unsure |= opens + closes > 0;
                        match alone {
                            Some(after_and) if writes => before.bare.push((target, after_and)),
                            None if writes => before.redirects.push(target),
                            _ => {}
                        }
                    }
                    None => {
                        owners.push((at, last, false));
                        front = (front.0 + opens, front.1 + closes);
                        if writes {
                            redirects.push(target);
                        }
                    }
                }
                continue;
            }
        };
        while all.get(paren).is_some_and(|known| known.segment < at) {
            paren += 1;
        }
        let from = paren;
        while all.get(paren).is_some_and(|known| known.segment == at) {
            paren += 1;
        }
        let parens = &all[from..paren];
        while functions
            .regions
            .get(region)
            .is_some_and(|body| body.end <= at)
        {
            region += 1;
        }
        let before_run = lines.partition_point(|run| run.end <= at);
        let mut placed = Placed {
            words: Vec::new(),
            segment: at,
            start: 0,
            before: Vec::new(),
            after: Vec::new(),
            after_and: noted(&after_and, &at),
            after_or: noted(&after_or, &at),
            piped: noted(&piped, &at),
            document: lines.get(before_run).is_some_and(|run| run.start <= at),
            feeds: feeds.contains(&at),
            in_function: functions
                .regions
                .get(region)
                .is_some_and(|body| body.start <= at),
            function: {
                let behind = bodies_of.partition_point(|(run, _)| run.start <= at);
                bodies_of[..behind]
                    .iter()
                    .rev()
                    .take(4)
                    .find(|(run, _)| run.contains(&at))
                    .map(|(_, name)| name.clone())
            },
            redirects: std::mem::take(&mut redirects),
            bare: Vec::new(),
            unsure: false,
            closes_behind_word: false,
        };
        // The parentheses its words have by their characters, and the
        // ones the reader noted for it: the pattern of a `case` arm has
        // its own, which close nothing.
        let mut texts = std::mem::take(&mut front);
        let mut marked = (0usize, 0usize);
        let mut arms: Vec<usize> = Vec::new();
        if !parens.is_empty() || may_step(&program) {
            let in_case = levels.last().copied().unwrap_or(false);
            let (steps, start) = compound_walk(&program, &args, parens, in_case);
            placed.start = start;
            arms.extend(
                steps
                    .iter()
                    .filter(|(_, step)| *step == Step::Arm)
                    .map(|(word, _)| *word),
            );
            let raw = |word: usize| match word {
                0 => program.as_str(),
                _ => args.get(word - 1).map_or("", String::as_str),
            };
            let open = |levels: &mut Vec<bool>, unkept: &mut usize, case: bool| {
                if levels.len() < Standing::DEPTH {
                    levels.push(case);
                } else {
                    *unkept += 1;
                }
            };
            let close = |levels: &mut Vec<bool>, unkept: &mut usize| {
                if *unkept > 0 {
                    *unkept -= 1;
                } else {
                    levels.pop();
                }
            };
            // In the order of the words, as [`compound_events`] has
            // them: what a word opens, the step it makes, what it closes.
            let (mut known, mut next) = (0usize, 0usize);
            loop {
                let word = match (parens.get(known), steps.get(next)) {
                    (Some(paren), Some((at, _))) => paren.word.min(*at),
                    (Some(paren), None) => paren.word,
                    (None, Some((at, _))) => *at,
                    (None, None) => break,
                };
                let step = steps
                    .get(next)
                    .filter(|(at, _)| *at == word)
                    .map(|(_, step)| *step);
                let front = word <= start;
                let mut closes = 0usize;
                while let Some(paren) = parens.get(known).filter(|paren| paren.word == word) {
                    known += 1;
                    if step == Some(Step::Arm) {
                        continue;
                    }
                    let (opened, closed) = paren.net();
                    // The target of a redirect is written without the
                    // parenthesis behind it (`2>/dev/null)`).
                    if paren.word != usize::MAX {
                        marked = (marked.0 + opened, marked.1 + closed);
                    }
                    // `(cd`, `(`, `((`: nothing but the parentheses in
                    // front of what the word says.
                    let own = front && {
                        let text = raw(word);
                        text.starts_with('(') && !text.trim_start_matches('(').contains('(')
                    };
                    for _ in 0..opened.min(Standing::DEPTH + 1) {
                        match front {
                            true => placed.before.push(Mark::Opens(own)),
                            false => placed.after.push(Mark::Opens(own)),
                        }
                        open(&mut levels, &mut unkept, false);
                    }
                    closes += closed;
                }
                if let Some(step) = step {
                    next += 1;
                    let said = raw(word).trim_start_matches('(');
                    let mark = match step {
                        Step::Open(compound) => {
                            open(&mut levels, &mut unkept, compound == Compound::Case);
                            match compound {
                                Compound::Case => Some(Mark::Case),
                                Compound::Branch
                                    if matches!(said, "while" | "until" | "for" | "select") =>
                                {
                                    Some(Mark::Loop)
                                }
                                Compound::Branch if said == "if" => Some(Mark::If),
                                _ => None,
                            }
                        }
                        Step::Close(compound) => {
                            close(&mut levels, &mut unkept);
                            match compound {
                                Compound::Case => Some(Mark::Esac),
                                Compound::Branch if said.starts_with("done") => Some(Mark::Done),
                                Compound::Branch if said.starts_with("fi") => Some(Mark::Fi),
                                _ => None,
                            }
                        }
                        Step::Other | Step::Arm => None,
                    };
                    if let Some(mark) = mark {
                        match front {
                            true => placed.before.push(mark),
                            false => placed.after.push(mark),
                        }
                    }
                }
                placed.closes_behind_word |= closes > 0 && word >= start && word != usize::MAX;
                for _ in 0..closes.min(Standing::DEPTH + 1) {
                    match word < start {
                        true => placed.before.push(Mark::Closes),
                        false => placed.after.push(Mark::Closes),
                    }
                    if levels.len() + unkept > 0 {
                        close(&mut levels, &mut unkept);
                    }
                }
            }
        }
        placed.words = std::iter::once(program).chain(args).collect();
        if moves {
            for (word, text) in placed.words.iter().enumerate() {
                if !arms.contains(&word) {
                    let (opens, closes) = written(text);
                    texts = (texts.0 + opens, texts.1 + closes);
                }
            }
            placed.unsure = texts != marked;
        }
        commands.push(placed);
    }
    Placing {
        commands,
        redirects,
        owners,
        moved_otherwise,
        bodies,
    }
}

/// How many `)` at the end of `word` close no `(` of the word itself
/// (`$(date)` none, `x)` one, `f(a))` one): the ones that close what
/// opened in front of the word. Counted in one pass, however long the
/// word is.
fn unmatched_closes(word: &str) -> usize {
    let (opens, closes) = word
        .bytes()
        .fold((0usize, 0usize), |(opens, closes), byte| match byte {
            b'(' => (opens + 1, closes),
            b')' => (opens, closes + 1),
            _ => (opens, closes),
        });
    let behind = word.len() - word.trim_end_matches(')').len();
    behind.min(closes.saturating_sub(opens))
}

/// Whether `sorted` (see [`Read::settle`]) holds `wanted`.
fn noted<T: Ord>(sorted: &[T], wanted: &T) -> bool {
    sorted.binary_search(wanted).is_ok()
}

impl Read {
    /// Put what was noted of the segments in order, once the text is
    /// read: each is then looked up in a time that does not grow with
    /// how many there are (see [`noted`]), so a line of a thousand
    /// commands is not looked through a thousand times.
    fn settle(&mut self) {
        self.fed.sort_unstable();
        self.fed.dedup();
        self.escaped.sort_unstable();
        self.joined.sort_unstable();
        self.joined.dedup();
        self.piped.sort_unstable();
        self.after_and.sort_unstable();
        self.after_or.sort_unstable();
        self.behind.sort_unstable();
        self.posted.sort_unstable();
        self.literal.sort_unstable();
        // The segments that are lines of a here-document, as runs that
        // do not meet.
        let mut lines: Vec<std::ops::Range<usize>> = self
            .heredocs
            .iter()
            .map(|heredoc| heredoc.lines.clone())
            .filter(|lines| !lines.is_empty())
            .collect();
        lines.sort_by_key(|lines| (lines.start, std::cmp::Reverse(lines.end)));
        self.lines.clear();
        for run in lines {
            match self.lines.last_mut() {
                Some(last) if run.start <= last.end => last.end = last.end.max(run.end),
                _ => self.lines.push(run),
            }
        }
    }

    /// Whether segment `at` is one of the lines of a here-document that
    /// are read as commands ([`Heredoc::lines`]).
    fn in_a_document(&self, at: usize) -> bool {
        let before = self.lines.partition_point(|run| run.end <= at);
        self.lines.get(before).is_some_and(|run| run.start <= at)
    }

    /// Whether the shell or interpreter at segment `at`, right behind a
    /// `|`, reads a here-document of its own instead of the pipe (`cat x |
    /// python3 - <<'EOF'`): the shell opens that after the pipe, so
    /// nothing of what the pipe brings is left. Only as plainly as that,
    /// for the pipe can be kept beside it:
    ///
    /// - not behind a word of the shell's or a program that runs it (`{
    ///   python3 - <<EOF …; sh; }`), and not in the lines of another
    ///   here-document, which a shell reads that may do otherwise (zsh
    ///   joins the two);
    /// - with no other number for it (`3<<EOF`) and no doubt where it ends;
    /// - with nothing in its lines or its arguments that the shell expands
    ///   first: a substitution there reads the pipe (`<<EOF` with `$(cat)`);
    /// - with no other input and no copy of a descriptor in the line but
    ///   `>&1` and `>&2` (`<&3`, `3>&0`, `exec 3<&0`, `3>/dev/stdin`).
    fn takes_its_document(&self, at: usize, program: &str, args: &[String]) -> bool {
        let base = program.rsplit('/').next().unwrap_or(program);
        let expands = |text: &str| text.contains(['$', '`']);
        let descriptor = |text: &str| {
            ["/dev/std", "/dev/fd", "/proc/"]
                .iter()
                .any(|path| text.contains(path))
        };
        let mut own = self
            .heredocs
            .iter()
            .filter(|heredoc| heredoc.program == Some(at))
            .peekable();
        let only_this = own.peek().is_some()
            && own.all(|heredoc| {
                heredoc.input
                    && heredoc.plain
                    && heredoc.ended
                    && !heredoc.doubtful
                    && (heredoc.literal || !expands(&heredoc.body))
            });
        only_this
            && (SHELLS.contains(&base) || interpreter_options(base).is_some())
            && self.piped.contains(&at)
            && !self.in_a_document(at)
            && !self.input_replaced
            && !args.iter().any(|arg| expands(arg) || arg.starts_with('{'))
            && !self
                .heredocs
                .iter()
                .any(|heredoc| descriptor(&heredoc.body))
            && self
                .parsed
                .segments
                .iter()
                .enumerate()
                .all(|(at, segment)| {
                    self.in_a_document(at)
                        || match segment {
                            Segment::Program { program, args } => {
                                program != "exec"
                                    && !std::iter::once(program)
                                        .chain(args)
                                        .any(|word| word.contains('<') || descriptor(word))
                            }
                            Segment::Redirect { target, .. } => match target.strip_prefix('&') {
                                Some(copied) => matches!(copied, "1" | "2"),
                                None => {
                                    !target.is_empty()
                                        && !descriptor(target)
                                        && !target.contains(['$', '`', '{', '*', '?', '['])
                                }
                            },
                        }
                })
    }

    /// Whether the command may run the lines of a here-document that
    /// `cat` or `tee` prints, so that none of them is only text: it makes
    /// `cat` something else (a function, an alias, another place to look
    /// programs up), or the output goes into a pipe or a process
    /// substitution. Looked for outside the lines that are text.
    ///
    /// Into a pipe: the `cat` or `tee`, or a compound command it stands
    /// in, runs apart from the line ([`Read::apart`]: it feeds a `|`, or
    /// `&` puts it in the background): `cat <<'EOF' | sh`, `{ cat <<'EOF';
    /// } | sh`. A pipe elsewhere in the line takes nothing of what it
    /// prints (`cat > notes.txt <<'EOF' … EOF`, then `git log | head`).
    fn runs_what_it_prints(&self, all: &[char]) -> bool {
        if self.renames() {
            return true;
        }
        let piped = |heredoc: &Heredoc| {
            heredoc
                .program
                .is_none_or(|at| self.apart.iter().any(|run| run.contains(&at)))
        };
        if self
            .heredocs
            .iter()
            .filter(|heredoc| heredoc.text && !heredoc.message)
            .any(piped)
        {
            return true;
        }
        let process = |text: &[char]| text.windows(2).any(|pair| matches!(pair, ['<' | '>', '(']));
        let mut from = 0;
        for heredoc in self.heredocs.iter().filter(|heredoc| heredoc.text) {
            let lines = heredoc.at.start.min(all.len())..heredoc.at.end.min(all.len());
            if lines.start > from && process(&all[from..lines.start]) {
                return true;
            }
            from = from.max(lines.end);
        }
        process(&all[from.min(all.len())..])
    }

    /// Whether the command may make a program something else than its
    /// name says: a function, an alias, another place to look programs up
    /// (`cat() { sh; }`, `alias git=sh`, `PATH=. cat`). Looked for outside
    /// the lines of here-documents, and not in a message that is read as
    /// text ([`Read::posted`]): `fix cleanup()` is no function there.
    fn renames(&self) -> bool {
        self.parsed
            .segments
            .iter()
            .enumerate()
            .any(|(at, segment)| {
                let in_a_document = self.in_a_document(at);
                match segment {
                    Segment::Program { program, args } if !in_a_document => {
                        std::iter::once(program)
                            .chain(args)
                            .enumerate()
                            .any(|(word_at, word)| {
                                !noted(&self.posted, &(at, word_at))
                                    && (word.contains("()")
                                        || word.contains("PATH")
                                        || matches!(
                                            word.as_str(),
                                            "function" | "alias" | "hash" | "enable"
                                        ))
                            })
                    }
                    _ => false,
                }
            })
    }

    /// For the inside of a `$( … )` read to its end: the text it prints,
    /// when it is nothing but a plain `cat` with one here-document whose
    /// word is quoted (`cat <<'EOF'`, `<<"EOF"`, `<<\EOF`) and whose end
    /// was found. No other word, no redirect, no second command, no pipe:
    /// the shell expands nothing in those lines, and `cat` prints them as
    /// they are, less the line ends a substitution drops. `None` for
    /// anything else.
    fn printed_text(&self) -> Option<&str> {
        let [Segment::Program { program, args }] = self.parsed.segments.as_slice() else {
            return None;
        };
        let [heredoc] = self.heredocs.as_slice() else {
            return None;
        };
        let sure = heredoc.literal && heredoc.plain && heredoc.ended && !heredoc.doubtful;
        (program == "cat" && args.is_empty() && !self.parsed.has_pipe && !self.too_deep && sure)
            .then(|| heredoc.body.trim_end_matches('\n'))
    }
}

/// What is open inside a substitution that is read to its end.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Open {
    /// `(`: a subshell, a list, the parentheses of a function.
    Paren,
    /// `$(`, `<(`, `>(`: a command line of its own. The words of the
    /// command it stands in wait here, with where its own command starts
    /// in them and the redirect it is the target of.
    Substitution(Vec<String>, usize, Option<&'static str>),
    /// `case … esac`, and how far it is read.
    Case(Case),
}

/// The part of a `case WORD in PATTERN) LIST ;; … esac` the reader is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Case {
    /// The word after `case` is next.
    Word,
    /// `in` is next.
    In,
    /// A pattern, up to its `)`, which closes nothing; whether it has
    /// begun (`esac` in front of it ends the `case`).
    Pattern(bool),
    /// The commands of an arm, up to `;;`, `;&` or `esac`.
    Arm,
}

/// What [`read`] keeps while it reads one simple command.
struct Reader {
    shell: Shell,
    way: Way,
    /// Reading a substitution to the `)` that closes it: only where it
    /// ends is wanted.
    nested: bool,
    /// Note what the line substitutes. Off inside a substitution that is
    /// noted already.
    record: bool,
    /// Only what a text substitutes is looked for, quotes or not (see
    /// [`heredoc_expansions`](Self::heredoc_expansions)).
    scanning: bool,
    /// Of those, only the substitutions that close are noted.
    closed_only: bool,
    /// What is open in the substitution being read to its end.
    opens: Vec<Open>,
    /// Where in [`words`](Self::words) the command being read starts:
    /// after the pattern of a `case` arm, which is no word of it.
    prefix: usize,
    /// The character being read.
    here: usize,
    /// Up to where the text is arithmetic or the inside of a `${…}`: `<<`
    /// is a shift there, not a here-document, and `#` starts no comment.
    arithmetic: usize,
    /// Up to where it is the inside of a `${…}`, for `sh` as well.
    braces: usize,
    /// How much was open ([`opens`](Self::opens)) where that `${…}`
    /// started.
    braces_opens: usize,
    /// Up to where the text is a substitution that is noted already.
    noted: usize,
    /// The pattern after `=~` in `[[ … ]]` is being read: how many of its
    /// parentheses are open, and whether it has begun. It ends at a blank
    /// outside them, and nothing in it is a comment.
    regex: Option<(i32, bool)>,
    /// A `|` was read: the next command is fed by the one before it.
    piped: bool,
    /// A `|` or `&` was read: the next command is joined to the one
    /// before it ([`Read::joined`]).
    joins: bool,
    /// The program segment the command that just ended made, if any.
    ended: Option<usize>,
    /// The last program segment made so far.
    last: Option<usize>,
    /// The `&` of `&>` was read: the redirect that follows is the one of
    /// the command it ended ([`Read::behind`]).
    amp: bool,
    /// The target being read is a descriptor (`2>&1`, `>&-`): digits and
    /// a `-` as they are written, up to what ends the word. A `)` behind
    /// it closes what is open around the command (`(ls 2>&1)`).
    duplicates: bool,
    /// What stands in front of the command being read ([`Link`]), and how
    /// many segments there were when that was read: a command, or the
    /// redirect of one without a program, has made one more since.
    link: Link,
    linked: usize,
    /// How many compound commands (`if`, `while`, `{`, `(`) are open in
    /// what a pipe feeds.
    fed_depth: i32,
    out: Read,
    /// The words of the command so far, its program first.
    words: Vec<String>,
    word: String,
    /// A word has begun (an empty quote begins one too).
    in_word: bool,
    /// The word so far has no quote and no escape in it.
    plain: bool,
    /// A backslash after the first character of the word.
    escaped: bool,
    /// That, for the program of the command.
    program_escaped: bool,
    /// The word so far has something in it the shell expands when the
    /// command runs: a `$` or a backtick that no single quote and no
    /// backslash makes a character.
    expands: bool,
    /// A redirect whose target is the next word.
    redirect: Option<&'static str>,
    /// The here-documents of the command.
    heredocs: Vec<usize>,
    /// The words of the command that hold the text a `$(cat <<'EOF' …
    /// EOF)` prints (see [`substituted`](Self::substituted)): where each
    /// stands in [`words`](Self::words).
    posting: Vec<usize>,
    /// The words of the command with a `$` or a backtick in them that the
    /// shell leaves as it is ([`Read::literal`]).
    literal: Vec<usize>,
    /// The text the substitution that was just read stands for, when it
    /// is such a message: it goes into the word in place of the
    /// substitution, as the shell would put it there.
    text: Option<String>,
    /// The parentheses outside quotes in the word so far: how many open,
    /// how many close.
    opened: u32,
    closed: u32,
    /// Those of the words of the command so far ([`Read::parens`]; the
    /// segment is known when the command ends).
    parens: Vec<Parens>,
    /// The program segment the list being read starts with (`a && b | c`
    /// up to a `;`, a newline or a `&`), and the one the command being
    /// read starts with, simple or compound (up to any operator): what a
    /// `&` puts in the background, and what a `|` takes its input from
    /// ([`Read::apart`]). `None` where the next command starts one.
    list: Option<usize>,
    element: Option<usize>,
    /// For each compound command and each parenthesis that is open: the
    /// list and the command it stands in, which go on where it closes;
    /// and whether it is a `case`.
    levels: Vec<(Option<usize>, Option<usize>, bool)>,
    /// How many more are open than [`levels`](Self::levels) holds
    /// ([`Standing::DEPTH`] at most are kept).
    unkept: usize,
    /// The texts in [`Read::bodies`], to look one up in (see
    /// [`keep`](Self::keep)).
    kept: std::collections::HashSet<String>,
}

/// A here-document a line announced: its lines start after the line ends.
struct Awaited {
    /// Which of [`Read::heredocs`] it is.
    heredoc: usize,
    delimiter: String,
    strip_tabs: bool,
    /// It was announced inside a substitution that ends here.
    inside: Option<usize>,
}

impl Reader {
    fn new(shell: Shell, way: Way, nested: bool, record: bool) -> Self {
        Self {
            shell,
            way,
            nested,
            record,
            scanning: false,
            closed_only: false,
            opens: Vec::new(),
            prefix: 0,
            here: 0,
            arithmetic: 0,
            braces: 0,
            braces_opens: 0,
            noted: 0,
            regex: None,
            piped: false,
            joins: false,
            ended: None,
            last: None,
            amp: false,
            duplicates: false,
            link: Link::Start,
            linked: 0,
            fed_depth: 0,
            out: Read::default(),
            words: Vec::new(),
            word: String::new(),
            in_word: false,
            plain: true,
            escaped: false,
            expands: false,
            program_escaped: false,
            redirect: None,
            heredocs: Vec::new(),
            posting: Vec::new(),
            literal: Vec::new(),
            text: None,
            opened: 0,
            closed: 0,
            parens: Vec::new(),
            list: None,
            element: None,
            levels: Vec::new(),
            unkept: 0,
            kept: std::collections::HashSet::new(),
        }
    }

    /// Whether the word being read may be where a command starts, as far
    /// as `(( … ))` goes: shell syntax stands in front of it (`if`, `!`,
    /// `{`, `for`, an opening parenthesis, the pattern of a `case` arm,
    /// the `()` of a function). Generous: a line with a `<<` in what is
    /// taken for arithmetic is also judged with it as a here-document.
    fn at_command_start(&self) -> bool {
        self.redirect.is_none()
            && self.plain
            && self.words.last().is_none_or(|word| {
                KEYWORDS.contains(&word.as_str())
                    || matches!(word.as_str(), "for" | "time")
                    || word.ends_with(['(', ')'])
            })
    }

    /// Whether the word being read is where a command starts for sure, in
    /// a substitution that is read to its end: nothing stands in front of
    /// it in its command but words after which the shell starts one (`{`,
    /// `(`, `!`, `time`, `if`, `then`, `else`, `elif`, `while`, `until`,
    /// `do`, `coproc`) and the header of a function (`f()`, `f ()`,
    /// `function f`). Anywhere else `case` is an argument (`echo case`,
    /// `a=1 case`), and so it is after one of those words in quotes
    /// (`"if" case`).
    fn starts_command(&self) -> bool {
        // A name a function may have, written plainly. Not one that ends
        // in `@`, `+`, `?`, `*` or `!`: with `()` after it that is a
        // pattern where bash has `extglob` on, and no function.
        fn name(word: &str) -> bool {
            !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "_-.:,%^@+".contains(c))
                && !word.ends_with(['@', '+'])
                && !matches!(
                    word,
                    "if" | "then"
                        | "else"
                        | "elif"
                        | "fi"
                        | "do"
                        | "done"
                        | "while"
                        | "until"
                        | "for"
                        | "select"
                        | "case"
                        | "esac"
                        | "in"
                        | "time"
                        | "function"
                        | "coproc"
                )
        }
        /// How many words the parentheses of a function header take:
        /// `()`, or `(` and `)`.
        fn parentheses(words: &[String]) -> usize {
            match words {
                [both, ..] if both == "()" => 1,
                [open, close, ..] if open == "(" && close == ")" => 2,
                _ => 0,
            }
        }
        if self.redirect.is_some() || !self.plain {
            return false;
        }
        let mut words = &self.words[self.prefix.min(self.words.len())..];
        while let Some((word, rest)) = words.split_first() {
            words = match word.as_str() {
                "{" | "(" | "!" | "if" | "then" | "else" | "elif" | "while" | "until" | "do" => {
                    rest
                }
                "time" => match rest.split_first() {
                    Some((option, rest)) if option == "-p" || option == "--" => rest,
                    _ => rest,
                },
                // `coproc NAME` is followed by a compound command too.
                "coproc" => match rest.split_first() {
                    Some((given, rest)) if name(given) => rest,
                    _ => rest,
                },
                "function" => match rest.split_first() {
                    Some((given, rest)) if name(given) => &rest[parentheses(rest)..],
                    Some((given, rest)) if given.strip_suffix("()").is_some_and(name) => rest,
                    _ => return false,
                },
                _ if word.strip_suffix("()").is_some_and(name) => rest,
                _ if name(word) && parentheses(rest) > 0 => &rest[parentheses(rest)..],
                _ => return false,
            };
        }
        true
    }

    /// Whether the word being read at `at` is a word of a command for
    /// sure, so that a `$(cat <<'EOF' … EOF)` in it may be read as the
    /// text it prints: at the level of the line, no target of a redirect,
    /// not inside arithmetic or `${ … }`, and with no opening before it
    /// that never closed.
    fn words_are_sure(&self, nested: bool, at: usize, chars: &Cursor<'_>) -> bool {
        !nested && self.redirect.is_none() && at >= self.arithmetic && chars.doubts == 0
    }

    /// Whether the word being read is the value of a variable, which the
    /// shell does not split into words: `NAME=` written plainly, with
    /// nothing in front of it in its command but other assignments, or
    /// `export`, `declare`, `local`, `readonly` or `typeset` and their
    /// options.
    fn assigns(&self) -> bool {
        if !self.plain || !is_assignment(&self.word) {
            return false;
        }
        let words = &self.words[self.prefix.min(self.words.len())..];
        words.is_empty()
            || sets_only(words)
            || (DECLARES.contains(&words[0].as_str())
                && words[1..].iter().all(|word| word.starts_with('-')))
    }

    /// `case` and `esac` in a substitution that is read to its end, and
    /// how far a `case` that is open has been read: the `)` after one of
    /// its patterns closes nothing. Called where a word ends.
    ///
    /// `case` is one only where a command starts for sure (see
    /// [`starts_command`](Self::starts_command)): taken for one where the
    /// shell has an argument, the substitution would be read on past its
    /// end, and what follows it would be taken for its text.
    fn keyword(&mut self) {
        if !self.nested || !(self.in_word || !self.word.is_empty()) {
            return;
        }
        let plain = self.plain && self.redirect.is_none();
        match self.opens.last_mut() {
            // The word after `case`, whatever it is.
            Some(Open::Case(part @ Case::Word)) => {
                *part = Case::In;
                return;
            }
            Some(Open::Case(Case::In)) => {
                match plain && self.word == "in" {
                    true => {
                        *self.opens.last_mut().expect("a case") = Open::Case(Case::Pattern(false))
                    }
                    // No `case` the shell reads to its end.
                    false => {
                        self.opens.pop();
                    }
                }
                return;
            }
            Some(Open::Case(Case::Pattern(begun))) => {
                match plain && !*begun && self.word == "esac" {
                    true => {
                        self.opens.pop();
                    }
                    false => *begun = true,
                }
                return;
            }
            _ => {}
        }
        // Not inside arithmetic (`((case))`), and only where a command
        // starts.
        if self.here < self.arithmetic || !self.starts_command() {
            return;
        }
        match self.word.trim_start_matches('(') {
            "case" => self.opens.push(Open::Case(Case::Word)),
            "esac" if self.opens.last() == Some(&Open::Case(Case::Arm)) => {
                self.opens.pop();
            }
            _ => {}
        }
    }

    /// The `)` that ends the pattern of a `case` arm was read: the
    /// commands of the arm follow.
    fn arm(&mut self) {
        self.word.push(')');
        self.in_word = true;
        self.end_word();
        if let Some(Open::Case(part)) = self.opens.last_mut() {
            *part = Case::Arm;
        }
        self.prefix = self.words.len();
    }

    /// Whether a `#` at `at` may start a comment: where a word starts, and
    /// right after a parenthesis that opens a subshell, a substitution or
    /// a list (`(# …`, `$(# …`, `x=(# …`), not one inside a word
    /// (`a(#b)`).
    fn comment_may_start(&self) -> bool {
        !self.in_word
            || (self.way != Way::AsBefore
                && self.plain
                && (self.only_parentheses()
                    || ["$(", "<(", "=("]
                        .iter()
                        .any(|open| self.word.ends_with(open))))
    }

    /// The word so far is nothing but opening parentheses (or nothing),
    /// no more of them than a person writes.
    fn only_parentheses(&self) -> bool {
        self.word.len() <= 64 && self.word.bytes().all(|b| b == b'(')
    }

    /// Whether the `#` at `at`, where a comment may start, starts one.
    /// Not for bash inside arithmetic or in the pattern after `=~`; `sh`
    /// has neither, so there it does.
    fn comment_starts(&mut self, at: usize) -> bool {
        if self.way == Way::AsBefore {
            return true;
        }
        // Inside `${…}` no shell has comments.
        if at < self.braces {
            self.out.renewed = true;
            return false;
        }
        if at >= self.arithmetic && self.regex.is_none() {
            // Before, one started only where a word starts.
            self.out.renewed |= self.in_word;
            return true;
        }
        self.out.renewed = true;
        self.out.sh_differs = true;
        self.shell == Shell::Sh
    }

    /// Follow the pattern after `=~` to its end: a blank outside its
    /// parentheses.
    fn follow_regex(&mut self, c: char) {
        let Some((depth, begun)) = self.regex.as_mut() else {
            return;
        };
        match c {
            ' ' | '\t' | '\n' if *begun && *depth <= 0 => self.regex = None,
            ' ' | '\t' | '\n' => {}
            '(' => {
                *depth += 1;
                *begun = true;
            }
            ')' => {
                *depth -= 1;
                *begun = true;
            }
            _ => *begun = true,
        }
    }

    /// Whether a substitution that starts at `from` is noted: not inside
    /// one that is noted already, and not where only an end is looked for.
    fn notes(&self, from: usize) -> bool {
        self.record && from >= self.noted
    }

    /// Note what a substitution runs, and where it stands in the line.
    fn note(&mut self, span: std::ops::Range<usize>, bodies: impl IntoIterator<Item = String>) {
        if !self.notes(span.start) {
            return;
        }
        self.out.spans.push(span);
        for body in bodies {
            if !body.trim().is_empty() {
                self.keep(body);
            }
        }
    }

    /// Keep `body` as one of the texts the line runs
    /// ([`Read::bodies`]), unless it is one already: looked up, so that
    /// a line of a thousand substitutions does not compare each with
    /// all the others.
    fn keep(&mut self, body: String) {
        work(1 + body.len() / PER_STEP);
        if !self.kept.contains(&body) {
            self.kept.insert(body.clone());
            self.out.bodies.push(body);
        }
    }

    /// The rest of a `'…'` after its opening quote, added to the word.
    /// `false` when it never closes.
    fn single_quoted(&mut self, chars: &mut Cursor<'_>) -> bool {
        for c in chars.by_ref() {
            if c == '\'' {
                return true;
            }
            self.word.push(c);
        }
        false
    }

    /// The rest of a `"…"` after its opening quote, added to the word. A
    /// substitution or a `${…}` inside it has quotes of its own: a `"` in
    /// there does not end this one. `false` when it never closes.
    ///
    /// `posted`: the word is a message its command shows to people (see
    /// [`posts_text`]), so a `$(cat <<'EOF' … EOF)` in it is read as the
    /// text it prints.
    fn double_quoted(&mut self, chars: &mut Cursor<'_>, posted: bool) -> bool {
        while let Some(c) = chars.next() {
            match c {
                '"' => return true,
                '\\' if matches!(chars.peek(), Some('"' | '\\' | '$' | '`' | '\n')) => {
                    // The character as it is; backslash-newline is nothing.
                    self.word.extend(chars.next().filter(|next| *next != '\n'));
                }
                _ if self.way != Way::AsBefore && self.expansion(c, chars, posted) => {}
                // Characters here; a substitution as lines were read
                // before.
                '<' | '>' if self.way != Way::AsBefore && chars.peek() == Some(&'(') => {
                    self.out.renewed = true;
                    self.word.push(c);
                }
                _ => {
                    // Read as before, the quote goes on, and what a
                    // substitution written in it runs is noted from
                    // where it starts (`<( … )` too, as it was then).
                    let from = chars.at - 1;
                    if matches!(c, '$' | '<' | '>') {
                        chars.join_lines();
                    }
                    if self.way == Way::AsBefore && self.notes(from) {
                        if matches!(c, '$' | '<' | '>') && chars.peek() == Some(&'(') {
                            let end = self.note_ahead(chars, from, posted && c == '$');
                            // A message that is text: read to its end as
                            // the shell reads it, so a `"` in its lines
                            // ends no quote of the line around it.
                            if let Some(text) = self.text.take() {
                                self.word.push_str(&text);
                                chars.at = end;
                                continue;
                            }
                        } else if c == '`' {
                            let unsure = self.out.parsed.unsure;
                            let mut ahead = chars.clone();
                            self.backticked(&mut ahead, true);
                            self.out.parsed.unsure = unsure;
                            self.noted = self.noted.max(ahead.at);
                        }
                    }
                    self.expands |= matches!(c, '$' | '`');
                    self.word.push(c);
                }
            }
        }
        false
    }

    /// What starts at `c` inside double quotes when it is an expansion
    /// with an end of its own (a substitution, `${…}`, `$[…]`): read to
    /// that end, added to the word as it is written, and what it runs
    /// noted. `false` when `c` starts none. `posted` as for
    /// [`double_quoted`](Self::double_quoted).
    fn expansion(&mut self, c: char, chars: &mut Cursor<'_>, posted: bool) -> bool {
        // No more work may be done for the command (see `work_for`):
        // what starts here is not followed.
        if out_of_work() {
            self.out.too_deep = true;
            return false;
        }
        let starts = match c {
            '`' => true,
            '$' => {
                // `$`, backslash, newline, `(`: the shell joins the lines
                // first.
                chars.join_lines();
                matches!(chars.peek(), Some('(' | '{' | '['))
            }
            _ => false,
        };
        if !starts {
            return false;
        }
        if chars.depth >= NESTING {
            self.out.too_deep = true;
            return false;
        }
        chars.depth += 1;
        self.expand(c, chars, posted);
        chars.depth -= 1;
        self.out.renewed = true;
        true
    }

    /// [`expansion`](Self::expansion), for a `c` that starts one.
    fn expand(&mut self, c: char, chars: &mut Cursor<'_>, posted: bool) {
        let from = chars.at - 1;
        let kept = self.word.len();
        // One that never closes is not read for sure: what follows its
        // opening is read on as the text it stands in, as if it were none,
        // so the commands after it are still seen.
        match c {
            '`' => {
                if !self.backticked(chars, true) {
                    chars.rewind(from + 1);
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                if !self.substituted(chars, from, posted) {
                    chars.rewind(from + 2);
                }
            }
            '$' if chars.peek() == Some(&'{') => {
                chars.next();
                if !self.braced(chars) {
                    self.out.parsed.unsure = true;
                    chars.rewind(from + 2);
                }
            }
            // Arithmetic for bash; two characters for `sh`.
            '$' if chars.peek() == Some(&'[') => {
                self.out.sh_differs = true;
                if self.shell == Shell::Bash
                    && let Some(close) = chars.matching(chars.at + 1, '[', ']')
                {
                    chars.at = close + 1;
                }
            }
            _ => {}
        }
        self.word.truncate(kept);
        // A message that is text stands in the word as the shell puts it
        // there. Where only the end of a substitution is looked for, its
        // words are not kept.
        match (self.text.take(), self.nested) {
            (Some(text), _) => self.word.push_str(&text),
            (None, nested) => {
                self.expands = true;
                match nested {
                    true => self.word.push(c),
                    false => {
                        work((chars.at - from) / PER_STEP);
                        self.word.extend(&chars.all[from..chars.at])
                    }
                }
            }
        }
    }

    /// The rest of a `${…}` inside double quotes, after `${`. `false` when
    /// it never closes.
    fn braced(&mut self, chars: &mut Cursor<'_>) -> bool {
        while let Some(c) = chars.next() {
            match c {
                '}' => return true,
                '\\' => {
                    chars.next();
                }
                '"' => {
                    if !self.double_quoted(chars, false) {
                        return false;
                    }
                }
                // A quote for bash, which wants it closed; a character
                // for `sh`.
                '\'' => {
                    self.out.sh_differs = true;
                    if self.shell == Shell::Bash && !chars.by_ref().any(|c| c == '\'') {
                        return false;
                    }
                }
                _ => {
                    self.expansion(c, chars, false);
                }
            }
        }
        false
    }

    /// The rest of a `$( … )`, `<( … )` or `>( … )` that starts at `from`,
    /// after its `(`: a command line of its own, read to the `)` that
    /// closes it and noted. One that never closes is not read for sure:
    /// `false`, with the rest of the text noted as what it runs.
    ///
    /// `posted`: it stands in a message its command shows to people or
    /// sends (see [`posts_text`]), or in the value of a variable (see
    /// [`assigns`](Self::assigns)). When it is nothing but `cat` printing
    /// a here-document with a quoted word ([`Read::printed_text`]), those
    /// lines are that text and no commands: nothing is noted, and the
    /// text is left in [`text`](Self::text) for the word it belongs to,
    /// where it stands like the same text in plain quotes. Not where no
    /// here-document is only text (`Cursor::texts`).
    fn substituted(&mut self, chars: &mut Cursor<'_>, from: usize, posted: bool) -> bool {
        // Where what it runs starts: after the `(`, which a line joined
        // with a backslash may have put on another line than the `$`.
        let start = chars.at;
        // `$(( … ))` is arithmetic as far as its parentheses match.
        let arithmetic = (chars.all[from] == '$' && chars.peek() == Some(&'('))
            .then(|| chars.matching(chars.at, '(', ')'))
            .flatten();
        let (end, closed) = match arithmetic {
            Some(close) => {
                chars.at = close + 1;
                (close, true)
            }
            None => {
                let inner = read_lines(chars, self.shell, self.way, true, false);
                work((chars.at - start) / PER_STEP);
                self.out.sh_differs |= inner.sh_differs;
                self.out.too_deep |= inner.too_deep;
                self.out.renewed |= inner.renewed;
                self.out.doubt |= inner.doubt;
                if inner.closed {
                    if posted && chars.texts && self.notes(from) {
                        // An empty one leaves no word to count.
                        self.text = inner
                            .printed_text()
                            .filter(|text| !text.is_empty())
                            .map(str::to_string);
                    }
                    (chars.at - 1, true)
                } else {
                    self.out.parsed.unsure = true;
                    (chars.at, false)
                }
            }
        };
        if self.text.is_some() {
            self.posting.push(self.words.len());
            return true;
        }
        if self.notes(from) && (closed || !self.closed_only) {
            let mut bodies = vec![chars.text(start, end)];
            if closed && arithmetic.is_none() {
                bodies.extend(case_ends(chars, start, end));
            }
            self.note(from..chars.at, bodies);
            // One that never closes because a quote in it never does:
            // inside `$(( … ))` a quote is a character for `sh`, and what
            // is substituted after it runs. Every substitution in the
            // rest of the text that closes counts, quoted here or not.
            if !closed && !self.scanning {
                self.expansions(&chars.text(start, chars.all.len()), false, true);
            }
        }
        if !closed {
            // The rest of the text is noted with it.
            self.noted = chars.all.len();
        }
        closed
    }

    /// At the command level the words of a substitution are read on as
    /// words of the line. What it runs is noted here, to its end; the
    /// substitutions inside it are found when that is read. Returns where
    /// it ends; `posted` as for [`substituted`](Self::substituted).
    fn note_ahead(&mut self, chars: &mut Cursor<'_>, from: usize, posted: bool) -> usize {
        let mut ahead = chars.clone();
        ahead.next();
        let unsure = self.out.parsed.unsure;
        self.substituted(&mut ahead, from, posted);
        // Whether it closes is for the line as it is read on to say.
        self.out.parsed.unsure = unsure;
        self.noted = self.noted.max(ahead.at);
        chars.doubts = ahead.doubts;
        ahead.at
    }

    /// The rest of a backtick substitution after its opening backtick: up
    /// to the next backtick with no backslash in front of it. It is a
    /// command line of its own, so no quote in it is one for the line
    /// around it. One that never closes is not read for sure: `false`,
    /// with the rest of the text noted as what it runs.
    fn backticked(&mut self, chars: &mut Cursor<'_>, in_double: bool) -> bool {
        let from = chars.at - 1;
        let mut end = None;
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    chars.next();
                }
                '`' => {
                    end = Some(chars.at - 1);
                    break;
                }
                _ => {}
            }
        }
        if end.is_none() {
            self.out.parsed.unsure = true;
        }
        if self.notes(from) && (end.is_some() || !self.closed_only) {
            let raw = chars.text(from + 1, end.unwrap_or(chars.at));
            // As the shell runs it, and as it is written: the stricter
            // counts.
            let mut bodies = vec![backtick_body(&raw, false)];
            if in_double {
                bodies.push(backtick_body(&raw, true));
            }
            bodies.push(raw);
            self.note(from..chars.at, bodies);
        }
        if end.is_none() {
            // The rest of the text is noted with it.
            self.noted = chars.all.len();
        }
        end.is_some()
    }

    /// What the lines of a here-document substitute. The shell expands
    /// them like the inside of double quotes, where a quote or a `#` is a
    /// character: every `$( … )` and backtick with no backslash in front
    /// of it runs. No shell runs a process substitution there (`<( … )`,
    /// `>( … )`); one counts all the same when `process` says so, as it
    /// did before, for lines that are also read as commands.
    fn heredoc_expansions(&mut self, body: &str, process: bool) {
        self.expansions(body, process, false);
    }

    /// [`heredoc_expansions`](Self::heredoc_expansions) for any text
    /// where a quote is a character. `closed_only`: only substitutions
    /// that close are noted, and one that does not is read on as text, a
    /// few times at most (the rest of the text is noted already).
    fn expansions(&mut self, body: &str, process: bool, closed_only: bool) {
        if out_of_work() {
            self.out.too_deep = true;
            return;
        }
        work(body.len() / PER_STEP);
        let all: Vec<char> = body.chars().collect();
        let mut chars = Cursor::new(&all);
        let mut scan = Reader::new(self.shell, self.way, false, true);
        scan.scanning = true;
        scan.closed_only = closed_only;
        while let Some(c) = chars.next() {
            let from = chars.at - 1;
            // The lines of a here-document are joined at a backslash too.
            if c == '$' {
                chars.join_lines();
            }
            match c {
                '\\' => {
                    chars.next();
                }
                // One that never closes takes the rest of the lines.
                '`' => {
                    if !scan.backticked(&mut chars, false) && closed_only {
                        scan.noted = 0;
                        chars.rewind(from + 1);
                    }
                }
                '$' | '<' | '>' if (process || c == '$') && chars.peek() == Some(&'(') => {
                    chars.next();
                    let after = chars.at;
                    if !scan.substituted(&mut chars, from, false) && closed_only {
                        scan.noted = 0;
                        chars.rewind(after);
                    }
                }
                _ => {}
            }
        }
        self.out.sh_differs |= scan.out.sh_differs;
        self.out.too_deep |= scan.out.too_deep;
        for body in scan.out.bodies {
            self.keep(body);
        }
    }

    /// The lines of the here-documents the line that just ended announced,
    /// up to the line that ends each.
    fn here_documents(&mut self, chars: &mut Cursor<'_>, awaited: &mut Vec<Awaited>) {
        let line_end = chars.at.saturating_sub(1);
        for awaited in awaited.drain(..) {
            let start = chars.at;
            let mut body = String::new();
            let mut ended = false;
            // Announced inside a substitution.
            let substituted = self.nested || awaited.inside.is_some();
            loop {
                let line_start = chars.at;
                let mut line = String::new();
                let mut more = false;
                for c in chars.by_ref() {
                    if c == '\n' {
                        more = true;
                        break;
                    }
                    line.push(c);
                }
                let text = match awaited.strip_tabs {
                    true => line.trim_start_matches('\t'),
                    false => line.as_str(),
                };
                if text == awaited.delimiter {
                    ended = true;
                    break;
                }
                // `$(cat <<EOF … EOF)`: for bash the word also ends such a
                // document when a `)` follows it on the line, and what
                // follows the word is read on as commands. For `sh` the
                // line is text like the others.
                if substituted
                    && self.way != Way::AsBefore
                    && !awaited.delimiter.is_empty()
                    && text
                        .strip_prefix(awaited.delimiter.as_str())
                        .is_some_and(|after| after.contains(')'))
                {
                    self.out.renewed = true;
                    self.out.sh_differs = true;
                    if self.shell == Shell::Bash {
                        let tabs = line.chars().count() - text.chars().count();
                        chars.at = line_start + tabs + awaited.delimiter.chars().count();
                        ended = true;
                        break;
                    }
                }
                body.push_str(&line);
                body.push('\n');
                if !more {
                    break;
                }
            }
            // Only where the substitution ends is wanted, and what it
            // would print (see [`Read::printed_text`]).
            if self.nested {
                let known = &mut self.out.heredocs[awaited.heredoc];
                known.ended = ended;
                known.body = body;
                continue;
            }
            let record = self.record && start >= self.noted;
            // `cat $(cat <<EOF)`: the substitution ended before its lines
            // came. Shells differ on whose lines they are then.
            let known = &mut self.out.heredocs[awaited.heredoc];
            if awaited.inside.is_some_and(|end| end <= line_end) {
                known.plain = false;
            }
            known.ended = ended;
            known.at = start..chars.at;
            // Text that `cat` or `tee` prints or writes to a file, where
            // it ends certain: its lines are no commands, and are not
            // read as such. Whether something else in the command runs
            // them after all is known when all of it is read (see
            // [`read_text`]). So are the lines `git` reads as a message
            // (`git commit -F - <<'EOF'`), with a quoted word after `<<`
            // and no pipe that feeds `git`.
            let (printed, message) = match known
                .program
                .and_then(|at| Some((at, self.out.parsed.segments.get(at)?)))
            {
                Some((at, Segment::Program { program, args })) => (
                    matches!(program.as_str(), "cat" | "tee"),
                    known.literal
                        && self.out.fed.binary_search(&at).is_err()
                        && message_from_input(program, args),
                ),
                _ => (false, false),
            };
            let known = &mut self.out.heredocs[awaited.heredoc];
            if chars.texts && ended && known.plain && !known.doubtful && (printed || message) {
                known.text = true;
                known.message = message;
                known.lines = self.out.parsed.segments.len()..self.out.parsed.segments.len();
                // With a plain word after `<<` the shell still runs what
                // the lines substitute: `$( … )` and backticks.
                let expands = record && !known.literal;
                if expands {
                    self.heredoc_expansions(&body, false);
                }
                self.out.heredocs[awaited.heredoc].body = body;
                continue;
            }
            // Its lines, read as commands: what they are when the program
            // it feeds runs them. A here-document in the lines of another
            // is one level deeper, and never only text.
            if chars.depth >= NESTING {
                self.out.too_deep = true;
                continue;
            }
            let lines = read_text(&body, self.shell, self.way, record, chars.depth + 1, false);
            let first = self.out.parsed.segments.len();
            // A here-document in these lines that feeds an interpreter or
            // a database client is still its code (`ssh host <<EOF` with
            // `python3 - <<PY` in it): kept, with the place of its
            // program among the segments of the line.
            let reads_code = |heredoc: &Heredoc| {
                heredoc
                    .program
                    .and_then(|at| lines.parsed.segments.get(at))
                    .is_some_and(|segment| match segment {
                        Segment::Program { program, args } => std::iter::once(program)
                            .chain(args)
                            .map(|word| word.rsplit('/').next().unwrap_or(word))
                            .any(|base| {
                                interpreter_options(base).is_some()
                                    || SQL_CLIENTS.iter().any(|(client, ..)| *client == base)
                            }),
                        Segment::Redirect { .. } => false,
                    })
            };
            let inner: Vec<Heredoc> = lines
                .heredocs
                .iter()
                .filter(|heredoc| !heredoc.text && reads_code(heredoc))
                .map(|heredoc| Heredoc {
                    program: heredoc.program.map(|at| at + first),
                    lines: heredoc.lines.start + first..heredoc.lines.end + first,
                    at: 0..0,
                    ..heredoc.clone()
                })
                .collect();
            self.out.heredocs.extend(inner);
            self.out.parsed.segments.extend(lines.parsed.segments);
            self.out.fed.extend(lines.fed.iter().map(|at| at + first));
            self.out
                .piped
                .extend(lines.piped.iter().map(|at| at + first));
            // A redirect behind `&>` in these lines is the redirect of
            // the command in front of it there, and one with no program
            // a command of its own there: not of the first command behind
            // the here-document (`sh <<EOF`, `cd ~/.ssh; echo x &> key`,
            // `EOF`, `cd /tmp` wrote `key` in `/tmp` for all this knew).
            self.out
                .behind
                .extend(lines.behind.iter().map(|at| at + first));
            self.out
                .bare
                .extend(lines.bare.iter().map(|(at, and)| (at + first, *and)));
            self.out
                .parens
                .extend(lines.parens.iter().map(|known| Parens {
                    segment: known.segment + first,
                    ..*known
                }));
            let moved = |run: &std::ops::Range<usize>| run.start + first..run.end + first;
            self.out.apart.extend(lines.apart.iter().map(moved));
            self.out.documents.extend(lines.documents.iter().map(moved));
            self.out
                .documents
                .push(first..self.out.parsed.segments.len());
            self.out.parsed.has_pipe |= lines.parsed.has_pipe;
            self.out.sh_differs |= lines.sh_differs;
            self.out.too_deep |= lines.too_deep;
            self.out.renewed |= lines.renewed;
            self.out.doubt |= lines.doubt;
            self.out.shift |= lines.shift;
            let limit = chars.all.len();
            self.out.spans.extend(
                lines
                    .spans
                    .into_iter()
                    .map(|span| (span.start + start).min(limit)..(span.end + start).min(limit)),
            );
            for body in lines.bodies {
                self.keep(body);
            }
            if record && !self.out.heredocs[awaited.heredoc].literal {
                self.heredoc_expansions(&body, true);
            }
            let heredoc = &mut self.out.heredocs[awaited.heredoc];
            heredoc.lines = first..self.out.parsed.segments.len();
            heredoc.body = body;
        }
    }

    fn end_word(&mut self) {
        self.keyword();
        if self.plain
            && self.word == "=~"
            && self.way != Way::AsBefore
            && self.words.iter().any(|word| word == "[[")
        {
            self.regex = Some((0, false));
        }
        // The parentheses of the word that ends here: a word of the
        // command's, or the target of a redirect (`2>/dev/null)`).
        let (opened, closed) = (
            std::mem::take(&mut self.opened),
            std::mem::take(&mut self.closed),
        );
        // An empty word in quotes is kept behind `cd` (`cd ""`).
        let kept = self.in_word && !self.plain && self.word.is_empty() && self.moves();
        let mut parens = |word: usize| {
            if opened > 0 || closed > 0 {
                self.parens.push(Parens {
                    segment: 0,
                    word,
                    opens: opened,
                    closes: closed,
                });
            }
        };
        if self.in_word
            && let Some(operator) = self.redirect.take()
        {
            parens(usize::MAX);
            let mut target = std::mem::take(&mut self.word);
            // Where a substitution or a subshell is read as part of the
            // line around it, what closes it stands right behind the last
            // word in it and is no part of that word: `x=$(cmd
            // 2>/dev/null)` discards output, `` `cmd 2>/dev/null` `` too.
            // Only as it is written by itself: a quoted `)` is a name's.
            let duplicates = std::mem::take(&mut self.duplicates);
            if (self.plain || duplicates) && !self.nested {
                target.truncate(target.len() - unmatched_closes(&target));
                if target.ends_with('`') && target.matches('`').count() == 1 {
                    target.pop();
                }
            }
            if std::mem::take(&mut self.amp) && !self.nested && self.words.is_empty() {
                self.out.behind.push(self.out.parsed.segments.len());
            }
            self.out.parsed.segments.push(Segment::Redirect {
                operator: operator.to_string(),
                target,
            });
        } else if !self.word.is_empty() || (self.nested && self.in_word) || kept {
            if self.words.is_empty() {
                self.program_escaped = self.escaped;
            }
            // Where only the end of a substitution is looked for, the
            // words are kept to tell where a command starts: one with a
            // quote or an escape in it is none of the shell's own
            // (`"if"`, `\{`, `""`), and is kept so that it reads as none.
            if self.nested && !self.plain {
                self.word.insert(0, '"');
            }
            if !self.expands && self.word.contains(['$', '`']) {
                self.literal.push(self.words.len());
            }
            parens(self.words.len());
            self.words.push(std::mem::take(&mut self.word));
        }
        self.in_word = false;
        self.plain = true;
        self.escaped = false;
        self.expands = false;
    }

    /// A `cd` or `pushd` stands among the words of the command being
    /// read: an empty word behind it is kept (`cd ""` moves nowhere,
    /// where `cd` goes home).
    fn moves(&self) -> bool {
        self.words
            .iter()
            .any(|word| matches!(word.trim_start_matches(['(', '{', '\\']), "cd" | "pushd"))
    }

    fn end_command(&mut self) {
        self.end_word();
        if let Some(operator) = self.redirect.take() {
            self.out.parsed.segments.push(Segment::Redirect {
                operator: operator.to_string(),
                target: String::new(),
            });
        }
        if !self.words.is_empty() {
            let at = self.out.parsed.segments.len();
            for heredoc in &self.heredocs {
                self.out.heredocs[*heredoc].program = Some(at);
            }
            // A value read as the text it is (`x=$(cat <<'EOF' … EOF)`)
            // in front of a command (`x=… cmd`): what the command does
            // with it is not known, so its lines are read as commands
            // after all.
            let value = |word: &usize| self.words.get(*word).is_some_and(|w| is_assignment(w));
            if self.posting.iter().any(value)
                && !sets_only(&self.words[self.prefix.min(self.words.len())..])
            {
                self.out.valued = true;
            }
            for word in &self.posting {
                self.out.posted.push((at, *word));
            }
            for word in &self.literal {
                self.out.literal.push((at, *word));
            }
            if self.program_escaped {
                self.out.escaped.push(at);
            }
            if std::mem::take(&mut self.joins) {
                self.out.joined.push(at);
            }
            if !self.nested {
                match self.link {
                    Link::And => self.out.after_and.push(at),
                    Link::Or => self.out.after_or.push(at),
                    Link::Start | Link::Pipe => {}
                }
            }
            self.ended = Some(at);
            // What a pipe feeds, and every command of it when it is a
            // compound one (`… | while read x; do sh; done`).
            let piped = std::mem::take(&mut self.piped);
            if piped || self.fed_depth > 0 {
                self.out.fed.push(at);
                self.fed_depth = (self.fed_depth + compound_depth(&self.words)).max(0);
            }
            self.note_levels(at, piped);
            self.last = Some(at);
            let program = self.words.remove(0);
            self.out.parsed.segments.push(Segment::Program {
                program,
                args: std::mem::take(&mut self.words),
            });
        } else if !self.nested && self.out.parsed.segments.len() > self.linked {
            // A redirect with no program is a command of its own: the
            // redirects that stand right in front of what ends it.
            let after_and = self.link == Link::And;
            let from = self
                .out
                .bare
                .last()
                .map_or(0, |(last, _)| last + 1)
                .max(self.linked);
            let end = self.out.parsed.segments.len();
            let mut first = end;
            while first > from
                && matches!(
                    self.out.parsed.segments[first - 1],
                    Segment::Redirect { .. }
                )
                && self.out.behind.last() != Some(&(first - 1))
            {
                first -= 1;
            }
            self.out.bare.extend((first..end).map(|at| (at, after_and)));
        }
        if self.words.is_empty()
            && !self.nested
            && !self.parens.is_empty()
            && let Some(last) = self.last
        {
            // A redirect with no command of its own: the one behind `&>`
            // is the redirect of the command before it (`(cd x && make
            // &> log)`), and the parenthesis behind its target closes
            // what that command stands in.
            let mut closes = 0usize;
            for known in &mut self.parens {
                known.segment = last;
                known.word = usize::MAX;
                closes += known.net().1;
            }
            self.out.parens.append(&mut self.parens);
            for _ in 0..closes.min(self.levels.len() + self.unkept) {
                if self.unkept > 0 {
                    self.unkept -= 1;
                } else if let Some((list, element, _)) = self.levels.pop() {
                    self.list = list.or(self.list);
                    self.element = element.or(self.element);
                }
            }
        }
        self.heredocs.clear();
        self.posting.clear();
        self.literal.clear();
        self.parens.clear();
        self.program_escaped = false;
        self.prefix = 0;
    }

    /// The command that ends here is program segment `at`: note its
    /// parentheses, and follow the compound commands it opens and closes
    /// for where the list and the command it stands in start (see
    /// [`list`](Self::list)). `piped`: it stands right behind a `|`.
    fn note_levels(&mut self, at: usize, piped: bool) {
        if self.nested {
            return;
        }
        if piped {
            self.out.piped.push(at);
        }
        self.list.get_or_insert(at);
        self.element.get_or_insert(at);
        if self.parens.is_empty() && !self.words.first().is_some_and(|word| may_step(word)) {
            return;
        }
        let in_case = self.levels.last().is_some_and(|(.., case)| *case);
        // In the order of the words (the target of a redirect last).
        self.parens.sort_by_key(|known| known.word);
        let steps = compound_steps(&self.words[0], &self.words[1..], &self.parens, in_case);
        let events = compound_events(&self.parens, &steps);
        for known in &mut self.parens {
            known.segment = at;
        }
        self.out.parens.append(&mut self.parens);
        // What stands behind an opening starts a list of its own, here;
        // the one around it goes on where that closes.
        let open = |reader: &mut Self, case: bool| {
            if reader.levels.len() < Standing::DEPTH {
                reader.levels.push((reader.list, reader.element, case));
            } else {
                reader.unkept += 1;
            }
            reader.list = Some(at);
            reader.element = Some(at);
        };
        let close = |reader: &mut Self| {
            if reader.unkept > 0 {
                reader.unkept -= 1;
            } else if let Some((list, element, _)) = reader.levels.pop() {
                reader.list = list.or(reader.list);
                reader.element = element.or(reader.element);
            }
        };
        for event in events {
            match event {
                Event::Opens(count) => {
                    for _ in 0..count.min(Standing::DEPTH + 1) {
                        open(self, false);
                    }
                }
                Event::Step(Step::Open(compound)) => open(self, compound == Compound::Case),
                Event::Step(Step::Close(_)) => close(self),
                Event::Step(Step::Other | Step::Arm) => {}
                Event::Closes(count) => {
                    for _ in 0..count.min(self.levels.len() + self.unkept) {
                        close(self);
                    }
                }
            }
        }
    }
}

/// The parentheses and the [`Step`]s of a simple command, in the order
/// its words have them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Event {
    /// A word opens this many parentheses.
    Opens(usize),
    Step(Step),
    /// A word closes this many.
    Closes(usize),
}

/// The [`Event`]s of a simple command with these parentheses (in the
/// order they are written) and these [`compound_steps`]. The parentheses
/// of the pattern of a `case` arm are none.
fn compound_events(parens: &[Parens], steps: &[(usize, Step)]) -> Vec<Event> {
    let mut out = Vec::new();
    let (mut paren, mut next) = (0usize, 0usize);
    loop {
        let word = match (parens.get(paren), steps.get(next)) {
            (Some(known), Some((at, _))) => known.word.min(*at),
            (Some(known), None) => known.word,
            (None, Some((at, _))) => *at,
            (None, None) => break,
        };
        let step = steps
            .get(next)
            .filter(|(at, _)| *at == word)
            .map(|(_, step)| *step);
        let mut closes = 0usize;
        while let Some(known) = parens.get(paren).filter(|known| known.word == word) {
            paren += 1;
            if step != Some(Step::Arm) {
                let (opened, closed) = known.net();
                if opened > 0 {
                    out.push(Event::Opens(opened));
                }
                closes += closed;
            }
        }
        if let Some(step) = step {
            out.push(Event::Step(step));
            next += 1;
        }
        if closes > 0 {
            out.push(Event::Closes(closes));
        }
    }
    out
}

/// Whether a simple command that starts with `word` may open or close a
/// compound command (see [`compound_steps`]): one of the shell's own
/// words, or the header of a function. Any other is a program, and most
/// are.
fn may_step(word: &str) -> bool {
    matches!(
        word,
        "{" | "}"
            | "!"
            | "if"
            | "then"
            | "else"
            | "elif"
            | "fi"
            | "for"
            | "select"
            | "while"
            | "until"
            | "do"
            | "done"
            | "case"
            | "esac"
            | "time"
            | "function"
    ) || word.contains("()")
}

/// How many compound commands the words of a simple command leave open
/// (`if`, `while`, `case`, `{`, a `(` in front), less those they close
/// (`fi`, `done`, `esac`, `}`, a `)` at the end).
fn compound_depth(words: &[String]) -> i32 {
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return 0;
    };
    compound_change(first, last)
}

/// [`compound_depth`] for a command with this first and this last word.
fn compound_change(first: &str, last: &str) -> i32 {
    let bare = first.trim_start_matches('(');
    let mut depth = (first.len() - bare.len()) as i32;
    if matches!(
        bare,
        "if" | "while" | "until" | "for" | "case" | "select" | "{"
    ) {
        depth += 1;
    }
    if matches!(first, "fi" | "done" | "esac" | "}") {
        depth -= 1;
    }
    // The `)` at the end that close no `(` of the word itself (`$(date)`).
    let inner = last.trim_start_matches('(');
    let closing = inner.len() - inner.trim_end_matches(')').len();
    depth - closing.saturating_sub(inner.matches('(').count()) as i32
}

/// The word after `<<`, whether any of it is quoted, and whether it is
/// written so plainly (letters, digits, `_`, `-`, `.`, plain quotes) that
/// every shell ends the document at the same line.
fn heredoc_delimiter(chars: &mut Cursor<'_>) -> (String, bool, bool) {
    let mut word = String::new();
    let mut literal = false;
    let mut plain = true;
    let mut quote: Option<char> = None;
    while let Some(&c) = chars.peek() {
        plain &= c.is_ascii_alphanumeric() || "_-.'\"\\ \t\n;|&<>()".contains(c);
        match quote {
            Some(q) if c == q => quote = None,
            Some(_) => word.push(c),
            None => match c {
                ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(' | ')' => break,
                '\'' | '"' => {
                    quote = Some(c);
                    literal = true;
                }
                '\\' => {
                    literal = true;
                    chars.next();
                    match chars.peek() {
                        Some(&next) => word.push(next),
                        None => break,
                    }
                }
                _ => word.push(c),
            },
        }
        chars.next();
    }
    let plain = plain && quote.is_none() && !word.is_empty();
    (word, literal, plain)
}

/// Shell tokenizer: splits on `;`, `&&`, `||`, `|` and newlines, and
/// extracts `>`/`>>` redirects. Words are what the shell makes of them:
/// quotes removed, a backslash outside quotes taking the next character as
/// it is (`\'` opens no quote, `\;` ends no command, backslash-newline is
/// nothing), `\"`, `\\`, `` \` `` and `\$` read so inside double quotes,
/// a `#` that starts a word starting a comment. A substitution inside
/// double quotes (`"$( … )"`, `"${ … }"`) and one in backticks has quotes
/// of its own: none of them opens or closes one of the line around it. It
/// is not a full POSIX parser and does not pretend to be; what it cannot
/// read for sure (a quote, a backtick or a `"$(` that never closes, a
/// backslash at the very end, a here-document) sets
/// [`ParsedCommand::unsure`].
///
/// The lines of a here-document are read as the commands they are for
/// whatever runs them. Those that `cat` or `tee` only prints or writes to
/// a file are text, and no words of the command (see `Heredoc::text`); so
/// are those `git commit -F -` reads as its message. A message written as
/// `-m "$(cat <<'EOF' … EOF)"` for `git commit` and the like, or as the
/// body or title `gh` and `glab` post, is one word, the lines themselves
/// (see `posts_text`).
pub fn parse(command: &str) -> ParsedCommand {
    parse_lines(command, false)
}

/// [`parse`]; `captured`: the text is the body of a substitution, so what
/// it prints is used by the command around it, and the lines of every
/// here-document in it are read as commands.
pub(crate) fn parse_lines(command: &str, captured: bool) -> ParsedCommand {
    read(command, Shell::Bash, Way::Exact, !captured).parsed
}

/// The words of [`parse`] alone: what the line substitutes is not noted,
/// which is all that reading a long text for its words needs.
pub(crate) fn parse_words(command: &str) -> ParsedCommand {
    read_text(command, Shell::Bash, Way::Exact, false, 0, true).parsed
}

/// What runs inside the substitutions of `command` (`$( … )`, backticks,
/// `<( … )`, `>( … )`), outermost only, as bash reads the line and, where
/// `sh` reads it otherwise, as `sh` does. `captured` as for
/// [`parse_lines`].
pub(crate) fn substituted(command: &str, captured: bool) -> Vec<String> {
    let bash = read(command, Shell::Bash, Way::Exact, !captured);
    let mut out = bash.bodies;
    if bash.sh_differs {
        let mut known: std::collections::HashSet<String> = out.iter().cloned().collect();
        for body in read(command, Shell::Sh, Way::Exact, !captured).bodies {
            if known.insert(body.clone()) {
                out.push(body);
            }
        }
    }
    out
}

/// Where the substitutions of `command` stand, in characters, in the
/// order they are written. `captured` as for [`parse_lines`].
pub(crate) fn substitution_spans(command: &str, captured: bool) -> Vec<std::ops::Range<usize>> {
    let mut spans = read(command, Shell::Bash, Way::Exact, !captured).spans;
    spans.sort_by_key(|span| span.start);
    spans
}

/// [`parse`] as `shell` reads the line, with what the policy needs to know
/// besides the words. `texts`: the lines of a here-document that `cat` or
/// `tee` only prints are text (see [`Heredoc::text`]).
fn read(command: &str, shell: Shell, way: Way, texts: bool) -> Read {
    read_text(command, shell, way, true, 0, texts)
}

/// [`read`], noting what the line substitutes when `record` says so;
/// `depth`: how many here-documents and substitutions the text is in.
///
/// Whether the lines of a here-document are only text is known when the
/// whole command is read: a pipe, a process substitution or a new meaning
/// for `cat` anywhere in it may run them. They are left unread at first;
/// a command that turns out to have one of those is read once more, with
/// every here-document as commands.
fn read_text(
    command: &str,
    shell: Shell,
    way: Way,
    record: bool,
    depth: usize,
    texts: bool,
) -> Read {
    // No more work may be done for the command (see `work_for`): the
    // text is left unread, and whoever asked is told so.
    if out_of_work() {
        return Read {
            too_deep: true,
            ..Read::default()
        };
    }
    let all: Vec<char> = command.chars().collect();
    let mut texts = texts;
    loop {
        let mut chars = Cursor::new(&all);
        chars.depth = depth;
        chars.texts = texts;
        work(all.len() / PER_STEP);
        let mut out = read_lines(&mut chars, shell, way, false, record);
        out.settle();
        // Each opening that never closed was followed to the end of the
        // text.
        spend(all.len().saturating_mul(1 + chars.doubts));
        // What `cat` or `tee` prints, and what `git` or `gh` is given as
        // a message: the first is run by a pipe as well, the second only
        // where a program is not what its name says, or the words of the
        // line may be a list and no command ([`Read::listed`]).
        let text = |message: bool| {
            out.heredocs
                .iter()
                .any(|heredoc| heredoc.text && heredoc.message == message)
        };
        if texts
            && ((text(false) && out.runs_what_it_prints(&all))
                || ((text(true) || !out.posted.is_empty()) && (out.renames() || out.listed))
                || out.valued)
        {
            texts = false;
            continue;
        }
        return out;
    }
}

/// Read from where `chars` stands: to the end of the text, or, for a
/// substitution (`nested`), to the `)` that closes it.
fn read_lines(chars: &mut Cursor<'_>, shell: Shell, way: Way, nested: bool, record: bool) -> Read {
    let mut r = Reader::new(shell, way, nested, record);
    // The here-documents of the line being read: their lines start after
    // its end.
    let mut awaited: Vec<Awaited> = Vec::new();
    // Where the last line of the text starts, once it is asked for: a
    // `<<` before it has lines after it.
    let mut last_line: Option<Option<usize>> = None;
    let before = way == Way::AsBefore;
    // No more work may be done for the command (see `work_for`): the
    // text is left unread, and whoever asked is told so.
    if out_of_work() {
        chars.at = chars.all.len();
        r.out.too_deep = true;
    }

    while let Some(c) = chars.next() {
        let at = chars.at - 1;
        r.here = at;
        work(TURN_STEPS);
        // The work for the command is used up in the middle of a text
        // (see `work_for`): the rest of it is left unread.
        if at.is_multiple_of(256) && out_of_work() {
            chars.at = chars.all.len();
            r.out.too_deep = true;
            break;
        }
        // A backslash at the end of a line joins the next line to it: what
        // follows this character is what follows it there (`$`, backslash,
        // newline, `(` is a substitution). Looked for after the characters
        // an operator may start with, and nowhere else: not after a
        // newline, where the lines of a here-document may begin.
        if matches!(c, '$' | '<' | '>' | '(' | '|' | ';') {
            chars.join_lines();
        }
        // Where the character after this one stands.
        let next = chars.at;
        // Arithmetic, up to where it ends: `$(( … ))`, `$[ … ]`, and
        // `(( … ))` where a command starts. `<<` is a shift in there, and
        // no here-document inside `${ … }` either.
        if at >= r.arithmetic && !before {
            let end = match c {
                '$' if chars.peek() == Some(&'(') && chars.all.get(next + 1) == Some(&'(') => {
                    chars.matching(next + 1, '(', ')')
                }
                '$' if chars.peek() == Some(&'[') => chars.matching(next + 1, '[', ']'),
                '$' if chars.peek() == Some(&'{') => chars.matching(next + 1, '{', '}'),
                '(' if chars.peek() == Some(&'(')
                    && chars.doubts < DOUBTS
                    && r.only_parentheses()
                    && r.at_command_start() =>
                {
                    // An arithmetic command only when both close together.
                    let close = chars.matching(next + 1, '(', ')');
                    let both = close.filter(|close| chars.all.get(close + 1) == Some(&')'));
                    chars.doubts += usize::from(close.is_some() && both.is_none());
                    both.map(|close| close + 1)
                }
                _ => None,
            };
            if let Some(end) = end {
                r.arithmetic = end + 1;
                if chars.peek() == Some(&'{') {
                    r.braces = end + 1;
                    r.braces_opens = r.opens.len();
                }
            }
        }
        // A `<<` with `((` or `$[` in front of it on its line may be a
        // shift, whatever it is taken for here.
        let after_arithmetic =
            c == '<' && chars.peek() == Some(&'<') && chars.arithmetic_before(at);
        // What a substitution runs is noted where it starts; its words are
        // read on as words of the line.
        if r.record && at >= r.noted && matches!(c, '$' | '<' | '>') && chars.peek() == Some(&'(') {
            // The value of a variable is not split into words: a `$(cat
            // <<'EOF' … EOF)` that is all or part of it is the text it
            // prints, as it is inside double quotes.
            let value = c == '$' && r.words_are_sure(nested, at, chars) && r.assigns();
            let end = r.note_ahead(chars, at, value);
            if let Some(text) = r.text.take() {
                r.word.push_str(&text);
                r.in_word = true;
                chars.at = end;
                continue;
            }
        }
        // What the shell expands when the command runs.
        r.expands |= match c {
            '$' => !matches!(chars.peek(), Some('\'' | '"')),
            '`' => true,
            _ => false,
        };
        r.follow_regex(c);
        match c {
            '\\' => match chars.next() {
                // Nothing to take: not a line the shell runs as it stands.
                None => r.out.parsed.unsure = true,
                Some('\n') => {}
                Some(next) => {
                    r.escaped |= !r.word.is_empty();
                    r.word.push(next);
                    r.in_word = true;
                    r.plain = false;
                }
            },
            '\'' => {
                r.in_word = true;
                r.plain = false;
                if !r.single_quoted(chars) {
                    r.out.parsed.unsure = true;
                }
            }
            '"' => {
                // The value of `git commit -m` and the like: a message,
                // which the program shows to people and does not run. So
                // is the value of a variable (`x="$(cat <<'EOF' … EOF)"`):
                // text, until something uses it. Only where this is a
                // command for sure: not inside `${ … }` or arithmetic,
                // where a `;` ends none (`eval ${x:-a; git commit -m
                // "…"}`), and not after an opening that never closed.
                let posted = r.words_are_sure(nested, at, chars)
                    && (posts_text(&r.words, &r.word) || r.assigns());
                r.in_word = true;
                r.plain = false;
                if !r.double_quoted(chars, posted) {
                    r.out.parsed.unsure = true;
                }
            }
            // A command line of its own, whatever stands in it. One that
            // never closes is not read for sure: the text after the
            // backtick is read on as part of the line.
            '`' if !before => {
                r.in_word = true;
                r.out.renewed = true;
                if !r.backticked(chars, false) {
                    chars.rewind(at + 1);
                }
                match nested {
                    true => r.word.push(c),
                    false => r.word.extend(&chars.all[at..chars.at]),
                }
            }
            // `$"rm"` is a quoted word like any other; `$'rm'` is one whose
            // escapes bash decodes (`$'\x72m'` is `rm` too).
            '$' if chars.peek() == Some(&'"') => {
                r.in_word = true;
                r.plain = false;
            }
            '$' if chars.peek() == Some(&'\'') => {
                r.in_word = true;
                r.plain = false;
                r.out.sh_differs = true;
                match shell {
                    Shell::Bash => {
                        chars.next();
                        if !ansi_c_quoted(chars, &mut r.word) {
                            r.out.parsed.unsure = true;
                        }
                    }
                    // The quote that follows is an ordinary one.
                    Shell::Sh => r.word.push('$'),
                }
            }
            // A comment, up to the end of the line.
            '#' if r.comment_may_start() => {
                if r.comment_starts(at) {
                    // Read as before, a substitution written after `>#`
                    // counted, comment or not: it still does.
                    let after_operator = at
                        .checked_sub(1)
                        .is_some_and(|prev| matches!(chars.all[prev], '<' | '>'));
                    // Each is followed to the end of the text: a few at
                    // most (see [`DOUBTS`]).
                    if before && after_operator && r.notes(at) && chars.doubts < DOUBTS {
                        chars.doubts += 1;
                        r.heredoc_expansions(&chars.text(at, chars.all.len()), true);
                    }
                    r.out.renewed |= after_operator;
                    while chars.next_if(|next| *next != '\n').is_some() {}
                } else {
                    r.word.push(c);
                    r.in_word = true;
                }
            }
            // In a substitution read to its end: what is open, and the `)`
            // that closes it. A parenthesis of the text inside `${ … }`
            // opens and closes nothing (`${x:-)}`); a substitution in
            // there does.
            '(' | ')'
                if r.nested
                    && at < r.braces
                    && r.opens.len() <= r.braces_opens
                    && !(c == '(' && substitution_opens(chars.all, at)) =>
            {
                r.word.push(c);
                r.in_word = true;
            }
            '(' if r.nested => {
                if substitution_opens(chars.all, at) {
                    // A command line of its own: the words of the command
                    // around it wait until it closes.
                    let words = std::mem::take(&mut r.words);
                    r.opens
                        .push(Open::Substitution(words, r.prefix, r.redirect.take()));
                    r.prefix = 0;
                    r.word.clear();
                    r.in_word = false;
                    r.plain = true;
                } else {
                    // The pattern of a `case` arm may stand in parentheses.
                    if let Some(Open::Case(Case::Pattern(begun))) = r.opens.last_mut() {
                        *begun = true;
                    }
                    r.opens.push(Open::Paren);
                    r.word.push(c);
                    r.in_word = true;
                }
            }
            ')' if r.nested => {
                r.keyword();
                // A `case` with no word or no `in` after it is none.
                while matches!(r.opens.last(), Some(Open::Case(Case::Word | Case::In))) {
                    r.opens.pop();
                }
                match r.opens.last() {
                    None => {
                        r.out.closed = true;
                        break;
                    }
                    // The `)` after a pattern closes nothing.
                    Some(Open::Case(Case::Pattern(_))) => {
                        r.arm();
                        continue;
                    }
                    Some(Open::Case(_)) => {}
                    Some(Open::Paren) => {
                        r.opens.pop();
                        // `(pattern)`.
                        if matches!(r.opens.last(), Some(Open::Case(Case::Pattern(_)))) {
                            r.arm();
                            continue;
                        }
                    }
                    Some(Open::Substitution(..)) => {
                        if let Some(Open::Substitution(words, prefix, redirect)) = r.opens.pop() {
                            r.words = words;
                            r.prefix = prefix;
                            r.redirect = redirect;
                        }
                        // The word it stands in goes on, and is no word
                        // of the shell's own.
                        r.word.clear();
                        r.word.push_str("$(");
                        r.plain = true;
                        r.escaped = false;
                    }
                }
                r.word.push(c);
                r.in_word = true;
            }
            ' ' | '\t' => r.end_word(),
            ';' | '|' | '&' | '\n' => {
                r.ended = None;
                r.end_command();
                if matches!(c, '|' | '&') {
                    r.out.joined.extend(r.ended);
                    r.joins = true;
                }
                // What runs in a shell of its own ([`Read::apart`]): the
                // command a `|` takes its input from, and the list a `&`
                // puts in the background. Not `||` and `&&`, and not the
                // `&` of a redirect (`&>file`, `<&3`).
                let background = c == '&'
                    && !matches!(chars.peek(), Some('&' | '>'))
                    && !at
                        .checked_sub(1)
                        .is_some_and(|before| matches!(chars.all[before], '<' | '&' | '|'));
                if !nested && let Some(ended) = r.ended {
                    let run = match c {
                        '|' if chars.peek() != Some(&'|') => r.element,
                        '&' if background => r.list,
                        _ => None,
                    };
                    if let Some(start) = run {
                        r.out.apart.push(start.min(ended)..ended + 1);
                    }
                }
                // What the next command stands behind ([`Link`]). The `&`
                // of a redirect (`&>file`, `<&3`, `>&2`) and the second
                // character of `&&` and `|&` say nothing new; a line that
                // ends behind `&&`, `||` or `|` goes on in the next.
                let behind = at
                    .checked_sub(1)
                    .is_some_and(|before| matches!(chars.all[before], '<' | '>' | '&' | '|'));
                let said = r.out.parsed.segments.len() > r.linked;
                r.amp = c == '&' && chars.peek() == Some(&'>') && r.ended.is_some();
                let link = match c {
                    '&' if behind || chars.peek() == Some(&'>') => None,
                    '&' if chars.peek() == Some(&'&') => Some(Link::And),
                    '|' if chars.peek() == Some(&'|') => Some(Link::Or),
                    '|' => Some(Link::Pipe),
                    '\n' if !said && r.link != Link::Start => None,
                    _ => Some(Link::Start),
                };
                if let Some(link) = link {
                    r.link = link;
                    r.linked = r.out.parsed.segments.len();
                }
                // Where the next list and the next command start.
                match c {
                    ';' | '\n' => (r.list, r.element) = (None, None),
                    '&' if background => (r.list, r.element) = (None, None),
                    _ => r.element = None,
                }
                // `;;`, `;&` and `;;&` end an arm of a `case`: a pattern,
                // or `esac`, is next.
                if c == ';'
                    && r.nested
                    && r.opens.last() == Some(&Open::Case(Case::Arm))
                    && matches!(chars.peek(), Some(';' | '&'))
                {
                    if chars.next_if_eq(&';').is_some() {
                        let _ = chars.next_if_eq(&'&');
                    } else {
                        chars.next();
                    }
                    r.opens.pop();
                    r.opens.push(Open::Case(Case::Pattern(false)));
                }
                if c == '|' {
                    r.out.parsed.has_pipe = true;
                    // `|` and `|&` feed the next command; `||` runs it
                    // instead.
                    r.piped = chars.next_if_eq(&'|').is_none();
                }
                if c == '\n' {
                    r.here_documents(chars, &mut awaited);
                }
            }
            '>' => {
                // A number right in front of it is the descriptor.
                if r.plain && r.in_word && r.word.chars().all(|c| c.is_ascii_digit()) {
                    r.out.input_replaced |= r.word.chars().all(|c| c == '0');
                    r.word.clear();
                    r.in_word = false;
                }
                r.end_word();
                if let Some(operator) = r.redirect.take() {
                    r.out.parsed.segments.push(Segment::Redirect {
                        operator: operator.to_string(),
                        target: String::new(),
                    });
                }
                r.redirect = Some(match chars.next_if_eq(&'>') {
                    Some(_) => ">>",
                    None => ">",
                });
                // `>|` writes like `>`; `>&2` names a descriptor. `>&file`
                // and `>& file` write both outputs to the file, like
                // `&>file`: the word behind the `&` is the target then.
                let _ = chars.next_if_eq(&'|');
                if chars.next_if_eq(&'&').is_some() {
                    let rest = &chars.all[chars.at.min(chars.all.len())..];
                    let word = rest
                        .iter()
                        .skip_while(|next| matches!(next, ' ' | '\t'))
                        .take_while(|next| {
                            !next.is_whitespace()
                                && !matches!(next, ';' | '|' | '&' | '<' | '>' | '(' | ')' | '`')
                        });
                    // `2`, `-`, `3-`: digits, and one `-` at the end.
                    let (mut any, mut closed, mut other) = (false, false, false);
                    for next in word {
                        any = true;
                        if closed || !(next.is_ascii_digit() || *next == '-') {
                            other = true;
                            break;
                        }
                        closed = *next == '-';
                    }
                    let descriptor = any && !other;
                    if descriptor || !any {
                        r.word.push('&');
                        r.in_word = true;
                        r.plain = false;
                        r.duplicates = descriptor;
                        // `>& 2` is `>&2`.
                        while descriptor
                            && chars.next_if(|next| matches!(next, ' ' | '\t')).is_some()
                        {
                        }
                    }
                }
            }
            // A shift, with lines after it that a here-document would take.
            '<' if way == Way::Exact && at < r.arithmetic && chars.peek() == Some(&'<') => {
                let last_line =
                    *last_line.get_or_insert_with(|| chars.all.iter().rposition(|c| *c == '\n'));
                r.out.shift |= last_line.is_some_and(|line| line > at);
                r.out.renewed = true;
                r.word.push(c);
                r.in_word = true;
            }
            // A here-document. Read as before, one with `((` or `$[` in
            // front of it on its line is none.
            '<' if !(before && after_arithmetic) && chars.peek() == Some(&'<') => {
                chars.next();
                if chars.next_if_eq(&'<').is_some() {
                    // A here-string: its word is an argument like any
                    // other, and one of its own (`sh<<<x` is `sh <<<x`; a
                    // number in front of it is the descriptor).
                    if r.plain && r.word.chars().all(|c| c.is_ascii_digit()) {
                        r.word.clear();
                    } else {
                        r.end_word();
                    }
                    r.word.push_str("<<<");
                    r.in_word = true;
                    r.plain = false;
                    // `<<<(…)` is no line a shell runs; what stands in
                    // the parentheses counted before, and still does.
                    if r.notes(chars.at - 1) && chars.peek() == Some(&'(') {
                        r.note_ahead(chars, chars.at - 1, false);
                    }
                    continue;
                }
                let mut input = true;
                if r.plain && r.word.chars().all(|c| c.is_ascii_digit()) {
                    input = r.word.chars().all(|c| c == '0');
                    r.word.clear();
                }
                r.end_word();
                let strip_tabs = chars.next_if_eq(&'-').is_some();
                while chars.next_if(|next| matches!(next, ' ' | '\t')).is_some() {}
                let word = chars.at;
                let (delimiter, literal, plain) = heredoc_delimiter(chars);
                // The word is text for the shell. A substitution written
                // in it counted before, with what follows it, and still
                // does.
                // Each of them is followed to the end of the text: a few
                // at most (see [`DOUBTS`]). What stands behind those is
                // in what was noted for them.
                let written = chars.text(word, chars.at + 1);
                if r.notes(word)
                    && (written.contains('`') || written.contains("$("))
                    && chars.doubts < DOUBTS
                {
                    chars.doubts += 1;
                    r.heredoc_expansions(&chars.text(word, chars.all.len()), true);
                }
                r.out.parsed.unsure = true;
                // It may be a shift after all: its lines are read as
                // commands, and the line as it was read before.
                let doubtful = after_arithmetic || chars.doubts >= DOUBTS;
                r.out.doubt |= doubtful;
                r.heredocs.push(r.out.heredocs.len());
                awaited.push(Awaited {
                    heredoc: r.out.heredocs.len(),
                    delimiter,
                    strip_tabs,
                    inside: (at < r.noted && !before).then_some(r.noted),
                });
                r.out.heredocs.push(Heredoc {
                    program: None,
                    input,
                    lines: 0..0,
                    body: String::new(),
                    literal,
                    plain,
                    ended: false,
                    doubtful,
                    text: false,
                    message: false,
                    at: 0..0,
                });
            }
            _ => {
                // A parenthesis that opens inside a word is no subshell
                // and no substitution: an array (`x=(`), a pattern
                // (`@(a|b)`), a function. Words in it are no commands.
                r.out.listed |= c == '('
                    && at >= r.arithmetic
                    && !r.word.is_empty()
                    && !r.word.ends_with(['$', '<', '>', '(']);
                // A parenthesis of the shell's own: outside quotes (those
                // never come here), arithmetic, `${ … }` and the pattern
                // after `=~`.
                if at >= r.arithmetic && r.regex.is_none() {
                    match c {
                        '(' => r.opened += 1,
                        ')' => r.closed += 1,
                        _ => {}
                    }
                }
                r.word.push(c);
                r.in_word = true;
            }
        }
    }
    // More that never closes than is followed to the end: not read for
    // sure.
    if chars.doubts >= DOUBTS {
        r.out.parsed.unsure = true;
    }
    r.end_command();
    r.out
}

/// `>&2`, `2>&1`, `>&-` duplicate a descriptor. `>& file` writes a file and
/// must not share this exception.
/// Commands that destroy work in ways a human should see first, even when
/// ask-tier commands are auto-approved. `None` for everything else.
fn dangerous(base: &str, args: &[String]) -> Option<&'static str> {
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let short = |c: char| {
        args.iter()
            .any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
    };
    match base {
        "rm" if short('r') || short('R') || has("--recursive") => Some("recursive delete"),
        "find"
            if has("-delete")
                || args.windows(2).any(|w| {
                    (w[0] == "-exec" || w[0] == "-execdir") && w[1].rsplit('/').next() == Some("rm")
                }) =>
        {
            Some("find deletes files")
        }
        "fd" | "fdfind"
            if args.windows(2).any(|w| {
                matches!(w[0].as_str(), "-x" | "-X" | "--exec" | "--exec-batch")
                    && w[1].rsplit('/').next() == Some("rm")
            }) =>
        {
            Some("fd runs rm on every result")
        }
        "xargs" if args.iter().any(|a| a.rsplit('/').next() == Some("rm")) => {
            Some("xargs runs rm on every input")
        }
        "chmod" | "chown" | "chgrp" if short('R') || has("--recursive") => {
            Some("recursive permission or ownership change")
        }
        "shred" | "wipefs" => Some("destroys file contents"),
        "truncate"
            if args.iter().any(|a| {
                a.starts_with("-s")
                    || a.starts_with("--size")
                    || a.starts_with("-r")
                    || a.starts_with("--reference")
            }) =>
        {
            Some("truncate discards file contents")
        }
        "dd" if args
            .iter()
            .filter_map(|a| a.strip_prefix("of="))
            .any(|target| !writes_no_file(target)) =>
        {
            Some("dd overwrites data in place")
        }
        // `-n` and `--dry-run` only say what would go.
        "rsync" if has_option(args, &RSYNC_DELETES, "") && !rsync_dry_run(args) => {
            let elsewhere = plain_words(args).any(|word| {
                word.starts_with("rsync://")
                    || word
                        .split_once(':')
                        .is_some_and(|(host, _)| !host.is_empty() && !host.contains('/'))
            });
            Some(if elsewhere {
                RSYNC_ELSEWHERE
            } else {
                RSYNC_HERE
            })
        }
        "crontab" if short('r') => Some("crontab -r removes every scheduled job of the user"),
        "git" => {
            // The subcommand comes after git's own options and their
            // values (`git -C repo -c k=v reset --hard`); its options and
            // arguments are what follows it.
            let (sub, args) = match git_subcommand(args).split_first() {
                Some((sub, rest)) => (Some(sub.as_str()), rest),
                None => (None, args),
            };
            let has = |flag: &str| args.iter().any(|a| a == flag);
            let short = |c: char| {
                args.iter()
                    .any(|a| a.starts_with('-') && !a.starts_with("--") && a[1..].contains(c))
            };
            match sub {
                Some("reset") if has("--hard") => {
                    Some("git reset --hard discards uncommitted work")
                }
                Some("clean") if short('f') || has("--force") => {
                    Some("git clean deletes untracked files")
                }
                Some("push")
                    if short('f')
                        || has("--force")
                        || args.iter().any(|a| a.starts_with("--force-with-lease"))
                        || args.iter().any(|a| a.starts_with('+')) =>
                {
                    Some("force push rewrites remote history")
                }
                Some("branch") if has("-D") => Some("git branch -D deletes an unmerged branch"),
                Some("stash") if has("drop") || has("clear") => {
                    Some("git stash drop/clear discards work")
                }
                Some("checkout") | Some("restore") if has(".") => {
                    Some("discards local changes to every file")
                }
                _ => None,
            }
        }
        // What these delete is not in the workspace and does not come
        // back: containers, volumes, cluster resources, releases, whole
        // infrastructures. Never for a session.
        "docker" | "podman" | "nerdctl" => after_global_options(args).find_map(containers),
        "docker-compose" | "podman-compose" => after_global_options(args).find_map(compose),
        "kubectl" | "oc" => after_global_options(args).find_map(|words| {
            let force = || words.iter().any(|a| a == "--force" || a == "--force=true");
            match words.first().map(String::as_str) {
                Some("delete") => Some("delete removes resources from the cluster"),
                Some("drain") => Some("drain evicts every pod from a node"),
                Some("adm") if words.get(1).is_some_and(|a| a == "drain") => {
                    Some("drain evicts every pod from a node")
                }
                Some("replace") if force() => {
                    Some("replace --force deletes the resource and creates it again")
                }
                _ => None,
            }
        }),
        "helm" => after_global_options(args).find_map(|words| {
            matches!(
                words.first().map(String::as_str),
                Some("uninstall" | "delete" | "del" | "un")
            )
            .then_some("uninstall removes a release and everything it deployed")
        }),
        "terraform" | "tofu" => after_global_options(args).find_map(|words| {
            // `-destroy`, `--destroy=true`; `-destroy=false` is none.
            let destroy = || {
                words.iter().any(|a| {
                    let (name, value) = a.split_once('=').unwrap_or((a, "true"));
                    matches!(name, "-destroy" | "--destroy")
                        && !matches!(value.to_ascii_lowercase().as_str(), "false" | "f" | "0")
                })
            };
            match words.first().map(String::as_str) {
                Some("destroy") => Some("destroy deletes the infrastructure it manages"),
                Some("apply") if destroy() => {
                    Some("apply -destroy deletes the infrastructure it manages")
                }
                Some("state") if words.get(1).is_some_and(|a| a == "rm") => {
                    Some("state rm makes it forget resources it manages, which stay behind")
                }
                Some("workspace") if words.get(1).is_some_and(|a| a == "delete") => {
                    Some("workspace delete removes a workspace and its state")
                }
                _ => None,
            }
        }),
        // Cloud storage, cloud resources and database servers: what
        // these delete is on another machine and does not come back.
        _ => deletes_elsewhere(base, args),
    }
}

/// The long options of `rsync` that take no value: the word after one of
/// them is an option or a path of its own.
const RSYNC_FLAGS: [&str; 62] = [
    "archive",
    "verbose",
    "quiet",
    "recursive",
    "relative",
    "update",
    "inplace",
    "append",
    "dirs",
    "links",
    "copy-links",
    "hard-links",
    "perms",
    "executability",
    "acls",
    "xattrs",
    "owner",
    "group",
    "devices",
    "specials",
    "times",
    "omit-dir-times",
    "sparse",
    "dry-run",
    "whole-file",
    "one-file-system",
    "existing",
    "ignore-existing",
    "remove-source-files",
    "del",
    "delete",
    "delete-before",
    "delete-during",
    "delete-delay",
    "delete-after",
    "delete-excluded",
    "delete-missing-args",
    "ignore-errors",
    "force",
    "partial",
    "delay-updates",
    "prune-empty-dirs",
    "numeric-ids",
    "ignore-times",
    "size-only",
    "compress",
    "cvs-exclude",
    "stats",
    "human-readable",
    "progress",
    "itemize-changes",
    "checksum",
    "mkpath",
    "fuzzy",
    "safe-links",
    "backup",
    "super",
    "fake-super",
    "list-only",
    "ipv4",
    "ipv6",
    "protect-args",
];

/// Whether the argument at `at` is an option of the program itself, and
/// not the value of the option in front of it (`--exclude -n`): nothing
/// stands in front of it, or a word that is no option, or an option that
/// takes no value. `flags`: the long options known to take none (one with
/// `=value` in it has its value); `letters`: whether a group of short
/// options takes none.
fn own_option(args: &[String], at: usize, flags: &[&str], letters: impl Fn(&str) -> bool) -> bool {
    let Some(before) = at.checked_sub(1).and_then(|before| args.get(before)) else {
        return true;
    };
    match (before.strip_prefix("--"), before.strip_prefix('-')) {
        (Some(long), _) => long.contains('=') || flags.contains(&long) || long.starts_with("no-"),
        (None, Some(group)) if !group.is_empty() => letters(group),
        _ => true,
    }
}

/// Whether an `rsync` call only says what it would do: `--dry-run`, or
/// `-n` among letters that are options and take no value, as an option of
/// its own ([`own_option`]).
fn rsync_dry_run(args: &[String]) -> bool {
    // `-e`, `-f`, `-B`, `-T`, `-M` and `-@` take what follows them.
    let flags_only = |group: &str| {
        group
            .chars()
            .all(|c| c.is_ascii_alphanumeric() && !"efBTM".contains(c))
    };
    args.iter().enumerate().any(|(at, arg)| {
        let named = match arg.strip_prefix("--") {
            Some(long) => long == "dry-run",
            None => arg
                .strip_prefix('-')
                .is_some_and(|group| group.contains('n') && flags_only(group)),
        };
        named && own_option(args, at, &RSYNC_FLAGS, flags_only)
    })
}

/// The settings of `ssh -o` that name a command `ssh` runs on this
/// machine (`LocalCommand` once `PermitLocalCommand` is on, which the
/// same line or its configuration may say).
const SSH_RUNS: [&str; 3] = ["proxycommand", "localcommand", "knownhostscommand"];

/// The long options of `tar` whose value is a command it runs.
const TAR_RUNS: [&str; 6] = [
    "to-command",
    "use-compress-program",
    "rsh-command",
    "rmt-command",
    "info-script",
    "new-volume-script",
];

/// The options of `git filter-branch` whose value is a shell command.
const GIT_FILTERS: [&str; 8] = [
    "setup",
    "env-filter",
    "tree-filter",
    "index-filter",
    "parent-filter",
    "msg-filter",
    "commit-filter",
    "tag-name-filter",
];

/// The programs that run on another side for `git`, named by an option.
const GIT_PACKS: [&str; 3] = ["upload-pack", "receive-pack", "exec"];

/// Editors and pagers that run a shell command from their own command
/// line (`vim -c '!cmd'`, `less '+!cmd'`).
const EDITORS: [&str; 9] = [
    "vim", "vi", "nvim", "view", "ex", "vimdiff", "gvim", "less", "more",
];

/// The value of the long option at `at` when it is one of `names`:
/// `--name=value`, or the next word. `cut`: the program takes a name cut
/// short as well (`--to-comm` for `--to-command`, `--ev` for `--eval`), as
/// getopt does; two letters or more count, which is more than it would
/// take.
fn long_value<'a>(args: &'a [String], at: usize, names: &[&str], cut: bool) -> Option<&'a str> {
    let arg = args.get(at)?.strip_prefix("--")?;
    let (name, value) = match arg.split_once('=') {
        Some((name, value)) => (name, Some(value)),
        None => (arg, None),
    };
    let named = names
        .iter()
        .any(|full| *full == name || (cut && name.len() >= 2 && full.starts_with(name)));
    if !named {
        return None;
    }
    value.or_else(|| args.get(at + 1).map(String::as_str))
}

/// The value of the short option `letter` in the word at `at`: the rest
/// of the word, or the next word when the letter ends it (`-e ssh`,
/// `-avze ssh`, `-oProxyCommand=…`).
fn short_value(args: &[String], at: usize, letter: char) -> Option<&str> {
    let group = args
        .get(at)?
        .strip_prefix('-')
        .filter(|rest| !rest.is_empty() && !rest.starts_with('-'))?;
    let found = group.find(letter)?;
    match &group[found + letter.len_utf8()..] {
        "" => args.get(at + 1).map(String::as_str),
        rest => Some(rest),
    }
}

/// The commands a program is told to run by an option of its own: `ssh -o
/// ProxyCommand=…` and `LocalCommand`, `rsync -e` and `--rsh`, `tar
/// --to-command`, `--checkpoint-action=exec=…` and `-I`, `git rebase -x`,
/// `git submodule foreach`, `git bisect run`, the filters of `git
/// filter-branch`, `sort --compress-program`, `rg --pre`. Each is judged
/// as the command it is (see `Policy::unseen_danger`): `rsync -e ssh` is
/// `ssh`, `git rebase -x 'cargo test'` is `cargo test`.
fn told_to_run(base: &str, args: &[String]) -> Vec<String> {
    let mut out: Vec<&str> = Vec::new();
    let mut joined: Vec<String> = Vec::new();
    match base {
        "ssh" | "scp" | "sftp" => {
            for at in 0..args.len() {
                // `-o Key=value`, `-o 'Key value'`, `-oKey=value`.
                if let Some(setting) = short_value(args, at, 'o') {
                    let (key, value) = setting.split_once(['=', ' ']).unwrap_or((setting, ""));
                    if SSH_RUNS.contains(&key.trim().to_ascii_lowercase().as_str()) {
                        out.push(value);
                    }
                }
                // The program `scp` and `sftp` connect with.
                if base != "ssh" {
                    out.extend(short_value(args, at, 'S'));
                }
            }
        }
        "rsync" => {
            for at in 0..args.len() {
                out.extend(short_value(args, at, 'e'));
                out.extend(long_value(args, at, &["rsh", "rsync-path"], false));
            }
        }
        "tar" | "gtar" | "bsdtar" => {
            for at in 0..args.len() {
                out.extend(long_value(args, at, &TAR_RUNS, true));
                let action = long_value(args, at, &["checkpoint-action"], true);
                out.extend(action.and_then(|action| action.strip_prefix("exec=")));
                // `-I prog`; in a group of letters the value may be the
                // rest of the word or the next one: both are looked at.
                if let Some(program) = short_value(args, at, 'I') {
                    out.push(program);
                    out.extend(args.get(at + 1).map(String::as_str));
                }
            }
        }
        "sort" => {
            for at in 0..args.len() {
                out.extend(long_value(args, at, &["compress-program"], true));
            }
        }
        "rg" => {
            for at in 0..args.len() {
                out.extend(long_value(args, at, &["pre"], false));
            }
        }
        "git" => {
            let Some((command, rest)) = git_subcommand(args).split_first() else {
                return Vec::new();
            };
            match command.as_str() {
                "rebase" => {
                    for at in 0..rest.len() {
                        out.extend(short_value(rest, at, 'x'));
                        out.extend(long_value(rest, at, &["exec"], true));
                    }
                }
                "submodule" => {
                    if let Some(at) = rest.iter().position(|word| word == "foreach") {
                        let words: Vec<&str> = rest[at + 1..]
                            .iter()
                            .skip_while(|word| word.starts_with('-'))
                            .map(String::as_str)
                            .collect();
                        joined.push(words.join(" "));
                    }
                }
                "bisect" if rest.first().is_some_and(|word| word == "run") => {
                    joined.push(rest[1..].join(" "));
                }
                "filter-branch" => {
                    for at in 0..rest.len() {
                        out.extend(long_value(rest, at, &GIT_FILTERS, true));
                    }
                }
                "difftool" | "mergetool" => {
                    for at in 0..rest.len() {
                        out.extend(short_value(rest, at, 'x'));
                        out.extend(long_value(rest, at, &["extcmd"], true));
                    }
                }
                "clone" | "fetch" | "pull" | "push" | "ls-remote" => {
                    for at in 0..rest.len() {
                        out.extend(long_value(rest, at, &GIT_PACKS, true));
                    }
                }
                _ => {}
            }
        }
        _ if EDITORS.contains(&base) => {
            for (at, arg) in args.iter().enumerate() {
                // `+cmd`, `-c cmd`, `--cmd cmd`: a command of the editor;
                // `!` in it hands the rest to a shell.
                let command = match arg.strip_prefix('+') {
                    Some(command) => Some(command),
                    None => at
                        .checked_sub(1)
                        .filter(|before| matches!(args[*before].as_str(), "-c" | "--cmd"))
                        .map(|_| arg.as_str()),
                };
                out.extend(command.and_then(|command| Some(command.split_once('!')?.1)));
            }
        }
        _ => {}
    }
    joined.extend(out.into_iter().map(str::to_string));
    joined.retain(|text| !text.trim().is_empty() && !text.trim().eq_ignore_ascii_case("none"));
    joined
}

/// The programs `awk` is given on its command line: the first word that
/// is no option and no value of one, and what follows `-e` or `--source`.
/// Nothing when it reads its program from a file (`-f`).
fn awk_programs(args: &[String]) -> Vec<&str> {
    let mut programs = Vec::new();
    let mut from_file = false;
    let mut at = 0usize;
    while let Some(arg) = args.get(at) {
        at += 1;
        match arg.as_str() {
            "-e" | "--source" => {
                programs.extend(args.get(at).map(String::as_str));
                at += 1;
            }
            "-f" | "--file" | "-E" | "--exec" => {
                from_file = true;
                at += 1;
            }
            // Their value is the next word.
            "-F" | "-v" | "-i" | "-l" | "--field-separator" | "--assign" | "--include"
            | "--load" => at += 1,
            "--" => {
                programs.extend(args.get(at).map(String::as_str));
                break;
            }
            _ if arg.starts_with("--source=") => programs.push(&arg["--source=".len()..]),
            _ if arg.starts_with("-f") && !arg.starts_with("--") => from_file = true,
            _ if arg.len() > 1 && arg.starts_with('-') => {}
            _ => {
                if programs.is_empty() && !from_file {
                    programs.push(arg);
                }
                break;
            }
        }
    }
    programs
}

/// The shell commands an `awk` program runs, as far as they are written
/// in it: `system("…")`, `print | "…"`, `"…" | getline`, `print > "|…"`,
/// and the same through a variable that holds a string and nothing else
/// (`cmd = "date"; cmd | getline`). Each with whether it is all of the
/// command: `system("rm -rf " $1)` only starts with what is written.
/// Then those of them that are fed what the program prints (`print |
/// "sh"`): a shell there runs it. And whether the program runs one that
/// is not written in it at all (`system($0)`, `print | cmd` with a `cmd`
/// it puts together).
///
/// Strings, comments and patterns between slashes are stepped over: a `|`
/// in `/a|b/` or in `"a|b"` is no pipe.
fn awk_runs(program: &str) -> (Vec<(String, bool)>, Vec<String>, bool) {
    /// What was read last that is no blank.
    enum Last {
        Text(String),
        Name(String),
        Other,
    }
    /// The string that starts at `at` (after its opening quote), and
    /// where the text goes on behind it.
    fn string(chars: &[char], mut at: usize) -> (String, usize) {
        let mut text = String::new();
        while let Some(&c) = chars.get(at) {
            at += 1;
            match c {
                '"' => break,
                '\\' => {
                    text.extend(chars.get(at));
                    at += 1;
                }
                _ => text.push(c),
            }
        }
        (text, at)
    }
    let chars: Vec<char> = program.chars().collect();
    let letter = |c: char| c.is_alphanumeric() || c == '_';
    let after_blanks = |mut at: usize| {
        while chars.get(at).is_some_and(|c| *c == ' ' || *c == '\t') {
            at += 1;
        }
        at
    };
    // Whether a value ends at `at`: nothing is joined to it.
    let ends = |at: usize| {
        matches!(
            chars.get(after_blanks(at)),
            None | Some(')' | ';' | '\n' | '}' | '|' | ',' | '>')
        )
    };
    // The name that starts at `at`, and where it ends.
    let name_at = |at: usize| {
        let from = at.min(chars.len());
        let end = from + chars[from..].iter().take_while(|c| letter(**c)).count();
        (end > from).then(|| (chars[from..end].iter().collect::<String>(), end))
    };
    // The variables that hold a string and nothing else (`cmd = "date"`).
    let mut set: Vec<(String, String)> = Vec::new();
    let held = |set: &[(String, String)], name: &str| {
        set.iter()
            .rev()
            .find(|(known, _)| known == name)
            .map(|(_, text)| text.clone())
    };
    // The command at `at`: a string, or a variable that holds one. Its
    // text when that is written in the program, whether that is all of
    // it, and where the program goes on.
    let command_at = |at: usize, set: &[(String, String)]| -> (Option<(String, bool)>, usize) {
        let at = after_blanks(at);
        if chars.get(at) == Some(&'"') {
            let (text, end) = string(&chars, at + 1);
            return (Some((text, ends(end))), end);
        }
        match name_at(at) {
            Some((name, end)) => (held(set, &name).map(|text| (text, ends(end))), end),
            None => (None, at),
        }
    };
    let mut commands = Vec::new();
    // Those of them that are fed what the program prints.
    let mut fed = Vec::new();
    let mut unseen = false;
    let mut before = ';';
    let mut last = Last::Other;
    let mut at = 0usize;
    while let Some(&c) = chars.get(at) {
        at += 1;
        if c == ' ' || c == '\t' {
            continue;
        }
        let mut read = Last::Other;
        match c {
            '#' => {
                while chars.get(at).is_some_and(|c| *c != '\n') {
                    at += 1;
                }
                continue;
            }
            '"' => {
                let (text, end) = string(&chars, at);
                at = end;
                read = Last::Text(text);
            }
            // A pattern, where a value may start: not a division.
            '/' if "(,{;~!&|=\n".contains(before) => {
                let mut bracket = false;
                while let Some(&c) = chars.get(at) {
                    at += 1;
                    match c {
                        '\\' => at += 1,
                        '[' => bracket = true,
                        ']' => bracket = false,
                        '/' if !bracket => break,
                        '\n' => break,
                        _ => {}
                    }
                }
            }
            '|' if chars.get(at) == Some(&'|') => at += 1,
            '|' => {
                // `|&` is a pipe both ways.
                if chars.get(at) == Some(&'&') {
                    at += 1;
                }
                let getline = name_at(after_blanks(at)).is_some_and(|(name, _)| name == "getline");
                let command = match getline {
                    // What stands in front of the pipe is the command.
                    true => match &last {
                        Last::Text(text) => Some((text.clone(), true)),
                        Last::Name(name) => held(&set, name).map(|text| (text, true)),
                        Last::Other => None,
                    },
                    false => {
                        let (command, end) = command_at(at, &set);
                        at = end;
                        command
                    }
                };
                match command {
                    Some(command) => {
                        if !getline {
                            fed.push(command.0.clone());
                        }
                        commands.push(command);
                    }
                    None => unseen = true,
                }
            }
            // `print > "|cmd"`.
            '>' => {
                let from = after_blanks(at + usize::from(chars.get(at) == Some(&'>')));
                if chars.get(from) == Some(&'"') {
                    let (target, _) = string(&chars, from + 1);
                    if let Some(command) = target.strip_prefix('|') {
                        fed.push(command.to_string());
                        commands.push((command.to_string(), true));
                    }
                }
            }
            _ if letter(c) && !c.is_ascii_digit() => {
                let (name, end) = name_at(at - 1).unwrap_or_default();
                at = end.max(at);
                let next = after_blanks(at);
                let sets = chars.get(next) == Some(&'=')
                    && !matches!(chars.get(next + 1), Some('=' | '~'));
                if name == "system" && chars.get(next) == Some(&'(') {
                    let (command, end) = command_at(next + 1, &set);
                    at = end;
                    match command {
                        Some(command) => commands.push(command),
                        None => unseen = true,
                    }
                } else if sets {
                    // `name = "text"` and nothing more: what it holds.
                    // Set to anything else, it is not known any more.
                    set.retain(|(known, _)| *known != name);
                    let value = after_blanks(next + 1);
                    if chars.get(value) == Some(&'"') {
                        let (text, end) = string(&chars, value + 1);
                        if matches!(chars.get(after_blanks(end)), None | Some(';' | '\n' | '}')) {
                            set.push((name, text));
                        }
                        at = end;
                    }
                } else {
                    read = Last::Name(name);
                }
            }
            _ => {}
        }
        // A `)` behind a string or a name leaves it: `("date") | getline`.
        if c != ')' {
            last = read;
        }
        before = c;
    }
    (commands, fed, unseen)
}

/// The options of `rsync` that delete: what the receiving side has and
/// the source has not, or the source files once they are copied.
const RSYNC_DELETES: [&str; 9] = [
    "del",
    "delete",
    "delete-before",
    "delete-during",
    "delete-delay",
    "delete-after",
    "delete-excluded",
    "delete-missing-args",
    "remove-source-files",
];

/// Why an `rsync` that deletes is dangerous when both sides are folders
/// of this machine: the kind of step a task repeats, so one a person may
/// allow for a session (see [`SESSION_DANGERS`]).
const RSYNC_HERE: &str = "rsync deletes files: what the source does not have, or the source \
                          itself";

/// The same with another machine on one side: a human answers every time.
const RSYNC_ELSEWHERE: &str = "rsync deletes files on another machine";

/// The programs that send SQL to a database, and the options that carry
/// it on the command line.
const SQL_CLIENTS: [(&str, &[&str], char); 5] = [
    ("psql", &["command"], 'c'),
    ("mysql", &["execute"], 'e'),
    ("mariadb", &["execute"], 'e'),
    ("clickhouse-client", &["query"], 'q'),
    ("sqlite3", &[], ' '),
];

/// Why SQL deletes for good: it drops a database, a schema or a table, or
/// empties one (`DROP DATABASE`, `DROP TABLE IF EXISTS`, `TRUNCATE`), in
/// any case of letters and with anything between the words that is no
/// word (`drop/**/table`). `None` for any other statement, a `DELETE`
/// among them: what that removes is in its `WHERE`, which is not read.
fn destructive_sql(text: &str) -> Option<&'static str> {
    let mut words = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|word| !word.is_empty());
    let mut dropping = false;
    words.find_map(|word| {
        let word = word.to_ascii_uppercase();
        let found = match word.as_str() {
            "TRUNCATE" => Some("the SQL empties a table (TRUNCATE)"),
            "DATABASE" | "SCHEMA" if dropping => {
                Some("the SQL drops a database or a schema with everything in it")
            }
            "TABLE" if dropping => Some("the SQL drops a table and the rows in it"),
            _ => None,
        };
        // `DROP TABLE`, `DROP TEMPORARY TABLE`, `DROP TABLE IF EXISTS`.
        dropping = word == "DROP" || (dropping && matches!(word.as_str(), "TEMPORARY" | "TEMP"));
        found
    })
}

/// The SQL a database client is given on its command line: the value of
/// `-c`/`--command` (`psql`), `-e`/`--execute` (`mysql`, `mariadb`),
/// `-q`/`--query` (`clickhouse-client`), every word after the options of
/// `sqlite3`, and what a here-string feeds any of them.
fn sql_given<'a>(base: &str, args: &'a [String]) -> Vec<&'a str> {
    let Some((_, long, short)) = SQL_CLIENTS.iter().find(|(client, ..)| *client == base) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (at, arg) in args.iter().enumerate() {
        out.extend(long_value(args, at, long, true));
        if *short != ' ' {
            out.extend(short_value(args, at, *short));
        } else if !arg.starts_with('-') {
            out.push(arg.as_str());
        }
        if let Some(text) = arg.strip_prefix("<<<") {
            out.push(text);
            out.extend(
                args.get(at + 1)
                    .filter(|_| text.is_empty())
                    .map(String::as_str),
            );
        }
    }
    out
}

/// The words of a call that are no options, in order: its subcommands and
/// what they work on, and the values of options written as their own
/// word, which are not told apart from them.
fn plain_words(args: &[String]) -> impl Iterator<Item = &str> {
    args.iter()
        .map(String::as_str)
        .filter(|arg| !arg.starts_with('-'))
}

/// Why a call of a command line for cloud storage, cloud resources or a
/// database server deletes what does not come back: buckets and the
/// objects in them, machines, databases, whole projects. `None` for a
/// program that is none of these, and for their calls that delete
/// nothing of the kind.
fn deletes_elsewhere(base: &str, args: &[String]) -> Option<&'static str> {
    let has = |word: &str| plain_words(args).any(|arg| arg.eq_ignore_ascii_case(word));
    // Asked only to say what it would do: the option for that, as an
    // option of its own and no value of another (`--exclude -n`). The
    // long options listed take no value; a short one in front of it may.
    let dry_run = |options: &[&str], flags: &[&str], letters: &str| {
        args.iter().enumerate().any(|(at, arg)| {
            options.contains(&arg.as_str())
                && own_option(args, at, flags, |group| {
                    group.chars().all(|c| letters.contains(c))
                })
        })
    };
    const AWS_FLAGS: [&str; 12] = [
        "delete",
        "recursive",
        "quiet",
        "dryrun",
        "exact-timestamps",
        "size-only",
        "only-show-errors",
        "follow-symlinks",
        "force",
        "debug",
        "sse",
        "page-size",
    ];
    const RCLONE_FLAGS: [&str; 16] = [
        "dry-run",
        "verbose",
        "quiet",
        "progress",
        "checksum",
        "update",
        "interactive",
        "fast-list",
        "delete-excluded",
        "delete-before",
        "delete-during",
        "delete-after",
        "ignore-existing",
        "size-only",
        "ignore-times",
        "track-renames",
    ];
    match base {
        "aws" => after_global_options(args).find_map(|words| {
            let (service, rest) = words.split_first()?;
            let action = plain_words(rest).next()?;
            match (service.as_str(), action) {
                ("s3", "rm" | "sync") if dry_run(&["--dryrun"], &AWS_FLAGS[..10], "") => None,
                ("s3", "rm") if has_option(rest, &["recursive"], "") => {
                    Some("aws s3 rm --recursive deletes every object under the prefix")
                }
                ("s3", "rb") => Some("aws s3 rb deletes the bucket"),
                ("s3", "sync") if has_option(rest, &["delete"], "") => {
                    Some("aws s3 sync --delete deletes what the source does not have")
                }
                _ if ["delete-", "terminate-", "purge-"]
                    .iter()
                    .any(|deletes| action.starts_with(deletes)) =>
                {
                    Some("the aws call deletes or terminates cloud resources")
                }
                _ => None,
            }
        }),
        "gsutil" => match plain_words(args).find(|arg| matches!(*arg, "rm" | "rb" | "rsync"))? {
            "rm" if has_option(args, &[], "rRam") => {
                Some("gsutil rm deletes objects in bulk (-r, -a or -m)")
            }
            "rb" => Some("gsutil rb deletes the bucket"),
            "rsync" if has_option(args, &[], "d") && !dry_run(&["-n"], &[], "mdrRncCeUiuPJq") => {
                Some("gsutil rsync -d deletes what the source does not have")
            }
            _ => None,
        },
        "gcloud" => {
            let mut words = plain_words(args);
            let storage_rm = words.next() == Some("storage") && words.next() == Some("rm");
            if storage_rm && has_option(args, &["recursive", "all-versions"], "r") {
                Some("gcloud storage rm --recursive deletes every object under the prefix")
            } else if plain_words(args).any(|word| word == "delete") {
                Some("the gcloud call deletes cloud resources")
            } else {
                None
            }
        }
        "az" => plain_words(args)
            .any(|word| matches!(word, "delete" | "delete-batch" | "purge"))
            .then_some("the az call deletes cloud resources"),
        "rclone" if dry_run(&["--dry-run", "-n"], &RCLONE_FLAGS, "vqnPicuLl") => None,
        "rclone" => {
            after_global_options(args).find_map(|words| match words.first().map(String::as_str) {
                Some("delete" | "deletefile" | "purge") => {
                    Some("rclone deletes the files of the path")
                }
                Some("sync") => Some("rclone sync deletes what the source does not have"),
                _ => None,
            })
        }
        "mc" | "mcli" => {
            after_global_options(args).find_map(|words| match words.first().map(String::as_str) {
                Some("rm") if has_option(args, &["recursive"], "r") => {
                    Some("mc rm --recursive deletes every object under the prefix")
                }
                Some("rb") => Some("mc rb deletes the bucket"),
                _ => None,
            })
        }
        "dropdb" => Some("dropdb deletes a database"),
        "mysqladmin" | "mariadb-admin" => {
            has("drop").then_some("mysqladmin drop deletes a database")
        }
        "redis-cli" | "valkey-cli" => {
            (has("flushall") || has("flushdb")).then_some("flushall and flushdb delete every key")
        }
        "mongo" | "mongosh" => (0..args.len())
            .filter_map(|at| long_value(args, at, &["eval"], true))
            .any(|code| code.contains("dropDatabase") || code.contains(".drop("))
            .then_some("the code drops a database or a collection"),
        _ => sql_given(base, args).into_iter().find_map(destructive_sql),
    }
}

/// The words of a call from where its subcommand may start: the first word
/// that is no option, and each word right after an option (the value of
/// the option, or the subcommand when it takes none). Which options of a
/// tool take a value is not known here, so an option in front of the
/// subcommand (`docker --context x system prune`, `kubectl -n ns delete`)
/// never hides it.
fn after_global_options(args: &[String]) -> impl Iterator<Item = &[String]> {
    let mut starts = Vec::new();
    let mut after_option = false;
    for (i, arg) in args.iter().enumerate() {
        if arg.len() > 1 && arg.starts_with('-') {
            after_option = !arg.contains('=');
            continue;
        }
        starts.push(i);
        if !std::mem::take(&mut after_option) {
            break;
        }
    }
    starts.into_iter().map(|start| &args[start..])
}

/// Whether one of these options is among `args`: a long one (also as
/// `--name=value`), or one of the letters in `short` (also in a group,
/// `-fv`).
fn has_option(args: &[String], long: &[&str], short: &str) -> bool {
    args.iter().any(|arg| match arg.strip_prefix("--") {
        Some(name) => long.contains(&name.split('=').next().unwrap_or(name)),
        None => arg.starts_with('-') && arg[1..].contains(|c| short.contains(c)),
    })
}

/// Why a `docker`, `podman` or `nerdctl` call, read from its subcommand
/// on, deletes containers, volumes or images for good.
fn containers(words: &[String]) -> Option<&'static str> {
    let (command, rest) = words.split_first()?;
    let next = rest.first().map(String::as_str);
    let removes = |words: &[String]| {
        has_option(words, &["force", "volumes"], "fv")
            .then_some("removes a container that may be running, or its volumes")
    };
    match (command.as_str(), next) {
        ("system", Some("prune")) => {
            Some("system prune deletes every unused container, network and image")
        }
        ("volume", Some("rm" | "remove" | "prune")) => Some("deletes volumes and the data in them"),
        ("container", Some("prune")) => Some("container prune deletes every stopped container"),
        ("container", Some("rm" | "remove")) => removes(rest),
        ("image", Some("prune")) if has_option(rest, &["all"], "a") => {
            Some("image prune --all deletes every image no container uses")
        }
        ("rm", _) => removes(rest),
        ("rmi", _) | ("image", Some("rm" | "remove")) if has_option(rest, &["force"], "f") => {
            Some("removes images by force, also ones a container uses")
        }
        ("compose", _) => after_global_options(rest).find_map(compose),
        _ => None,
    }
}

/// Why a `docker compose` call, read from its subcommand on, deletes the
/// volumes, images or containers of a project.
fn compose(words: &[String]) -> Option<&'static str> {
    let (command, rest) = words.split_first()?;
    match command.as_str() {
        "down" if has_option(rest, &["volumes", "rmi"], "v") => {
            Some("compose down deletes the volumes or images of the project")
        }
        "rm" if has_option(rest, &["force", "volumes"], "fv") => {
            Some("compose rm deletes the containers of the project and their volumes")
        }
        _ => None,
    }
}

/// The words of a `git` call from its subcommand on: after git's own
/// options and the values of those that take one.
fn git_subcommand(args: &[String]) -> &[String] {
    const TAKES_VALUE: [&str; 8] = [
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--super-prefix",
        "--config-env",
        "--attr-source",
    ];
    let mut i = 0usize;
    while i < args.len() && args[i].starts_with('-') {
        i += if TAKES_VALUE.contains(&args[i].as_str()) {
            2
        } else {
            1
        };
    }
    args.get(i..).unwrap_or_default()
}

/// What a runner is given to run.
enum Given<'a> {
    /// A string a shell reads where it runs (`ssh host '…'`, `watch …`).
    Text(String),
    /// A program and its arguments, run as they are.
    Words(&'a [String]),
}

/// The command a program carries to where it runs (see
/// `Policy::runs_elsewhere`).
struct Carried<'a> {
    /// The runner, for the reason: `ssh`, `docker exec`.
    runner: String,
    /// Where the command runs, for the reason.
    place: &'static str,
    given: Vec<Given<'a>>,
    /// Where the command starts is known.
    sure: bool,
    /// The words to look through when it is not.
    scan: &'a [String],
}

/// The options of a runner that stand in front of what it runs: the
/// letters that stand alone, the letters whose value follows, and the long
/// options whose value is the next word (`--name=value` is one word).
struct Options {
    flags: &'static str,
    values: &'static str,
    long_values: &'static [&'static str],
}

const SSH: Options = Options {
    flags: "46AaCfGgKkMNnqsTtVvXxYy",
    values: "BbcDEeFIiJLlmOopQRSWw",
    long_values: &[],
};
const MOSH: Options = Options {
    flags: "an46",
    values: "p",
    long_values: &[],
};
const SSHPASS: Options = Options {
    flags: "evhV",
    values: "pfdP",
    long_values: &[],
};
const DOCKER_EXEC: Options = Options {
    flags: "ditT",
    values: "euw",
    long_values: &[
        "--env",
        "--env-file",
        "--user",
        "--workdir",
        "--detach-keys",
        "--index",
    ],
};
const KUBE_EXEC: Options = Options {
    flags: "itqT",
    values: "cnfs",
    long_values: &[
        "--container",
        "--namespace",
        "--filename",
        "--pod-running-timeout",
        "--context",
        "--kubeconfig",
        "--cluster",
        "--user",
        "--server",
        "--token",
        "--as",
        "--request-timeout",
        "--cwd",
        "--env",
        "--group",
        "--mode",
        "--project",
        "--target",
    ],
};
const NSENTER: Options = Options {
    flags: "amuinpUCTrwFZe",
    values: "tSG",
    long_values: &["--target", "--setuid", "--setgid"],
};
const UNSHARE: Options = Options {
    flags: "muinpUCTfrc",
    values: "SGRw",
    long_values: &[
        "--setuid",
        "--setgid",
        "--root",
        "--wd",
        "--map-user",
        "--map-group",
        "--map-users",
        "--map-groups",
        "--propagation",
        "--setgroups",
    ],
};
const SYSTEMD_RUN: Options = Options {
    flags: "tqGdrSP",
    values: "upEMH",
    long_values: &[
        "--unit",
        "--property",
        "--setenv",
        "--machine",
        "--host",
        "--description",
        "--slice",
        "--uid",
        "--gid",
        "--nice",
        "--working-directory",
        "--on-active",
        "--on-boot",
        "--on-startup",
        "--on-unit-active",
        "--on-unit-inactive",
        "--on-calendar",
        "--timer-property",
        "--path-property",
        "--socket-property",
        "--service-type",
    ],
};
const CHROOT: Options = Options {
    flags: "",
    values: "",
    long_values: &["--userspec", "--groups"],
};
const WATCH: Options = Options {
    flags: "bcCdegprtwx",
    values: "nq",
    long_values: &["--interval", "--equexit"],
};
const FLOCK: Options = Options {
    flags: "sxenuoF",
    values: "wEc",
    long_values: &["--wait", "--timeout", "--conflict-exit-code", "--command"],
};
const RUNUSER: Options = Options {
    flags: "lmpPfh",
    values: "ugGswc",
    long_values: &[
        "--user",
        "--group",
        "--supp-group",
        "--shell",
        "--whitelist-environment",
        "--command",
        "--session-command",
    ],
};

/// Where the words after a runner's options start, looking from `from`:
/// the first word that is not an option or the value of one, or the word
/// after `--`. `sure` is cleared for an option that is not known: it may
/// take the next word as its value.
fn after_options(args: &[String], from: usize, options: &Options, sure: &mut bool) -> usize {
    let mut i = from;
    while let Some(arg) = args.get(i) {
        if arg == "--" {
            return i + 1;
        }
        if !arg.starts_with('-') || arg == "-" {
            break;
        }
        i += 1;
        if arg.starts_with("--") {
            if arg.contains('=') {
                // The value is in the word.
            } else if options.long_values.contains(&arg.as_str()) {
                i += 1;
            } else {
                *sure = false;
            }
            continue;
        }
        for (at, letter) in arg.char_indices().skip(1) {
            if options.values.contains(letter) {
                // The value is the rest of the word, or the next word.
                if at + letter.len_utf8() == arg.len() {
                    i += 1;
                }
                break;
            }
            if !options.flags.contains(letter) {
                *sure = false;
            }
        }
    }
    i.min(args.len())
}

/// What `base` with these arguments carries to another machine, a
/// container, another root, a later time or a lock; `None` for a program
/// that carries nothing, and for a call of one that names no command.
fn carried<'a>(base: &str, args: &'a [String]) -> Option<Carried<'a>> {
    const OTHER_SIDE: &str = " on the other side";
    const CONTAINER: &str = " in the container";
    let rest = |from: usize| args.get(from..).unwrap_or_default();
    let mut out = Carried {
        runner: base.to_string(),
        place: "",
        given: Vec::new(),
        sure: true,
        scan: args,
    };
    match base {
        "ssh" | "mosh" => {
            let options = if base == "ssh" { &SSH } else { &MOSH };
            let host = after_options(args, 0, options, &mut out.sure);
            // Options may follow the host as well.
            let start = after_options(args, host + 1, options, &mut out.sure);
            out.place = OTHER_SIDE;
            if start < args.len() {
                out.given.push(if base == "ssh" {
                    // ssh hands its words to the remote shell as one string.
                    Given::Text(args[start..].join(" "))
                } else {
                    Given::Words(&args[start..])
                });
            }
        }
        "sshpass" => {
            let start = after_options(args, 0, &SSHPASS, &mut out.sure);
            out.given.push(Given::Words(rest(start)));
        }
        "ansible" => {
            let call = ansible_call(args);
            if !call.runs(&["shell", "command", "raw"]) {
                return None;
            }
            out.place = if call.as_root {
                " on the other side as root"
            } else {
                OTHER_SIDE
            };
            for text in call.args {
                // Leading `chdir=/srv`, `creates=…` are for the module; the
                // policy reads them as variables set for the command.
                out.given.push(Given::Text(text.to_string()));
                // `cmd='…'` names the command as a parameter.
                if let Some((_, command)) = text.split_once("cmd=") {
                    let command = command.trim().trim_matches(['\'', '"']);
                    out.given.push(Given::Text(command.to_string()));
                }
            }
        }
        "docker" | "podman" | "nerdctl" | "docker-compose" | "podman-compose" => {
            let at = args.iter().position(|a| a == "exec" || a == "run")?;
            out.runner = format!("{base} {}", args[at]);
            out.place = CONTAINER;
            out.scan = rest(at + 1);
            // Options of the program itself in front of it: whether one
            // of them took `exec` for its value is not known.
            out.sure = args[..at]
                .iter()
                .all(|a| a == "compose" || a == "container");
            if args[at] == "run" {
                // Where the image ends and its command starts is not known.
                out.sure = false;
            } else {
                let container = after_options(args, at + 1, &DOCKER_EXEC, &mut out.sure);
                out.given.push(Given::Words(rest(container + 1)));
            }
        }
        "kubectl" | "oc" | "lxc" | "incus" => {
            let at = args.iter().position(|a| a == "exec")?;
            let after = rest(at + 1);
            out.runner = format!("{base} exec");
            out.place = CONTAINER;
            out.scan = after;
            match after.iter().position(|a| a == "--") {
                Some(dashes) => out.given.push(Given::Words(&after[dashes + 1..])),
                None => {
                    // Without `--`: after the pod and the options around it.
                    let pod = after_options(args, at + 1, &KUBE_EXEC, &mut out.sure);
                    let start = after_options(args, pod + 1, &KUBE_EXEC, &mut out.sure);
                    out.given.push(Given::Words(rest(start)));
                    out.sure = false;
                }
            }
        }
        "nsenter" | "unshare" | "systemd-run" => {
            let options = match base {
                "nsenter" => &NSENTER,
                "unshare" => &UNSHARE,
                _ => &SYSTEMD_RUN,
            };
            let start = after_options(args, 0, options, &mut out.sure);
            out.given.push(Given::Words(rest(start)));
        }
        "chroot" => {
            let root = after_options(args, 0, &CHROOT, &mut out.sure);
            out.given.push(Given::Words(rest(root + 1)));
        }
        "watch" => {
            // One string for `sh -c`, or with `-x` the words as they are.
            let words = rest(after_options(args, 0, &WATCH, &mut out.sure));
            if !words.is_empty() {
                out.given.push(Given::Text(words.join(" ")));
                out.given.push(Given::Words(words));
            }
        }
        "flock" | "script" | "runuser" => {
            // `-c '…'`: a string for a shell.
            for command in su_commands(args) {
                out.given.push(Given::Text(command.to_string()));
            }
            if base == "flock" {
                let file = after_options(args, 0, &FLOCK, &mut out.sure);
                let words = rest(file + 1);
                if words.first().is_some_and(|w| !w.starts_with('-')) {
                    out.given.push(Given::Words(words));
                }
            } else if base == "runuser" && args.iter().any(|a| a == "-u" || a.starts_with("--user"))
            {
                let start = after_options(args, 0, &RUNUSER, &mut out.sure);
                out.given.push(Given::Words(rest(start)));
            }
        }
        // Package and project runners: what follows `run` or `exec` is a
        // command, somewhere after options that are not all known.
        "uv" | "uvx" | "poetry" | "pipx" | "npm" | "npx" | "pnpm" | "yarn" | "bun" | "bunx"
        | "cargo" => {
            let at = if matches!(base, "uvx" | "npx" | "bunx") {
                0
            } else {
                let runs = |a: &String| matches!(a.as_str(), "run" | "exec" | "x" | "dlx");
                let at = args.iter().position(runs)?;
                out.runner = format!("{base} {}", args[at]);
                at + 1
            };
            out.sure = false;
            out.scan = rest(at);
        }
        _ => return None,
    }
    Some(out)
}

/// An `ansible` call: the modules it names (the last part of a dotted
/// name), the arguments for them, and whether it runs as another user
/// (`-b`, `--become` …).
struct AnsibleCall<'a> {
    modules: Vec<&'a str>,
    args: Vec<&'a str>,
    as_root: bool,
}

impl AnsibleCall<'_> {
    /// Whether it runs one of these modules; `command` is the one it runs
    /// when none is named.
    fn runs(&self, names: &[&str]) -> bool {
        match self.modules.is_empty() {
            true => names.contains(&"command"),
            false => self.modules.iter().any(|module| names.contains(module)),
        }
    }
}

fn ansible_call(args: &[String]) -> AnsibleCall<'_> {
    // `-m shell`, `-mshell`, `--module-name shell`, `--module-name=shell`:
    // the value, and whether it is the next word.
    fn value<'a>(args: &'a [String], i: usize, short: &str, long: &str) -> Option<(&'a str, bool)> {
        let arg = args[i].as_str();
        if arg == short || arg == long {
            args.get(i + 1).map(|next| (next.as_str(), true))
        } else if let Some(value) = arg.strip_prefix(long) {
            value.strip_prefix('=').map(|value| (value, false))
        } else {
            arg.strip_prefix(short)
                .filter(|_| !arg.starts_with("--"))
                .map(|value| (value, false))
        }
    }
    let mut call = AnsibleCall {
        modules: Vec::new(),
        args: Vec::new(),
        as_root: false,
    };
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        let module = value(args, i, "-m", "--module-name");
        let module_args = value(args, i, "-a", "--args");
        if let Some((name, _)) = module {
            call.modules.push(name.rsplit('.').next().unwrap_or(name));
        }
        if let Some((text, _)) = module_args {
            call.args.push(text);
        }
        call.as_root |= matches!(arg, "-b" | "-K" | "--become" | "--ask-become-pass")
            || arg.starts_with("--become-");
        // A value is not read as an option itself.
        let next_is_value = module.or(module_args).is_some_and(|(_, next)| next);
        i += if next_is_value { 2 } else { 1 };
    }
    call
}

/// The words of a `gh` or `glab` call that posts something (`gh pr create`,
/// `gh issue comment`, `glab mr note` …) without the text it posts: the
/// values of `--title`, `--body`, `--notes`, `--message`, `--description`
/// and their short forms. These programs show that text to people and do
/// not run it. Every other word, and every other program, is as it was.
fn without_posted_text(base: &str, mut words: Vec<String>) -> Vec<String> {
    let posts = matches!(base, "gh" | "glab")
        && words
            .get(1)
            .is_some_and(|what| POSTS_TO.contains(&what.as_str()));
    if !posts {
        return words;
    }
    let mut text_follows = false;
    words.retain(|word| {
        if std::mem::take(&mut text_follows) {
            return false;
        }
        if let Some((option, _)) = word.split_once('=')
            && POSTED_LONG.contains(&option)
        {
            return false;
        }
        text_follows =
            POSTED_LONG.contains(&word.as_str()) || POSTED_SHORT.contains(&word.as_str());
        true
    });
    words
}

/// `words` (the program first) without an interpreter's code on its
/// command line: the value of `-r`, `-e`, `-c`, `--eval` … as
/// [`one_liners`] finds it, and a word that carries code behind its option
/// letters (`-e'print 1'`). Everything else stays, so words after the code
/// (`perl -e 'exec @ARGV' rm -rf ~`) are still read.
fn without_code(base: &str, words: Vec<String>) -> Vec<String> {
    let codes: Vec<String> = one_liners(base, words.get(1..).unwrap_or(&[]))
        .into_iter()
        .map(str::to_string)
        .collect();
    if codes.is_empty() {
        return words;
    }
    words
        .into_iter()
        .enumerate()
        .filter(|(i, word)| {
            *i == 0
                || !codes.iter().any(|code| {
                    word == code || (word.starts_with('-') && word.ends_with(code.as_str()))
                })
        })
        .map(|(_, word)| word)
        .collect()
}

/// What `gh` and `glab` post text to (`gh pr create`, `glab mr note` …).
const POSTS_TO: [&str; 6] = ["pr", "issue", "release", "mr", "discussion", "snippet"];

/// Their options whose value is the text they post.
const POSTED_LONG: [&str; 5] = ["--title", "--body", "--notes", "--message", "--description"];

/// The short forms of those.
const POSTED_SHORT: [&str; 5] = ["-t", "-b", "-n", "-m", "-d"];

/// Whether the word that follows `words` in their command, begun as
/// `word`, is a message the command shows to people and never runs: for
/// `git commit`, `git tag`, `git merge` and `git notes add` the value of
/// `-m` (`-am` too), `--message` and `--message=`; for a `gh` or `glab`
/// call that posts something, the value of an option
/// [`without_posted_text`] leaves out; for `curl`, the body or header it
/// sends ([`CURL_SENDS`]). Only for the command these words start: not
/// behind `sudo`, `env`, a keyword or an assignment.
///
/// Such a word written as `"$(cat <<'EOF' … EOF)"` is the lines of that
/// here-document and nothing else (see `Reader::substituted`): with a
/// quoted word after `<<` the shell expands nothing in them, `cat` prints
/// them, and the program takes them as text. They are read as the same
/// message in plain quotes is.
fn posts_text(words: &[String], word: &str) -> bool {
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    match program.rsplit('/').next().unwrap_or(program) {
        "git" => {
            let options = match git_subcommand(args) {
                [what, options @ ..] if matches!(what.as_str(), "commit" | "tag" | "merge") => {
                    options
                }
                [what, add, options @ ..] if what == "notes" && add == "add" => options,
                _ => return false,
            };
            // `-m`, and `-am`, `-sm`: short options written as one.
            let short = |option: &str| {
                option.strip_prefix('-').is_some_and(|letters| {
                    letters.ends_with('m') && letters.chars().all(|c| c.is_ascii_alphabetic())
                })
            };
            match word {
                "" => options
                    .last()
                    .is_some_and(|option| option == "--message" || short(option)),
                _ => word == "--message=",
            }
        }
        "gh" | "glab" => {
            let options = match args {
                [what, options @ ..] if POSTS_TO.contains(&what.as_str()) => options,
                _ => return false,
            };
            match word {
                "" => options.last().is_some_and(|option| {
                    POSTED_LONG.contains(&option.as_str())
                        || POSTED_SHORT.contains(&option.as_str())
                }),
                _ => word
                    .strip_suffix('=')
                    .is_some_and(|option| POSTED_LONG.contains(&option)),
            }
        }
        "curl" => {
            word.is_empty()
                && args
                    .last()
                    .is_some_and(|option| CURL_SENDS.contains(&option.as_str()))
        }
        _ => false,
    }
}

/// The options of `curl` whose value is what it sends to the server: a
/// body or a header, which nothing on this machine runs.
const CURL_SENDS: [&str; 9] = [
    "-d",
    "--data",
    "--data-raw",
    "--data-binary",
    "--data-ascii",
    "--data-urlencode",
    "--json",
    "-H",
    "--header",
];

/// Whether `git` reads its message from its input: `git commit -F -`,
/// `git tag --file=-`. The lines of a here-document it is given are that
/// message (see [`Heredoc::message`]).
fn message_from_input(program: &str, args: &[String]) -> bool {
    if program.rsplit('/').next().unwrap_or(program) != "git" {
        return false;
    }
    let [what, options @ ..] = git_subcommand(args) else {
        return false;
    };
    matches!(what.as_str(), "commit" | "tag")
        && (options.iter().any(|option| option == "--file=-")
            || options
                .windows(2)
                .any(|pair| matches!(pair[0].as_str(), "-F" | "--file") && pair[1] == "-"))
}

/// A program name the shell works out when the command runs: a variable,
/// a substitution, a pattern for file names (`/bin/r?`, `r[m]`) or a
/// sequence in braces (`r{m..m}`). `[` and `[[` are the test commands.
fn is_computed(base: &str) -> bool {
    base.contains(['$', '`', '?', '*'])
        || (base.len() > 2 && base.contains('[') && base.contains(']'))
        || (base.contains('{') && base.contains('}'))
}

/// What the arguments of a program read like when its name is not known:
/// those of a recursive or forced delete or change (`-rf x`, `-R 755 x`,
/// `--force x`), or what makes `find`, `git` or `dd` dangerous (`-delete`,
/// `reset --hard`, `push --force`, `of=…`). `None` for anything else.
fn looks_destructive(args: &[String]) -> Option<&'static str> {
    // `-r`, `-R`, `-rf`, `-fr`, `-Rv` …: only letters that `rm`, `chmod`
    // and `chown` take, one of them the recursive one.
    let deletes = |arg: &String| {
        arg == "--recursive"
            || arg == "--force"
            || (arg.len() > 1
                && arg.starts_with('-')
                && !arg.starts_with("--")
                && arg[1..].contains(['r', 'R'])
                && arg[1..].chars().all(|c| "rRfivdIch".contains(c)))
    };
    if args.iter().any(deletes) && args.iter().any(|arg| !arg.starts_with('-')) {
        return Some("recursive or forced delete or change");
    }
    ["find", "git", "dd"]
        .into_iter()
        .find_map(|program| dangerous(program, args))
}

/// How many words one list in braces may make, and how many all of them
/// together: more than a person writes is not read as a command.
const BRACE_WORDS: usize = 256;

/// How much text around a list in braces is written out once more for each
/// of its forms (`before{a,b}after`). A list with more around it than this
/// stands in a text (JSON, code in quotes) and forms no word of a command:
/// a form of it cannot be a program or an option, as each has all of that
/// text in it. Such a word is left as it is written, so a long text is read
/// once, not once for every list in it.
const BRACE_REPEATS: usize = 4096;

/// The words of a command after the first simple list in braces of each is
/// expanded (`{rm,-rf,x}` is `rm -rf x`, `/bin/{rm,-rf}` is `/bin/rm
/// /bin/-rf`); `None` when no word has one. `${…}` is a variable, not a
/// list. Lists inside lists are left for the next reading.
fn brace_expanded(program: &str, args: &[String]) -> Option<Vec<String>> {
    /// The forms of the first list of `word` that is one: it closes, it
    /// has a comma, no list stands inside it, and it is not too long (see
    /// [`BRACE_WORDS`] and [`BRACE_REPEATS`]). The word is read through
    /// once, whatever stands in it.
    fn forms(word: &str) -> Option<Vec<String>> {
        if !word.contains('{') {
            return None;
        }
        // The last `{` that may open a list, with no `}` after it yet.
        let mut open: Option<usize> = None;
        let mut before = '\0';
        for (at, c) in word.char_indices() {
            match c {
                '{' if before != '$' => open = Some(at),
                // The `{` of a variable inside a list: no simple list.
                '{' => open = None,
                '}' => {
                    if let Some(open) = open.take() {
                        let list = &word[open + 1..at];
                        let (before, after) = (&word[..open], &word[at + 1..]);
                        let parts = list.split(',').count();
                        let repeats = (parts - 1).saturating_mul(before.len() + after.len());
                        if parts > 1 && parts <= BRACE_WORDS && repeats <= BRACE_REPEATS {
                            return Some(
                                list.split(',')
                                    .map(|part| format!("{before}{part}{after}"))
                                    .filter(|form| !form.is_empty())
                                    .collect(),
                            );
                        }
                    }
                }
                _ => {}
            }
            before = c;
        }
        None
    }
    let mut changed = false;
    let mut words = Vec::with_capacity(args.len() + 1);
    for word in std::iter::once(program).chain(args.iter().map(String::as_str)) {
        match forms(word) {
            Some(expanded) => {
                changed = true;
                words.extend(expanded);
            }
            None => words.push(word.to_string()),
        }
    }
    // More words than a person writes: not read as a command.
    (changed && words.len() <= BRACE_WORDS).then_some(words)
}

/// For an interpreter this policy reads code of (`python`, `python3.12`,
/// `perl`, `ruby`, `node`, `php`, `lua`, `Rscript`, `pwsh`): the option
/// letters and the long options that are followed by code. `None` for any
/// other program.
fn interpreter_options(base: &str) -> Option<(&'static str, &'static [&'static str])> {
    let versioned = |name: &str| {
        base.strip_prefix(name)
            .is_some_and(|version| version.chars().all(|c| c.is_ascii_digit() || c == '.'))
    };
    match base {
        _ if versioned("python") => Some(("c", &[])),
        "perl" => Some(("eE", &[])),
        "ruby" => Some(("e", &[])),
        "node" | "nodejs" => Some(("ep", &["--eval", "--print"])),
        "php" => Some(("r", &[])),
        "luajit" | "Rscript" | "R" => Some(("e", &[])),
        _ if versioned("lua") => Some(("e", &[])),
        "pwsh" | "powershell" => Some(("", &["-c", "-C", "-Command", "-command"])),
        _ => None,
    }
}

/// Whether an interpreter with these arguments takes its program from its
/// input: it is given no script, no code on its command line and nothing
/// else to do (`python3`, `python3 -u -`, `perl`, `node -`, `php`, `pwsh
/// -Command -`). What a pipe feeds it then runs, like what a pipe feeds a
/// shell. Not `python3 script.py`, `python3 -c '…'`, `python3 -m
/// json.tool`, `perl -ne '…'`: there the input is data.
///
/// An option this does not know is taken to stand alone, and the word
/// after it for the script.
fn reads_code(base: &str, args: &[String]) -> bool {
    if interpreter_options(base).is_none() {
        return false;
    }
    // Code on the command line; `-` in its place is the input.
    if one_liners(base, args).iter().any(|code| code.trim() != "-") {
        return false;
    }
    // Code written right behind its option in a group of letters (`perl
    // -lane'print'`); the options whose value stands there are no group.
    let glued = |values: &[char]| {
        args.iter().any(|arg| {
            arg.strip_prefix('-').is_some_and(|group| {
                !group.starts_with('-') && !group.starts_with(values) && group.contains('e')
            })
        })
    };
    match base {
        "perl" if glued(&['M', 'm', 'I', 'x', '0', 'i', 'F', 'C', 'D']) => return false,
        "ruby" if glued(&['r', 'I', 'C', 'E', 'K', 'x', '0', 'F', 'T', 'W']) => return false,
        _ => {}
    }
    let lua = base.starts_with("lua");
    // The options whose value is the next word, and those that make the
    // interpreter do something else than run a program from its input.
    let (values, other): (&[&str], &[&str]) = match base {
        _ if base.starts_with("python") => (
            &["-W", "-X", "--check-hash-based-pycs"],
            &["-m", "-V", "--version", "-h", "--help"],
        ),
        "perl" => (&["-I"], &["-v", "-V", "--version", "-h", "--help"]),
        "ruby" => (
            &["-I", "-r", "-C", "-E", "-K"],
            &["-v", "--version", "-h", "--help"],
        ),
        "node" | "nodejs" => (
            &[
                "-r",
                "--require",
                "--import",
                "--loader",
                "--experimental-loader",
                "--env-file",
                "-C",
                "--conditions",
                "--input-type",
                "--title",
            ],
            &["-v", "--version", "-h", "--help", "-c", "--check", "--test"],
        ),
        "php" => (
            &["-c", "-d", "-z", "-t"],
            &[
                "-f",
                "-S",
                "-B",
                "-R",
                "-F",
                "-E",
                "-a",
                "-v",
                "-i",
                "-m",
                "--version",
                "-h",
                "--help",
                "--ini",
                "--rf",
                "--rc",
                "--re",
                "--ri",
            ],
        ),
        _ if lua => (&["-l"], &["-v"]),
        "Rscript" | "R" => (&[], &["--version", "--help", "-h"]),
        _ => (
            &[
                "-workingdirectory",
                "-wd",
                "-executionpolicy",
                "-ep",
                "-ex",
                "-configurationname",
                "-custompipename",
                "-outputformat",
                "-inputformat",
                "-windowstyle",
                "-settingsfile",
            ],
            &[
                "-file",
                "-f",
                "-version",
                "-v",
                "-help",
                "-h",
                "-?",
                "-encodedcommand",
                "-e",
                "-ec",
            ],
        ),
    };
    // The options of PowerShell are written in any case of letters.
    let named = |names: &[&str], arg: &str| match base {
        "pwsh" | "powershell" => names.contains(&arg.to_ascii_lowercase().as_str()),
        _ => names.contains(&arg),
    };
    let mut at = 0usize;
    while let Some(arg) = args.get(at) {
        at += 1;
        match arg.as_str() {
            "-" => return true,
            "--" => break,
            arg if named(other, arg) => return false,
            arg if named(values, arg) => at += 1,
            // The code that follows `-Command`: only `-` is the input.
            "-c" | "-C" | "-Command" | "-command" if at <= args.len() => at += 1,
            arg if arg.starts_with('-') => {}
            // A script, or the input named as a file.
            file => return INPUT_FILES.contains(&file),
        }
    }
    args.get(at)
        .is_none_or(|file| file == "-" || INPUT_FILES.contains(&file.as_str()))
}

/// The code an interpreter is given on its command line: `python -c`,
/// `perl -e`/`-E`, `ruby -e`, `node -e`/`-p`/`--eval`/`--print`, `php -r`.
fn one_liners<'a>(base: &str, args: &'a [String]) -> Vec<&'a str> {
    let Some((letters, long)) = interpreter_options(base) else {
        return Vec::new();
    };
    let mut codes = Vec::new();
    for (i, arg) in args.iter().enumerate() {
        if let Some((option, code)) = arg.split_once('=')
            && long.contains(&option)
        {
            codes.push(code);
        } else if long.contains(&arg.as_str()) {
            codes.extend(args.get(i + 1).map(String::as_str));
        } else if arg.starts_with('-') && !arg.starts_with("--") {
            // `-c CODE`, `-Ic CODE`, `-ne CODE`; `-eCODE` in one word.
            if arg.ends_with(|c| letters.contains(c)) {
                codes.extend(args.get(i + 1).map(String::as_str));
            }
            let mut rest = arg[1..].chars();
            if rest.next().is_some_and(|c| letters.contains(c)) && !rest.as_str().is_empty() {
                codes.push(rest.as_str());
            }
        }
    }
    codes
}

/// The strings in a piece of code: what stands between `'`, `"` or
/// backticks, with backslash escapes taken as the character they escape.
fn quoted_strings(code: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = code.chars();
    while let Some(quote) = chars.next() {
        if !matches!(quote, '\'' | '"' | '`') {
            continue;
        }
        let mut text = String::new();
        while let Some(c) = chars.next() {
            match c {
                _ if c == quote => break,
                '\\' => text.extend(chars.next()),
                _ => text.push(c),
            }
        }
        if !text.is_empty() {
            out.push(text);
        }
    }
    out
}

/// The variables a simple command sets for the rest of the line (`a=rm`,
/// `export A=1 B=2`, `then a=rm`), each with its value when that is
/// written out and `None` when the shell computes it. Nothing for
/// variables set for one command only (`A=1 cmd`).
///
/// `literal`: whether the word at this place (the program counted) has
/// only a `$` or a backtick in it that the shell leaves as it is (see
/// [`Read::literal`]): its value is written out all the same.
fn assignments(
    program: &str,
    args: &[String],
    literal: impl Fn(usize) -> bool,
) -> Vec<(String, Option<String>)> {
    let mut words = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .map(|word| word.trim_start_matches('('))
        .enumerate()
        .skip(syntax_words(program, args))
        .peekable();
    if words
        .peek()
        .is_some_and(|(_, word)| DECLARES.contains(word))
    {
        words.next();
        while words.peek().is_some_and(|(_, word)| word.starts_with('-')) {
            words.next();
        }
    }
    let mut out = Vec::new();
    for (at, word) in words {
        let Some((name, value)) = word.split_once('=').filter(|_| is_assignment(word)) else {
            return Vec::new();
        };
        let computed = name.ends_with('+') || (value.contains(['$', '`']) && !literal(at));
        out.push((
            name.trim_end_matches('+').to_string(),
            (!computed).then(|| value.to_string()),
        ));
    }
    out
}

/// [`assignments`], also for the first command of a function that stands
/// behind its header (`f() { x='…'`): what the reader noted of the words
/// does not count there.
fn set_in(
    program: &str,
    args: &[String],
    literal: impl Fn(usize) -> bool,
) -> Vec<(String, Option<String>)> {
    let mut header = function_header(program, args);
    if header.is_none() {
        return assignments(program, args, literal);
    }
    let mut body: Vec<String> = Vec::new();
    for _ in 0..8 {
        let Some((_, inline)) = header.take() else {
            break;
        };
        header = inline
            .split_first()
            .and_then(|(first, rest)| function_header(first, rest));
        body = inline;
    }
    match body.split_first() {
        Some((first, rest)) => assignments(first, rest, |_| false),
        None => Vec::new(),
    }
}

/// The first line of `text` that is nothing but what the shell expands
/// (`$sql`, `${code}`, `$(cat x.py)`, a command in backticks): fed to an
/// interpreter or a database client, what it runs is not in the command.
fn expanded_line(text: &str) -> Option<&str> {
    text.lines().map(str::trim).find(|line| {
        line.starts_with("$(")
            || line.starts_with('`')
            || (line.starts_with('$') && !line.contains(char::is_whitespace) && line.len() > 1)
    })
}

/// Whether `text` uses the variable `name`: `$name`, `${name}`,
/// `${name:-x}`, `${#name}`, `${!name}`.
fn mentions(text: &str, name: &str) -> bool {
    let letter = |c: char| c.is_ascii_alphanumeric() || c == '_';
    text.match_indices(name).any(|(at, _)| {
        let before = text[..at].trim_end_matches(['{', '#', '!']);
        before.ends_with('$') && !text[at + name.len()..].starts_with(letter)
    })
}

/// Whether what a variable is set to is a path under a home variable
/// and nothing else the shell computes: `$HOME/.ssh/authorized_keys`,
/// `${HOME}/.netrc`, `$OSCAR_HOME/credentials.env`. The write guard
/// reads such a path as it is written (see `PathGuard::expand_word`).
fn under_home_variable(value: &str) -> bool {
    const HOMES: [&str; 4] = ["${HOME}", "${OSCAR_HOME}", "$HOME", "$OSCAR_HOME"];
    let mut rest = value;
    let mut found = false;
    while let Some(at) = rest.find(['$', '`']) {
        let after = &rest[at..];
        let Some(variable) = HOMES.iter().find(|variable| {
            after.strip_prefix(**variable).is_some_and(|behind| {
                variable.ends_with('}')
                    || !behind.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
            })
        }) else {
            return false;
        };
        found = true;
        rest = &after[variable.len()..];
    }
    found
}

/// [`with_assigned`], with what the line set to a path under a home
/// variable (`held`, see [`under_home_variable`]) as well.
fn with_held(
    program: &str,
    args: &[String],
    assigned: &std::collections::HashMap<String, String>,
    held: &std::collections::HashMap<String, String>,
) -> Option<Vec<String>> {
    if held.is_empty() {
        return with_assigned(program, args, assigned);
    }
    let mut both = assigned.clone();
    both.extend(
        held.iter()
            .map(|(name, value)| (name.clone(), value.clone())),
    );
    with_assigned(program, args, &both)
}

/// The words of a command with `$NAME` and `${NAME}` replaced by what the
/// line assigned to them (`a=rm; $a -rf x` is `rm -rf x`); `None` when it
/// uses none of them. A value with spaces in it is several words where it
/// is the program (`RM="rm -rf"; $RM x`).
fn with_assigned(
    program: &str,
    args: &[String],
    assigned: &std::collections::HashMap<String, String>,
) -> Option<Vec<String>> {
    fn replaced(
        word: &str,
        assigned: &std::collections::HashMap<String, String>,
    ) -> Option<String> {
        let mut out = String::with_capacity(word.len());
        let mut changed = false;
        let mut rest = word;
        while let Some(at) = rest.find('$') {
            out.push_str(&rest[..at]);
            let after = &rest[at + 1..];
            // `${NAME}` or `$NAME`, and how much of the word it takes.
            // `${NAME:-x}`, `${NAME%x}` and `${#NAME}` use the variable
            // too: what comes of it is made of its value, which stands in
            // for it here.
            let (name, len) = match after.strip_prefix('{') {
                Some(braced) => match braced.find('}') {
                    Some(end) => {
                        let inside = braced[..end].trim_start_matches('#');
                        let name = inside
                            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                            .map_or(inside, |at| &inside[..at]);
                        (name, end + 2)
                    }
                    None => ("", 0),
                },
                None => {
                    let end = after
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                        .unwrap_or(after.len());
                    (&after[..end], end)
                }
            };
            match assigned.get(name) {
                Some(value) => {
                    out.push_str(value);
                    changed = true;
                    rest = &after[len..];
                }
                None => {
                    out.push('$');
                    rest = after;
                }
            }
        }
        out.push_str(rest);
        changed.then_some(out)
    }
    if assigned.is_empty() {
        return None;
    }
    let mut changed = false;
    let mut words = Vec::with_capacity(args.len() + 1);
    match replaced(program, assigned) {
        // What a variable is set to is one word, whatever stands in it
        // (`EDITOR="$E" git commit`).
        Some(value) if is_assignment(program) => {
            changed = true;
            words.push(value);
        }
        Some(value) => {
            changed = true;
            words.extend(value.split_whitespace().map(str::to_string));
        }
        None => words.push(program.to_string()),
    }
    for arg in args {
        let value = replaced(arg, assigned);
        changed |= value.is_some();
        words.push(value.unwrap_or_else(|| arg.clone()));
    }
    changed.then_some(words)
}

/// One simple command of a line, and what the line says around it.
#[derive(Clone, Copy)]
struct Line<'a> {
    read: &'a Read,
    functions: &'a Functions,
    /// Which of the segments the command is.
    at: usize,
    /// The line names `IFS`: how a value is split into words is not what
    /// it is without that.
    splits: bool,
    /// A `set --` (or `set` with words) stands in front of the command on
    /// the line: `$1` and `"$@"` are what that made them.
    reset: bool,
}

/// What a function a line defines does with what it is given.
#[derive(Debug, Clone, Copy, Default)]
struct Function {
    /// Its body reads its input as commands (`f() { sh; }`): a pipe or a
    /// here-string that feeds a call of it feeds that shell.
    feeds: bool,
    /// Its body is an interpreter that takes its program from its input
    /// (`f() { python3; }`): a pipe that feeds a call of it feeds that.
    code: bool,
    /// Its body runs the words it is called with as a command (`run() {
    /// "$@"; }`, `f() { sudo "$@"; }`).
    words: bool,
    /// Its body runs a word it is called with as the text of a command
    /// (`f() { eval "$1"; }`, `f() { sh -c "$1"; }`, `f() { ssh host
    /// "$1"; }`).
    text: bool,
}

impl Function {
    /// It runs what it is called with, one way or the other.
    fn runs(self) -> bool {
        self.words || self.text
    }
}

/// The functions a line defines (`f() { …; }`, `f () ( … )`, `function f {
/// …; }`) and the aliases it sets (`alias ll='ls -l'`), as far as the
/// policy needs them: a name the line gives one is that function or that
/// text wherever the line runs it, `ls` and `cat` included.
#[derive(Debug, Default)]
struct Functions {
    known: std::collections::HashMap<String, Function>,
    /// What each alias stands for. `sh` puts it in place of the name on
    /// the lines after the one that sets it; bash only where a line turns
    /// that on.
    aliases: std::collections::HashMap<String, String>,
    /// The segments that are the header of a function or set an alias,
    /// in order.
    headers: Vec<usize>,
    /// The segments in the body of a function that runs what it is called
    /// with, when every mention of its name in the line is its header or a
    /// call the policy judges: `$1` and `"$@"` in there are what those
    /// calls give it.
    given: Vec<std::ops::Range<usize>>,
    /// The segments that stand in a function of the line, header to end,
    /// as runs that do not meet: in the order they stand in the line.
    regions: Vec<std::ops::Range<usize>>,
    /// The segments of each function by its name, header to end: one run
    /// for each time the line defines it.
    defined: std::collections::HashMap<String, Vec<std::ops::Range<usize>>>,
}

impl Functions {
    /// The functions of `segments`, the commands of the line `command`.
    /// The segments are read through once.
    fn of(command: &str, segments: &[Segment]) -> Self {
        /// A function whose body is being read.
        struct Open {
            name: String,
            header: usize,
            /// How many compound commands were open in front of it.
            level: i32,
            does: Function,
        }
        let mut out = Self::default();
        if !command.contains(')') && !command.contains("function") && !command.contains("alias") {
            return out;
        }
        let mut bodies: Vec<(String, std::ops::Range<usize>)> = Vec::new();
        let mut open: Vec<Open> = Vec::new();
        let mut depth = 0i32;
        for (at, segment) in segments.iter().enumerate() {
            let Segment::Program { program, args } = segment else {
                continue;
            };
            // The command of this segment that belongs to the innermost
            // function that is open: all of it, or what follows a header.
            let mut inner: Option<(&str, &[String])> = Some((program.as_str(), args.as_slice()));
            if let Some(("alias", set, _)) = command_of(program, args) {
                let before = out.aliases.len();
                out.aliases.extend(
                    set.iter()
                        .filter(|word| !word.starts_with('-'))
                        .filter_map(|word| word.split_once('='))
                        .filter(|(name, _)| !name.is_empty())
                        .map(|(name, text)| (name.to_string(), text.to_string())),
                );
                if out.aliases.len() > before {
                    out.headers.push(at);
                }
            }
            // The headers this command holds, one in the body of the
            // other (`f() { g() { cmd`), each with the words behind it.
            let mut inline: Vec<Vec<String>> = Vec::new();
            let mut header = function_header(program, args);
            while let Some((name, body)) = header.take() {
                if inline.is_empty() {
                    out.headers.push(at);
                }
                open.push(Open {
                    name,
                    header: at,
                    level: depth,
                    does: Function::default(),
                });
                if inline.len() < 8
                    && let Some((first, rest)) = body.split_first()
                {
                    header = function_header(first, rest);
                    // What opens this body is open inside the next.
                    if header.is_some() {
                        depth += compound_change(first, rest.last().map_or(first, String::as_str));
                    }
                }
                inline.push(body);
            }
            if let Some(body) = inline.last() {
                inner = body
                    .split_first()
                    .map(|(first, rest)| (first.as_str(), rest));
                // Its body starts with the next command.
                if inner.is_none() {
                    continue;
                }
            }
            if let Some((first, rest)) = inner {
                depth += compound_change(first, rest.last().map_or(first, String::as_str));
                if let Some(function) = open.last_mut() {
                    let (words, text) = runs_parameters(first, rest, 0);
                    function.does.feeds |= runs_its_input(first, rest, 0);
                    function.does.code |= reads_input(first, rest, true, 0);
                    function.does.words |= words;
                    function.does.text |= text;
                    // A function of the line it calls does the same.
                    if let Some((called, given, _)) = command_of(first, rest)
                        && let Some(known) = out.known.get(called)
                    {
                        let passes = given.iter().any(|word| has_parameter(word));
                        function.does.feeds |= known.feeds;
                        function.does.code |= known.code;
                        function.does.words |= known.words && passes;
                        function.does.text |= known.text && passes;
                    }
                }
            }
            // The functions that end here; one inside another passes on
            // what it does.
            while open.last().is_some_and(|function| depth <= function.level) {
                let Some(closed) = open.pop() else { break };
                if let Some(outer) = open.last_mut() {
                    outer.does.feeds |= closed.does.feeds;
                    outer.does.code |= closed.does.code;
                    outer.does.words |= closed.does.words;
                    outer.does.text |= closed.does.text;
                }
                let known = out.known.entry(closed.name.clone()).or_default();
                known.feeds |= closed.does.feeds;
                known.code |= closed.does.code;
                known.words |= closed.does.words;
                known.text |= closed.does.text;
                bodies.push((closed.name, closed.header..at + 1));
            }
        }
        // One that never closes takes the rest of the line.
        for closed in open.into_iter().rev() {
            let known = out.known.entry(closed.name.clone()).or_default();
            known.feeds |= closed.does.feeds;
            known.code |= closed.does.code;
            known.words |= closed.does.words;
            known.text |= closed.does.text;
            bodies.push((closed.name, closed.header..segments.len()));
        }
        // The segments that stand in a function, each run of them once:
        // one function inside another, or behind one that never closes,
        // adds nothing.
        let mut regions: Vec<std::ops::Range<usize>> =
            bodies.iter().map(|(_, body)| body.clone()).collect();
        regions.sort_by_key(|body| (body.start, std::cmp::Reverse(body.end)));
        for (name, body) in &bodies {
            out.defined
                .entry(name.clone())
                .or_default()
                .push(body.clone());
        }
        for body in regions {
            match out.regions.last_mut() {
                Some(last) if body.start <= last.end => last.end = last.end.max(body.end),
                _ => out.regions.push(body),
            }
        }
        if !out.known.values().any(|function| function.runs()) {
            return out;
        }
        // Where the line calls the functions that run what they are
        // called with.
        let mut calls: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for (at, segment) in segments.iter().enumerate() {
            if let Segment::Program { program, args } = segment
                && out.headers.binary_search(&at).is_err()
                && let Some((name, ..)) = command_of(program, args)
                && out.known.get(name).is_some_and(|function| function.runs())
            {
                *calls.entry(name).or_default() += 1;
            }
        }
        let mut headers: std::collections::HashMap<&str, usize> = std::collections::HashMap::new();
        for (name, _) in &bodies {
            *headers.entry(name.as_str()).or_default() += 1;
        }
        // Each name is looked for in the whole line. With more functions
        // than a person writes in one line, none is taken to be given
        // only what its calls give it: `$1` in them is asked about, as it
        // is anywhere else.
        const GIVEN: usize = 64;
        for (name, body) in bodies.iter().take(GIVEN).filter(|_| bodies.len() <= GIVEN) {
            if !out.known.get(name).is_some_and(|function| function.runs()) {
                continue;
            }
            let headers = headers.get(name.as_str()).copied().unwrap_or(0);
            let seen = headers + calls.get(name.as_str()).copied().unwrap_or(0);
            if named_as_a_word(command, name) == seen {
                out.given.push(body.clone());
            }
        }
        out
    }

    /// The function `name` is when the command of segment `at` runs it:
    /// `None` for a name the line gives no function, and for the header
    /// that defines it.
    fn called(&self, name: &str, at: usize, inside: bool) -> Option<Function> {
        if self.known.is_empty() || (!inside && self.headers.binary_search(&at).is_ok()) {
            return None;
        }
        self.known.get(name).copied()
    }

    /// What the alias `name` stands for when the command of segment `at`
    /// runs it: `None` for a name the line makes no alias, and for the
    /// command that sets it.
    fn alias(&self, name: &str, at: usize, inside: bool) -> Option<&str> {
        if self.aliases.is_empty() || (!inside && self.headers.binary_search(&at).is_ok()) {
            return None;
        }
        self.aliases.get(name).map(String::as_str)
    }

    /// Whether a function of the line has a `cd`, `pushd` or `popd` in
    /// it: where the line stands after a call of it is that function's
    /// to say.
    ///
    /// Each segment that stands in a function is read once, however many
    /// functions it stands in ([`regions`](Self::regions)).
    fn moves(&self, segments: &[Segment]) -> bool {
        self.regions.iter().any(|body| {
            segments[body.start.min(segments.len())..body.end.min(segments.len())]
                .iter()
                .any(|segment| {
                    let Segment::Program { program, args } = segment else {
                        return false;
                    };
                    // Most commands are none of these by any reading.
                    if !std::iter::once(program)
                        .chain(args)
                        .any(|word| matches!(word.trim_start_matches('('), "cd" | "pushd" | "popd"))
                    {
                        return false;
                    }
                    let inline = behind_headers(program, args);
                    let ran = match &inline {
                        Some(inline) => inline
                            .split_first()
                            .and_then(|(first, rest)| command_of(first, rest)),
                        None => command_of(program, args),
                    };
                    matches!(ran, Some(("cd" | "pushd" | "popd", ..)))
                })
        })
    }

    /// Whether segment `at` stands in a function whose every call is
    /// judged where it is made.
    fn given(&self, at: usize) -> bool {
        self.given.iter().any(|body| body.contains(&at))
    }
}

/// How often `name` stands in `text` as a word of its own: with nothing in
/// front of it but a blank, an operator, a quote, a parenthesis or `=`,
/// and nothing after it but one of those (`f()`, `f "$x"`, `(f)`, `g=f`,
/// `trap f EXIT`, `"f x"`). Not `-f`, `$f`, `./f` or `f.txt`.
fn named_as_a_word(text: &str, name: &str) -> usize {
    let before = |c: char| c.is_whitespace() || ";|&({!'\"`=".contains(c);
    let after = |c: char| c.is_whitespace() || ";|&(){}'\"`<>".contains(c);
    text.match_indices(name)
        .filter(|(at, _)| {
            text[..*at].chars().next_back().is_none_or(before)
                && text[at + name.len()..].chars().next().is_none_or(after)
        })
        .count()
}

/// How many words the parentheses of a function header take at the start
/// of `words`: `()`, or `(` and `)`.
fn header_parentheses(words: &[String]) -> usize {
    match words {
        [both, ..] if both == "()" => 1,
        [open, close, ..] if open == "(" && close == ")" => 2,
        _ => 0,
    }
}

/// The header of a function as a simple command writes it, whatever the
/// name is made of: the name, a word written right behind the
/// parentheses, and the words after them. `None` for a command that is
/// no header.
fn header_words<'a>(
    program: &'a str,
    args: &'a [String],
) -> Option<(&'a str, &'a str, &'a [String])> {
    let (first, rest, _) = command_of(program, args)?;
    Some(if first == "function" {
        let (name, rest) = rest.split_first()?;
        match name.split_once("()") {
            Some((name, glued)) => (name, glued, rest),
            None => (name.as_str(), "", &rest[header_parentheses(rest)..]),
        }
    } else if let Some((name, glued)) = first.split_once("()") {
        (name, glued, rest)
    } else {
        match header_parentheses(rest) {
            // `f (){ cmd`.
            0 => {
                let (second, rest) = rest.split_first()?;
                (first, second.strip_prefix("()")?, rest)
            }
            taken => (first, "", &rest[taken..]),
        }
    })
}

/// The name of the function a simple command defines, and the words of
/// its body that stand in the same command (what opens the body first):
/// `f() { cmd`, `f(){ cmd`, `f () ( cmd`, `function f { cmd`.
fn function_header(program: &str, args: &[String]) -> Option<(String, Vec<String>)> {
    let (name, glued, rest) = header_words(program, args)?;
    if name.is_empty() || name.contains(['$', '`', '=', '(', ')', '{', '}', '"', '\'']) {
        return None;
    }
    let mut body = Vec::with_capacity(rest.len() + 1);
    if !glued.is_empty() {
        body.push(glued.to_string());
    }
    body.extend(rest.iter().cloned());
    Some((name.to_string(), body))
}

/// How many words at the start of a simple command are the shell's own
/// and no part of what it runs: an opening parenthesis, `if`, `then`,
/// `do`, `{`, `!` and the like, `time` and its options, `case WORD in
/// PATTERN)`, and the pattern of a later arm of a `case` (`b) cmd`).
fn syntax_words(program: &str, args: &[String]) -> usize {
    let word = |at: usize| match at {
        0 => Some(program),
        _ => args.get(at - 1).map(String::as_str),
    };
    let mut at = 0usize;
    while let Some(raw) = word(at) {
        let bare = raw.trim_start_matches('(');
        if bare.is_empty() || KEYWORDS.contains(&bare) {
            at += 1;
        } else if bare == "time" {
            at += 1;
            while word(at).is_some_and(|option| option == "-p" || option == "--") {
                at += 1;
            }
        } else if bare == "case" {
            // After the pattern that follows `in`: the word of the `case`
            // may have a `)` of its own (`case $(x) in a) cmd`).
            let rest = at + 1..=args.len();
            let from = rest.clone().find(|i| word(*i) == Some("in")).unwrap_or(at);
            match rest
                .skip_while(|i| *i <= from)
                .find(|i| word(*i).is_some_and(|w| w.ends_with(')')))
            {
                Some(pattern) => at = pattern + 1,
                None => break,
            }
        } else if bare.ends_with(')') && !bare.contains(['(', '$', '`']) && word(at + 1).is_some() {
            at += 1;
        } else {
            break;
        }
    }
    at
}

/// The command a simple command runs once the shell's own words in front
/// of it are off ([`syntax_words`]), and the variables set for it. Its
/// first word, the arguments after that, and where those start in `args`.
/// `None` when there is no command (`x=1`, `then`).
fn command_of<'a>(program: &'a str, args: &'a [String]) -> Option<(&'a str, &'a [String], usize)> {
    std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .enumerate()
        .skip(syntax_words(program, args))
        .find_map(|(at, word)| {
            let word = word.trim_start_matches('(');
            (!is_assignment(word)).then(|| (word, &args[at.min(args.len())..], at))
        })
}

/// The variables whose value a program runs as a command when it needs
/// what they name: the program `git` and `rsync` connect with, a pager,
/// an editor, the helper that asks for a password, what `less` opens a
/// file with, the browser, what an interactive shell runs before each
/// prompt.
const COMMAND_VARIABLES: [&str; 19] = [
    "GIT_SSH_COMMAND",
    "GIT_SSH",
    "GIT_PROXY_COMMAND",
    "GIT_EXTERNAL_DIFF",
    "GIT_PAGER",
    "PAGER",
    "MANPAGER",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "EDITOR",
    "VISUAL",
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "SUDO_ASKPASS",
    "LESSOPEN",
    "LESSCLOSE",
    "RSYNC_RSH",
    "BROWSER",
    "PROMPT_COMMAND",
];

/// The variables that name a file a shell runs when it starts. The shell
/// expands what they hold first, a substitution in it included
/// (`BASH_ENV='$(…)' bash -c :`). A file that is written out is a script
/// like any other, and not looked into.
const STARTUP_VARIABLES: [&str; 2] = ["BASH_ENV", "ENV"];

/// The variables a simple command sets for the command it runs or for the
/// rest of the line, each with what it is set to: `A=1 cmd`, `export
/// A=1`, `env A=1 cmd`, `sudo A=1 cmd`, and the same behind `time`,
/// `nohup` and the like or one behind the other.
fn variables_set<'a>(program: &'a str, args: &'a [String]) -> Vec<(&'a str, &'a str)> {
    let words: Vec<&str> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .collect();
    let pair = |word: &'a str| {
        let word = word.trim_start_matches('(');
        let (name, value) = word.split_once('=').filter(|_| is_assignment(word))?;
        Some((name.trim_end_matches('+'), value))
    };
    let mut out = Vec::new();
    let mut at = syntax_words(program, args);
    for _ in 0..4 {
        while let Some(set) = words.get(at).copied().and_then(pair) {
            out.push(set);
            at += 1;
        }
        let Some(command) = words.get(at) else {
            break;
        };
        at += 1;
        let base = command.rsplit('/').next().unwrap_or(command);
        match base.trim_start_matches(['(', '\\']) {
            base if DECLARES.contains(&base) => {
                out.extend(words[at..].iter().copied().filter_map(pair));
                break;
            }
            // Their options and the values of those, then the variables
            // for the command, then the command.
            base @ ("env" | "sudo" | "doas") => {
                let takes_value = |option: &str| match base {
                    "env" => matches!(option, "-u" | "-C" | "-S" | "--unset" | "--chdir"),
                    _ => {
                        SUDO_VALUE_OPTIONS.contains(&option)
                            || SUDO_MORE_VALUE_OPTIONS.contains(&option)
                    }
                };
                while let Some(word) = words.get(at).copied() {
                    if let Some(set) = pair(word) {
                        out.push(set);
                    } else if word.starts_with('-') && word.len() > 1 {
                        at += usize::from(takes_value(word));
                    } else {
                        break;
                    }
                    at += 1;
                }
            }
            base if WRAPPERS.contains(&base) => {
                at += wrapped_start(&args[(at - 1).min(args.len())..]);
            }
            _ => break,
        }
    }
    out
}

/// Programs that bring what they print from another machine.
const FETCHERS: [&str; 19] = [
    "curl", "wget", "fetch", "aria2c", "http", "https", "xh", "httpie", "lynx", "links", "w3m",
    "nc", "ncat", "netcat", "socat", "telnet", "ftp", "ssh", "scp",
];

/// The programs that run the statements they read from their input:
/// database clients.
const FED_CLIENTS: [&str; 8] = [
    "psql",
    "mysql",
    "mariadb",
    "sqlite3",
    "clickhouse-client",
    "mongosh",
    "mongo",
    "redis-cli",
];

/// What a command that feeds a database client brings from elsewhere:
/// the command itself when the shell works it out (`$cmd`) or it is one of
/// the [`FETCHERS`]. `ssh host cmd` is judged by what it runs there: a
/// dump on the other machine is a dump (`ssh host pg_dump shop | psql`),
/// a download or a command that is not shown is not.
fn brought(program: &str, args: &[String]) -> Option<String> {
    let (word, rest) = innermost(program, args, 0)?;
    if word.contains(['$', '`']) {
        return Some(shown(word));
    }
    let base = word.rsplit('/').next().unwrap_or(word);
    if base == "ssh" {
        let there = carried("ssh", rest)?
            .given
            .into_iter()
            .find_map(|given| match given {
                Given::Text(text) => Some(text),
                Given::Words(_) => None,
            });
        return match there {
            // A shell there, with nothing said of what it prints.
            None => Some("`ssh`".to_string()),
            Some(text) => unseen_command(&text, false)
                .map(|word| shown(&word))
                .or_else(|| fetches_text(&text).then(|| format!("`{text}`"))),
        };
    }
    fetches(program, args).then(|| format!("`{base}`"))
}

/// Whether a database client is given its statements on its command line
/// or in a file (`psql -c`, `-f`; `mysql -e`; `clickhouse-client -q`;
/// `sqlite3 db 'sql'`; `mongosh --eval` or a script; `redis-cli` with a
/// command): what it reads from its input is then data, not statements.
/// `args`: the words after the client's name.
fn statements_given(client: &str, args: &[String]) -> bool {
    /// The letters of these clients that are options with no value.
    const FLAGS: &str = "AaBbEeHLlNnqSsTtvwXxz01";
    let rest = args;
    // The long option, or its letter behind letters that take no value
    // (`-c`, `-Atc`; not the `e` in `-psecret`).
    let option = |long: &[&str], short: &str| {
        (0..rest.len()).any(|at| {
            long_value(rest, at, long, true).is_some()
                || rest[at]
                    .strip_prefix('-')
                    .filter(|group| !group.starts_with('-'))
                    .and_then(|group| {
                        let found = group.find(|c| short.contains(c))?;
                        Some(&group[..found])
                    })
                    .is_some_and(|before| before.chars().all(|c| FLAGS.contains(c)))
        })
    };
    let plain = || {
        rest.iter()
            .filter(|arg| !arg.starts_with(['-', '<']))
            .count()
    };
    match client {
        "psql" => option(&["command", "file"], "cf"),
        "mysql" | "mariadb" => option(&["execute"], "e"),
        "clickhouse-client" => option(&["query", "queries-file"], "q"),
        "sqlite3" => plain() >= 2,
        "mongosh" | "mongo" => option(&["eval", "file"], "f") || plain() >= 2,
        // `redis-cli -h host -p 6379 get key`: a command after its
        // options and their values.
        _ => {
            let mut at = 0usize;
            let mut given = false;
            while let Some(arg) = rest.get(at) {
                at += 1;
                match arg.as_str() {
                    "-h" | "-p" | "-s" | "-a" | "-u" | "-n" | "-r" | "-i" | "-d" | "--user"
                    | "--pass" | "--cacert" | "--cert" | "--key" | "--tls-ciphers" | "--sni" => {
                        at += 1
                    }
                    arg if arg.starts_with(['-', '<']) => {}
                    _ => given = true,
                }
            }
            given
        }
    }
}

/// Whether what a copy puts into a folder is not shown by the command, or
/// may take the folder's place: a move, a copy of whole folders (`-r`,
/// `-a`), a list of names in a file, a destination that is to be the file
/// itself (`-T`, `ln -n`), a source that is the contents of a folder
/// (`dir/.`, `src/`) or a name the shell works out (`"$f"`, `*.json`).
fn names_unseen(base: &str, args: &[String], operands: &[&str], folder: &str) -> bool {
    let short = |letters: &str| {
        args.iter().any(|arg| {
            arg.strip_prefix('-').is_some_and(|group| {
                !group.starts_with('-') && group.contains(|c| letters.contains(c))
            })
        })
    };
    let long = |names: &[&str]| {
        args.iter().any(|arg| {
            arg.strip_prefix("--")
                .is_some_and(|name| names.contains(&name.split('=').next().unwrap_or(name)))
        })
    };
    let whole = match base {
        "mv" => true,
        "cp" => short("rRaT") || long(&["recursive", "archive", "no-target-directory"]),
        "scp" => short("r"),
        "rsync" => {
            short("ra") || long(&["recursive", "archive", "files-from", "include-from", "dirs"])
        }
        "ln" => short("nT") || long(&["no-dereference", "no-target-directory"]),
        "install" => short("T") || long(&["no-target-directory"]),
        _ => false,
    };
    whole
        || operands.iter().any(|source| {
            *source != folder
                && (source.contains(['$', '`', '*', '?', '[', '{'])
                    || source.ends_with('/')
                    || source.ends_with("/.")
                    || matches!(*source, "." | ".."))
        })
}

/// The command a simple command runs in the end, behind the shell's own
/// words and behind `sudo`, `env`, `timeout` and the like: its first word
/// and the arguments after it.
fn innermost<'a>(
    program: &'a str,
    args: &'a [String],
    depth: u8,
) -> Option<(&'a str, &'a [String])> {
    let (word, rest, _) = command_of(program, args)?;
    if depth >= 4 {
        return Some((word, rest));
    }
    let base = word.rsplit('/').next().unwrap_or(word);
    let from = match base.trim_start_matches('\\') {
        "sudo" | "doas" => escalated_command_start(rest, false),
        "xargs" => None,
        base if WRAPPERS.contains(&base) => Some(wrapped_start(rest)),
        _ => None,
    };
    match from
        .and_then(|from| rest.get(from..))
        .and_then(<[String]>::split_first)
    {
        Some((program, args)) => innermost(program, args, depth + 1),
        None => Some((word, rest)),
    }
}

/// Whether a simple command brings what it prints from another machine:
/// one of the [`FETCHERS`], or an interpreter that is told to (`python3 -m
/// urllib.request`, `python3 -c 'import urllib…'`).
fn fetches(program: &str, args: &[String]) -> bool {
    let Some((word, rest)) = innermost(program, args, 0) else {
        return false;
    };
    let base = word.rsplit('/').next().unwrap_or(word);
    if FETCHERS.contains(&base) {
        return true;
    }
    const FETCHING: [&str; 6] = [
        "urllib",
        "requests",
        "http.client",
        "httpx",
        "socket",
        "fetch(",
    ];
    interpreter_options(base).is_some()
        && (one_liners(base, rest)
            .iter()
            .any(|code| FETCHING.iter().any(|name| code.contains(name)))
            || rest
                .windows(2)
                .any(|pair| pair[0] == "-m" && FETCHING.iter().any(|name| pair[1].contains(name))))
}

/// Whether a command of `text`, read as a command line, does
/// ([`fetches`]).
fn fetches_text(text: &str) -> bool {
    parse(text).segments.iter().any(|segment| match segment {
        Segment::Program { program, args } => fetches(program, args),
        Segment::Redirect { .. } => false,
    })
}

/// The command inside the process substitution that starts in the word
/// at `at` (`<(curl -s url)`, which the reader has in several words), and
/// the word it ends in. `None` when no `<(` starts there.
fn substitution_at(words: &[String], at: usize) -> Option<(String, usize)> {
    let first = words.get(at)?.strip_prefix("<(")?;
    let mut inside = vec![first.to_string()];
    let mut open = 1 + first.matches('(').count() as i64 - first.matches(')').count() as i64;
    let mut end = at;
    while open > 0
        && let Some(next) = words.get(end + 1)
    {
        open += next.matches('(').count() as i64 - next.matches(')').count() as i64;
        inside.push(next.clone());
        end += 1;
    }
    // The `)` that closes it is no part of its last word.
    if let Some(last) = inside.last_mut()
        && last.ends_with(')')
    {
        last.pop();
    }
    // Each word as it was one, whatever stands in it.
    let text = inside
        .iter()
        .filter(|word| !word.is_empty())
        .map(|word| match word.contains(['$', '`']) {
            true => word.clone(),
            false => shell_word(word),
        })
        .collect::<Vec<_>>()
        .join(" ");
    Some((text, end))
}

/// The other ways to read a simple command whose words name a variable
/// with a word to use in its place (`${NAME:-word}`, see
/// `paths::respelled`): each word in the first of its other spellings,
/// then in the second, a few at most. Empty for a command with no such
/// word, which most are.
fn respelled_words(program: &str, args: &[String]) -> Vec<Vec<String>> {
    /// How many are read.
    const READINGS: usize = 4;
    let words = || std::iter::once(program).chain(args.iter().map(String::as_str));
    if !words().any(|word| word.contains("${")) {
        return Vec::new();
    }
    let spellings: Vec<Vec<String>> = words().map(paths::respelled).collect();
    let most = spellings.iter().map(Vec::len).max().unwrap_or(0);
    (0..most.min(READINGS))
        .map(|at| {
            words()
                .zip(&spellings)
                .map(|(word, spellings)| {
                    spellings
                        .get(at)
                        .or(spellings.last())
                        .map_or_else(|| word.to_string(), String::clone)
                })
                .collect()
        })
        .collect()
}

/// The program among `words` that writes a file it names, and where it
/// stands: the first word that is one, behind `sudo`, `env` and the like
/// (see `Policy::written_from`).
fn writer_among<'a>(words: &[&'a str]) -> Option<(usize, &'a str)> {
    let base_of = |word: &'a str| {
        let word = word.trim_start_matches(['(', '\\']);
        word.rsplit('/').next().unwrap_or(word)
    };
    let writes = |base: &str| {
        WRITERS.contains(&base)
            || COPIERS.contains(&base)
            || INTO_FOLDERS.contains(&base)
            || matches!(base, "tar" | "gtar" | "bsdtar" | "unzip")
    };
    // Or, with none of those, the first that writes the file an option
    // of its own names (`outputs::fetches`): behind the others, so that
    // a command with both is judged as it was (`git mv x config`).
    let mut fetches: Option<(usize, &'a str)> = None;
    for (at, word) in words.iter().enumerate() {
        let base = base_of(word);
        if writes(base) {
            return Some((at, base));
        }
        if fetches.is_none() && outputs::fetches(base) {
            fetches = Some((at, base));
        }
    }
    fetches
}

/// The words among `words` that name a program which writes the file an
/// option of its own names (`outputs::fetches`), each with where it
/// stands.
fn fetchers_among<'a, 'w>(words: &'w [&'a str]) -> impl Iterator<Item = (usize, &'a str)> + 'w {
    words.iter().enumerate().filter_map(|(at, word)| {
        let word = word.trim_start_matches(['(', '\\']);
        let base = word.rsplit('/').next().unwrap_or(word);
        outputs::fetches(base).then_some((at, base))
    })
}

/// The names of the folders a command may stand in (see `reads::stood`).
type FolderNames = std::rc::Rc<[std::rc::Rc<str>]>;

/// The folders each write of a line is judged in (see
/// `Policy::evaluate_read`).
struct WriteFolders {
    /// Each segment of the line with the folders it may stand in, where
    /// the line is followed from command to command.
    stood: Option<std::collections::HashMap<usize, FolderNames>>,
    /// The line has more writes and folders than are judged one in the
    /// other: only these of the folders count, with the last `cd`.
    hot: Option<std::collections::HashSet<std::rc::Rc<str>>>,
    /// For a line that is not followed: the folders of credentials its
    /// `cd`s name, each with the segment that names it.
    named: Vec<(usize, String)>,
    /// Those count only for what stands behind them.
    ordered: bool,
}

impl WriteFolders {
    /// The folders the segment `at` may write in. `last`: where the last
    /// `cd` in front of it leads, as it is written.
    fn at<'a>(&'a self, at: usize, last: Option<&'a str>) -> Vec<&'a str> {
        let stands = || {
            self.stood
                .as_ref()
                .and_then(|stood| stood.get(&at))
                .into_iter()
                .flat_map(|folders| folders.iter())
                .map(|folder| &**folder)
        };
        match (&self.stood, &self.hot) {
            (Some(_), None) => stands().collect(),
            (Some(_), Some(hot)) => last
                .into_iter()
                .chain(stands().filter(|folder| hot.contains(*folder)))
                .collect(),
            (None, _) => last
                .into_iter()
                .chain(
                    self.named
                        .iter()
                        .filter(|(named, _)| !self.ordered || *named <= at)
                        .map(|(_, folder)| folder.as_str()),
                )
                .collect(),
        }
    }
}

/// The folders the `cd`s and `pushd`s of a line name, as they are written
/// and wherever they stand: also in the text of an `eval` or of a shell
/// (`eval 'cd ~/.ssh'`). Each with the segment that names it, in order,
/// and none longer than [`FOLDER_BYTES`]. For a line that is not followed
/// from command to command (see `Policy::evaluate_read`).
fn named_folders(segments: &[Segment]) -> Vec<(usize, String)> {
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (at, segment) in segments.iter().enumerate() {
        let Segment::Program { program, args } = segment else {
            continue;
        };
        let mut moves = false;
        let words = std::iter::once(program)
            .chain(args)
            .flat_map(|word| word.split(|c: char| c.is_whitespace() || ";&|(){}".contains(c)))
            .filter(|word| !word.is_empty());
        // What a variable may hold that a `cd` uses (`for d in api
        // ~/.ssh; do cd "$d"`, `d=~/.ssh; cd $d`): the words of a list,
        // and a value that is set.
        let listed = match program.trim_start_matches(['(', '{']) {
            "for" | "select" => args
                .iter()
                .position(|word| word == "in")
                .map_or(&[][..], |word| &args[word + 1..]),
            _ => &[][..],
        };
        let set = std::iter::once(program)
            .chain(args)
            .take_while(|word| is_assignment(word))
            .filter_map(|word| word.split_once('=').map(|(_, value)| value));
        for folder in listed.iter().map(String::as_str).chain(set) {
            let folder = folder.trim_matches(['"', '\'']);
            if !folder.is_empty() && folder.len() <= FOLDER_BYTES && seen.insert(folder) {
                found.push((at, folder.to_string()));
            }
        }
        for word in words {
            if matches!(word.trim_start_matches('\\'), "cd" | "pushd") {
                moves = true;
            } else if moves && (!word.starts_with('-') || word == "-") {
                moves = false;
                let folder = word.trim_matches(['"', '\'']);
                if !folder.is_empty() && folder.len() <= FOLDER_BYTES && seen.insert(folder) {
                    found.push((at, folder.to_string()));
                }
            }
        }
    }
    found
}

/// How many times the writes of a line are judged in a folder the line
/// may stand in, each write once for each folder it may be made in. A
/// line with more than that is judged as it was before its folders were
/// followed, each write where the last `cd` in front of it leads, and in
/// every folder of credentials and every home folder the line moves to
/// besides (see `Policy::evaluate_read`).
const WRITES_FOLLOWED: usize = 4096;

/// The longest folder a line is followed to, in bytes: what a path may be
/// on Linux (`PATH_MAX`). A line that stands deeper (`cd a` a thousand
/// times over) stands where this does not know.
const FOLDER_BYTES: usize = 4096;

/// Where `cd`, `pushd` or `popd` (`word`) with these arguments leaves a
/// line that stood in `from`, as far as the line says: `None` for a
/// folder the shell works out when it runs (`cd "$dir"`, `cd -`, `cd ~-`,
/// `pushd +1`, `popd`). A folder that is not written from the root or
/// from the home is one under `from`, or under wherever the line started.
/// `pushd -n` leaves the line where it stood.
fn folder_after(word: &str, rest: &[String], from: Option<&str>) -> Option<String> {
    let to = rest
        .iter()
        .map(|arg| arg.trim_end_matches(')'))
        .find(|arg| !arg.starts_with('-') || *arg == "-");
    // `$HOME` is a folder that is known; any other variable is not.
    let computed = |to: &str| {
        let rest = to
            .strip_prefix("${HOME}")
            .or_else(|| to.strip_prefix("$HOME"))
            .unwrap_or(to);
        rest.contains(['$', '`', '*', '?'])
    };
    // `~-` is where the line stood before, `~+` where it stands, `~2` a
    // folder `pushd` kept: none of them is in the line.
    let kept = |to: &str| {
        to.strip_prefix('~').is_some_and(|rest| {
            rest.starts_with(|c: char| c == '+' || c == '-' || c.is_ascii_digit())
        })
    };
    let options = rest
        .iter()
        .take_while(|arg| arg.starts_with('-') && *arg != "-");
    let folder = match to {
        _ if word == "popd" => None,
        _ if word == "pushd" && options.clone().any(|option| option == "-n") => {
            return from.map(str::to_string);
        }
        None if word == "cd" => Some("~".to_string()),
        // `cd ""` moves nowhere.
        Some("") => return from.map(str::to_string),
        Some(to) if to == "-" || computed(to) || kept(to) => None,
        // `pushd +2` turns the list of folders it keeps.
        Some(to) if word == "pushd" && to.starts_with('+') => None,
        Some(to) if to.starts_with("$HOME") || to.starts_with("${HOME}") => Some(to.to_string()),
        Some(to) if to.starts_with(['/', '~']) => Some(to.to_string()),
        Some(to) => Some(match from {
            Some(from) => {
                let joined = format!("{}/{to}", from.trim_end_matches('/'));
                // A path put together from one `cd` after the other
                // (`cd d1; cd d2; …`), longer than a person writes one:
                // a folder this does not know. (Every write behind it
                // was held against a path of four thousand bytes, a
                // hundred thousandths of a second each. The folders of
                // credentials the line names are judged whatever this
                // says: see `WriteFolders::at`.)
                if joined.len() > JOINED_BYTES {
                    return None;
                }
                joined
            }
            None => to.to_string(),
        }),
        None => None,
    };
    folder.filter(|folder| folder.len() <= FOLDER_BYTES)
}

/// How long a folder put together from the `cd`s of a line may get (see
/// [`folder_after`]).
const JOINED_BYTES: usize = 1024;

/// Where a line stands at each of its commands, for what it deletes there
/// (`cd ~ && rm -rf *`, see `Policy::deleted_from`): the folder its `cd`s
/// have taken it to, as the shell that runs the command has it.
///
/// A `cd` moves the shell that runs it, and a line has more than one:
///
/// - `( … )` and a substitution are a shell of their own, and so is each
///   command of a pipeline (`cd ~ | cat`, `echo | cd ~`) and what a `&`
///   puts in the background (`cd ~ &`): where that moves to is over when
///   it ends. The parentheses are the ones outside quotes
///   ([`Read::parens`]); `echo ")"` closes nothing.
/// - The lines of a here-document are run by whatever they feed (`ssh
///   host <<EOF`, `docker exec -i app sh <<EOF`): where the line stands
///   says nothing of them, and they nothing of the line.
/// - The body of a function runs where it is called: where it is
///   written nothing is known, and what it deletes is judged at each
///   call (`Policy::deleted_by_call`). A function with a `cd` of its own
///   moves the line when it is called, and such a line is not followed
///   at all (`Functions::moves`).
/// - A `cd` in a branch (`if`, a loop, an arm of a `case`) holds for the
///   rest of that branch only: behind it the line may stand in either
///   place, so in neither that is known.
///
/// Where this cannot tell what closes what, nothing is known either. Not
/// knowing costs nothing new: the delete is then judged as it is written,
/// as it always was.
///
/// What is kept grows with the commands that move, not with what is open
/// around them: a shell that never moves keeps nothing of its own.
#[derive(Debug)]
struct Standing<'a> {
    read: &'a Read,
    /// Where in [`Read::parens`] the segment being read starts.
    paren: usize,
    /// The runs of segments a shell of their own runs, by where they
    /// start, and which of them is next.
    runs: Vec<Run>,
    next: usize,
    /// What is open around the command being read, outermost first.
    frames: Vec<Frame>,
    /// Where each run that is open ends, outermost first: the innermost
    /// ends first.
    ends: Vec<usize>,
    /// The folders that are known, each with how many frames were open
    /// where the line moved there: a command stands in the last of them.
    places: Vec<Place>,
    /// The `if`s, loops and `case`s open here: whether each is a `case`.
    branches: Vec<bool>,
    /// More is open than is followed ([`DEPTH`](Self::DEPTH)): nothing
    /// is known from here on.
    lost: bool,
}

/// Segments that a shell of their own runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    start: usize,
    end: usize,
    /// It starts where nothing is known (the lines of a here-document,
    /// the body of a function); any other starts where the line stands.
    own: bool,
}

/// What is open around a command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// `(`: a shell of its own, up to its `)`.
    Paren,
    /// `{`: the same shell, unless a pipe or a `&` takes all of it.
    Group,
    /// The command behind a `|`, simple or compound: a shell of its own,
    /// up to where that command ends.
    Fed,
    /// A [`Run`], up to the segment where it ends.
    Run { own: bool },
}

#[derive(Debug, Clone, Copy)]
struct Frame {
    open: Scope,
    /// How many branches were open where it opened.
    branches: usize,
}

#[derive(Debug, Clone)]
struct Place {
    /// How many frames were open where the line moved here.
    level: usize,
    /// `None`: not known (a barrier: what is known further out does not
    /// hold here).
    folder: Option<String>,
    /// How many branches were open there.
    set: usize,
}

impl<'a> Standing<'a> {
    /// How many shells and compound commands inside one another are
    /// followed: more than a person writes. A line with more is one of
    /// which nothing is known.
    const DEPTH: usize = 1024;

    fn new(read: &'a Read, functions: &Functions) -> Self {
        let mut runs: Vec<Run> = Vec::new();
        let own = read.documents.iter().chain(&functions.regions);
        runs.extend(own.map(|run| Run {
            start: run.start,
            end: run.end,
            own: true,
        }));
        runs.extend(read.apart.iter().map(|run| Run {
            start: run.start,
            end: run.end,
            own: false,
        }));
        // By where they start, the longer first: one inside another
        // opens after it.
        runs.sort_by(|a, b| {
            (a.start, std::cmp::Reverse(a.end), !a.own).cmp(&(
                b.start,
                std::cmp::Reverse(b.end),
                !b.own,
            ))
        });
        runs.dedup();
        Self {
            read,
            paren: 0,
            runs,
            next: 0,
            frames: Vec::new(),
            ends: Vec::new(),
            places: Vec::new(),
            branches: Vec::new(),
            lost: false,
        }
    }

    /// The folder the command being read runs in, when the line says it.
    fn folder(&self) -> Option<&str> {
        self.places.last().and_then(|place| place.folder.as_deref())
    }

    /// The line may stand elsewhere from here on, in every shell that is
    /// open.
    fn forget(&mut self) {
        self.places.clear();
    }

    /// What was known in the frames from `level` on is over.
    fn drop_places(&mut self, level: usize) {
        while self.places.last().is_some_and(|place| place.level >= level) {
            self.places.pop();
        }
    }

    fn open(&mut self, open: Scope) {
        if self.frames.len() >= Self::DEPTH {
            self.lost = true;
            self.places.clear();
            return;
        }
        self.frames.push(Frame {
            open,
            branches: self.branches.len(),
        });
        if open == (Scope::Run { own: true }) {
            self.places.push(Place {
                level: self.frames.len(),
                folder: None,
                set: self.branches.len(),
            });
        }
    }

    /// The innermost frame closes, and where its shell stood is over.
    fn close(&mut self) {
        let level = self.frames.len();
        if self.frames.pop().is_some() {
            self.drop_places(level);
        }
    }

    /// The innermost frame, a group, closes: where it stood is where the
    /// shell around it stands now.
    fn close_into(&mut self) {
        let level = self.frames.len();
        if self.frames.pop().is_none() {
            return;
        }
        if let Some(mut place) = self.places.pop_if(|place| place.level == level) {
            self.drop_places(level - 1);
            place.level = level - 1;
            self.places.push(place);
        }
    }

    /// The innermost run that is open ends.
    fn end_run(&mut self) {
        self.ends.pop();
        let Some(at) = self
            .frames
            .iter()
            .rposition(|frame| matches!(frame.open, Scope::Run { .. }))
        else {
            return;
        };
        let frame = self.frames[at];
        self.drop_places(at + 1);
        if frame.open == (Scope::Run { own: true }) {
            // What its lines left open ends with them.
            self.frames.truncate(at);
            self.branches.truncate(frame.branches);
        } else {
            // What is still open opened in front of it, in the same
            // command (`( cd /tmp/x | cat; …`): that stays open.
            self.frames.remove(at);
        }
    }

    /// The run on top is one a `|` or a `&` made, and what closes now
    /// opened in front of it (`{ …; } | cat`, `( … ) &`): the run is
    /// over, and what closes ran in a shell of its own. Whether there
    /// was one.
    fn out_of_run(&mut self) -> bool {
        let mut out = false;
        while self
            .frames
            .last()
            .is_some_and(|frame| frame.open == (Scope::Run { own: false }))
        {
            self.ends.pop();
            self.close();
            out = true;
        }
        out
    }

    fn in_case(&self) -> bool {
        let floor = self.frames.last().map_or(0, |frame| frame.branches);
        self.branches.len() > floor && self.branches.last() == Some(&true)
    }

    /// A branch ends or another begins: a folder set in it is no longer
    /// where the line stands for sure.
    fn branch(&mut self) {
        let open = self.branches.len();
        if let Some(place) = self.places.last_mut()
            && open > 0
            && place.set >= open
        {
            place.folder = None;
        }
    }

    fn step(&mut self, step: Step) {
        match step {
            Step::Open(Compound::Group) => self.open(Scope::Group),
            Step::Open(Compound::Branch) => self.branches.push(false),
            Step::Open(Compound::Case) => self.branches.push(true),
            Step::Other | Step::Arm => self.branch(),
            Step::Close(Compound::Branch | Compound::Case) => {
                let floor = |standing: &Self| standing.frames.last().map_or(0, |f| f.branches);
                if self.branches.len() <= floor(self) {
                    self.out_of_run();
                }
                self.branch();
                if self.branches.len() > floor(self) {
                    self.branches.pop();
                }
            }
            Step::Close(Compound::Group) => {
                let apart = self.out_of_run();
                match self.frames.last().map(|frame| frame.open) {
                    Some(Scope::Group) if apart => self.close(),
                    Some(Scope::Group) => self.close_into(),
                    // No group is open here: it closes nothing.
                    _ => {}
                }
            }
        }
    }

    /// A `)` outside quotes: the shell it closes.
    fn close_paren(&mut self) {
        loop {
            match self.frames.last().map(|frame| frame.open) {
                Some(Scope::Paren) => return self.close(),
                // The command a pipe feeds ends with the shell it is in
                // (`(a | b)`), and so does a run.
                Some(Scope::Fed) => self.close(),
                Some(Scope::Run { own: false }) => {
                    self.out_of_run();
                }
                // `{ … )`: what it closes is not known.
                Some(Scope::Group) => {
                    self.forget();
                    self.close();
                }
                // With none open, it closes a shell that opened in front
                // of this text (the text is the inside of a substitution
                // read past its end, see `case_ends`; the lines of a
                // here-document; the body of a function): what ran so
                // far ran in that shell, and where the one around it
                // stands is not in the text.
                Some(Scope::Run { own: true }) | None => {
                    let level = self.frames.len();
                    self.drop_places(level);
                    self.places.push(Place {
                        level,
                        folder: None,
                        set: self.branches.len(),
                    });
                    return;
                }
            }
        }
    }

    /// Before the simple command of segment `at` is judged: the runs that
    /// end and start there, the shells and compound commands its words
    /// open, and the ones its first word ends. How many shells its words
    /// close, for [`leave`](Self::leave).
    fn enter(&mut self, at: usize, program: &str, args: &[String]) -> usize {
        if self.lost {
            return 0;
        }
        while self.ends.last().is_some_and(|end| *end <= at) {
            self.end_run();
        }
        while let Some(run) = self
            .runs
            .get(self.next)
            .copied()
            .filter(|run| run.start <= at)
        {
            self.next += 1;
            if run.end > at {
                // One inside another ends with it at the latest.
                let end = self
                    .ends
                    .last()
                    .map_or(run.end, |outer| run.end.min(*outer));
                self.open(Scope::Run { own: run.own });
                if self.lost {
                    return 0;
                }
                self.ends.push(end);
            }
        }
        let read = self.read;
        while read
            .parens
            .get(self.paren)
            .is_some_and(|known| known.segment < at)
        {
            self.paren += 1;
        }
        let from = self.paren;
        while read
            .parens
            .get(self.paren)
            .is_some_and(|known| known.segment == at)
        {
            self.paren += 1;
        }
        let parens = &read.parens[from..self.paren];
        let piped = read.piped.binary_search(&at).is_ok();
        if parens.is_empty() && !piped && !may_step(program) {
            return 0;
        }
        let steps = compound_steps(program, args, parens, self.in_case());
        // Behind a `|`: a shell of its own for the command that starts
        // here. Not the `|` between the patterns of a `case` arm.
        if piped && steps.first() != Some(&(0, Step::Arm)) {
            self.open(Scope::Fed);
        }
        let mut closes = 0usize;
        for event in compound_events(parens, &steps) {
            match event {
                Event::Opens(count) => {
                    for _ in 0..count {
                        self.open(Scope::Paren);
                        if self.lost {
                            return 0;
                        }
                    }
                }
                Event::Step(step) => self.step(step),
                Event::Closes(count) => closes += count,
            }
        }
        // A parenthesis that closes inside a `case` may be a pattern
        // this did not take for one: what it closes is not known.
        if closes > 0 && self.in_case() {
            self.forget();
        }
        closes
    }

    /// The command was `cd`, `pushd` or `popd`.
    fn moved(&mut self, word: &str, rest: &[String]) {
        if self.lost {
            return;
        }
        let level = self.frames.len();
        let place = Place {
            level,
            folder: folder_after(word, rest, self.folder()),
            set: self.branches.len(),
        };
        self.places.pop_if(|known| known.level == level);
        self.places.push(place);
    }

    /// After it: the shells its words closed, and the command a pipe fed
    /// when it ends here.
    fn leave(&mut self, closed: usize) {
        if self.lost {
            return;
        }
        for _ in 0..closed.min(self.frames.len() + 1) {
            self.close_paren();
        }
        while self
            .frames
            .last()
            .is_some_and(|frame| frame.open == Scope::Fed && self.branches.len() <= frame.branches)
        {
            self.close();
        }
    }
}

/// The command a simple command runs behind the shell's own words, the
/// variables set for it and the programs that only run another (`sudo`,
/// `env`, `nice`, `command`, `time` …), as its name and its arguments;
/// `None` where that is not written out (`xargs` takes them from its
/// input), and where one of those programs runs it in another folder
/// (`sudo -D`, `env -C`).
fn wrapped_command(program: &str, args: &[String]) -> Option<(String, Vec<String>)> {
    let (word, rest, _) = command_of(program, args)?;
    let mut word = word.to_string();
    // The `)` that closes a subshell is no word of the command.
    let mut rest = without_closing(rest).unwrap_or_else(|| rest.to_vec());
    for _ in 0..6 {
        let base = word
            .rsplit('/')
            .next()
            .unwrap_or(&word)
            .trim_start_matches('\\')
            .to_string();
        let start = match base.as_str() {
            "xargs" => return None,
            "sudo" | "doas" => escalated_command_start(&rest, false)?,
            _ if WRAPPERS.contains(&base.as_str()) => wrapped_start(&rest),
            _ => return Some((base, rest)),
        };
        let mut inner = rest.split_off(start.min(rest.len())).into_iter();
        // `sudo -D dir`, `env -C dir`: the command runs in a folder of
        // its own.
        if rest
            .iter()
            .any(|option| matches!(option.as_str(), "-C" | "-D") || option.starts_with("--chdir"))
        {
            return None;
        }
        word = inner.next()?;
        rest = inner.collect();
    }
    None
}

/// The first command of a function that stands behind its header, and
/// behind the header of one inside it (`f(){ g(){ cmd`): its words.
/// `None` for a command that is no header.
fn behind_headers(program: &str, args: &[String]) -> Option<Vec<String>> {
    let mut header = function_header(program, args);
    let mut body = None;
    for _ in 0..8 {
        let Some((_, inline)) = header.take() else {
            break;
        };
        header = inline
            .split_first()
            .and_then(|(first, rest)| function_header(first, rest));
        body = Some(inline);
    }
    body
}

/// The commands whose output a command takes as its input (`< <(curl …)`).
fn input_substitutions(args: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for (at, arg) in args.iter().enumerate() {
        let source = match arg.trim_start_matches('0').strip_prefix('<') {
            // `< <(…)`.
            Some("") => at + 1,
            // `<<(…)` is no redirect, and `<(…)` alone no input.
            _ => continue,
        };
        out.extend(substitution_at(args, source).map(|(inner, _)| inner));
    }
    out
}

/// The arguments of a command without the redirect that takes its input
/// from what a command prints or the network sends (`< <(curl …)`, `<
/// /dev/tcp/host/80`): `None` when it has no such redirect. A file that
/// is named is a script like any other, and not looked into.
fn input_from_elsewhere(args: &[String]) -> Option<Vec<String>> {
    if !args.iter().any(|arg| arg.starts_with('<')) {
        return None;
    }
    let elsewhere = |source: &str| {
        source.starts_with("<(")
            || source.starts_with("/dev/tcp/")
            || source.starts_with("/dev/udp/")
    };
    let mut rest = Vec::new();
    let mut found = false;
    let mut at = 0usize;
    while let Some(arg) = args.get(at) {
        at += 1;
        // `< source`, `<source`, `0< source`.
        let Some(source) = arg.trim_start_matches('0').strip_prefix('<') else {
            rest.push(arg.clone());
            continue;
        };
        let source = match source {
            "" => {
                at += 1;
                args.get(at - 1).map_or("", String::as_str)
            }
            // `<(…)` as a word of its own is no redirect.
            source if source.starts_with(['(', '<', '&']) => {
                rest.push(arg.clone());
                continue;
            }
            source => source,
        };
        found |= elsewhere(source);
        // The words of a substitution, up to the one that closes it.
        let mut open = source.matches('(').count() as i64 - source.matches(')').count() as i64;
        while open > 0
            && let Some(next) = args.get(at)
        {
            open += next.matches('(').count() as i64 - next.matches(')').count() as i64;
            at += 1;
        }
    }
    found.then_some(rest)
}

/// Whether the program of a command, or the one behind what runs it, has
/// a name the shell works out, or a text it reads once more has such a
/// word (see `reads::may_be_a_move`).
fn odd_program(program: &str, args: &[String]) -> bool {
    if !reads::worked_out(program.trim_start_matches('('))
        && !args.iter().any(|word| reads::worked_out(word))
    {
        return false;
    }
    // Behind the variables set for it (`f=$HOME/x; …` is no program).
    let words: Vec<&str> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .skip_while(|word| is_assignment(word))
        .collect();
    !words.is_empty() && reads::may_be_a_move(&words, 0)
}

/// The here-strings among the arguments of a command (`<<<word`, `<<<
/// word`), each with the argument its text starts in, and the arguments
/// without them. Nothing for a command that has none.
///
/// The reader takes the words of a substitution for words of the line, so
/// one written without quotes (`<<<$(curl -s url)`) is put together again:
/// up to the word that closes it.
pub(crate) fn here_strings(args: &[String]) -> (Option<Vec<String>>, Vec<(usize, String)>) {
    if !args.iter().any(|arg| arg.starts_with("<<<")) {
        return (None, Vec::new());
    }
    // What a text leaves open: more `(` than `)`, a backtick with no
    // second one.
    let open = |text: &str| {
        text.matches('(').count() > text.matches(')').count() || text.matches('`').count() % 2 == 1
    };
    let mut plain = Vec::new();
    let mut strings = Vec::new();
    let mut at = 0usize;
    while let Some(arg) = args.get(at) {
        at += 1;
        let Some(text) = arg.strip_prefix("<<<") else {
            plain.push(arg.clone());
            continue;
        };
        let (from, mut text) = match text {
            "" => match args.get(at) {
                Some(next) => {
                    at += 1;
                    (at - 1, next.clone())
                }
                None => continue,
            },
            text => (at - 1, text.to_string()),
        };
        while open(&text)
            && let Some(next) = args.get(at)
        {
            text.push(' ');
            text.push_str(next);
            at += 1;
        }
        strings.push((from, text));
    }
    (Some(plain), strings)
}

/// A word for a reason: as it is written, cut where it gets long.
fn shown(word: &str) -> String {
    let short: String = word.chars().take(48).collect();
    match short.len() < word.len() {
        true => format!("`{short}…`"),
        false => format!("`{short}`"),
    }
}

/// The first command of `text`, read as a command line, whose program the
/// shell works out when the line runs (`$x`, `"$(curl …)"`, `` `cmd` ``,
/// also behind `exec`, `env`, `sudo` and the like): what such a text runs
/// is not in it. A path that ends in a name is no such program
/// (`$HOME/bin/tool` is `tool`). `given`: `$1` and `"$@"` are what a
/// function of the line is called with, judged at its calls.
fn unseen_command(text: &str, given: bool) -> Option<String> {
    fn unseen(program: &str, args: &[String], given: bool, depth: u8) -> Option<String> {
        let (word, rest, _) = command_of(program, args)?;
        // A variable in front of a name is a folder (`$HOME/bin/tool`); a
        // substitution anywhere in the word is not.
        let base = word.rsplit('/').next().unwrap_or(word);
        // `</dev/tcp/$host/$port` alone opens a connection to see whether
        // the port answers: a redirect, and no program at all.
        let bare = word.trim_start_matches(|c: char| c.is_ascii_digit());
        if rest.is_empty()
            && let Some(target) = bare.strip_prefix(['<', '>'])
            && network_path(target.trim_start_matches('>'))
            && !word.contains("$(")
            && !word.contains('`')
        {
            return None;
        }
        if base.contains('$') || word.contains("$(") || word.contains('`') {
            return (!(given && only_parameters(word))).then(|| word.to_string());
        }
        if depth >= 4 {
            return None;
        }
        let from = match base.trim_start_matches('\\') {
            "sudo" | "doas" => escalated_command_start(rest, false)?,
            "xargs" => return None,
            base if WRAPPERS.contains(&base) => wrapped_start(rest),
            _ => return None,
        };
        let (program, args) = rest.get(from..)?.split_first()?;
        unseen(program, args, given, depth + 1)
    }
    if !text.contains(['$', '`']) {
        return None;
    }
    parse(text)
        .segments
        .iter()
        .find_map(|segment| match segment {
            Segment::Program { program, args } => unseen(program, args, given, 0),
            Segment::Redirect { .. } => None,
        })
}

/// Whether a word is nothing but what a function is called with: `$1`,
/// `"$@"`, `$*`, `${2}`, `${@:2}`.
fn only_parameters(word: &str) -> bool {
    let parameter = |c: char| matches!(c, '1'..='9' | '@' | '*');
    let mut rest = word;
    if rest.is_empty() {
        return false;
    }
    while !rest.is_empty() {
        let Some(after) = rest.strip_prefix('$') else {
            return false;
        };
        rest = match after.strip_prefix('{') {
            Some(braced) => match braced.find('}') {
                Some(end) if braced.starts_with(parameter) => &braced[end + 1..],
                _ => return false,
            },
            None => match after.strip_prefix(parameter) {
                Some(rest) => rest,
                None => return false,
            },
        };
    }
    true
}

/// Whether a word has in it something a function is called with (`$1`,
/// `$@`, `${2}`).
fn has_parameter(word: &str) -> bool {
    word.match_indices('$').any(|(at, _)| {
        let after = &word[at + 1..];
        after
            .strip_prefix('{')
            .unwrap_or(after)
            .starts_with(|c: char| matches!(c, '1'..='9' | '@' | '*'))
    })
}

/// Whether a command in the body of a function runs what the function is
/// called with, as the words of a command (`"$@"`, `$1 "$2"`, also behind
/// `sudo`, `env`, `exec` and the like, `xargs "$@"`, `find -exec "$@"`),
/// and whether as the text of one (`eval "$1"`, `sh -c "$1"`, a runner
/// that carries it elsewhere: `ssh host "$1"`).
fn runs_parameters(program: &str, args: &[String], depth: u8) -> (bool, bool) {
    let Some((word, rest, _)) = command_of(program, args) else {
        return (false, false);
    };
    if has_parameter(word) {
        return (true, false);
    }
    if depth > 4 {
        return (false, false);
    }
    let given = rest.iter().any(|arg| has_parameter(arg));
    let wrapped = |from: usize| {
        rest.get(from..)
            .and_then(<[String]>::split_first)
            .map_or((false, false), |(program, args)| {
                runs_parameters(program, args, depth + 1)
            })
    };
    let base = word
        .rsplit('/')
        .next()
        .unwrap_or(word)
        .trim_start_matches('\\');
    match base {
        "eval" | "su" => (false, given),
        "xargs" | "find" | "fd" | "fdfind" => (given, given),
        "sudo" | "doas" => escalated_command_start(rest, false).map_or((false, false), wrapped),
        _ if SHELLS.contains(&base) => (false, given),
        _ if WRAPPERS.contains(&base) => wrapped(wrapped_start(rest)),
        _ => (false, carried(base, rest).is_some() && given),
    }
}

/// The variables of a line whose value is certain where the line uses
/// them (see [`certain_variables`]).
#[derive(Debug)]
struct Certain {
    names: Vec<String>,
    /// The first segment that may set any variable without naming it
    /// ([`SETS_UNSEEN`]): the values are certain up to the words of that
    /// command, and not after it.
    until: usize,
}

impl Default for Certain {
    /// No variable is certain.
    fn default() -> Self {
        Self {
            names: Vec::new(),
            until: 0,
        }
    }
}

impl Certain {
    /// Whether what `name` holds is certain in the words of segment `at`.
    fn holds(&self, name: &str, at: usize) -> bool {
        at <= self.until && self.names.iter().any(|known| known == name)
    }
}

/// The commands that may set a variable the line does not name beside
/// them, or run later what does: they read its name from their input or
/// their arguments (`read "$n"`, `printf -v "$n"`, `read ?`), or run text
/// as commands (`eval 'CM'D=…`, `source`, `trap`, `alias`). After one of
/// these no variable is certain.
const SETS_UNSEEN: [&str; 18] = [
    "eval",
    "source",
    ".",
    "read",
    "mapfile",
    "readarray",
    "getopts",
    "let",
    "unset",
    "trap",
    "alias",
    "coproc",
    "wait",
    "enable",
    "printf",
    "command",
    "builtin",
    "exec",
];

/// What the variables a line runs as a program hold (`S="ssh host sh
/// x.sh"; $S setup`), as far as it takes to know that one of them is not
/// Oscar.
#[derive(Default)]
struct Programs {
    /// Each value the line sets a variable to, as it is written, with the
    /// segment that does; `None` when the line may set it to more than
    /// that. Found once for each name.
    set: std::collections::HashMap<String, Option<Vec<(usize, String)>>>,
    /// Whether a command of the line may set a variable it does not name.
    unseen: Option<bool>,
}

impl Programs {
    /// Whether `program`, a variable (`$S`, `${S}`), is known not to be
    /// Oscar where the line runs it with `args`: whatever the line sets it
    /// to begins with a program that is written out and is another one, and
    /// neither the rest of the value nor `args` runs Oscar behind that. A
    /// word in there that the shell works out may be Oscar. Or a program
    /// that is written out in a folder the line sets (`$D/go`).
    ///
    /// Asked only where the words would be a change to Oscar's settings if
    /// the variable were Oscar; `false` whenever it is not certain. In a
    /// text inside the command (`sh -c '…'`) it never is: what stands
    /// around it may have set the variable too.
    fn known(&mut self, command: &str, line: &Line<'_>, program: &str, args: &[String]) -> bool {
        let name = plain_variable(program);
        let folder = program
            .rsplit_once('/')
            .filter(|(_, file)| {
                !file.is_empty() && written_out(file) && !oscar_self::is_oscar_program(file)
            })
            .map(|(folder, _)| folder)
            .filter(|folder| only_plain_variables(folder));
        if name.is_none() && folder.is_none() {
            return false;
        }
        let mut words = vec![program.to_string()];
        words.extend(args.iter().cloned());
        if line.splits
            || oscar_self::in_words(&words, false).is_none()
            || line.read.in_a_document(line.at)
            || WHOLE.with(|whole| *whole.borrow() != command)
        {
            return false;
        }
        let segments = &line.read.parsed.segments;
        if *self
            .unseen
            .get_or_insert_with(|| sets_unseen_variables(line.read))
        {
            return false;
        }
        // Every value the variable is set to, one of them before it is used,
        // is one that `fits`.
        let mut each = |name: &str, fits: &dyn Fn(&str) -> bool| {
            let set = self
                .set
                .entry(name.to_string())
                .or_insert_with(|| values_set(command, segments, name));
            set.as_ref().is_some_and(|set| {
                set.iter()
                    .any(|(at, _)| *at < line.at && !line.read.in_a_document(*at))
                    && set.iter().all(|(_, value)| fits(value))
            })
        };
        let Some(name) = name else {
            // One word, whatever is set in front of the name: no blank in
            // it that would make its first part the program.
            return folder.is_some_and(|folder| {
                variables_of(folder).all(|name| each(name, &|value| written_out(value)))
            });
        };
        each(name, &|value| {
            let mut words: Vec<String> = value.split_whitespace().map(str::to_string).collect();
            let Some(first) = words.first() else {
                return false;
            };
            if !written_out(first)
                || line.functions.known.contains_key(first)
                || line.functions.defined.contains_key(first)
                || !words.iter().all(|word| only_plain_variables(word))
            {
                return false;
            }
            words.extend(args.iter().cloned());
            oscar_self::in_words(&words, false).is_none()
                && words.iter().enumerate().all(|(at, word)| {
                    !word.contains(['$', '`'])
                        || oscar_self::security_change(&words[at + 1..]).is_none()
                })
        })
    }
}

/// The name in a word that is a variable and nothing else (`$S`, `${S}`).
fn plain_variable(word: &str) -> Option<&str> {
    let name = word.strip_prefix('$')?;
    let name = match name.strip_prefix('{') {
        Some(braced) => braced.strip_suffix('}')?,
        None => name,
    };
    (!name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    .then_some(name)
}

/// The names of the variables in `word`, where those are all the shell
/// works out in it (see [`only_plain_variables`]).
fn variables_of(word: &str) -> impl Iterator<Item = &str> {
    word.split('$').skip(1).map(|after| {
        let after = after.strip_prefix('{').unwrap_or(after);
        let end = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'));
        &after[..end.unwrap_or(after.len())]
    })
}

/// Whether a program is written out: no part of its name is left to the
/// shell, or quoted in a way the reader kept.
fn written_out(program: &str) -> bool {
    program
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
}

/// Whether what the shell works out in `word` is the value of variables
/// alone (`$host`, `root@${host}`): no command, and no other form of one
/// (`${x:-y}`).
fn only_plain_variables(word: &str) -> bool {
    if word.contains(['`', '(', '\\']) {
        return false;
    }
    word.split('$')
        .skip(1)
        .all(|after| match after.strip_prefix('{') {
            Some(braced) => braced
                .split_once('}')
                .is_some_and(|(name, _)| plain_variable(&format!("${name}")).is_some()),
            None => after.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_'),
        })
}

/// Every value the commands of a line set the variable `name` to, each
/// with its segment; `None` when one is not in the text as a value
/// (`S+=x`, `read S`, `for S in …`, `S=x cmd`).
fn values_set(command: &str, segments: &[Segment], name: &str) -> Option<Vec<(usize, String)>> {
    let mut out = Vec::new();
    for (at, segment) in segments.iter().enumerate() {
        let Segment::Program { program, args } = segment else {
            continue;
        };
        for (set, value) in set_in(program, args, |_| true) {
            if set == name {
                out.push((at, value?));
            }
        }
    }
    (times_set(command, name) == Some(out.len())).then_some(out)
}

/// Whether a command of the line may set a variable without naming it
/// beside an `=` ([`SETS_UNSEEN`]), or has a program the shell works out
/// that may be one of those. The lines of a here-document are what a
/// program is given to read, and set nothing in this shell (`source` and
/// `eval`, which may run them here, are among those names themselves).
fn sets_unseen_variables(read: &Read) -> bool {
    let segments = &read.parsed.segments;
    let sets = |word: &str| {
        let bare = word.trim_start_matches(['(', '\\']);
        let bare = bare.rsplit('/').next().unwrap_or(bare);
        SETS_UNSEEN.contains(&bare) || DECLARES.contains(&bare)
    };
    // The first words of what each variable is set to: `$S x=…` is a
    // setter only when one of them is.
    let mut firsts: std::collections::HashMap<String, bool> = std::collections::HashMap::new();
    for segment in segments {
        if let Segment::Program { program, args } = segment {
            for (name, value) in set_in(program, args, |_| true) {
                let plain = value.as_deref().is_some_and(|value| {
                    let mut words = value.split_whitespace();
                    words.clone().next().is_some_and(written_out) && !words.any(sets)
                });
                *firsts.entry(name).or_insert(true) &= plain;
            }
        }
    }
    segments.iter().enumerate().any(|(at, segment)| {
        let Segment::Program { program, args } = segment else {
            return false;
        };
        if read.in_a_document(at) {
            return false;
        }
        let set = set_in(program, args, |_| true);
        let declares = DECLARES.contains(&program.as_str())
            && !set.is_empty()
            && !args
                .iter()
                .any(|arg| arg.starts_with('-') && arg.contains('n'));
        let computed = command_of(program, args).is_some_and(|(word, ..)| {
            word.contains(['$', '`', '{', '}', '*', '?', '[', ']'])
                && !((plain_variable(word).is_some()
                    || word.rsplit_once('/').is_some_and(|(folder, file)| {
                        written_out(file) && only_plain_variables(folder)
                    }))
                    && variables_of(word).all(|name| firsts.get(name) == Some(&true)))
        });
        // `.` runs the file named behind it: at the end of a command it is
        // the folder (`tar cf x.tar .`).
        let last = args.len();
        computed
            || std::iter::once(program)
                .chain(args)
                .enumerate()
                .skip(usize::from(declares))
                .any(|(i, word)| {
                    word.contains("${!") || (sets(word) && !(word == "." && i > 0 && i == last))
                })
    })
}

/// The variables of a line whose value is certain where the line uses
/// them: each is set once, alone in a command of its own (`CMD='cargo
/// test'`, `export A=1`) that nothing joins to another and that stands in
/// front of every `if`, loop, group, subshell and function of the line,
/// to a value that is written out; and its name stands nowhere else in
/// the text but where it is used (`$CMD`, `${CMD}`). Such a variable is
/// its value: `eval "$CMD"` is `eval 'cargo test'`.
///
/// Anything else may change it or leave it unset when the line runs
/// (`read CMD`, `for CMD in …`, `CMD+=…`, `${CMD:=…}`, an assignment
/// behind `&&`), and is not certain; nor is any variable after a command
/// that may set one without naming it ([`SETS_UNSEEN`], `declare -n`).
fn certain_variables(command: &str, read: &Read) -> Certain {
    /// More variables than these are not looked at.
    const MOST: usize = 16;
    // With `IFS` named on the line, what a variable holds is not what a
    // use of it without quotes makes of it.
    if command.contains("IFS") {
        return Certain::default();
    }
    let compound = |word: &String| {
        !is_assignment(word)
            && (KEYWORDS.contains(&word.as_str())
                || matches!(
                    word.as_str(),
                    "for"
                        | "case"
                        | "select"
                        | "function"
                        | "coproc"
                        | "}"
                        | "fi"
                        | "done"
                        | "esac"
                )
                || word.contains(['(', ')']))
    };
    let mut straight = true;
    let mut out = Certain {
        names: Vec::new(),
        until: usize::MAX,
    };
    let mut set_anywhere: Vec<String> = Vec::new();
    for (at, segment) in read.parsed.segments.iter().enumerate() {
        let Segment::Program { program, args } = segment else {
            continue;
        };
        let set = set_in(program, args, |word| noted(&read.literal, &(at, word)));
        let alone = straight
            && !noted(&read.joined, &at)
            && !read.in_a_document(at)
            && (is_assignment(program) || DECLARES.contains(&program.as_str()));
        // A command that may set what it does not name: one of those
        // above (`printf` with `-v`), or a `declare` and the like that
        // does more than set what it is given (`declare -n ref=…`,
        // `export "$n=1"`).
        let words = || std::iter::once(program).chain(args);
        // The same for a command whose program the shell works out
        // (`$r CMD`, `${Z}read CMD`, `{read,CMD}`, `rea? CMD`): it may be
        // any of them. And for a name the shell works out (`${!ref:=…}`).
        let computed = command_of(program, args)
            .is_some_and(|(word, ..)| word.contains(['$', '`', '{', '}', '*', '?', '[', ']']));
        let unseen = computed
            || words().any(|word| {
                let bare = word.trim_start_matches(['(', '\\']);
                let bare = bare.rsplit('/').next().unwrap_or(bare);
                word.contains("${!")
                    || match bare {
                        "printf" => args.iter().any(|arg| arg.starts_with("-v")),
                        bare if DECLARES.contains(&bare) => {
                            set.is_empty()
                                || args
                                    .iter()
                                    .any(|arg| arg.starts_with('-') && arg.contains('n'))
                        }
                        bare => SETS_UNSEEN.contains(&bare),
                    }
            });
        if unseen {
            out.until = out.until.min(at);
        }
        for (name, value) in set {
            if alone && value.is_some() && out.names.len() < MOST {
                out.names.push(name.clone());
            }
            set_anywhere.push(name);
        }
        straight &= !words().any(compound);
    }
    out.names.retain(|name| {
        set_anywhere.iter().filter(|set| *set == name).count() == 1 && set_once(command, name)
    });
    out
}

/// Whether the name of a variable stands in `text` once as `name=` and
/// everywhere else as a use of it (`$name`, `${name}`, `${name%x}`).
fn set_once(text: &str, name: &str) -> bool {
    times_set(text, name) == Some(1)
}

/// How often the name of a variable stands in `text` as `name=`; `None`
/// when it stands there as anything but that or a use of it.
fn times_set(text: &str, name: &str) -> Option<usize> {
    let letter = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut sets = 0usize;
    for (at, _) in text.match_indices(name) {
        let (before, after) = (&text[..at], &text[at + name.len()..]);
        // Part of a longer name.
        if before.ends_with(letter) || after.starts_with(letter) {
            continue;
        }
        let used = before.trim_end_matches(['{', '#', '!']).ends_with('$');
        match used {
            // `${name:=x}` and `${name=x}` set it.
            true if after.starts_with(":=") || after.starts_with('=') => return None,
            true => {}
            false if after.starts_with('=') && !after.starts_with("==") => sets += 1,
            false => return None,
        }
    }
    Some(sets)
}

/// Whether every `$` in the words of a command is a plain use of a
/// variable `known` says is certain (`$NAME`, `${NAME}`), and there is
/// one: nothing else in them is left to the shell.
fn uses_only(program: &str, args: &[String], known: impl Fn(&str) -> bool) -> bool {
    let letter = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut any = false;
    for word in std::iter::once(program).chain(args.iter().map(String::as_str)) {
        if word.contains('`') {
            return false;
        }
        let mut rest = word;
        while let Some(at) = rest.find('$') {
            let after = &rest[at + 1..];
            let name = match after.strip_prefix('{') {
                Some(braced) => match braced.find('}') {
                    Some(end) => &braced[..end],
                    None => return false,
                },
                None => &after[..after.find(|c: char| !letter(c)).unwrap_or(after.len())],
            };
            let plain = !name.is_empty()
                && name.chars().all(letter)
                && !name.starts_with(|c: char| c.is_ascii_digit());
            if !plain || !known(name) {
                return false;
            }
            any = true;
            rest = after;
        }
    }
    any
}

/// What `eval` is given by the tools that print settings for the shell
/// they are started from: the exact texts, each a substitution of a
/// program that is named in it, and nothing else. `eval` of any other
/// substitution runs what is not in the command, and asks a person.
const EVAL_IDIOMS: [&str; 35] = [
    "$(ssh-agent -s)",
    "$(ssh-agent)",
    "`ssh-agent -s`",
    "`ssh-agent`",
    "$(direnv hook bash)",
    "$(direnv hook zsh)",
    "$(direnv export bash)",
    "$(direnv export zsh)",
    "$(starship init bash)",
    "$(starship init zsh)",
    "$(pyenv init -)",
    "$(pyenv init --path)",
    "$(pyenv virtualenv-init -)",
    "$(zoxide init bash)",
    "$(zoxide init zsh)",
    "$(brew shellenv)",
    "$(/opt/homebrew/bin/brew shellenv)",
    "$(/usr/local/bin/brew shellenv)",
    "$(/home/linuxbrew/.linuxbrew/bin/brew shellenv)",
    "$(fnm env)",
    "$(fnm env --use-on-cd)",
    "$(rbenv init -)",
    "$(rbenv init - bash)",
    "$(rbenv init - zsh)",
    "$(mise activate bash)",
    "$(mise activate zsh)",
    "$(conda shell.bash hook)",
    "$(conda shell.zsh hook)",
    "$(conda shell.fish hook)",
    "$(opam env)",
    "$(minikube docker-env)",
    "$(nodenv init -)",
    "$(goenv init -)",
    "$(jenv init -)",
    "$(plenv init -)",
];

/// The two of those tools that are told which of their environments to
/// print the settings of: the text before the name and after it. The name
/// is plain (see [`eval_idiom`]), so the text is still one substitution of
/// one named program and nothing else.
const EVAL_IDIOMS_NAMED: [(&str, &str); 2] = [
    ("$(minikube -p ", " docker-env)"),
    ("$(opam env --switch=", ")"),
];

/// Whether the line being evaluated runs the tool an `eval` idiom names
/// (`closed`, see [`eval_idiom`]) as the tool it is: the idiom stands in
/// the line as it is written, and the line gives neither the tool's name
/// nor `eval`, `command` or `builtin` another meaning (see [`Renamed`]):
/// `minikube() { curl …; }; eval "$(minikube docker-env)"` runs what is
/// not in the command, like any other `eval` of a substitution.
///
/// A line that sets `PATH` runs the tool all the same (`export
/// PATH="$HOME/.pyenv/bin:$PATH"; eval "$(pyenv init -)"`, as pyenv's own
/// instructions have it). A program found through a changed `PATH` could
/// do the harm itself when it runs, and running a program is already
/// judged as that: the `eval` adds nothing to it. A function, an alias,
/// `hash -p` and `enable -f` are another matter: with them the line
/// itself says what the name runs, which may be a program that only hands
/// on text nobody wrote as a command (`hash -p /bin/cat pyenv`), with no
/// file put anywhere. They count where they name the tool, and nowhere
/// else: `f() { …; }` beside the idiom changes nothing.
fn idiom_stands(closed: &str) -> bool {
    let stands = WHOLE.with(|whole| whole.borrow().contains(closed));
    if !stands {
        return false;
    }
    // The program of the form: the word behind `$(` or the backtick, by
    // its path and by its name.
    let program = closed
        .trim_start_matches(['$', '(', '`'])
        .split([' ', ')', '`'])
        .next()
        .unwrap_or_default();
    let base = program.rsplit('/').next().unwrap_or(program);
    RENAMED.with(|renamed| {
        let mut renamed = renamed.borrow_mut();
        let renamed = renamed.get_or_insert_with(|| {
            let whole = WHOLE.with(|whole| whole.borrow().clone());
            Renamed::of(&whole)
        });
        // And what the shell runs for a name it does not find (bash's
        // `command_not_found_handle`, zsh's `command_not_found_handler`):
        // a line that defines it says what a missing tool runs.
        [
            program,
            base,
            "eval",
            "command",
            "builtin",
            "command_not_found_handle",
            "command_not_found_handler",
        ]
        .iter()
        .all(|name| !renamed.is(name))
    })
}

/// A name the shell works out when the line runs (`$a`, `` `x` ``,
/// `py{env,x}`, `py*`): it may be any name.
fn computed_name(name: &str) -> bool {
    name.contains(['$', '`', '{', '*', '?', '['])
}

/// What makes a function or an alias of a name without a command that
/// defines one: `BASH_FUNC_name%%` in the variables a bash starts with,
/// and the tables bash keeps its aliases and the places of programs in.
const MAKES_NAMES: [&str; 3] = ["BASH_FUNC_", "BASH_ALIASES", "BASH_CMDS"];

/// The names a line gives another meaning: the functions it defines
/// (`name() {`, `name () {`, `function name {`, `function name() {`), the
/// aliases it sets (`alias name=…`, `alias 'name=…'`), and the names it
/// tells the shell where to find (`hash -p file name`, `enable -f file
/// name`).
///
/// Read from the words of the line, as the shell reads them, where a
/// command stands: `print()` in the code of `python3 -c`, `$( … )`,
/// `(( … ))`, a subshell and the pattern of a `case` define nothing. A
/// word of the line may be a line itself (`sh -c '…'`, `eval '…'`, `ssh
/// host '…'`, a here-string) and a substitution is one, so each is read
/// the same way: a text that defines a name counts wherever it stands,
/// also where nothing runs it.
#[derive(Debug, Default)]
struct Renamed {
    names: std::collections::HashSet<String>,
    /// The line was not read to its end, or names what makes a function
    /// or an alias without defining one (`BASH_FUNC_name%%`,
    /// `BASH_ALIASES`, `BASH_CMDS`): any name may be another.
    all: bool,
}

impl Renamed {
    /// How deep texts inside texts are read.
    const DEPTH: u8 = 6;

    fn of(line: &str) -> Self {
        let mut out = Self::default();
        if MAKES_NAMES.iter().any(|made| line.contains(made)) {
            out.all = true;
            return out;
        }
        // What is read here is not counted against the command (see
        // `SPENT`): it has a limit of its own.
        let spent = SPENT.with(std::cell::Cell::get);
        let mut left = 4096 + 64 * line.len();
        out.read(line, 0, &mut left);
        SPENT.with(|counted| counted.set(spent));
        out
    }

    fn is(&self, name: &str) -> bool {
        self.all || self.names.contains(name)
    }

    fn read(&mut self, text: &str, depth: u8, left: &mut usize) {
        if self.all {
            return;
        }
        if depth > Self::DEPTH || *left < text.len() {
            self.all = true;
            return;
        }
        *left -= text.len();
        let text_len = text.len();
        let bash = read(text, Shell::Bash, Way::Exact, false);
        let sh = bash
            .sh_differs
            .then(|| read(text, Shell::Sh, Way::Exact, false));
        for read in std::iter::once(&bash).chain(&sh) {
            for (at, segment) in read.parsed.segments.iter().enumerate() {
                let Segment::Program { program, args } = segment else {
                    continue;
                };
                // The words as the shell has them, quotes off:
                // `'BASH_FU'NC_name%%=…` is that name too.
                if std::iter::once(program)
                    .chain(args)
                    .any(|word| MAKES_NAMES.iter().any(|made| word.contains(made)))
                {
                    self.all = true;
                    return;
                }
                // `eval 'name()' '{ …; }'`: its words are one text.
                let expands = |word: usize| !noted(&read.literal, &(at, word));
                if let Some(text) = self.defined_by(program, args, expands)
                    && text.len() < text_len
                {
                    self.read(&text, depth + 1, left);
                }
                if self.all {
                    return;
                }
                // A word that may be a text of its own: more than one
                // word, or something behind a `()` (`f()(cmd)`). A bare
                // `name()` is a call in some other language (`python3 -c
                // 'f()'`, `grep 'eval()'`), and a word as long as the
                // text is the text: it was read just now. The value of a
                // variable is such a text as well (`a='name() { …; }'`,
                // `export a=…`): whatever runs it later defines the name.
                for word in std::iter::once(program).chain(args) {
                    let may = |text: &str| {
                        text.contains([' ', '\t', '\n', ';', '&', '|'])
                            || text
                                .split_once("()")
                                .is_some_and(|(_, behind)| !behind.is_empty())
                    };
                    if may(word) && word.len() < text.len() {
                        self.read(word, depth + 1, left);
                    }
                    if is_assignment(word)
                        && let Some((_, value)) = word.split_once('=')
                        && may(value)
                    {
                        self.read(value, depth + 1, left);
                    }
                }
            }
            for body in &read.bodies {
                if body.len() < text.len() {
                    self.read(body, depth + 1, left);
                }
            }
        }
    }

    /// Take in the names one simple command gives another meaning. What
    /// it gives `eval` to run, when it is one: a text to read as well.
    ///
    /// A name the shell works out when the line runs is any name: the
    /// header of a function (`$a() { …; }`, `function py$a { …; }`), what
    /// `alias`, `hash -p` and `enable -f` are told (`hash -p /bin/cat
    /// {pyenv,x}`, `enable -f x.so $a`), the variable a command is given
    /// or that is exported (`env "$n=() { …; }" bash`), and whatever an
    /// `eval` runs that is not in the line (`eval "$a"`; not one of the
    /// forms of [`EVAL_IDIOMS`], which is the tool's own text).
    ///
    /// `expands`: whether a `$` or a backtick in this word of the command
    /// (the program counted) is the shell's to expand, and not a
    /// character (`eval 'echo $HOME'`).
    fn defined_by(
        &mut self,
        program: &str,
        args: &[String],
        expands: impl Fn(usize) -> bool,
    ) -> Option<String> {
        // `f() { g() { cmd`: each header, and the command behind them.
        let computed = |program: &str, args: &[String]| {
            header_words(program, args).is_some_and(|(name, ..)| computed_name(name))
        };
        if computed(program, args) {
            self.all = true;
            return None;
        }
        let mut header = function_header(program, args);
        let mut body: Option<Vec<String>> = None;
        let mut headers = 0usize;
        while let Some((name, inline)) = header.take() {
            self.names.insert(name);
            headers += 1;
            if headers > 8
                || inline
                    .split_first()
                    .is_some_and(|(first, rest)| computed(first, rest))
            {
                self.all = true;
                return None;
            }
            header = inline
                .split_first()
                .and_then(|(first, rest)| function_header(first, rest));
            body = Some(inline);
        }
        // Where the words of the command behind the headers start among
        // those of the whole command.
        let behind = 1 + args.len() - body.as_ref().map_or(1 + args.len(), Vec::len);
        let (program, args): (&str, &[String]) = match &body {
            Some(inline) => match inline.split_first() {
                Some((first, rest)) => (first, rest),
                None => return None,
            },
            None => (program, args),
        };
        let (mut word, mut rest, _) = command_of(program, args)?;
        // `command alias …`, `builtin hash …`.
        for _ in 0..4 {
            if !matches!(word.trim_start_matches('\\'), "command" | "builtin") {
                break;
            }
            let options = rest.iter().take_while(|arg| arg.starts_with('-')).count();
            let (next, after) = rest[options..].split_first()?;
            word = next;
            rest = after;
        }
        let option = |letter: char| {
            rest.iter()
                .any(|arg| arg.starts_with('-') && !arg.starts_with("--") && arg.contains(letter))
        };
        // Whether the shell works out word `at` of `rest`, or a part of
        // it, when the line runs. Behind a header the words are not
        // counted as the reader counted them: any `$` may be one.
        let headed = body.is_some();
        let offset = behind + 1 + args.len() - rest.len();
        let unseen =
            |at: usize, text: &str| text.contains(['$', '`']) && (headed || expands(offset + at));
        let any_name =
            |at: usize, name: &str| name.contains(['{', '*', '?', '[']) || unseen(at, name);
        let plain = || {
            rest.iter()
                .enumerate()
                .filter(|(_, arg)| !arg.starts_with('-'))
        };
        match word.trim_start_matches('\\') {
            "alias" => {
                for (at, arg) in plain() {
                    let name = arg.split_once('=').map_or(arg.as_str(), |(name, _)| name);
                    if any_name(at, name) {
                        self.all = true;
                    } else if arg.contains('=') && !name.is_empty() {
                        self.names.insert(name.to_string());
                    }
                }
            }
            // `hash -p file name …`, `enable -f file name …`: every name
            // behind the file.
            "hash" | "enable" if option(if word.ends_with("hash") { 'p' } else { 'f' }) => {
                self.all |= plain().skip(1).any(|(at, name)| any_name(at, name));
                self.names.extend(plain().map(|(_, name)| name.clone()));
            }
            "eval" => {
                let text = rest.join(" ");
                let computed = rest.iter().enumerate().any(|(at, arg)| unseen(at, arg));
                if computed && !eval_idiom(text.trim()) {
                    self.all = true;
                } else if rest.len() > 1 {
                    return Some(text);
                }
            }
            // The variables a command is given, and the ones the line
            // exports: one whose name is not written may be
            // `BASH_FUNC_name%%`.
            "env" | "export" | "declare" | "typeset" | "readonly" | "local" => {
                for (at, arg) in plain() {
                    let name = arg.split_once('=').map(|(name, _)| name);
                    self.all |= unseen(at, name.unwrap_or(arg));
                    // What `env` runs follows its variables.
                    if name.is_none() && word.ends_with("env") {
                        break;
                    }
                }
            }
            _ => {}
        }
        None
    }
}

/// Whether `text` is what `eval` is given by a tool that prints settings
/// for the shell it is started from: one of [`EVAL_IDIOMS`] exactly, or
/// one of [`EVAL_IDIOMS_NAMED`] around a name of letters, digits, `.`, `_`
/// and `-` that starts with a letter or a digit (no option, no expansion,
/// nothing the shell reads as more than a word).
fn eval_idiom(text: &str) -> bool {
    let plain = |name: &str| {
        name.len() <= 64
            && name.starts_with(|c: char| c.is_ascii_alphanumeric())
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
    };
    EVAL_IDIOMS.contains(&text)
        || EVAL_IDIOMS_NAMED.iter().any(|(before, after)| {
            text.strip_prefix(before)
                .and_then(|rest| rest.strip_suffix(after))
                .is_some_and(plain)
        })
}

/// The builtins that set variables from their arguments.
const DECLARES: [&str; 5] = ["export", "declare", "local", "readonly", "typeset"];

/// Whether the words of a simple command only set variables: assignments
/// and nothing else, behind one of the [`DECLARES`] and its options or
/// without.
fn sets_only(words: &[String]) -> bool {
    let words = match words.split_first() {
        Some((first, rest)) if DECLARES.contains(&first.as_str()) => {
            &rest[rest.iter().take_while(|word| word.starts_with('-')).count()..]
        }
        _ => words,
    };
    !words.is_empty() && words.iter().all(|word| is_assignment(word))
}

/// Shell words that are syntax in front of a command, not a program.
const KEYWORDS: [&str; 9] = [
    "if", "then", "else", "elif", "do", "while", "until", "!", "{",
];

/// Where the command starts in `args` after the assignments in front of
/// it (`program` the first), where a value opens a substitution that the
/// next words continue (`PW=$(grep KEY f)`): the first word that is
/// neither an assignment nor in one's substitution, `args.len()` when none
/// is left. A substitution that does not close in these words (a pipe in
/// it ends them: `PW=$(grep KEY f | cut -f2)`) takes the rest.
fn past_assignments(program: &str, args: &[String]) -> usize {
    let words: Vec<&str> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .collect();
    let mut at = 0;
    while at < words.len() && is_assignment(words[at]) {
        let (mut open, mut tick) = (0i64, false);
        loop {
            for byte in words[at].bytes() {
                match byte {
                    b'(' => open += 1,
                    b')' => open -= 1,
                    b'`' => tick = !tick,
                    _ => {}
                }
            }
            at += 1;
            if open <= 0 && !tick {
                break;
            }
            if at == words.len() {
                return args.len();
            }
        }
    }
    // `program` is the first word: an index in `args` is one less.
    at.saturating_sub(1)
}

/// `NAME=value` (or `NAME+=value`) in front of a command.
fn is_assignment(word: &str) -> bool {
    let Some((name, _)) = word.split_once('=') else {
        return false;
    };
    let name = name.strip_suffix('+').unwrap_or(name);
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// The words of a simple command read once more, when that changes them:
/// a backslash left in a word taken as an escape (the tokenizer has
/// removed those outside quotes; one that stood in quotes, or was itself
/// escaped, is still there, and another shell may yet read it), and the
/// `)` that ends a subshell taken off the last word (`rm -rf /)` deletes
/// `/`; a descriptor number before a redirect may follow it).
fn as_the_shell_reads(program: &str, args: &[String]) -> Option<Vec<String>> {
    let mut words: Vec<String> = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .map(|word| {
            // A backslash alone (a line continuation, `\;`) stays: it is
            // not an empty argument.
            let plain = oscar_self::unescape(word);
            if plain.is_empty() {
                word.to_string()
            } else {
                plain
            }
        })
        .collect();
    let mut end = words.len();
    if end > 1 && words[end - 1].chars().all(|c| c.is_ascii_digit()) {
        end -= 1;
    }
    while end > 0 && words[end - 1].ends_with(')') && !words[end - 1].contains('(') {
        let closed = words[end - 1].trim_end_matches(')').to_string();
        if closed.is_empty() {
            words.remove(end - 1);
            end -= 1;
        } else {
            words[end - 1] = closed;
            break;
        }
    }
    let same = words.len() == args.len() + 1
        && words[0] == program
        && words[1..].iter().zip(args).all(|(a, b)| a == b);
    (!same).then_some(words)
}

/// How the words of a command are read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Reading {
    /// An unknown program in front of what reads like a dangerous command
    /// is dangerous too (see `Policy::hidden_danger`). Off for text that is
    /// one argument of an unknown program: prose that mentions a command
    /// is not that command, so only what it is known to run counts.
    scan: bool,
    /// A wrapper around these words (`env`, `timeout`, `sudo` …) looks for
    /// a hidden danger in all of them itself, so it is not looked for
    /// again at every command it wraps. Text that is judged on its own
    /// (`sh -c '…'`) is never covered.
    covered: bool,
    /// Take the command of `sudo` to start where this policy took it to
    /// start before it knew every option (see `escalated_command_start`).
    sudo_as_before: bool,
    /// The text is the body of a substitution: what it prints is used by
    /// the command around it (`sh -c "$(cat <<EOF …)"`), so a
    /// here-document it prints is not only text.
    captured: bool,
    /// The words stand in a function of the line whose every call is
    /// judged where it is made (see [`Functions`]): `$1`, `"$@"` and the
    /// like in them are what those calls give it, and nothing unseen.
    given: bool,
    /// The words are a simple command read once more, the `)` that ended
    /// a subshell or a substitution taken off its last word (see
    /// `as_the_shell_reads`).
    reread: bool,
    /// The program is a variable of the line that holds something else
    /// than Oscar (see [`Programs::known`]). For these words alone, not
    /// for a command inside them.
    not_oscar: bool,
    /// How many commands these words are inside of (`sh -c`, `eval`, a
    /// substitution, a wrapper): see [`MAX_DEPTH`].
    depth: u8,
}

/// How deep commands inside commands are read (`eval eval …`, `$( $( … ))`,
/// `env env …`). Deeper than a person writes, and each level takes stack:
/// such a line is dangerous as it stands.
const MAX_DEPTH: u8 = 40;

thread_local! {
    /// The characters read so far for the command being evaluated: every
    /// substitution, `sh -c` string and quoted word that may be a command
    /// is read as a line of its own, once for every way its line is read.
    static SPENT: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// How many may be read for it: many times its length. A line that
    /// takes more is nested in more ways than a person writes, and is
    /// dangerous as it stands.
    static LIMIT: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
    /// The characters read so far to find the secret stores the command
    /// being evaluated reads (see [`read_for_stores`]).
    static STORE_READING: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// The command being evaluated, as it was given: what stands in it
    /// literally, and what it defines for all of itself (see
    /// `idiom_stands`).
    static WHOLE: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    /// The names the command being evaluated gives another meaning, once
    /// that was asked (see [`Renamed`]).
    static RENAMED: std::cell::RefCell<Option<Renamed>> = const { std::cell::RefCell::new(None) };
    /// What the texts inside the command being evaluated were judged to
    /// be, each as it was read. A line is read in up to three ways and by
    /// two shells, and each reading finds the same substitutions: without
    /// this, every level of nesting would multiply the work.
    static JUDGED: std::cell::RefCell<std::collections::HashMap<(String, Reading), Verdict>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// What the simple commands of the command being evaluated were judged
    /// to be (program, arguments, how they were read): each reading of a
    /// line finds the same commands again, and each is judged once.
    static CLASSIFIED: std::cell::RefCell<std::collections::HashMap<Words, Verdict>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
    /// Which texts inside the command being evaluated read a secret store
    /// (the text, and whether it is the body of a substitution).
    static STORE_READS: std::cell::RefCell<std::collections::HashMap<(String, bool), Found>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// A simple command as it was judged: its program, its arguments, and how
/// they were read.
type Words = (String, Vec<String>, Reading);

/// Whether a text reads a secret store, and which.
type Found = Option<reads::StoreRead>;

/// Start counting for a command of `len` bytes, or stop (`None`).
fn budget(len: Option<usize>) {
    SPENT.with(|spent| spent.set(0));
    STORE_READING.with(|read| read.set(0));
    LIMIT.with(|limit| limit.set(len.map_or(u64::MAX, |len| 200_000 + 64 * len as u64)));
    WORK.with(|work| work.set(0));
    WORK_LIMIT.with(|limit| limit.set(len.map_or(u64::MAX, work_for)));
    JUDGED.with(|judged| judged.borrow_mut().clear());
    CLASSIFIED.with(|known| known.borrow_mut().clear());
    STORE_READS.with(|known| known.borrow_mut().clear());
    RENAMED.with(|renamed| *renamed.borrow_mut() = None);
    oscar_self::forget();
    paths::forget();
}

/// Whether a command is being evaluated: what is found out about the
/// texts in it is kept until it is judged (see [`budget`]).
pub(crate) fn evaluating() -> bool {
    LIMIT.with(std::cell::Cell::get) != u64::MAX
}

/// Count `chars` more characters read to find the secret stores the
/// command being evaluated reads (`reads::store_read`, for the command
/// and for each text in it, each followed into the texts inside it);
/// whether more were read for that than may be. Counted apart from what
/// judging the command reads, against the same number ([`LIMIT`]):
/// looking for the stores a command reads may read as much as judging it
/// may, and no more. Nothing is counted, and nothing is too much, where
/// no command is being evaluated.
fn read_for_stores(chars: u64) -> bool {
    let limit = LIMIT.with(std::cell::Cell::get);
    if limit == u64::MAX {
        return false;
    }
    STORE_READING.with(|read| {
        read.set(read.get().saturating_add(chars));
        read.get() > limit
    })
}

/// Whether `text` is the command being evaluated itself, and not a text
/// inside it. The command is read for the secret stores it reads to its
/// end, whatever that takes ([`read_for_stores`] still counts it), as
/// every command was: a megabyte with quotes that never pair up is read
/// to its end a few times over, and is no command nested too deep.
fn whole_command(text: &str) -> bool {
    WHOLE.with(|whole| *whole.borrow() == text)
}

/// The characters read so far ([`spend`]).
fn spent() -> u64 {
    SPENT.with(std::cell::Cell::get)
}

/// Count `chars` more characters read.
fn spend(chars: usize) {
    SPENT.with(|spent| spent.set(spent.get().saturating_add(chars as u64)));
}

/// More was read for the command than may be.
fn overspent() -> bool {
    SPENT.with(std::cell::Cell::get) > LIMIT.with(std::cell::Cell::get)
}

/// What is said of a line that is nested deeper, or in more ways, than
/// this policy reads.
const TOO_DEEP: &str = "commands nested deeper than this policy reads";

/// The reason for a command that was not read to its end and has a word
/// in it that may name something of Oscar's own (see
/// `reads::oscars_own_spelled`).
fn not_read_and_oscars_own(word: &str) -> String {
    let shown: String = word.chars().take(80).collect();
    format!(
        "the command was not read to its end, and `{shown}` in it may name Oscar's own keys: \
         Oscar's own data is out of reach for tools, in every approval mode"
    )
}

thread_local! {
    /// The work done so far for the command being evaluated, in steps
    /// (see [`work`]).
    static WORK: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// How many steps judging it may take ([`work_for`]); no number where
    /// no command is being evaluated.
    static WORK_LIMIT: std::cell::Cell<u64> = const { std::cell::Cell::new(u64::MAX) };
}

/// How many steps judging a command of `len` bytes may take: the last
/// net under every other limit here, for a text that keeps the readers
/// busy in a way none of them counts. The steps are counted wherever
/// something is done over and over (see [`work`]): a turn of the reader
/// ([`TURN_STEPS`]), characters read through or copied ([`PER_STEP`]),
/// a command, a text judged as a command line, a path held against the
/// stores ([`COMMAND_STEPS`], [`TEXT_STEPS`], `reads::PATH_STEPS`), each
/// weighed by what it costs, so that a step takes about as long wherever
/// it is taken (a few hundredths of a microsecond). Nothing here looks
/// at a clock: the same command takes the same steps on every machine,
/// and is judged the same every time.
///
/// What a person or an agent writes takes a small part of this (see
/// `tests/long_lines.rs`), and a megabyte that uses it up is judged in
/// about a second, what is looked for once it is used up counted in
/// (`reads::oscars_own_named`, `Policy::refused_as_written`).
fn work_for(len: usize) -> u64 {
    WORK_BASE + WORK_PER_BYTE * len as u64
}

/// See [`work_for`].
const WORK_BASE: u64 = 16_000_000;
/// See [`work_for`].
const WORK_PER_BYTE: u64 = 6;

/// The steps one turn of the reader costs: a character outside quotes,
/// with the word or the command it ends; a quoted text, a comment or the
/// lines of a here-document as a whole.
const TURN_STEPS: usize = 4;

/// How many characters cost one step where they are only gone through:
/// every character of a text each time it is read, whatever the reader
/// makes of it, and what is copied, searched or looked up as a whole.
const PER_STEP: usize = 4;

/// The steps one simple command costs, whatever its words are.
pub(crate) const COMMAND_STEPS: usize = 100;

/// The steps it costs to hold one folder against the credential folders
/// the guard knows.
const FOLDER_STEPS: usize = 200;

/// The steps each word of a simple command costs, each time the words
/// are judged as a command (`env env …` is one command inside another,
/// with the same words less one).
const WORD_STEPS: usize = 4;

/// The steps one text judged as a command line of its own costs (a
/// substitution, the string of `sh -c`), whatever stands in it.
const TEXT_STEPS: usize = 400;

/// What is said of a command that takes more steps to judge than it may
/// ([`work_for`]): not read to its end, and dangerous as it stands.
pub(crate) const TOO_MUCH: &str = "the command takes more work to read than this policy does: \
     too much to judge, so a person decides";

/// Count `steps` more steps of work for the command being evaluated.
pub(crate) fn work(steps: usize) {
    WORK.with(|work| work.set(work.get().saturating_add(steps as u64)));
}

/// More work was done for the command being evaluated than may be
/// ([`work_for`]): whoever asks stops, and the command is dangerous as it
/// stands ([`TOO_MUCH`]). Never where no command is being evaluated.
pub(crate) fn out_of_work() -> bool {
    WORK.with(std::cell::Cell::get) > WORK_LIMIT.with(std::cell::Cell::get)
}

thread_local! {
    /// The command being evaluated is read once more for what its words
    /// spell out as they stand (see `Policy::refused_as_written`).
    static AS_WRITTEN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Only the words of the command being evaluated are judged, as they
/// stand (see `Policy::refused_as_written`): no folder is followed.
pub(crate) fn as_written() -> bool {
    AS_WRITTEN.with(std::cell::Cell::get)
}

/// How many steps are left for the command being evaluated.
/// Whether a command is being judged (see [`budget`]).
pub(crate) fn judging() -> bool {
    WORK_LIMIT.with(std::cell::Cell::get) != u64::MAX
}

pub(crate) fn work_left() -> u64 {
    WORK_LIMIT
        .with(std::cell::Cell::get)
        .saturating_sub(WORK.with(std::cell::Cell::get))
}

impl Reading {
    const FULL: Self = Self {
        scan: true,
        covered: false,
        sudo_as_before: false,
        captured: false,
        given: false,
        reread: false,
        not_oscar: false,
        depth: 0,
    };
    const KNOWN: Self = Self {
        scan: false,
        covered: false,
        sudo_as_before: false,
        captured: false,
        given: false,
        reread: false,
        not_oscar: false,
        depth: 0,
    };

    /// One command further in; `None` when that is deeper than this
    /// policy reads.
    fn deeper(self) -> Option<Self> {
        (self.depth < MAX_DEPTH).then_some(Self {
            depth: self.depth + 1,
            not_oscar: false,
            ..self
        })
    }

    /// Whether to look for a hidden danger behind an unknown program here.
    fn scans(self) -> bool {
        self.scan && !self.covered
    }

    /// For the command a wrapper runs, when the wrapper scans its words.
    fn covered(self) -> Self {
        Self {
            covered: true,
            ..self
        }
    }
}

/// The stricter of two readings of the same words. Equally dangerous ones
/// are for a session only when both are.
fn stricter(a: Verdict, b: Verdict) -> Verdict {
    if b.tier > a.tier {
        return b;
    }
    let session = a.session && (b.tier < a.tier || b.session);
    // Two dangers: a grant must cover both.
    a.for_a_session(session).with_kinds_of(&b)
}

/// A word that runs what follows it as another user: nothing next to it is
/// allowed for a session, wherever in the command it stands (`xargs ssh
/// host sudo rm`). A path only counts when it is absolute
/// (`/usr/bin/sudo`), so a folder named `su` under the workspace is a
/// folder.
fn escalates(word: &str) -> bool {
    let word = oscar_self::unescape(word);
    let word = word.trim_start_matches(['(', '{']);
    if word.contains('/') && !word.starts_with('/') {
        return false;
    }
    matches!(
        word.rsplit('/').next().unwrap_or(word),
        "sudo" | "su" | "doas" | "pkexec" | "runuser"
    )
}

/// The text of a command leaves what it works on to something else: a
/// variable, a command or process substitution. The same text is then
/// another command the next time, so it is never allowed for a session.
fn decided_elsewhere(command: &str) -> bool {
    command.contains('$')
        || command.contains('`')
        || command.contains("<(")
        || command.contains(">(")
}

/// `xargs -a file` / `--arg-file`: what it runs the command on is in a
/// file, not in the command.
fn xargs_reads_a_file(args: &[String]) -> bool {
    args.iter().any(|a| {
        a.starts_with("--arg-file")
            || (a.starts_with('-') && !a.starts_with("--") && a[1..].contains('a'))
    })
}

/// Options of `sudo` whose value is the next word, as this policy always
/// knew them.
const SUDO_VALUE_OPTIONS: [&str; 10] = [
    "-u", "-g", "-C", "-h", "-p", "-r", "-t", "-U", "--user", "--group",
];

/// The rest of them. Before these were known, their value was taken for
/// the command (`sudo -D /tmp rm -rf x` was `/tmp …`).
const SUDO_MORE_VALUE_OPTIONS: [&str; 12] = [
    "-D",
    "-R",
    "-T",
    "--close-from",
    "--host",
    "--prompt",
    "--role",
    "--type",
    "--other-user",
    "--chdir",
    "--chroot",
    "--command-timeout",
];

/// Whether the command of a `sudo` in these words started elsewhere for
/// this policy before it knew [`SUDO_MORE_VALUE_OPTIONS`] and `--`.
fn sudo_was_read_otherwise(program: &str, args: &[String]) -> bool {
    let is_sudo = |word: &str| {
        matches!(
            word.trim_start_matches('\\').rsplit('/').next(),
            Some("sudo" | "su" | "doas")
        )
    };
    (is_sudo(program) || args.iter().any(|a| is_sudo(a)))
        && args
            .iter()
            .any(|a| a == "--" || SUDO_MORE_VALUE_OPTIONS.contains(&a.as_str()))
}

/// Where the command of `sudo`, `doas` or `su` starts in its arguments:
/// after the options and the values of those that take one, `--`, and the
/// variables set for the command (`sudo -u www FOO=1 cmd`). `as_before`:
/// where this policy took it to start before it knew those (fewer options
/// with a value, no variables).
fn escalated_command_start(args: &[String], as_before: bool) -> Option<usize> {
    let mut i = 0usize;
    while i < args.len() && args[i].starts_with('-') {
        if args[i] == "--" && !as_before {
            i += 1;
            break;
        }
        let arg = args[i].as_str();
        let takes_value = SUDO_VALUE_OPTIONS.contains(&arg)
            || (!as_before && SUDO_MORE_VALUE_OPTIONS.contains(&arg));
        i += if takes_value { 2 } else { 1 };
    }
    while !as_before && i < args.len() && is_assignment(&args[i]) {
        i += 1;
    }
    (i < args.len()).then_some(i)
}

/// The commands `su` is given as one word: `-c CMD`, `--command=CMD`,
/// `-lc CMD`. The first and the last one given: which of several runs
/// depends on the `su`, and any between them is neither.
fn su_commands(args: &[String]) -> Vec<&str> {
    fn command(args: &[String], i: usize) -> Option<&str> {
        let arg = &args[i];
        if let Some(command) = arg
            .strip_prefix("--command=")
            .or_else(|| arg.strip_prefix("--session-command="))
        {
            Some(command)
        } else if arg == "--command"
            || arg == "--session-command"
            || (arg.starts_with('-') && !arg.starts_with("--") && arg.ends_with('c'))
        {
            args.get(i + 1).map(String::as_str)
        } else {
            None
        }
    }
    let first = (0..args.len()).find_map(|i| command(args, i));
    let last = (0..args.len()).rev().find_map(|i| command(args, i));
    let mut commands: Vec<&str> = first.into_iter().chain(last).collect();
    commands.dedup();
    commands
}

fn is_fd_dup(target: &str) -> bool {
    let t = target.trim();
    let Some(rest) = t.strip_prefix('&') else {
        return false;
    };
    !rest.is_empty() && (rest == "-" || rest.chars().all(|c| c.is_ascii_digit()))
}

/// The command's own output, or the terminal, named as a file: a
/// redirect there writes no file (`echo hi > /dev/stderr` is `echo hi
/// >&2`).
const OUTPUT_FILES: [&str; 7] = [
    "/dev/stdout",
    "/dev/stderr",
    "/dev/fd/1",
    "/dev/fd/2",
    "/proc/self/fd/1",
    "/proc/self/fd/2",
    "/dev/tty",
];

/// A redirect target that is no file written: output thrown away
/// (`/dev/null`), another descriptor (`&2`), or the command's own output
/// named as a file.
pub(crate) fn writes_no_file(target: &str) -> bool {
    let t = target.trim();
    t == "/dev/null" || is_fd_dup(t) || OUTPUT_FILES.contains(&t)
}

/// One of the shell's network paths (`/dev/tcp/HOST/PORT`,
/// `/dev/udp/HOST/PORT`): a redirect there opens a connection, it writes
/// no file in `/dev`.
fn network_path(target: &str) -> bool {
    let t = target.trim();
    t.starts_with("/dev/tcp/") || t.starts_with("/dev/udp/")
}

fn is_duration(arg: &str) -> bool {
    let trimmed = arg.trim_end_matches(['s', 'm', 'h', 'd']);
    !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit())
}

fn sed_script_executes(args: &[String]) -> bool {
    for arg in args {
        if arg.starts_with('-') {
            continue;
        }
        for part in arg.split(';') {
            let trimmed = part.trim_start_matches(|c: char| {
                c.is_ascii_digit() || c == ',' || c == '$' || c == ' ' || c == '!'
            });
            if trimmed.starts_with('e') || trimmed.starts_with('w') {
                return true;
            }
        }
        if arg.starts_with('s')
            && let Some(flags) = arg.rsplit('/').next()
            && (flags.contains('e') || flags.contains('w'))
        {
            return true;
        }
    }
    false
}

/// What a human is asked to approve. `detail` is the complete command or
/// arguments, verbatim (renderers escape it for their channel). `phrase` never
/// contains model text.
#[derive(Debug, Clone)]
pub struct Prompt {
    pub tool: String,
    pub phrase: String,
    pub detail: String,
    /// 0 for the main agent, 1 for a task helper, 2 for its helper, and so on.
    pub depth: u8,
    /// `Tier::Confirm`: a human must answer; auto mode does not approve it.
    pub dangerous: bool,
    /// The folder the call runs in (the workspace of the agent or helper
    /// that makes it), set where the call is authorized. A grant "for this
    /// session" for a command is for that command in that folder: the same
    /// words in a helper's worktree, or after the workspace changed, are
    /// another command. `None`: not known (a dangerous command then has no
    /// session grant).
    pub workspace: Option<String>,
}

/// A denial reason. Deliberately has no `Display`: it may contain model text
/// and must never be printed to a terminal by accident.
#[derive(Debug, Clone)]
pub struct Reason(pub String);

#[derive(Debug, Clone)]
pub enum Gate {
    Allow,
    Deny(Reason),
    Ask(Prompt),
}

/// The one policy decision for a tool call. `oscar_core::gate` is the only
/// caller: the agent loop, scripts and helpers all reach it through there.
pub fn gate(tool: &str, args: &serde_json::Value, needs_approval: bool) -> Gate {
    gate_with(tool, args, needs_approval, &PathGuard::process_default())
}

/// A word for a shell command line: as is when plain, else single-quoted.
pub fn shell_word(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c))
    {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

/// [`gate`] with the credential locations of the agent making the call. A
/// call under another name for a tool (`terminal`, `delegate_task` …) is
/// judged as that tool.
pub fn gate_with(
    tool: &str,
    args: &serde_json::Value,
    needs_approval: bool,
    guard: &PathGuard,
) -> Gate {
    if aliases::is_alias(tool) {
        let canonical = aliases::canonical(tool).into_owned();
        let args = aliases::translate_args(tool, args);
        return gate_with(&canonical, &args, needs_approval, guard);
    }
    if tool == "bash" {
        let command = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
        if command.is_empty() {
            return Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: "shell command requires approval".into(),
                detail: args.to_string(),
                depth: 0,
                dangerous: false,
                workspace: None,
            });
        }
        // A command run in another folder is shown as what it amounts to.
        let workdir = args
            .get("workdir")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|w| !w.is_empty() && *w != ".");
        if let Some(dir) = workdir
            && let Some(kind) = guard.word_credential(dir)
        {
            return Gate::Deny(Reason(format!(
                "workdir {dir} is {kind}: commands do not run there"
            )));
        }
        let detail = match workdir {
            Some(dir) => format!("cd {} && {command}", shell_word(dir)),
            None => command.to_string(),
        };
        let verdict = Policy::default()
            .with_guard(guard.clone())
            .evaluate_from(command, workdir);
        // Mail that goes out or is gone for good asks a person as well,
        // named beside whatever else is dangerous in the command.
        let mail = match verdict.tier {
            Tier::Deny => Vec::new(),
            _ => mail::found(guard, command, workdir),
        };
        return match verdict.tier {
            Tier::Allow if mail.is_empty() => Gate::Allow,
            Tier::Deny => Gate::Deny(Reason(verdict.reason)),
            tier if !mail.is_empty() => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: format!(
                    "dangerous: {}",
                    mail::told((tier == Tier::Confirm).then(|| verdict.told()), &mail)
                ),
                detail,
                depth: 0,
                dangerous: true,
                workspace: None,
            }),
            Tier::Allow | Tier::Ask => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: "shell command requires approval".into(),
                detail,
                depth: 0,
                dangerous: false,
                workspace: None,
            }),
            Tier::Confirm => Gate::Ask(Prompt {
                tool: tool.to_string(),
                // What "allow for this session" covers is said with that
                // choice (see `session`).
                phrase: format!("dangerous: {}{MUST_APPROVE}", verdict.told()),
                detail,
                depth: 0,
                dangerous: true,
                workspace: None,
            }),
        };
    }

    // A file tool naming a credential location outright is refused before
    // anyone is asked (the tool checks the real path again).
    if matches!(tool, "write_file" | "edit_file")
        && let Some(path) = args.get("path").and_then(|v| v.as_str())
        && let Some(kind) = guard.word_credential(path)
        && (path.starts_with('/') || path.starts_with('~') || path.starts_with('$'))
    {
        return Gate::Deny(Reason(format!(
            "{path} is {kind}: tools never write credential files"
        )));
    }

    if tool == "skill_manage" {
        return skill_manage_gate(args);
    }

    // Input sent to a background process can drive a shell, so it is
    // judged like a command: refused or dangerous input stays refused or
    // asks a human every time; anything else asks. Reading, waiting and
    // stopping one's own processes do not.
    if tool == "process_manage" {
        let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(action, "write" | "submit") {
            return Gate::Allow;
        }
        let data = args.get("data").and_then(|v| v.as_str()).unwrap_or("");
        let target = args
            .get("process_id")
            .and_then(|v| v.as_str())
            .unwrap_or("?");
        let verdict = Policy::default().with_guard(guard.clone()).evaluate(data);
        let mail = match verdict.tier {
            Tier::Deny => Vec::new(),
            _ => mail::found(guard, data, None),
        };
        return match verdict.tier {
            Tier::Deny => Gate::Deny(Reason(verdict.reason)),
            tier if !mail.is_empty() => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: format!(
                    "dangerous input for background process {target}: {}",
                    mail::told((tier == Tier::Confirm).then_some(&verdict.reason), &mail)
                ),
                detail: data.to_string(),
                depth: 0,
                dangerous: true,
                workspace: None,
            }),
            Tier::Confirm => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: format!(
                    "dangerous input for background process {target}: {} — a human must approve",
                    verdict.reason
                ),
                detail: data.to_string(),
                depth: 0,
                dangerous: true,
                workspace: None,
            }),
            Tier::Allow | Tier::Ask => Gate::Ask(Prompt {
                tool: tool.to_string(),
                phrase: format!("send input to background process {target}"),
                detail: data.to_string(),
                depth: 0,
                dangerous: false,
                workspace: None,
            }),
        };
    }

    if tool == "browser_vault" {
        return vault_gate(args);
    }

    if tool == "cronjob" {
        return cronjob_gate(args);
    }

    if tool == "send_message" {
        return send_message_gate(args);
    }

    if tool == "vision_analyze" {
        return vision_gate(args);
    }

    if needs_approval {
        // A script is judged by reading it: show its code as written, not
        // escaped inside JSON. The calls it makes are each gated again.
        let script = (tool == "execute_code")
            .then(|| args.get("code").and_then(|c| c.as_str()))
            .flatten();
        // A multi-file patch is read the same way: as the patch text.
        let patch = (tool == "patch")
            .then(|| args.get("patch").and_then(|c| c.as_str()))
            .flatten();
        Gate::Ask(Prompt {
            tool: tool.to_string(),
            phrase: match script {
                Some(_) => "execute_code requires approval; each tool call the script makes \
                            is approved on its own"
                    .to_string(),
                None => format!("{tool} requires approval"),
            },
            detail: script
                .or(patch)
                .map(str::to_string)
                .unwrap_or_else(|| args.to_string()),
            depth: 0,
            dangerous: false,
            workspace: None,
        })
    } else {
        Gate::Allow
    }
}

/// The credential vault (`browser_vault`). Listing shows no secret and runs
/// freely. Filling a login into the page, entering a 2FA code and saving a
/// login ask; the detail names the action, the login and the site, and
/// "allow for this session" covers exactly that (see [`SessionAllows`]), never
/// another login or another site.
fn vault_gate(args: &serde_json::Value) -> Gate {
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let action = text("action").unwrap_or("");
    let site = text("origin");
    let ask = |phrase: &str, detail: String| {
        Gate::Ask(Prompt {
            tool: "browser_vault".into(),
            phrase: phrase.into(),
            detail,
            depth: 0,
            dangerous: false,
            workspace: None,
        })
    };
    match action {
        "list" => Gate::Allow,
        "fill" | "enter_code" => {
            let Some(handle) = text("handle") else {
                return Gate::Deny(Reason(format!(
                    "browser_vault {action} needs the `handle` of a saved login (see action list)"
                )));
            };
            let phrase = if action == "fill" {
                "fill a saved login into the browser page (the password stays hidden from the model)"
            } else {
                "enter a 2FA code from a saved login into the browser page (the code stays hidden \
                 from the model)"
            };
            ask(
                phrase,
                format!(
                    "action: {action}\nlogin: {handle}\nsite: {}",
                    site.unwrap_or("the login's saved site")
                ),
            )
        }
        "save_login" => ask(
            "ask you to type a login for this site and save it in the vault",
            format!(
                "action: save_login\nsite: {}",
                site.unwrap_or("the current page's site")
            ),
        ),
        // A payment card is money: every fill asks a human, in every mode,
        // and is never remembered for the session.
        "fill_card" => match text("handle") {
            None => Gate::Deny(Reason(
                "browser_vault fill_card needs the `handle` of a saved card (see action list)"
                    .into(),
            )),
            Some(handle) => Gate::Ask(Prompt {
                tool: "browser_vault".into(),
                phrase: "fill a saved payment card into the browser page (the card number stays \
                         hidden from the model; nothing is submitted)"
                    .into(),
                detail: format!(
                    "action: fill_card\ncard: {handle}\nsite: {}",
                    site.unwrap_or("the card's saved sites")
                ),
                depth: 0,
                dangerous: true,
                workspace: None,
            }),
        },
        "fill_address" => match text("handle") {
            None => Gate::Deny(Reason(
                "browser_vault fill_address needs the `handle` of a saved address (see action \
                 list)"
                    .into(),
            )),
            Some(handle) => ask(
                "fill a saved address into the browser page",
                format!(
                    "action: fill_address\naddress: {handle}\nsite: {}",
                    site.unwrap_or("the address's saved sites")
                ),
            ),
        },
        _ => ask("browser_vault requires approval", args.to_string()),
    }
}

/// The user's own skills (`skill_manage`): every change asks, like a file
/// write, and the human sees which skill, which file and the new text.
fn skill_manage_gate(args: &serde_json::Value) -> Gate {
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let action = text("action").unwrap_or("");
    let phrase = match action {
        "create" => "create a new skill in your skill folder",
        "edit" => "rewrite one of your skills",
        "patch" => "change text in one of your skills",
        "delete" => "delete one of your skills (it is moved to the skill archive)",
        "write_file" => "write a file inside one of your skills",
        "remove_file" => "remove a file from one of your skills",
        _ => "skill_manage requires approval",
    };
    let mut detail = format!("action: {action}");
    for key in ["name", "file"] {
        if let Some(value) = text(key) {
            detail.push_str(&format!("\n{key}: {value}"));
        }
    }
    for key in ["old", "new", "content"] {
        if let Some(value) = args.get(key).and_then(|v| v.as_str()) {
            detail.push_str(&format!("\n{key}:\n{value}"));
        }
    }
    Gate::Ask(Prompt {
        tool: "skill_manage".into(),
        phrase: phrase.into(),
        detail,
        depth: 0,
        dangerous: false,
        workspace: None,
    })
}

/// Scheduled jobs (`cronjob`). Listing runs freely. Everything else asks:
/// a job runs later with nobody watching, so the human sees what it will
/// do (the prompt), when (the schedule) and where its result goes.
fn cronjob_gate(args: &serde_json::Value) -> Gate {
    let text = |key: &str| {
        args.get(key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let action = text("action").unwrap_or("");
    if action == "list" {
        return Gate::Allow;
    }
    let phrase = match action {
        "create" => "schedule a job that runs unattended, later and repeatedly",
        "update" => "change a scheduled job",
        "remove" => "remove a scheduled job",
        "run" => "run a scheduled job now, unattended",
        "pause" => "pause a scheduled job",
        "resume" => "resume a scheduled job",
        _ => "cronjob requires approval",
    };
    let mut detail = format!("action: {action}");
    for key in [
        "job_id",
        "name",
        "schedule",
        "deliver",
        "model",
        "reasoning",
        "workdir",
        "timezone",
        "toolsets",
        "context_from",
    ] {
        if let Some(value) = text(key) {
            detail.push_str(&format!("\n{key}: {value}"));
        }
    }
    for key in ["repeat", "catch_up", "skills", "grace_minutes", "wrap"] {
        if let Some(value) = args.get(key).filter(|v| !v.is_null()) {
            detail.push_str(&format!("\n{key}: {value}"));
        }
    }
    // Commands that will run unattended are shown in full, as written.
    for key in ["check", "script"] {
        if let Some(command) = text(key) {
            detail.push_str(&format!(
                "\n{key} (a shell command run unattended):\n{command}"
            ));
        }
    }
    if let Some(prompt) = text("prompt") {
        detail.push_str(&format!("\nprompt:\n{prompt}"));
    }
    Gate::Ask(Prompt {
        tool: "cronjob".into(),
        phrase: phrase.into(),
        detail,
        depth: 0,
        dangerous: false,
        workspace: None,
    })
}

/// `vision_analyze`: a local file or a `data:` URL is only read and runs
/// freely; an http(s) address is a request to wherever the model points, and
/// the address itself can carry data away, so it asks like `web_fetch` (the
/// fetch makes the same address checks).
fn vision_gate(args: &serde_json::Value) -> Gate {
    let source = args
        .get("image_url")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if !fetches_url(source) {
        return Gate::Allow;
    }
    Gate::Ask(Prompt {
        tool: "vision_analyze".into(),
        phrase: "vision_analyze fetches an image from the web".into(),
        detail: format!("image_url: {source}"),
        depth: 0,
        dangerous: false,
        workspace: None,
    })
}

/// Whether a tool's source argument is a network address rather than a
/// file or inline data: http(s), any case, or a scheme-relative `//host`.
pub fn fetches_url(source: &str) -> bool {
    let lower = source.trim().to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("//")
}

/// The target of a `send_message` call as the prompt's first line names
/// it, so "allow for this session" covers that chat and no other.
fn send_message_target(args: &serde_json::Value) -> String {
    let target = args
        .get("target")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    match target.split_once(':') {
        Some((platform, room)) => {
            format!("{}:{}", platform.trim().to_ascii_lowercase(), room.trim())
        }
        None => target.to_ascii_lowercase(),
    }
}

/// `send_message` reaches people. Listing the chats Oscar may post to, and
/// posting into the chat the conversation is in (where the reply goes
/// anyway), run freely; any other chat asks, and a session grant covers
/// only that chat.
fn send_message_gate(args: &serde_json::Value) -> Gate {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("send");
    if action == "list" {
        return Gate::Allow;
    }
    let target = send_message_target(args);
    if matches!(target.as_str(), "" | "here" | "origin") {
        return Gate::Allow;
    }
    let mut detail = format!("to: {target}");
    if let Some(file) = args
        .get("file")
        .and_then(|v| v.as_str())
        .filter(|f| !f.trim().is_empty())
    {
        detail.push_str(&format!("\nfile: {}", file.trim()));
    }
    let message = args.get("message").and_then(|v| v.as_str()).unwrap_or("");
    detail.push_str(&format!("\n\n{message}"));
    Gate::Ask(Prompt {
        tool: "send_message".into(),
        phrase: "send a message to another chat".into(),
        detail,
        depth: 0,
        dangerous: false,
        workspace: None,
    })
}

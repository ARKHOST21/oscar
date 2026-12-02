//! "Allow for this session": what a person granted for the rest of a
//! conversation, what each grant covers, and how long it lasts.
//!
//! Every surface keeps one [`SessionAllows`] per conversation and asks it
//! three things: what the session option would cover for a prompt
//! ([`SessionAllows::offer`]), to keep a grant ([`SessionAllows::remember`]),
//! and whether a later call is covered ([`SessionAllows::covered`]).
//!
//! A grant is kept under the kind of the call. For a call that is not
//! dangerous that is what it always was (a shell command is its exact text
//! in its folder, most tools are covered as a whole), until the session
//! ends. A grant for a dangerous call ends after a time as well (an hour
//! unless [`configure`] says otherwise), and its kind is:
//!
//! - a danger to files of this machine ([`LOCAL`]: a recursive delete or
//!   permission change, `find -delete`, `truncate`, `dd of=`, `rsync
//!   --delete` between two folders, git's `reset --hard`, `clean` and
//!   `checkout .`), in the folder the call runs in, for one plain command
//!   whose every path lies in that folder (`rm -rf build`: "recursive
//!   delete in /srv/app"). The paths are looked at when the grant is
//!   consulted: what changes between that and the run is not seen;
//! - reading that kind of secret store, for one plain command that names
//!   that one place and only reads (`cat ~/.codex/auth.json`: "reading
//!   another agent's keys");
//! - the server, for `ssh [options] destination command` whose dangers are
//!   all on the other side (the same `ssh` with a harmless command is not
//!   dangerous): "dangerous commands over ssh to root@203.0.113.7", the
//!   login, port, jump host and configuration file part of it. Work on a
//!   server is many different commands, each asked about otherwise;
//! - the tool, for a tool of an untrusted MCP server;
//! - for anything else, that exact command in that folder, or that exact
//!   call: whatever else reaches another machine or system (`kubectl`,
//!   `psql`, `git push`), a line of several commands, a pipe, a word the
//!   shell works out here, a path outside the folder, a program named by
//!   its path.

use crate::{EVERY_TIME, MUST_APPROVE, PathGuard, Policy, Prompt, Tier};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, SystemTime};

/// How long a grant for a dangerous call lasts unless set otherwise.
const AN_HOUR: Duration = Duration::from_secs(60 * 60);

static LIMIT: RwLock<Option<Duration>> = RwLock::new(Some(AN_HOUR));

/// How long a grant for a dangerous call lasts in this process, from its
/// settings (`dangerous_session_minutes`); `None`: until the session ends.
/// Read when a grant is given.
pub fn configure(limit: Option<Duration>) {
    if let Ok(mut configured) = LIMIT.write() {
        *configured = limit;
    }
}

/// What "allow for this session" would grant, as every surface says it
/// after the word "allow": "for this session (60 min): reading another
/// agent's keys", or "this exact command for the rest of the session"
/// where nothing limits how long.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    /// What it covers, in plain words.
    pub covers: String,
    /// How long, in minutes; `None`: until the session ends.
    pub minutes: Option<u64>,
}

impl std::fmt::Display for Offer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.minutes {
            Some(minutes) => write!(f, "for this session ({minutes} min): {}", self.covers),
            None => write!(f, "{} for the rest of the session", self.covers),
        }
    }
}

/// The grants of one conversation. See the module notes for what a grant
/// covers.
#[derive(Debug, Default)]
pub struct SessionAllows {
    /// Each grant by its kind, with when it was given and when it ends
    /// (`None`: with the session). By the wall clock, which goes on
    /// while the machine sleeps.
    grants: Mutex<BTreeMap<String, Option<(SystemTime, SystemTime)>>>,
    /// This store's own limit for dangerous calls, where the process's
    /// (see [`configure`]) is not to count.
    limit: Option<Option<Duration>>,
    /// How far this store's clock is ahead and behind (see
    /// [`Self::advance`] and [`Self::set_back`]).
    ahead: Mutex<(Duration, Duration)>,
}

impl SessionAllows {
    /// A store whose grants for dangerous calls last `limit` (`None`:
    /// until the session ends), whatever the process is set to.
    pub fn with_limit(limit: Option<Duration>) -> Self {
        Self {
            limit: Some(limit),
            ..Self::default()
        }
    }

    /// Move this store's clock forward: its grants end that much sooner.
    /// For tests of what happens when one runs out, or when the machine
    /// slept through the time.
    pub fn advance(&self, by: Duration) {
        if let Ok(mut ahead) = self.ahead.lock() {
            ahead.0 += by;
        }
    }

    /// Move this store's clock back, as when the machine's clock is set
    /// back. For tests: a grant from the future counts as run out.
    pub fn set_back(&self, by: Duration) {
        if let Ok(mut ahead) = self.ahead.lock() {
            ahead.1 += by;
        }
    }

    fn now(&self) -> SystemTime {
        let (ahead, behind) = self.ahead.lock().map(|ahead| *ahead).unwrap_or_default();
        SystemTime::now() + ahead - behind
    }

    /// How long a grant for `prompt` lasts; `None`: until the session ends.
    fn limit(&self, prompt: &Prompt) -> Option<Duration> {
        if !prompt.dangerous {
            return None;
        }
        self.limit
            .unwrap_or_else(|| LIMIT.read().map(|limit| *limit).unwrap_or(Some(AN_HOUR)))
    }

    /// Whether a grant covers `prompt`, and for how much longer:
    /// `Some(None)` until the session ends, `Some(Some(left))` for that
    /// long, `None` when its kind was never granted or the grant ran out.
    pub fn covered(&self, prompt: &Prompt) -> Option<Option<Duration>> {
        let kind = kind(prompt)?;
        let now = self.now();
        let mut grants = self.grants.lock().ok()?;
        // Over when its time is up, and when the clock stands before the
        // moment it was given: set back, it says nothing of how long ago
        // that was.
        grants.retain(|_, times| times.is_none_or(|(given, ends)| given <= now && now < ends));
        let times = grants.get(&kind.key)?;
        Some(times.map(|(_, ends)| ends.duration_since(now).unwrap_or_default()))
    }

    pub fn covers(&self, prompt: &Prompt) -> bool {
        self.covered(prompt).is_some()
    }

    /// Remember the grant; `false` when the prompt cannot be remembered.
    pub fn remember(&self, prompt: &Prompt) -> bool {
        let now = self.now();
        let times = self.limit(prompt).map(|limit| (now, now + limit));
        match (kind(prompt), self.grants.lock()) {
            (Some(kind), Ok(mut grants)) => {
                grants.insert(kind.key, times);
                true
            }
            _ => false,
        }
    }

    /// What "allow for this session" would cover for `prompt` and for how
    /// long; `None` where it is not offered (see [`kind`]).
    pub fn offer(&self, prompt: &Prompt) -> Option<Offer> {
        Some(Offer {
            covers: kind(prompt)?.covers,
            minutes: self.limit(prompt).map(|limit| limit.as_secs().div_ceil(60)),
        })
    }

    /// What "allow for this session" would cover, where nothing limits how
    /// long (see [`Self::offer`] for a store's own words).
    pub fn scope(prompt: &Prompt) -> Option<String> {
        let offer = Offer {
            covers: kind(prompt)?.covers,
            minutes: None,
        };
        Some(offer.to_string())
    }
}

/// What a grant covers: what it is kept under, and how the prompt says it.
struct Kind {
    key: String,
    covers: String,
}

/// How an argument names a local file to send with an MCP call.
const LOCAL_FILE: &str = "oscar-file+";

/// The kind a grant for `prompt` is kept under. `None`: no grant is
/// offered and none covers it. That is a payment card filled into a page,
/// a local file handed to an untrusted MCP server (the same arguments may
/// name other content the next time), and a dangerous call whose folder is
/// not known.
fn kind(prompt: &Prompt) -> Option<Kind> {
    if !prompt.dangerous {
        return Some(ordinary(prompt));
    }
    let folder = prompt.workspace.as_deref()?;
    if prompt.tool == "browser_vault" || prompt.detail.contains(LOCAL_FILE) {
        return None;
    }
    // Why it asks is part of what was allowed: the same call asked for
    // another reason is another call.
    let why = why(prompt);
    let (class, covers) = if prompt.tool == "bash" {
        command(&prompt.detail, why, folder)
    } else if why == untrusted_tool(&prompt.tool) {
        ("every call".into(), format!("calls of {}", prompt.tool))
    } else {
        let what = match prompt.tool.as_str() {
            "process_manage" => "this exact input",
            _ => "this exact call",
        };
        (
            format!("{folder}\u{0}{why}\u{0}{}", prompt.detail),
            what.into(),
        )
    };
    Some(Kind {
        key: format!("dangerous\u{0}{}\u{0}{class}", prompt.tool),
        covers,
    })
}

/// Why a prompt asks, as the policy or the tool said it: without the name
/// of the helper that asks ("[helper 2] …"), which a surface shows but
/// which is no part of the call, and without the policy's "every time".
fn why(prompt: &Prompt) -> &str {
    let phrase = prompt.phrase.as_str();
    let phrase = phrase
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .map_or(phrase, |(_, rest)| rest);
    phrase.strip_suffix(EVERY_TIME).unwrap_or(phrase)
}

/// Why a tool of an untrusted MCP server asks, as its prompt says it. Its
/// grant covers the tool, whatever the arguments.
pub fn untrusted_tool(tool: &str) -> String {
    format!("{tool} is a tool of an untrusted MCP server{MUST_APPROVE}")
}

/// The kind of a dangerous shell command asked about for `why`, as its
/// key and its words (see the module notes).
fn command(command: &str, why: &str, folder: &str) -> (String, String) {
    let danger = why
        .strip_prefix("dangerous: ")
        .and_then(|danger| danger.strip_suffix(MUST_APPROVE));
    if let (Some(danger), Some(words)) = (danger, plain(command)) {
        match store(danger) {
            Some(store) if only_reads(command, &words, folder) => {
                return (format!("reads\u{0}{store}"), format!("reading {store}"));
            }
            None if LOCAL.contains(&danger) && stays_inside(danger, &words, folder) => {
                return (
                    format!("{folder}\u{0}{danger}"),
                    format!("{danger} in {folder}"),
                );
            }
            _ => {}
        }
    }
    if let Some(target) = ssh_target(command, folder) {
        return (
            format!("{folder}\u{0}ssh\u{0}{target}"),
            format!("dangerous commands over ssh to {target}"),
        );
    }
    (
        format!("{folder}\u{0}{why}\u{0}{command}"),
        format!("this exact command in {folder}"),
    )
}

/// The options of `ssh` that take a value (ssh(1)).
const SSH_VALUES: &str = "BbcDEeFIiJLlmOoPpQRSWw";

/// The options of `ssh` that pick the machine or the login: part of the
/// server a grant is for.
const SSH_TARGET: &str = "FJlp";

/// The settings of `ssh -o` that run a command on this machine.
const SSH_LOCAL_COMMANDS: [&str; 4] = [
    "proxycommand",
    "localcommand",
    "permitlocalcommand",
    "knownhostscommand",
];

/// What `ssh` may do with its own output here and nothing more: merge
/// it, or drop it.
const SSH_OUTPUT: [&str; 5] = [
    "2>&1",
    "2>/dev/null",
    ">/dev/null",
    "1>/dev/null",
    "&>/dev/null",
];

/// Where `ssh [options] destination command` goes, when every danger of
/// it is the command's, on the other side (`root@203.0.113.7`, `admin@db
/// -p 2222`): the same `ssh` with `true` for its command is not
/// dangerous, and nothing here works out a word of the command, so it
/// reaches the server as it is written. `None` for anything else: another
/// program, a line of several commands, a word the shell works out here,
/// an option that runs a command here, a danger of its own.
fn ssh_target(command: &str, folder: &str) -> Option<String> {
    let mut command = command.trim_end();
    while let Some(rest) = SSH_OUTPUT.iter().find_map(|output| {
        command
            .strip_suffix(output)
            .filter(|rest| rest.ends_with([' ', '\t']))
    }) {
        command = rest.trim_end();
    }
    let words = local_words(command)?;
    let (program, rest) = words.split_first()?;
    if program.1 != "ssh" {
        return None;
    }
    let mut target = Vec::new();
    let mut at = 0;
    while let Some((_, word)) = rest.get(at) {
        if word == "--" {
            at += 1;
            break;
        }
        let Some(flags) = word.strip_prefix('-').filter(|f| !f.is_empty()) else {
            break;
        };
        for (i, flag) in flags.char_indices() {
            if !SSH_VALUES.contains(flag) {
                continue;
            }
            let value = match &flags[i + flag.len_utf8()..] {
                "" => {
                    at += 1;
                    rest.get(at)?.1.clone()
                }
                glued => glued.to_string(),
            };
            let setting = value.split(['=', ' ']).next().unwrap_or("");
            // A command run here, or a log written here.
            if flag == 'E'
                || flag == 'o'
                    && SSH_LOCAL_COMMANDS.contains(&setting.to_ascii_lowercase().as_str())
            {
                return None;
            }
            if SSH_TARGET.contains(flag) {
                target.push(format!("-{flag} {value}"));
            }
            break;
        }
        at += 1;
    }
    let (_, destination) = rest.get(at)?;
    // `ssh` reads options after the destination too (`ssh host -o
    // ProxyCommand=… cmd`): those are not the command for the other side,
    // unless `--` ends them.
    let after = at + 1 + usize::from(rest.get(at + 1).is_some_and(|(_, word)| word == "--"));
    let (remote, first) = rest.get(after)?;
    if destination.starts_with('-') || destination.is_empty() || first.starts_with('-') {
        return None;
    }
    let guard = PathGuard::process_default().with_workspace(folder);
    let harmless = format!("{}true", &command[..*remote]);
    if Policy::default().with_guard(guard).evaluate(&harmless).tier >= Tier::Confirm {
        return None;
    }
    Some(
        std::iter::once(destination.clone())
            .chain(target)
            .collect::<Vec<_>>()
            .join(" "),
    )
}

/// The words of `command` with where each starts, as this shell reads
/// them, when it works nothing out here: text in single quotes is as it
/// is (the command for the other side), double quotes hold nothing the
/// shell expands, and outside quotes there is no operator, expansion,
/// pattern, comment or line break. `None` otherwise.
fn local_words(command: &str) -> Option<Vec<(usize, String)>> {
    if command.len() > MAX_SSH_BYTES {
        return None;
    }
    let mut words: Vec<(usize, String)> = Vec::new();
    let mut word: Option<(usize, String)> = None;
    let mut quote = None;
    for (i, c) in command.char_indices() {
        match quote {
            Some(open) if c == open => quote = None,
            Some('"') if matches!(c, '$' | '`' | '\\' | '!') => return None,
            Some(_) => word.get_or_insert((i, String::new())).1.push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.get_or_insert((i, String::new()));
            }
            None if c == ' ' || c == '\t' => words.extend(word.take()),
            None if "$`|;&<>(){}\\\n*?[#!".contains(c) => return None,
            None => word.get_or_insert((i, String::new())).1.push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// The longest `ssh` command whose grant can be for its server.
const MAX_SSH_BYTES: usize = 64 * 1024;

/// The dangers that are work on files of this machine, as the policy names
/// them: what one of these touches is where its paths lead, so a grant can
/// be for a folder. Any other danger reaches a machine or a system the
/// folder says nothing about, and is granted as the exact command.
const LOCAL: [&str; 9] = [
    "recursive delete",
    "find deletes files",
    "recursive permission or ownership change",
    "truncate discards file contents",
    "dd overwrites data in place",
    crate::RSYNC_HERE,
    GIT_RESET,
    "git clean deletes untracked files",
    "discards local changes to every file",
];

const GIT_RESET: &str = "git reset --hard discards uncommitted work";

/// The longest command that counts as a plain one.
const PLAIN_BYTES: usize = 4096;

/// The words of `command` as bash reads them, when it is one plain
/// command: a program by its name and literal words, cut at the blanks
/// outside quotes with the quotes taken off (`"."./x` is `../x`). `None`
/// for anything the shell joins, redirects, expands or works out, a quote
/// that never closes, a variable set in front, a program named by a path,
/// and Oscar's own command line (a change to its settings is always that
/// exact change).
fn plain(command: &str) -> Option<Vec<String>> {
    let program = command.split([' ', '\t']).find(|word| !word.is_empty())?;
    let simple = command.len() <= PLAIN_BYTES
        && !command.contains([
            '$', '`', '|', ';', '&', '<', '>', '(', ')', '{', '}', '\\', '\n',
        ])
        && program != "oscar"
        && program
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c));
    if !simple {
        return None;
    }
    let (mut words, mut word, mut quote) = (Vec::new(), None::<String>, None);
    for c in command.chars() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.get_or_insert_default().push(c),
            None if c == '\'' || c == '"' => {
                quote = Some(c);
                word.get_or_insert_default();
            }
            None if c == ' ' || c == '\t' => words.extend(word.take()),
            None => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    quote.is_none().then_some(words)
}

/// The kind of secret store a danger says is read, when that is all it
/// says ("reads a credential file: ~/.ssh/id_rsa (an SSH private key)").
fn store(danger: &str) -> Option<&str> {
    let read = danger
        .strip_prefix("reads a credential file: ")
        .or_else(|| danger.strip_prefix("reads a folder of credential files: "))
        .filter(|read| !read.contains("; "))?;
    read.split_once(" (")?.1.strip_suffix(')')
}

/// Whether a plain command that reads a secret store names that one place
/// and nothing else, without a pattern, and only reads: the policy names
/// the first store a command reads, and with the stores left out it must
/// be a command that runs without asking (`cat`, not `scp`).
fn only_reads(command: &str, words: &[String], folder: &str) -> bool {
    let places = words
        .iter()
        .filter(|word| word.contains('/') || word.starts_with(['.', '~']))
        .count();
    let guard = PathGuard::process_default()
        .with_workspace(folder)
        .allowing_credentials(true);
    places == 1
        && !command.contains(GLOB)
        && Policy::default().with_guard(guard).evaluate(command).tier == Tier::Allow
}

/// The characters of a shell pattern.
const GLOB: [char; 3] = ['*', '?', '['];

/// Whether every path the `words` of a plain command name lies in
/// `folder`, where the command runs, so that `danger` is one to that
/// folder alone. A word is taken for a path unless it is an option, and
/// every word after `--` is one. What an option is set to (`--file=x`,
/// `of=x`, `-Cx`) is a path too, and a word that looks like an option and
/// is the name of something in the folder (a link called `-o`) may be
/// either, so there is no kind for it. Never with an option that makes
/// the program go through links, and for git only where the folder is the
/// checkout itself (in a folder below, `git reset --hard` is for all of
/// the checkout).
fn stays_inside(danger: &str, words: &[String], folder: &str) -> bool {
    let Some(root) = resolved(Path::new(folder)) else {
        return false;
    };
    let checkout = root.join(".git").is_file() || root.join(".git/HEAD").is_file();
    let follows = |option: &str| {
        ["follow", "deref", "link"]
            .iter()
            .any(|w| option.contains(w))
            || (!option.starts_with("--") && option.contains(['L', 'H', 'K', 'k']))
    };
    let git = danger.starts_with("git ") || danger.starts_with("discards local");
    // These change a file where it is, so through another name of it too.
    let in_place = IN_PLACE.contains(&danger);
    let inside = |path: &str| inside(&root, path, in_place);
    let mut options = true;
    (checkout || !git)
        && words.iter().skip(1).all(|word| {
            let value = word.split_once('=').map(|(_, value)| value);
            if options && word == "--" {
                options = false;
                true
            } else if options && word.starts_with('-') {
                let option = word.split('=').next().unwrap_or(word);
                // What a short option has attached (`-Cdir`).
                let attached: String = option.chars().skip(2).collect();
                !follows(option)
                    && !word.contains(GLOB)
                    && !option.contains('/')
                    && !option.contains("..")
                    && root.join(word).symlink_metadata().is_err()
                    && (option.starts_with("--") || inside(&attached))
                    && value.is_none_or(inside)
            } else {
                inside(word) && value.is_none_or(inside)
            }
        })
}

/// The dangers of [`LOCAL`] that change a file where it is. A file with a
/// second name (a hard link) may be a file outside the folder.
const IN_PLACE: [&str; 3] = [
    "recursive permission or ownership change",
    "truncate discards file contents",
    "dd overwrites data in place",
];

/// Whether `path`, as a command run in `root` names it, lies in `root`:
/// no `~`, no step up, and where it leads when the links on the way are
/// followed is in there. A pattern may stand in the last name only, not
/// in one that starts with a dot (`.*` and `.[.]` match `..`), and only
/// in a folder without links, since it may match one. With `in_place`, a
/// file that has another name somewhere is not in the folder either.
fn inside(root: &Path, path: &str, in_place: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    let names: Vec<&str> = path.split('/').collect();
    let pattern = names
        .iter()
        .rposition(|name| !name.is_empty())
        .filter(|at| names[*at].contains(GLOB));
    // The folder a pattern is matched in (`/` for `/*`), or the path.
    let folder = match pattern {
        Some(at) if at == 1 && path.starts_with('/') => "/".to_string(),
        Some(at) => names[..at].join("/"),
        None => path.to_string(),
    };
    if path.starts_with('~')
        || names.contains(&"..")
        || folder.contains(GLOB)
        || pattern.is_some_and(|at| names[at].starts_with('.') || names[at].contains("**"))
    {
        return false;
    }
    let twice = |file: &Path| {
        in_place
            && file
                .metadata()
                .is_ok_and(|file| file.is_file() && file.nlink() > 1)
    };
    let no_links = |folder: &Path| {
        std::fs::read_dir(folder).map_or(true, |entries| {
            entries.flatten().all(|entry| {
                !entry.file_type().is_ok_and(|kind| kind.is_symlink()) && !twice(&entry.path())
            })
        })
    };
    resolved(&root.join(folder)).is_some_and(|real| {
        real.starts_with(root) && !twice(&real) && (pattern.is_none() || no_links(&real))
    })
}

/// Where `path` leads: its links followed as far as it exists, the rest
/// as it is written. `None` when a part of it is there and leads nowhere
/// that can be told (a link to a file that is not there yet).
fn resolved(path: &Path) -> Option<PathBuf> {
    let mut missing = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            return Some(
                missing
                    .iter()
                    .rev()
                    .fold(real, |real, name| real.join(name)),
            );
        }
        if at.symlink_metadata().is_ok() {
            return None;
        }
        missing.push(at.file_name()?);
        at = at.parent()?;
    }
}

/// The kind of a call that is not dangerous, as it always was.
fn ordinary(prompt: &Prompt) -> Kind {
    let detail = prompt.detail.as_str();
    // The folder a command runs in is part of what it is: the same words
    // in a helper's worktree, or after the workspace changed, are not
    // covered.
    let folder = prompt.workspace.as_deref().unwrap_or("");
    let (key, covers) = match prompt.tool.as_str() {
        "bash" => (
            format!("bash\u{0}{folder}\u{0}{detail}"),
            "this exact command",
        ),
        // Input to a process: exactly this text only.
        "process_manage" => (format!("process_manage\u{0}{detail}"), "this exact input"),
        // Vault actions: this action, login and site only (the detail
        // names all three).
        "browser_vault" => (
            format!("browser_vault\u{0}{detail}"),
            match detail.starts_with("action: save_login") {
                true => "saving logins for this site",
                false => "this action with this login on this site",
            },
        ),
        // Messages: this chat only, whatever the text (the detail's first
        // line names the chat).
        "send_message" => (
            format!("send_message\u{0}{}", detail.lines().next().unwrap_or("")),
            "messages to this chat",
        ),
        tool => (format!("tool\u{0}{tool}"), tool),
    };
    Kind {
        key,
        covers: covers.to_string(),
    }
}

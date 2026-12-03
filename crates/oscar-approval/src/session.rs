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
//! unless [`configure`] says otherwise), and covers:
//!
//! - for a shell command, each kind of danger in it, as the policy names
//!   them ([`crate::Verdict::kinds`]): "recursive delete", "reading an SSH
//!   private key". A later command is covered when every danger in it is
//!   of a kind granted, wherever it works: on this machine, in another
//!   folder, behind `sudo` or `ssh`. A command not read to the end is
//!   never covered this way;
//! - for `ssh [options] destination command` whose dangers are all on the
//!   other side (the same `ssh` with a harmless command is not dangerous),
//!   the server: "dangerous commands over ssh to root@203.0.113.7", the
//!   login, port, jump host and configuration file part of it, whatever
//!   the commands there are;
//! - the tool, for a tool of an untrusted MCP server;
//! - for anything else, that exact command in that folder, or that exact
//!   call.
//!
//! What the policy refuses is never asked about, so never granted.

use crate::{EVERY_TIME, MUST_APPROVE, PathGuard, Policy, Prompt, Tier, UNREADABLE};
use std::collections::BTreeMap;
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
        // Every part granted; it lasts as long as the first to end.
        let left = |keys: &[String]| {
            let mut left: Option<Duration> = None;
            for key in keys {
                if let Some((_, ends)) = grants.get(key)? {
                    let rest = ends.duration_since(now).unwrap_or_default();
                    left = Some(left.map_or(rest, |left| left.min(rest)));
                }
            }
            Some(left)
        };
        std::iter::once(&kind.keys)
            .chain(&kind.also)
            .find_map(|keys| left(keys))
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
                for key in kind.keys {
                    grants.insert(key, times);
                }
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

/// What a grant covers: what it is kept under (a later call is covered
/// when every one of them is granted), and how the prompt says it.
struct Kind {
    keys: Vec<String>,
    covers: String,
    /// Other grants that cover the call as well, each when all of it is
    /// granted, which a grant for it does not give (`ssh host 'rm -rf
    /// x'` is granted as the server, and covered by "recursive delete" too).
    also: Vec<Vec<String>>,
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
    if prompt.tool == "bash" {
        return Some(command(&prompt.detail, why, folder));
    }
    let (class, covers) = if why == untrusted_tool(&prompt.tool) {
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
        keys: vec![format!("dangerous\u{0}{}\u{0}{class}", prompt.tool)],
        covers,
        also: Vec::new(),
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

/// What a grant for a dangerous shell command asked about for `why`
/// covers (see the module notes).
fn command(command: &str, why: &str, folder: &str) -> Kind {
    let kinds = danger_kinds(command, why, folder).map(|kinds| {
        let keys: Vec<String> = kinds
            .iter()
            .map(|kind| format!("dangerous\u{0}kind\u{0}{kind}"))
            .collect();
        (keys, kinds.join("; "))
    });
    if let Some(target) = ssh_target(command, folder) {
        return Kind {
            keys: vec![format!("dangerous\u{0}ssh\u{0}{folder}\u{0}{target}")],
            covers: format!("dangerous commands over ssh to {target}"),
            also: kinds.into_iter().map(|(keys, _)| keys).collect(),
        };
    }
    if let Some((keys, covers)) = kinds {
        return Kind {
            keys,
            covers,
            also: Vec::new(),
        };
    }
    Kind {
        keys: vec![format!(
            "dangerous\u{0}bash\u{0}{folder}\u{0}{why}\u{0}{command}"
        )],
        covers: format!("this exact command in {folder}"),
        also: Vec::new(),
    }
}

/// The kinds of danger in `command` as the policy judges it in `folder`,
/// when that is what the person was shown (`why`: a command run in another
/// folder is shown as `cd … && …`, judged otherwise) and none is a command
/// not read to the end.
fn danger_kinds(command: &str, why: &str, folder: &str) -> Option<Vec<String>> {
    let policy = Policy::default().with_guard(PathGuard::process_default().with_workspace(folder));
    let shown = |verdict: &crate::Verdict| format!("dangerous: {}{MUST_APPROVE}", verdict.told());
    let mut verdict = policy.evaluate(command);
    // A command run in another folder (`workdir`) is shown as `cd DIR &&
    // COMMAND` and judged as the command in that folder.
    if why != shown(&verdict)
        && let Some((dir, rest)) = command
            .strip_prefix("cd ")
            .and_then(|line| line.split_once(" && "))
        && !dir.contains(['\'', '"', '\\', ' ', '$', '`'])
    {
        verdict = policy.evaluate_from(rest, Some(dir));
    }
    let reads = verdict.kinds.iter().any(|kind| {
        ["reading ", "writing ", "changing "]
            .iter()
            .any(|store| kind.starts_with(store))
            || kind.contains("credential")
    });
    (verdict.tier == Tier::Confirm
        && why == shown(&verdict)
        && !verdict.kinds.is_empty()
        && !verdict.kinds.iter().any(|kind| kind == UNREADABLE)
        && (!reads || one_place(command)))
    .then_some(verdict.kinds)
}

/// Whether `command` names one place and no pattern: words with a `/`, or
/// that start at a home or a dot. A read or write of a secret store is
/// granted by its kind only then: the policy names the first store a
/// command reads, and a second one in it would go unseen (`cat
/// ~/.ssh/id_rsa ~/.codex/auth.json`).
fn one_place(command: &str) -> bool {
    let places = command
        .split_whitespace()
        .map(|word| word.trim_matches(['\'', '"']))
        .filter(|word| word.contains('/') || word.starts_with(['~', '.']))
        .count();
    places == 1 && !command.contains(['*', '?', '['])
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
    // A command run in another folder (`workdir`) is shown as `cd DIR &&
    // COMMAND`: `ssh` started there reaches the same server, unless a
    // configuration file named from there (`-F ./ssh_config`) picks it.
    let (line, elsewhere) = match command
        .strip_prefix("cd ")
        .and_then(|line| line.split_once(" && "))
    {
        Some((dir, rest))
            if !dir.is_empty()
                && dir
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "/._-+:@%,=".contains(c)) =>
        {
            (rest, true)
        }
        _ => (command, false),
    };
    // Several of them in a line (`ssh host 'rm -rf x' && ssh host 'test !
    // -e x'`): the same server for each, `&&`, `||` and `;` between them
    // deciding only whether the next one runs.
    let mut target: Option<String> = None;
    for part in parts_of(line)? {
        let here = ssh_target_here(part, folder)?;
        match &target {
            Some(seen) if *seen != here => return None,
            Some(_) => {}
            None => target = Some(here),
        }
    }
    let target = target?;
    let relative_config = elsewhere
        && target.split(" -F ").skip(1).any(|value| {
            let path = value.split(' ').next().unwrap_or("");
            !path.starts_with(['/', '~'])
        });
    (!relative_config).then_some(target)
}

/// The commands of `line` that `&&`, `||` and `;` join, outside quotes
/// (a backslash in double quotes as the shell reads it). `None` when a
/// quote does not end. What else is in a part is for [`local_words`].
fn parts_of(line: &str) -> Option<Vec<&str>> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut quote = None;
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(b'"') if c == b'\\' => i += 1,
            Some(open) if c == open => quote = None,
            Some(_) => {}
            None if c == b'\'' || c == b'"' => quote = Some(c),
            None if c == b';' => {
                parts.push(&line[start..i]);
                start = i + 1;
            }
            None if (c == b'&' || c == b'|') && bytes.get(i + 1) == Some(&c) => {
                parts.push(&line[start..i]);
                i += 1;
                start = i + 1;
            }
            None => {}
        }
        i += 1;
    }
    if quote.is_some() {
        return None;
    }
    parts.push(&line[start..]);
    let parts: Vec<&str> = parts.into_iter().map(str::trim).collect();
    // `ssh host 'x';` ends in an empty part; one in the middle is no line.
    let last = parts.len() - 1;
    if parts
        .iter()
        .enumerate()
        .any(|(i, part)| part.is_empty() && i != last)
    {
        return None;
    }
    Some(parts.into_iter().filter(|part| !part.is_empty()).collect())
}

/// [`ssh_target`] for a command that starts where the session works.
fn ssh_target_here(command: &str, folder: &str) -> Option<String> {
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
/// shell expands (a backslash there only quotes `$`, `` ` ``, `"`, `\`
/// and a line break, and is kept in front of anything else: `'%m\n'`
/// reaches the other side as written), and outside quotes there is no
/// operator, expansion, pattern, comment or line break. `None` otherwise.
fn local_words(command: &str) -> Option<Vec<(usize, String)>> {
    if command.len() > MAX_SSH_BYTES {
        return None;
    }
    let mut words: Vec<(usize, String)> = Vec::new();
    let mut word: Option<(usize, String)> = None;
    let mut quote = None;
    let mut chars = command.char_indices();
    while let Some((i, c)) = chars.next() {
        match quote {
            Some(open) if c == open => quote = None,
            Some('"') if c == '\\' => {
                let (_, next) = chars.next()?;
                let text = &mut word.get_or_insert((i, String::new())).1;
                if !matches!(next, '$' | '`' | '"' | '\\' | '\n') {
                    text.push('\\');
                }
                if next != '\n' {
                    text.push(next);
                }
            }
            Some('"') if matches!(c, '$' | '`' | '!') => return None,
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
        keys: vec![key],
        covers: covers.to_string(),
        also: Vec::new(),
    }
}

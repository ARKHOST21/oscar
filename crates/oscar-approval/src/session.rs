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
//!   folder, behind `sudo` or `ssh`. Reading any secret store is one kind,
//!   "reading credentials", and writing one is "writing credentials". A
//!   command not read to the end is never covered this way;
//! - for `ssh [options] destination command` whose dangers are all on the
//!   other side (the same `ssh` with a harmless command is not dangerous),
//!   the server: "dangerous commands over ssh to root@203.0.113.7", the
//!   login, port, jump host and configuration file part of it, whatever
//!   the commands there are. Also for a line of such `ssh` to that server
//!   and other commands that are not dangerous (`scp` of a file there
//!   first, a script given as input with `<<'EOF'`, the server named first
//!   in `H=…`, `timeout` in front, `| tail` behind), and for `ansible
//!   HOSTS -m shell -a …` the same way, as those hosts;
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
            covers: match target.strip_prefix("ansible ") {
                Some(hosts) => format!("dangerous commands through ansible on {hosts}"),
                None => format!("dangerous commands over ssh to {target}"),
            },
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
    (verdict.tier == Tier::Confirm
        && why == shown(&verdict)
        && !verdict.kinds.is_empty()
        && !verdict.kinds.iter().any(|kind| kind == UNREADABLE))
    .then(|| {
        let mut kinds: Vec<String> = Vec::new();
        for kind in verdict.kinds.iter().map(|kind| secrets(kind)) {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        kinds
    })
}

/// Reading a secret store is one kind, "reading credentials", whichever
/// store and however many a command reads (an SSH key, `~/.config`
/// searched through, a line that names other folders as well); writing
/// one is "writing credentials". The person allowed that for the session,
/// not one file. A kind that holds more than one danger stays what it is.
fn secrets(kind: &str) -> String {
    let said = |phrases: &[&str]| {
        !kind.contains("; ") && phrases.iter().any(|phrase| kind.contains(phrase))
    };
    if kind.starts_with("writing ")
        || kind.starts_with("changing ")
        || said(&["writes a credential file", "changes a credential file"])
    {
        "writing credentials".into()
    } else if kind.starts_with("reading ")
        || said(&[
            "reads a credential file",
            "reads a folder of credential files",
            "reads a folder that holds credential files",
        ])
    {
        "reading credentials".into()
    } else {
        kind.to_string()
    }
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

/// Where the `ssh` commands of a line go (or `ansible HOSTS -m shell -a
/// …`, as `ansible HOSTS`), when every danger of the line is theirs, on
/// the other side (`root@203.0.113.7`, `admin@db -p 2222`; `timeout`
/// in front of them changes nothing): each goes to that one server, the same `ssh` with `true` for
/// its command is not dangerous, and nothing here works out a word of its
/// command, so it reaches the server as it is written; a here-document it
/// is given (`ssh host 'bash -s' <<'EOF'`) is its input there. Other
/// commands may stand beside them (`scp` of a file there, a script that
/// edits one here, `cd`) while the line with `true` for the command of
/// every `ssh` is not dangerous. A name the line sets once, where nothing
/// before may pass over it (`H=203.0.113.7; ssh root@$H …`), is read as
/// its value. `None` for anything else: no such `ssh`, a second server, a
/// word the shell works out here, an option that runs a command here, a
/// danger here, a command that may change how the shell finds or runs
/// `ssh` (`PATH=…`, a function, `alias`) or makes the line more than one
/// command after another (`if`, a loop, a subshell).
fn ssh_target(command: &str, folder: &str) -> Option<String> {
    if command.len() > MAX_LINE_BYTES {
        return None;
    }
    let statements = statements_of(command)?;
    let mut target: Option<String> = None;
    let mut others = false;
    let mut edits: Vec<(std::ops::Range<usize>, String)> = Vec::new();
    for (at, statement) in statements.iter().enumerate() {
        match ssh_statement(command, &statements, at, folder) {
            Some((here, harmless)) => {
                if target.as_ref().is_some_and(|seen| *seen != here) {
                    return None;
                }
                target = Some(here);
                edits.push((statement.head.clone(), harmless));
                for document in &statement.documents {
                    edits.push((document.lines.clone(), String::new()));
                }
            }
            None if stands_aside(&command[statement.head.clone()]) => others = true,
            None => return None,
        }
    }
    let target = target?;
    // Another command may have moved to where a configuration file or an
    // inventory named from there picks another server (`cd x && ssh -F
    // ./ssh_config …`, `ansible -i hosts …`).
    let relative_config = [" -F ", " -i "].iter().any(|option| {
        target.split(option).skip(1).any(|value| {
            let path = value.split(' ').next().unwrap_or("");
            !path.starts_with(['/', '~'])
        })
    });
    if others && relative_config {
        return None;
    }
    let harmless = with_edits(command, edits);
    let guard = PathGuard::process_default().with_workspace(folder);
    let verdict = Policy::default().with_guard(guard).evaluate(&harmless);
    (verdict.tier < Tier::Confirm).then_some(target)
}

/// The longest line whose `ssh` can be granted as its server.
const MAX_LINE_BYTES: usize = 1 << 20;

/// One command of a line, as [`statements_of`] reads it.
struct Statement {
    /// Where its words stand, a comment after them left out.
    head: std::ops::Range<usize>,
    /// What joins it to the command before it: `""` for the first, `;`, a
    /// line break, `&&`, `||` or `|`.
    joined: &'static str,
    /// The here-documents it is given, in order.
    documents: Vec<Document>,
}

/// A here-document of a [`Statement`].
struct Document {
    /// Where `<<WORD` stands in the line.
    operator: std::ops::Range<usize>,
    /// Its word is quoted: the shell works out nothing in its lines.
    quoted: bool,
    /// Where its lines stand, the one that ends it included.
    lines: std::ops::Range<usize>,
}

/// A command of a line while [`statements_of`] reads it.
struct Open {
    start: usize,
    /// Where a comment starts in it.
    comment: Option<usize>,
    joined: &'static str,
    documents: Vec<Document>,
}

impl Open {
    /// End it at `at`, where `ends` joins the next one (`""` at the end of
    /// the line). `None` where a command is missing: `a && ;`, `a &&` at
    /// the end. A line break after `&&` or `||` goes on with the command,
    /// and a blank line is none.
    fn close(
        &mut self,
        line: &str,
        at: usize,
        ends: &'static str,
        statements: &mut Vec<Statement>,
    ) -> Option<()> {
        let end = self.comment.take().unwrap_or(at);
        let text = &line[self.start..end];
        let head = self.start + (text.len() - text.trim_start().len())
            ..end - (text.len() - text.trim_end().len());
        let joins = matches!(self.joined, "&&" | "||" | "|");
        if head.is_empty() {
            return match ends {
                "\n" => Some(()),
                "" => (!joins).then_some(()),
                _ => None,
            };
        }
        statements.push(Statement {
            head,
            joined: self.joined,
            documents: std::mem::take(&mut self.documents),
        });
        self.joined = ends;
        Some(())
    }
}

/// The commands of `line` that `;`, `&&`, `||`, `|` and line breaks join,
/// outside quotes, comments and here-documents (a `&` and the rest stay
/// in the command). `None` when a quote or here-document does
/// not end, a command is missing, a line of a here-document whose word is
/// not quoted ends in a backslash, or there is a `$'…'`, whose quotes the
/// shell reads otherwise.
fn statements_of(line: &str) -> Option<Vec<Statement>> {
    let bytes = line.as_bytes();
    let mut statements = Vec::new();
    let mut open = Open {
        start: 0,
        comment: None,
        joined: "",
        documents: Vec::new(),
    };
    // The here-documents whose lines start after the next line break:
    // which command and which of its documents, the word that ends it,
    // and whether tabs in front of that word count (`<<-`).
    let mut awaited: Vec<(usize, usize, String, bool)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if open.comment.is_some() && c != b'\n' {
            i += 1;
            continue;
        }
        let ends: &'static str = match c {
            b'\\' => {
                i += 2;
                continue;
            }
            b'\'' => {
                i += line[i + 1..].find('\'')? + 2;
                continue;
            }
            b'"' => {
                i = double_quoted_end(bytes, i)?;
                continue;
            }
            b'$' if bytes.get(i + 1) == Some(&b'\'') => return None,
            b'#' if i == 0
                || bytes[i - 1].is_ascii_whitespace()
                || b";&|(".contains(&bytes[i - 1]) =>
            {
                open.comment = Some(i);
                i += 1;
                continue;
            }
            b'<' if bytes.get(i + 1) == Some(&b'<') => {
                if bytes.get(i + 2) == Some(&b'<') {
                    i += 3;
                    continue;
                }
                let (document, word, dash, next) = heredoc_operator(line, i)?;
                awaited.push((statements.len(), open.documents.len(), word, dash));
                open.documents.push(document);
                i = next;
                continue;
            }
            b';' => ";",
            b'&' if bytes.get(i + 1) == Some(&b'&') => "&&",
            b'|' if bytes.get(i + 1) == Some(&b'|') => "||",
            b'|' if bytes.get(i + 1) == Some(&b'&') => return None,
            b'|' => "|",
            b'\n' => "\n",
            _ => {
                i += 1;
                continue;
            }
        };
        open.close(line, i, ends, &mut statements)?;
        i += ends.len();
        if ends == "\n" {
            for (statement, document, word, dash) in awaited.drain(..) {
                let start = i;
                let quoted = statements[statement].documents[document].quoted;
                loop {
                    let end = line[i..].find('\n').map_or(line.len(), |at| i + at);
                    let text = &line[i..end];
                    // Where the word is not quoted, a line that ends in a
                    // backslash goes on in the next, which then ends
                    // nothing: not followed here.
                    if !quoted && text.ends_with('\\') {
                        return None;
                    }
                    let text = if dash {
                        text.trim_start_matches('\t')
                    } else {
                        text
                    };
                    let last = end == line.len();
                    i = (end + 1).min(line.len());
                    if text == word {
                        statements[statement].documents[document].lines = start..i;
                        break;
                    }
                    if last {
                        return None;
                    }
                }
            }
        }
        open.start = i;
    }
    if !awaited.is_empty() {
        return None;
    }
    open.close(line, line.len(), "", &mut statements)?;
    Some(statements)
}

/// Where the double-quoted text that opens at `at` ends, after its quote.
fn double_quoted_end(bytes: &[u8], at: usize) -> Option<usize> {
    let mut i = at + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

/// The here-document whose `<<` stands at `at`: the document with its
/// lines not yet known, the word that ends it, whether tabs in front of
/// that word count (`<<-`), and where the line goes on. `None` for a word
/// this does not read: none, or one with a `$` or a backtick.
fn heredoc_operator(line: &str, at: usize) -> Option<(Document, String, bool, usize)> {
    let bytes = line.as_bytes();
    let mut i = at + 2;
    let dash = bytes.get(i) == Some(&b'-');
    i += usize::from(dash);
    while matches!(bytes.get(i), Some(b' ' | b'\t')) {
        i += 1;
    }
    let mut word = String::new();
    let mut quoted = false;
    while let Some(&c) = bytes.get(i) {
        match c {
            b'\'' | b'"' => {
                let end = i + 1 + line[i + 1..].find(c as char)?;
                let inner = &line[i + 1..end];
                if c == b'"' && inner.contains(['\\', '$', '`']) {
                    return None;
                }
                word.push_str(inner);
                quoted = true;
                i = end + 1;
            }
            b'\\' => {
                let next = line[i + 1..].chars().next()?;
                word.push(next);
                quoted = true;
                i += 1 + next.len_utf8();
            }
            b'$' | b'`' => return None,
            _ if c.is_ascii_whitespace() || b";&|<>()".contains(&c) => break,
            _ => {
                let next = line[i..].chars().next()?;
                word.push(next);
                i += next.len_utf8();
            }
        }
    }
    if word.is_empty() {
        return None;
    }
    let document = Document {
        operator: at..i,
        quoted,
        lines: 0..0,
    };
    Some((document, word, dash, i))
}

/// The server and the harmless form (`ssh … server true`) of the command
/// at `at` among `statements`, when it is `ssh` that goes as written (see
/// [`ssh_target`]): a name set before is read as its value, and its
/// here-document is its input there, where the shell works out nothing.
fn ssh_statement(
    line: &str,
    statements: &[Statement],
    at: usize,
    folder: &str,
) -> Option<(String, String)> {
    let statement = &statements[at];
    match statement.documents.as_slice() {
        [] => {}
        [document]
            if document.quoted || !line[document.lines.clone()].contains(['$', '`', '\\']) => {}
        _ => return None,
    }
    let values = values_set_before(line, statements, at);
    ssh_target_here(&as_written(line, statement, &values), folder)
}

/// The names the commands before the one at `at` set to a plain value
/// (`H=web1`, `S="ssh -o BatchMode=yes"`) where nothing before them may
/// pass over them (after `;` or a line break, not `&&` or `||`) and not in
/// a pipe (whose commands set nothing for the line), each set nowhere else
/// in `line` and named there only as `$NAME` or `${NAME}`.
fn values_set_before(line: &str, statements: &[Statement], at: usize) -> Vec<(String, String)> {
    statements[..at]
        .iter()
        .enumerate()
        .filter(|(i, statement)| {
            matches!(statement.joined, "" | ";" | "\n") && statements[i + 1].joined != "|"
        })
        .map(|(_, statement)| statement)
        .filter(|statement| statement.documents.is_empty())
        .filter_map(|statement| plain_assignment(&line[statement.head.clone()]))
        .filter(|(name, _)| named_once(line, name))
        .collect()
}

/// `NAME=VALUE` as a command of its own, VALUE plain: letters, digits and
/// `._-/@:%,=+`, in quotes with spaces and tabs as well. Never a setting
/// of the shell's own ([`shell_setting`]).
fn plain_assignment(head: &str) -> Option<(String, String)> {
    let (name, value) = head.split_once('=')?;
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-/@:%,=+".contains(c);
    let value = match value.as_bytes().first() {
        Some(&quote @ (b'\'' | b'"')) => {
            let inner = value[1..].strip_suffix(quote as char)?;
            inner
                .chars()
                .all(|c| plain(c) || c == ' ' || c == '\t')
                .then_some(inner)?
        }
        _ => value.chars().all(plain).then_some(value)?,
    };
    (is_name(name) && !shell_setting(name) && !value.trim().is_empty())
        .then(|| (name.to_string(), value.to_string()))
}

fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Whether `name` stands in `line` once without a `$` in front (where it
/// is set), and otherwise only as `$NAME` or `${NAME}`.
fn named_once(line: &str, name: &str) -> bool {
    let word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let bare = line
        .match_indices(name)
        .filter(|(at, _)| {
            let before = line[..*at].chars().next_back();
            let after = line[at + name.len()..].chars().next();
            !before.is_some_and(word) && !after.is_some_and(word)
        })
        .filter(|(at, _)| !line[..*at].ends_with('$') && !line[..*at].ends_with("${"))
        .count();
    bare == 1
}

/// A variable of the shell's own, or one the programs it starts read:
/// setting it may change which `ssh` runs or how a line is read.
fn shell_setting(name: &str) -> bool {
    matches!(
        name,
        "PATH"
            | "IFS"
            | "CDPATH"
            | "HOME"
            | "ENV"
            | "SHELLOPTS"
            | "GLOBIGNORE"
            | "PS4"
            | "PROMPT_COMMAND"
            | "POSIXLY_CORRECT"
    ) || ["BASH", "LD_", "SSH_"]
        .iter()
        .any(|start| name.starts_with(start))
}

/// The commands that change how the shell finds or runs another, or make
/// a line more than one command after another.
const SHELL_STATE: [&str; 34] = [
    "alias", "unalias", "hash", "enable", "trap", "source", ".", "eval", "exec", "builtin",
    "command", "function", "declare", "typeset", "export", "readonly", "local", "shopt", "unset",
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "select", "coproc", "!",
];

/// Whether a command beside `ssh` in a line leaves how the shell finds
/// and runs that `ssh` as it was, and the line one command after
/// another: no function, alias, compound command or substitution, no
/// setting of the shell's own (`PATH=…`, `IFS=…`), no `set` but `-e`,
/// `-u`, `-x` and `-o pipefail`. What it does itself is for the policy to
/// judge.
fn stands_aside(head: &str) -> bool {
    let bytes = head.as_bytes();
    let mut quote = None;
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        match quote {
            Some(b'\'') if c == b'\'' => quote = None,
            Some(b'\'') => {}
            Some(_) if c == b'\\' => i += 1,
            Some(_) if c == b'"' => quote = None,
            Some(_) if c == b'`' || c == b'$' && bytes.get(i + 1) == Some(&b'(') => return false,
            Some(_) => {}
            None if c == b'\\' => i += 1,
            None if c == b'\'' || c == b'"' => quote = Some(c),
            None if b"(){}`".contains(&c) => return false,
            None => {}
        }
        i += 1;
    }
    let assigned = |word: &&str| {
        word.split_once('=')
            .is_some_and(|(name, _)| is_name(name.strip_suffix('+').unwrap_or(name)))
    };
    let words: Vec<&str> = head.split_whitespace().collect();
    if words.iter().copied().take_while(assigned).any(|word| {
        let name = word.split_once('=').map_or("", |(name, _)| name);
        shell_setting(name.strip_suffix('+').unwrap_or(name))
    }) {
        return false;
    }
    let mut rest = words.iter().copied().skip_while(assigned);
    match rest.next().map(|word| word.trim_matches(['\'', '"'])) {
        None => true,
        Some("set") => rest.all(|word| {
            word == "pipefail"
                || word.len() > 1
                    && word.starts_with(['-', '+'])
                    && word[1..].chars().all(|c| "euxo".contains(c))
        }),
        Some(program) => !SHELL_STATE.contains(&program),
    }
}

/// The words of `statement` as the shell gives them to `ssh` (for
/// [`ssh_target_here`]): its here-document's `<<WORD` left out, a line
/// that goes on after a backslash joined, and `$NAME` or `${NAME}` outside
/// single quotes read as one of `values`.
fn as_written(line: &str, statement: &Statement, values: &[(String, String)]) -> String {
    let bytes = line.as_bytes();
    let head = statement.head.clone();
    let mut out = String::new();
    let mut quote: Option<u8> = None;
    let mut i = head.start;
    while i < head.end {
        if let Some(document) = statement.documents.iter().find(|d| d.operator.start == i) {
            out.push(' ');
            i = document.operator.end;
            continue;
        }
        let c = bytes[i];
        match (quote, c) {
            (Some(b'\''), b'\'') | (Some(b'"'), b'"') => quote = None,
            (Some(b'\''), _) => {}
            (None, b'\'' | b'"') => quote = Some(c),
            (None, b'\\') if bytes.get(i + 1) == Some(&b'\n') => {
                out.push_str("  ");
                i += 2;
                continue;
            }
            (_, b'\\') => {
                let next = line[i + 1..].chars().next().map_or(0, char::len_utf8);
                let end = (i + 1 + next).min(head.end);
                out.push_str(&line[i..end]);
                i = end;
                continue;
            }
            (_, b'$') => {
                if let Some((value, used)) = value_at(&line[i..head.end], values) {
                    out.push_str(value);
                    i += used;
                    continue;
                }
            }
            _ => {}
        }
        let len = line[i..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&line[i..i + len]);
        i += len;
    }
    out
}

/// The value of the `$NAME` or `${NAME}` that `text` starts with, and how
/// long that is, for a name among `values`.
fn value_at<'a>(text: &str, values: &'a [(String, String)]) -> Option<(&'a str, usize)> {
    let rest = text.strip_prefix('$')?;
    values.iter().find_map(|(name, value)| {
        if let Some(after) = rest
            .strip_prefix('{')
            .and_then(|r| r.strip_prefix(name.as_str()))
            && after.starts_with('}')
        {
            return Some((value.as_str(), name.len() + 3));
        }
        let after = rest.strip_prefix(name.as_str())?;
        (!after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some((value.as_str(), name.len() + 1))
    })
}

/// `line` with each range of `edits` replaced by its text.
fn with_edits(line: &str, mut edits: Vec<(std::ops::Range<usize>, String)>) -> String {
    edits.sort_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(line.len());
    let mut at = 0;
    for (range, text) in edits {
        out.push_str(&line[at..range.start.max(at)]);
        out.push_str(&text);
        at = at.max(range.end);
    }
    out.push_str(&line[at..]);
    out
}

/// A word of a command, with where it starts (see [`local_words`]).
type Word = (usize, String);

/// The program `timeout` runs and its words: past `timeout`'s own options
/// and the duration. `None` for an option it does not know.
fn past_timeout(words: &[Word]) -> Option<(&Word, &[Word])> {
    let mut at = 0;
    while let Some((_, word)) = words.get(at) {
        match word.as_str() {
            "-s" | "-k" | "--signal" | "--kill-after" => at += 2,
            "--foreground" | "--preserve-status" | "-v" | "--verbose" => at += 1,
            _ if word.starts_with("--signal=") || word.starts_with("--kill-after=") => at += 1,
            _ if word.starts_with('-') => return None,
            _ => break,
        }
    }
    let duration = &words.get(at)?.1;
    let number = duration.trim_end_matches(['s', 'm', 'h', 'd']);
    if number.is_empty() || !number.chars().all(|c| c.is_ascii_digit() || c == '.') {
        return None;
    }
    let (program, rest) = words.get(at + 1..)?.split_first()?;
    Some((program, rest))
}

/// The modules of `ansible` that run their arguments as a command there.
const ANSIBLE_COMMANDS: [&str; 3] = ["shell", "command", "raw"];

/// [`ssh_target`] for `ansible HOSTS -m shell -a COMMAND` (the words after
/// `ansible`): `ansible HOSTS` with the inventory, login, limit and `-b`
/// it gives, and the same call with `true` for its command. Only the
/// options named here: any other (`-e`, `-c local`, `--ssh-common-args`,
/// `--tree`) may run or write something here, or pick another machine.
fn ansible_target(words: &[Word], folder: &str) -> Option<(String, String)> {
    let mut hosts: Option<&str> = None;
    let mut module = "command";
    let mut code = false;
    let mut target = Vec::new();
    let mut at = 0;
    while let Some((_, word)) = words.get(at) {
        let value = words.get(at + 1).map(|(_, value)| value.as_str());
        match word.as_str() {
            "-m" | "--module-name" => module = value?,
            "-a" | "--args" => code = value.is_some(),
            "-i" | "--inventory" | "-u" | "--user" | "-l" | "--limit" | "--become-user" => {
                target.push(format!("{word} {}", crate::shell_word(value?)));
            }
            "-f" | "--forks" | "-T" | "--timeout" => {
                value?;
            }
            "-b" | "--become" => {
                target.push(word.clone());
                at += 1;
                continue;
            }
            "-o" | "--one-line" | "-v" | "-vv" | "-vvv" => {
                at += 1;
                continue;
            }
            _ if word.starts_with('-') || hosts.is_some() => return None,
            _ => {
                hosts = Some(word);
                at += 1;
                continue;
            }
        }
        at += 2;
    }
    let module = module.rsplit('.').next().unwrap_or(module);
    if !code || !ANSIBLE_COMMANDS.contains(&module) {
        return None;
    }
    let target = std::iter::once(format!("ansible {}", crate::shell_word(hosts?)))
        .chain(target)
        .collect::<Vec<_>>()
        .join(" ");
    let harmless = format!("{target} -m command -a true");
    let guard = PathGuard::process_default().with_workspace(folder);
    if Policy::default().with_guard(guard).evaluate(&harmless).tier >= Tier::Confirm {
        return None;
    }
    Some((target, harmless))
}

/// [`ssh_target`] for one command: the server, and the same `ssh` with
/// `true` for its command.
fn ssh_target_here(command: &str, folder: &str) -> Option<(String, String)> {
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
    // `timeout 60 ssh …`: only how long it may take.
    let (program, rest) = match program.1.as_str() {
        "timeout" => past_timeout(rest)?,
        _ => (program, rest),
    };
    if program.1 == "ansible" {
        return ansible_target(rest, folder);
    }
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
    let target = std::iter::once(destination.clone())
        .chain(target)
        .collect::<Vec<_>>()
        .join(" ");
    Some((target, harmless))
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

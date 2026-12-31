//! "Allow for this session": what a person granted for the rest of a
//! conversation, what each grant covers, and how long it lasts.
//!
//! Every surface keeps one [`SessionAllows`] per conversation and asks it
//! three things: what the session option would cover for a prompt
//! ([`SessionAllows::offer`]), to keep a grant ([`SessionAllows::remember`]),
//! and whether a later call is covered ([`SessionAllows::covered`]).
//!
//! As upstream does it: a grant for a dangerous call is kept under its
//! danger, and a later call with that danger is covered for the rest of
//! the session, wherever it works (in any folder, behind `sudo`, `ssh`,
//! `xargs` or an interpreter), whatever else it does.
//!
//! - A shell command (or input to a background process) is kept under its
//!   first danger, without what it runs inside: "recursive delete",
//!   "reading credentials" (reading any secret store), "writing
//!   credentials". Mail it sends or deletes for good as well (see
//!   [`crate::mail`]) must be granted too. A command not read to the end
//!   is asked about every time.
//! - Any other call a person must approve is kept under its tool and the
//!   reason it asks.
//! - A payment card filled into a page, and a local file handed to an
//!   untrusted MCP server, are asked about every time.
//!
//! A call that is not dangerous is kept as it always was: a shell command
//! is its exact text in its folder, most tools are covered as a whole.
//! A grant lasts until the session ends, unless `dangerous_session_minutes`
//! sets a limit for dangerous calls ([`configure`]).
//!
//! What the policy refuses is never asked about, so never granted.
//!
//! A surface whose conversations go on after a restart of the process
//! (the chat gateways) keeps their grants with a [`KeepsGrants`].

use crate::{EVERY_TIME, MUST_APPROVE, Prompt, UNREADABLE};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};

/// How long a grant for a dangerous call lasts unless set otherwise: until
/// the session ends, as upstream.
static LIMIT: RwLock<Option<Duration>> = RwLock::new(None);

/// How long a grant for a dangerous call lasts in this process, from its
/// settings (`dangerous_session_minutes`); `None`: until the session ends.
/// Read when a grant is given.
pub fn configure(limit: Option<Duration>) {
    if let Ok(mut configured) = LIMIT.write() {
        *configured = limit;
    }
}

/// What "allow for this session" would grant, as every surface says it
/// after the word "allow": "recursive delete for the rest of the
/// session", or "for this session (30 min): recursive delete" where
/// `dangerous_session_minutes` sets a limit.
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

/// Keeps the grants of one conversation where a restart does not lose
/// them. A grant is known by its kind ([`SessionAllows::kinds`]), which can
/// hold a whole command: a keeper stores a digest of it, never the text.
pub trait KeepsGrants: std::fmt::Debug + Send + Sync {
    /// Keep the grant for `kind`, given at `given`, until `ends` (`None`:
    /// until the session ends).
    fn keep(&self, kind: &str, given: SystemTime, ends: Option<SystemTime>);
    /// The grant kept for `kind`: when it was given, and when it ends.
    fn kept(&self, kind: &str) -> Option<(SystemTime, Option<SystemTime>)>;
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
    /// Where the grants are kept as well, when a restart is not to lose
    /// them.
    keeper: Option<Arc<dyn KeepsGrants>>,
}

impl SessionAllows {
    /// A store whose grants `keeper` keeps too: what it kept before counts
    /// here, and so does what it is given later by another hand (a late
    /// answer).
    pub fn kept_by(keeper: Arc<dyn KeepsGrants>) -> Self {
        Self {
            keeper: Some(keeper),
            ..Self::default()
        }
    }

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
            .unwrap_or_else(|| LIMIT.read().map(|limit| *limit).unwrap_or(None))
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
        let holds = |times: &Option<(SystemTime, SystemTime)>| {
            times.is_none_or(|(given, ends)| given <= now && now < ends)
        };
        grants.retain(|_, times| holds(times));
        // Not known here: kept from before a restart, or given since by a
        // late answer. A limit set in between counts for it too.
        if let Some(keeper) = &self.keeper {
            let limit = self.limit(prompt);
            for key in &kind.keys {
                if !grants.contains_key(key)
                    && let Some((given, ends)) = keeper.kept(key)
                {
                    let ends = [ends, limit.map(|limit| given + limit)];
                    let times = ends.into_iter().flatten().min().map(|ends| (given, ends));
                    if holds(&times) {
                        grants.insert(key.clone(), times);
                    }
                }
            }
        }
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
        left(&kind.keys)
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
                    if let Some(keeper) = &self.keeper {
                        keeper.keep(&key, now, times.map(|(_, ends)| ends));
                    }
                    grants.insert(key, times);
                }
                true
            }
            _ => false,
        }
    }

    /// What a grant for `prompt` is kept under (every one of them); `None`
    /// where none is offered.
    pub fn kinds(prompt: &Prompt) -> Option<Vec<String>> {
        Some(kind(prompt)?.keys)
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

/// The tools whose dangerous calls are commands the policy judged: a
/// shell command, and input to a background process.
const SHELL_TOOLS: [&str; 2] = ["bash", "process_manage"];

/// What the policy says a dangerous shell command (or input to a
/// background process) does: its dangers, `; ` between them. `None` for
/// any other prompt.
pub(crate) fn dangers(prompt: &Prompt) -> Option<&str> {
    let why = why(prompt);
    why.strip_suffix(MUST_APPROVE)
        .filter(|_| why.starts_with("dangerous"))
        .and_then(|said| said.split_once(": "))
        .map(|(_, said)| said)
}

/// Whether a dangerous call is a person's to answer in every approval
/// mode: the `yolo` mode, which runs dangerous commands without asking,
/// leaves it to a person (and with nobody to ask it is refused).
///
/// `yolo` is for the commands the policy calls dangerous: recursive
/// deletes, hard resets, reading a secret store and the like, what a
/// person could have allowed for the session. A person's in every mode:
/// - a command not read to the end (no grant covers it either);
/// - every change to Oscar's own security posture (see
///   [`crate::oscar_self`]): a mode chosen for the work does not hand the
///   model Oscar's own settings;
/// - any call of another tool that needs a person, which is the tool's
///   own check and no judgement of a command: a payment card filled into
///   a page, a tool of an MCP server marked untrusted, a local file
///   handed to one.
pub fn person_only(prompt: &Prompt) -> bool {
    if !prompt.dangerous {
        return false;
    }
    let command = SHELL_TOOLS.contains(&prompt.tool.as_str())
        && dangers(prompt).is_some_and(|said| first_danger(said).is_some());
    !command
        || kind(prompt).is_none()
        || prompt.detail.contains(crate::oscar_self::TOOL_SHELL_VAR)
        || crate::oscar_self::named_in(&prompt.phrase)
}

/// What a grant covers: what it is kept under (a later call is covered
/// when every one of them is granted), and how the prompt says it.
struct Kind {
    keys: Vec<String>,
    covers: String,
}

/// How an argument names a local file to send with an MCP call.
const LOCAL_FILE: &str = "oscar-file+";

/// The kind a grant for `prompt` is kept under (see the module notes).
/// `None`: no grant is offered and none covers it.
fn kind(prompt: &Prompt) -> Option<Kind> {
    if !prompt.dangerous {
        return Some(ordinary(prompt));
    }
    if prompt.tool == "browser_vault" || prompt.detail.contains(LOCAL_FILE) {
        return None;
    }
    let why = why(prompt);
    // A shell command, or input to a background process: its danger.
    if let Some(said) = dangers(prompt) {
        let danger = first_danger(said)?;
        // Mail counts beside the first danger: who allowed "recursive
        // delete" has said nothing about a mail the same line sends.
        let mail = crate::mail::among(said)
            .into_iter()
            .filter(|what| *what != danger);
        let all: Vec<&str> = [danger.as_str()].into_iter().chain(mail).collect();
        return Some(Kind {
            keys: all
                .iter()
                .map(|danger| format!("dangerous\u{0}kind\u{0}{danger}"))
                .collect(),
            covers: all.join(" and "),
        });
    }
    // Anything else: the tool, for the reason it asks (a tool of an
    // untrusted MCP server asks for one reason whatever the arguments).
    Some(Kind {
        keys: vec![format!("dangerous\u{0}{}\u{0}{why}", prompt.tool)],
        covers: format!("calls of {}", prompt.tool),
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

/// The first danger the policy names in `said` (its dangers, `; ` between
/// them), without what runs it: `ssh runs a dangerous command on the other
/// side: recursive delete; …` is "recursive delete". The steps the policy
/// names beside a danger that are not dangerous themselves (`cp can modify
/// state`) are passed over. `None`: a command not read to the end.
fn first_danger(said: &str) -> Option<String> {
    if crate::kind_of(said) == UNREADABLE {
        return None;
    }
    let mut first = None;
    for part in said.split("; ") {
        let mut part = part;
        while let Some(inner) = inside(part) {
            part = inner;
        }
        first.get_or_insert(part);
        if !ordinary_step(part) {
            return Some(secrets(&crate::kind_of(part)));
        }
    }
    first.map(|part| secrets(&crate::kind_of(part)))
}

/// What a danger the policy names around another runs (`sudo`, `ssh`,
/// `docker exec`, `xargs`, an interpreter, a substitution: `… runs a
/// dangerous command …: <it>`).
fn inside(part: &str) -> Option<&str> {
    const AROUND: [&str; 5] = [
        "inside a substitution",
        "is an alias of this line",
        "it is fed",
        "eval runs",
        "forms a command",
    ];
    let mut from = 0;
    while let Some(at) = part[from..].find(": ") {
        let at = from + at;
        let before = &part[..at];
        if before.contains("a dangerous command")
            || before.contains("a destructive command")
            || AROUND.iter().any(|end| before.ends_with(end))
        {
            return Some(&part[at + 2..]);
        }
        from = at + 2;
    }
    None
}

/// A step the policy names beside a danger that is not one itself.
fn ordinary_step(part: &str) -> bool {
    const STEPS: [&str; 6] = [
        "command substitution",
        "process substitution",
        "sets a variable",
        "redirect writes a file",
        "pipeline: output feeds another command",
        "discarded or duplicated output",
    ];
    STEPS.contains(&part)
        || part.starts_with("unrecognised program ")
        || part.ends_with(" can modify state")
        || part.ends_with(" wraps another program")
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
    }
}

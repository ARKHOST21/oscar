//! `oscar batch <prompts.jsonl> --out <dir>`: many prompts, nobody watching.
//!
//! Each line of the input is a prompt: a JSON object (`{"id": "a1",
//! "prompt": "…"}`; `task`, `input` or `text` work as `prompt`) or a JSON
//! string. A line without an id gets its line number. Every prompt runs as
//! its own session, in its own empty temporary workspace (the real one only
//! with `--workspace`, given explicitly), with up to `--workers` at a time.
//!
//! Results go to `<dir>/results.jsonl`, one line per prompt as it finishes:
//! the id, the outcome (`done`, `refused`: a call needed an approval nobody
//! could give, `error`), the answer, the conversation, the tool calls, the
//! tokens and cost. Running the same command again skips the prompts that
//! already have a result (`--retry-failed` runs the errors again), so a
//! batch that was stopped carries on where it was. `<dir>/summary.json` says
//! how it went.
//!
//! A line may carry two shell commands of its author: `setup`, run in the
//! prompt's workspace before the turn (it makes the task's files), and
//! `check`, run there after it: exit status 0 means the task was solved
//! (`passed` in the result). They are the user's own commands, run like `!`
//! commands in the chats (`shell_mode`): on this machine, outside the
//! approval gate and the sandbox, never seen or written by the model. Each
//! is over when its shell exits; what it left running is stopped then, as
//! it is at its time limit and when the batch is stopped.
//!
//! Unattended, so: approvals are `never` (every call that needs approval is
//! refused) unless `--approve auto` is given (then what is not dangerous
//! runs, written to the audit log); dangerous commands are always refused,
//! as nobody is there. Tools that need a person (`clarify`) are not offered,
//! and memory is left out unless `--toolsets` names it, so a batch does not
//! write to what Oscar remembers about you.

use crate::{Agent, AgentEvent, ApproveMode, Approver, Cfg, Decision, SessionWriter, Store};
use crate::{ToolContext, toolsets};
use anyhow::{Result, anyhow, bail};
use futures_util::StreamExt;
use oscar_core::Message;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The most prompts that run at the same time.
pub const MAX_WORKERS: usize = 16;

/// The model calls one prompt may make when nothing else is set.
const DEFAULT_MAX_TURNS: usize = 50;

/// A line's `setup` or `check` is stopped after this long when the line
/// gives no limit of its own (`setup_timeout`, `check_timeout`).
const STEP_TIMEOUT: Duration = Duration::from_secs(120);

/// The longest limit a line may give, in seconds (a day).
const MAX_STEP_SECS: u64 = 86_400;

/// How much of what a `setup` or `check` printed a result keeps: its last
/// this many characters.
const STEP_OUTPUT_CHARS: usize = 4_000;

/// How much of it is held while the command runs: the last this many bytes
/// of its output and of its errors (up to twice that in between), so a
/// command that prints without end does not use up the memory.
const STEP_KEPT_BYTES: usize = 256 * 1024;

/// How long the rest of a command's output is waited for once the command
/// is over and what it started has been stopped.
const STEP_OUTPUT_WAIT: Duration = Duration::from_secs(2);

#[derive(clap::Args, Debug)]
pub(crate) struct BatchArgs {
    /// The prompts: JSON lines, each `{"id": …, "prompt": …}` or a string.
    pub prompts: PathBuf,
    /// Where results go (`results.jsonl`, `summary.json`); created if
    /// missing. Running again with the same folder resumes.
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
    /// How many prompts run at the same time (1-16).
    #[arg(long, default_value_t = 1, value_name = "N")]
    pub workers: usize,
    /// Run again the prompts whose earlier result was an error.
    #[arg(long)]
    pub retry_failed: bool,
    /// Keep each prompt's workspace in `<out>/workspaces/<id>` instead of
    /// removing it.
    #[arg(long)]
    pub keep_workspaces: bool,
    /// Offer only these tools or groups (comma-separated, e.g.
    /// `files,shell,web`).
    #[arg(
        long = "toolsets",
        short = 't',
        visible_alias = "tools",
        value_name = "LIST"
    )]
    pub tools: Option<String>,
    /// Do not offer these tools or groups (memory is left out unless
    /// --toolsets names what to offer).
    #[arg(long, value_name = "LIST")]
    pub no_tools: Option<String>,
}

/// One prompt of the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Item {
    pub id: String,
    pub prompt: String,
    /// The line it came from (1-based).
    pub line: usize,
    /// Run in the workspace before the turn.
    pub setup: Option<Step>,
    /// Run in the workspace after the turn: exit status 0 is a pass.
    pub check: Option<Step>,
}

/// A shell command of the prompts file's author, run in a prompt's
/// workspace: its `setup` or its `check`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Step {
    pub command: String,
    /// It is stopped after this long.
    pub timeout: Duration,
}

/// The `name` command (`setup`, `check`) of a prompt line, with its time
/// limit (`<name>_timeout`, in seconds).
fn read_step(
    map: &serde_json::Map<String, Value>,
    name: &str,
    line: usize,
) -> Result<Option<Step>, String> {
    let key = format!("{name}_timeout");
    let command = match map.get(name) {
        // A limit for a command that is not there is a mistake in the line
        // (a misspelt `check` would leave the prompt unchecked without a
        // word).
        None | Some(Value::Null) => {
            return match map.get(&key) {
                None | Some(Value::Null) => Ok(None),
                Some(_) => Err(format!("line {line}: \"{key}\" without \"{name}\"")),
            };
        }
        // The shell exits 0 on an empty command: a check that always
        // passes.
        Some(Value::String(s)) if s.trim().is_empty() => {
            return Err(format!("line {line}: \"{name}\" is empty"));
        }
        Some(Value::String(s)) => s.clone(),
        Some(_) => return Err(format!("line {line}: \"{name}\" must be a shell command")),
    };
    let timeout = match map.get(&key) {
        None | Some(Value::Null) => STEP_TIMEOUT,
        Some(value) => match value.as_u64() {
            Some(secs) if (1..=MAX_STEP_SECS).contains(&secs) => Duration::from_secs(secs),
            _ => {
                return Err(format!(
                    "line {line}: \"{key}\" must be a whole number of seconds, 1 to \
                     {MAX_STEP_SECS}"
                ));
            }
        },
    };
    Ok(Some(Step { command, timeout }))
}

/// Read the prompts: one per non-empty line; ids must be unique.
pub(crate) fn read_items(text: &str) -> Result<Vec<Item>, String> {
    let mut items = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let raw = raw.trim();
        if raw.is_empty() || raw.starts_with("//") {
            continue;
        }
        let value: Value = serde_json::from_str(raw)
            .map_err(|e| format!("line {line}: not JSON ({e}); write {{\"prompt\": \"…\"}}"))?;
        let (mut setup, mut check) = (None, None);
        let (id, prompt) = match &value {
            Value::String(prompt) => (None, prompt.clone()),
            Value::Object(map) => {
                let prompt = ["prompt", "task", "input", "text"]
                    .iter()
                    .find_map(|k| map.get(*k).and_then(Value::as_str))
                    .ok_or_else(|| format!("line {line}: no \"prompt\""))?
                    .to_string();
                let id = match map.get("id") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.trim().to_string()),
                    Some(Value::Number(n)) => Some(n.to_string()),
                    Some(_) => return Err(format!("line {line}: \"id\" must be text or a number")),
                };
                setup = read_step(map, "setup", line)?;
                check = read_step(map, "check", line)?;
                (id, prompt)
            }
            _ => return Err(format!("line {line}: a prompt is an object or a string")),
        };
        if prompt.trim().is_empty() {
            return Err(format!("line {line}: the prompt is empty"));
        }
        let id = id
            .filter(|i| !i.is_empty())
            .unwrap_or_else(|| line.to_string());
        if id.len() > 128 || id.chars().any(|c| c.is_control()) {
            return Err(format!(
                "line {line}: the id is too long or has control characters"
            ));
        }
        if !seen.insert(id.clone()) {
            return Err(format!("line {line}: the id `{id}` is used twice"));
        }
        items.push(Item {
            id,
            prompt,
            line,
            setup,
            check,
        });
    }
    if items.is_empty() {
        return Err("no prompts in the file".into());
    }
    Ok(items)
}

/// The ids that already have a result to keep: everything recorded, except
/// errors when they are to run again. A check that failed is a result like
/// any other (its outcome is the turn's), not an error.
pub(crate) fn finished_ids(results: &str, retry_failed: bool) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in results.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let Some(id) = value["id"].as_str() else {
            continue;
        };
        if retry_failed && value["outcome"] == "error" {
            out.remove(id);
        } else {
            out.insert(id.to_string());
        }
    }
    out
}

/// A name safe for a folder: letters, digits, `-`, `_` and `.`.
fn folder_name(id: &str) -> String {
    let clean: String = id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_matches('.').to_string();
    if clean.is_empty() {
        "prompt".into()
    } else {
        clean
    }
}

/// The approval mode a batch runs with: `never`, unless `--approve auto` or
/// `--approve yolo` (`--yolo`) was given on the command line (the
/// configured `approve` does not count).
pub(crate) fn batch_mode(mode: ApproveMode, given: bool) -> Result<ApproveMode, String> {
    if !given {
        return Ok(ApproveMode::Never);
    }
    match mode {
        ApproveMode::Never | ApproveMode::Auto | ApproveMode::Yolo => Ok(mode),
        other => Err(format!(
            "a batch runs unattended: --approve never (the default), auto or yolo, not {}",
            crate::live::mode_name(other)
        )),
    }
}

/// Approvals with nobody there: under `auto` what is not dangerous runs
/// (written to the audit log), everything else is refused at once.
struct Unattended {
    mode: ApproveMode,
    audit: PathBuf,
    session: String,
    refused: Mutex<Vec<String>>,
}

impl Unattended {
    fn refuse(&self, prompt: &oscar_core::ApprovalPrompt, why: &str) -> Decision {
        let first = prompt.detail.lines().next().unwrap_or("").trim();
        let what: String = first.chars().take(120).collect();
        if let Ok(mut list) = self.refused.lock() {
            list.push(format!("{}: {what} ({why})", prompt.tool));
        }
        Decision::Deny(format!(
            "{why}: nobody is attached to this run (a batch, or a prompt sent over MCP). Do not \
             retry it; find a way that needs no approval, or say in your answer what you would \
             have needed."
        ))
    }
}

#[async_trait::async_trait]
impl Approver for Unattended {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        if prompt.dangerous {
            return self.refuse(prompt, "dangerous command refused");
        }
        match self.mode {
            // Yolo is auto here: the guard in front decides what it adds.
            ApproveMode::Auto | ApproveMode::Yolo => {
                match crate::audit_auto(&self.audit, &self.session, prompt) {
                    Ok(()) => Decision::Allow,
                    Err(e) => self.refuse(prompt, &format!("the audit log is unavailable ({e})")),
                }
            }
            _ => self.refuse(prompt, "needs approval (approvals: never)"),
        }
    }
}

/// How a `setup` or `check` went.
#[derive(Debug)]
struct StepRun {
    /// Its exit status; none when it was stopped at its limit or could not
    /// be started.
    status: Option<i32>,
    timed_out: bool,
    took: Duration,
    /// What it printed: its output, then its errors (the end of each when
    /// there was more than is held).
    output: String,
    /// The characters that came before `output` and were not held.
    left_out: usize,
    /// Why it could not be started.
    error: Option<String>,
}

impl StepRun {
    fn ok(&self) -> bool {
        self.status == Some(0)
    }

    /// How it ended, in a few words.
    fn said(&self, step: &Step) -> String {
        match (&self.error, self.status) {
            (Some(why), _) => why.clone(),
            (None, Some(code)) => format!("exit status {code}"),
            (None, None) => format!("timed out after {}s", step.timeout.as_secs()),
        }
    }

    /// As a result line records it: redacted, the output's end.
    fn json(&self) -> Value {
        let mut out = json!({
            "exit_status": self.status,
            "timed_out": self.timed_out,
            "duration_ms": self.took.as_millis() as u64,
            "output": tail(
                &oscar_core::redact(self.output.trim_end()),
                STEP_OUTPUT_CHARS,
                self.left_out,
            ),
        });
        if let Some(why) = &self.error {
            out["error"] = json!(oscar_core::redact(why));
        }
        out
    }
}

/// The end of `text`: at most `max` characters, with a note of what is left
/// out (`before` characters were left out already).
fn tail(text: &str, max: usize, before: usize) -> String {
    let count = text.chars().count();
    if before == 0 && count <= max {
        return text.to_string();
    }
    let over = count.saturating_sub(max);
    let kept: String = text.chars().skip(over).collect();
    format!(
        "[… the first {} characters are not shown …]\n{kept}",
        before + over
    )
}

/// What a pipe of a `setup` or `check` delivered: its end, and how many
/// characters came before it.
#[derive(Debug, Default)]
struct Printed {
    bytes: Vec<u8>,
    /// Characters dropped from the start.
    dropped: usize,
}

impl Printed {
    fn push(&mut self, chunk: &[u8]) {
        self.bytes.extend_from_slice(chunk);
        if self.bytes.len() <= 2 * STEP_KEPT_BYTES {
            return;
        }
        let mut cut = self.bytes.len() - STEP_KEPT_BYTES;
        // Not inside a character.
        while self.bytes.get(cut).is_some_and(|b| b & 0xC0 == 0x80) {
            cut += 1;
        }
        self.dropped += self.bytes[..cut]
            .iter()
            .filter(|b| *b & 0xC0 != 0x80)
            .count();
        self.bytes.drain(..cut);
    }

    /// As text, and the characters left out before it. After a cut the
    /// text starts with the next line: the rest of a line could be the
    /// rest of a key, which redaction would not know.
    fn text(&self) -> (String, usize) {
        let text = String::from_utf8_lossy(&self.bytes);
        if self.dropped == 0 {
            return (text.into_owned(), 0);
        }
        match text.split_once('\n') {
            Some((rest, text)) => (text.to_string(), self.dropped + rest.chars().count() + 1),
            None => (String::new(), self.dropped + text.chars().count()),
        }
    }
}

/// Read a pipe of a `setup` or `check` as it comes, until it closes.
fn keep<R>(pipe: Option<R>) -> (Arc<Mutex<Printed>>, tokio::task::JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    use tokio::io::AsyncReadExt;
    let printed = Arc::new(Mutex::new(Printed::default()));
    let into = printed.clone();
    let reading = tokio::spawn(async move {
        let Some(mut pipe) = pipe else {
            return;
        };
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut all) = into.lock() {
                        all.push(&chunk[..n]);
                    }
                }
            }
        }
    });
    (printed, reading)
}

/// Stop a process group: a `setup` or `check` and everything it started.
fn stop_group(group: u32) {
    if let Ok(raw) = i32::try_from(group)
        && raw > 0
        && let Some(pid) = rustix::process::Pid::from_raw(raw)
    {
        let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
    }
}

/// The `setup` and `check` commands running now. Each has a process group
/// of its own, which a Ctrl-C in the terminal does not reach: stopping the
/// batch stops them here, so that none runs on, with no limit, after the
/// batch has gone.
struct Steps {
    /// The batch is being stopped.
    stopped: Arc<AtomicBool>,
    groups: Mutex<Vec<u32>>,
}

impl Steps {
    fn new(stopped: Arc<AtomicBool>) -> Self {
        Self {
            stopped,
            groups: Mutex::default(),
        }
    }

    fn stopped(&self) -> bool {
        self.stopped.load(Ordering::Relaxed)
    }

    /// A command started. One that starts while the batch is being stopped
    /// is stopped at once: listed first, so either this or [`Self::stop`]
    /// finds it.
    fn started(&self, group: u32) {
        if let Ok(mut groups) = self.groups.lock() {
            groups.push(group);
        }
        if self.stopped() {
            stop_group(group);
        }
    }

    fn ended(&self, group: u32) {
        if let Ok(mut groups) = self.groups.lock() {
            groups.retain(|g| *g != group);
        }
    }

    /// Stop every running one (after `stopped` was set).
    fn stop(&self) {
        if let Ok(groups) = self.groups.lock() {
            for group in groups.iter() {
                stop_group(*group);
            }
        }
    }
}

/// Run a `setup` or `check` in `shell` (the prompt's workspace). It is over
/// when its shell exits, and that exit status is what counts; whatever it
/// started and left running is stopped then, as at its time limit and when
/// the batch is stopped. So a command that leaves a server running is not
/// waited for until its limit, and nothing of it outlives the prompt.
async fn run_step(shell: &oscar_tools::host::HostShell, step: &Step, steps: &Steps) -> StepRun {
    let clock = std::time::Instant::now();
    let mut run = StepRun {
        status: None,
        timed_out: false,
        took: Duration::ZERO,
        output: String::new(),
        left_out: 0,
        error: None,
    };
    let mut child = match shell.spawn_attached_script(&step.command, &step.command) {
        Ok(child) => child,
        Err(why) => {
            run.took = clock.elapsed();
            run.error = Some(why);
            return run;
        }
    };
    // Nothing is typed to it: its input ends at once.
    drop(child.stdin.take());
    let group = child.id();
    let (stdout, mut stdout_read) = keep(child.stdout.take());
    let (stderr, mut stderr_read) = keep(child.stderr.take());
    if let Some(group) = group {
        steps.started(group);
    }
    let waited = tokio::time::timeout(step.timeout, child.wait()).await;
    run.took = clock.elapsed();
    if let Some(group) = group {
        stop_group(group);
        steps.ended(group);
    }
    // The rest of what it wrote. A pipe still open after that is held by
    // something that left the group: it is not waited for.
    let _ = tokio::time::timeout(STEP_OUTPUT_WAIT, async {
        let _ = (&mut stdout_read).await;
        let _ = (&mut stderr_read).await;
    })
    .await;
    stdout_read.abort();
    stderr_read.abort();
    match waited {
        Ok(Ok(status)) => run.status = Some(oscar_tools::process::shell_status(&status)),
        Ok(Err(e)) => run.error = Some(format!("wait: {e}")),
        Err(_) => run.timed_out = true,
    }
    let printed = |pipe: &Mutex<Printed>| pipe.lock().map(|p| p.text()).unwrap_or_default();
    let (errors, more) = printed(&stderr);
    (run.output, run.left_out) = printed(&stdout);
    if !errors.is_empty() {
        if !run.output.is_empty() && !run.output.ends_with('\n') {
            run.output.push('\n');
        }
        run.output.push_str(&errors);
    }
    run.left_out += more;
    let recorded = match run.status {
        _ if steps.stopped() => Err("stopped by the user".to_string()),
        Some(code) => Ok(code),
        None => Err(run.said(step)),
    };
    shell.audit(&step.command, recorded, run.took);
    run
}

/// What one prompt came to, as its results line: its `setup`, the turn,
/// then its `check`.
async fn run_one(
    cfg: &Cfg,
    mode: ApproveMode,
    item: &Item,
    session: &str,
    store: &Arc<Mutex<Store>>,
    stop: &oscar_core::TurnControl,
    steps: &Steps,
) -> Value {
    let mut base = json!({
        "id": item.id,
        "line": item.line,
        "prompt": oscar_core::redact(&item.prompt),
    });
    // The author's own commands, run as `!` commands are in the chats: on
    // this machine in the workspace, outside approvals and the sandbox.
    let shell =
        (item.setup.is_some() || item.check.is_some()).then(|| crate::shell_mode::shell(cfg));
    // A prompt that ends here never had its turn.
    let unrun = |mut base: Value, error: String| {
        base["workspace"] = json!(cfg.workspace.display().to_string());
        base["outcome"] = json!("error");
        base["error"] = json!(oscar_core::redact(&error));
        base
    };
    // A check that would be refused is found before anything is spent.
    if let (Some(shell), Some(check)) = (&shell, &item.check)
        && let Some(path) = shell.names_protected(&check.command)
    {
        return unrun(
            base,
            format!(
                "check not run: it names {}, Oscar's own data (keys, audit log), which no \
                 command may touch",
                path.display()
            ),
        );
    }
    if let (Some(shell), Some(setup)) = (&shell, &item.setup) {
        let ran = run_step(shell, setup, steps).await;
        // Stopped meanwhile: no result, so the prompt runs again next time.
        if steps.stopped() {
            base["outcome"] = json!("interrupted");
            return base;
        }
        if !ran.ok() {
            base["setup"] = ran.json();
            return unrun(base, format!("setup failed: {}", ran.said(setup)));
        }
    }
    let title = format!("batch {}", item.id);
    let out = unattended_turn(cfg, mode, &item.prompt, session, store, stop, Some(&title)).await;
    if let (Value::Object(base), Value::Object(out)) = (&mut base, out) {
        base.extend(out);
    }
    // Whatever the turn came to (done, refused, error): a task the agent
    // did not finish is a failed one. A stopped prompt has no result.
    if let (Some(shell), Some(check)) = (&shell, &item.check)
        && base["outcome"] != "interrupted"
    {
        let ran = run_step(shell, check, steps).await;
        // Stopped meanwhile: there is no verdict, so no result either.
        if steps.stopped() {
            base["outcome"] = json!("interrupted");
            return base;
        }
        base["passed"] = json!(ran.ok());
        base["check"] = ran.json();
    }
    base
}

/// One turn of `session` on `prompt` with nobody attached (a batch prompt,
/// a prompt sent over `oscar mcp serve`): approvals as `mode` says without
/// ever asking (see [`Unattended`]), no tools that need a person, the
/// session recorded as usual. What it came to, as JSON: the outcome
/// (`done`, `refused`, `error`, `interrupted`), the answer, the
/// conversation, the tool calls, tokens and cost, all text redacted.
pub(crate) async fn unattended_turn(
    cfg: &Cfg,
    mode: ApproveMode,
    prompt: &str,
    session: &str,
    store: &Arc<Mutex<Store>>,
    stop: &oscar_core::TurnControl,
    title: Option<&str>,
) -> Value {
    let started = chrono::Utc::now();
    let clock = std::time::Instant::now();
    let base = json!({
        "session": session,
        "workspace": cfg.workspace.display().to_string(),
        "started_at": started.to_rfc3339(),
    });
    let fail = |e: String| {
        let mut out = base.clone();
        out["outcome"] = json!("error");
        out["error"] = json!(oscar_core::redact(&e));
        out["duration_ms"] = json!(clock.elapsed().as_millis() as u64);
        out
    };
    let (provider, model) = match cfg.provider() {
        Ok(found) => found,
        Err(e) => return fail(format!("{e:#}")),
    };
    if let Err(e) = crate::ensure_session(store, session, &model, cfg) {
        return fail(format!("{e:#}"));
    }
    if let Some(title) = title
        && let Ok(s) = store.lock()
    {
        let _ = s.set_title_if_unset(session, title);
    }
    let jobs = Arc::new(Unattended {
        mode,
        audit: crate::approvals::audit_path(cfg),
        session: session.to_string(),
        refused: Mutex::default(),
    });
    let approver: Arc<dyn Approver> =
        crate::approvals::Guard::new(cfg, jobs.clone(), mode, session)
            .with_nobody(true)
            .arc();
    let (tools, _jail) = crate::toolbox(
        cfg,
        provider.clone(),
        approver.clone(),
        Vec::new(),
        Some((store, session)),
        toolsets::Surface::Cron,
    );
    let system = crate::system_prompt_in(
        cfg,
        &crate::skill_view(toolsets::Surface::Cron, Some(tools.as_ref())),
    );
    let agent = Agent::new(
        provider,
        tools,
        approver,
        model.clone(),
        system,
        ToolContext::new(cfg.workspace.clone())
            .with_reach(cfg.reach())
            .with_vision(crate::media::vision(cfg, &model)),
    )
    .with_recorder(Box::new(SessionWriter::new(
        store.clone(),
        session.to_string(),
    )))
    .with_conversation(session.to_string())
    .with_provider_label(crate::provider_label(cfg))
    .with_control(stop.clone())
    .with_max_turns(cfg.max_turns.unwrap_or(DEFAULT_MAX_TURNS));
    let mut agent = crate::tuning::apply_for(agent, cfg, &model, crate::tuning::Pace::Unattended);
    // Tool results, in order, as the calls finish.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
    let results = tokio::spawn(async move {
        let mut ok = Vec::new();
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::ToolResult { ok: done, .. } => ok.push(done),
                AgentEvent::ToolRejected { .. } => ok.push(false),
                _ => {}
            }
        }
        ok
    });
    // A session that already has a conversation continues it.
    if let Ok(Some(history)) = crate::load_history(store, session) {
        agent.set_history(history);
    }
    let outcome = agent.run_with(prompt, Vec::new(), Some(tx)).await;
    let oks = results.await.unwrap_or_default();
    let refused = jobs.refused.lock().map(|r| r.clone()).unwrap_or_default();
    let mut out = base;
    out["model"] = json!(model);
    out["provider"] = json!(crate::provider_label(cfg));
    out["refused_calls"] = json!(refused);
    match outcome {
        Ok(done) => {
            let cost = crate::record_turn(store, session, &model, done.usage);
            out["outcome"] = json!(if refused.is_empty() {
                "done"
            } else {
                "refused"
            });
            out["text"] = json!(oscar_core::redact(&done.text));
            out["conversation"] = conversation(&done.messages);
            out["tool_calls"] = tool_calls(&done.messages, &oks);
            out["usage"] = json!({
                "prompt_tokens": done.usage.prompt_tokens,
                "completion_tokens": done.usage.completion_tokens,
                "cached_tokens": done.usage.cached_tokens,
                "cache_write_tokens": done.usage.cache_write_tokens,
            });
            out["cost_usd"] = json!(cost);
            out["turns"] = json!(done.turns);
            out["stopped_at_limit"] = json!(done.stopped_at_limit);
        }
        Err(oscar_core::AgentError::Stopped) => {
            out["outcome"] = json!("interrupted");
        }
        Err(e) => {
            out["outcome"] = json!("error");
            out["error"] = json!(oscar_core::redact(&e.to_string()));
        }
    }
    out["finished_at"] = json!(chrono::Utc::now().to_rfc3339());
    out["duration_ms"] = json!(clock.elapsed().as_millis() as u64);
    out
}

/// The turn's messages as JSON, every text redacted.
fn conversation(messages: &[Message]) -> Value {
    Value::Array(
        messages
            .iter()
            .map(|m| {
                let mut entry = json!({
                    "role": m.role,
                    "content": oscar_core::redact(&m.content),
                });
                if !m.tool_calls.is_empty() {
                    entry["tool_calls"] = Value::Array(
                        m.tool_calls
                            .iter()
                            .map(|c| {
                                json!({
                                    "id": c.id,
                                    "name": c.name,
                                    "arguments": redact_value(&c.arguments),
                                })
                            })
                            .collect(),
                    );
                }
                if let Some(id) = &m.tool_call_id {
                    entry["tool_call_id"] = json!(id);
                }
                entry
            })
            .collect(),
    )
}

fn redact_value(value: &Value) -> Value {
    match serde_json::from_str(&oscar_core::redact(&value.to_string())) {
        Ok(v) => v,
        Err(_) => json!(oscar_core::redact(&value.to_string())),
    }
}

/// Every tool call of the turn: its name, arguments and whether it worked.
fn tool_calls(messages: &[Message], oks: &[bool]) -> Value {
    let calls: Vec<Value> = messages
        .iter()
        .flat_map(|m| m.tool_calls.iter())
        .enumerate()
        .map(|(i, c)| {
            json!({
                "name": c.name,
                "arguments": redact_value(&c.arguments),
                "ok": oks.get(i).copied(),
            })
        })
        .collect();
    Value::Array(calls)
}

/// The results file, appended to by every worker.
struct Results {
    file: Mutex<std::fs::File>,
}

impl Results {
    fn open(path: &Path) -> Result<Self> {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| anyhow!("{}: {e}", path.display()))?;
        Ok(Self {
            file: Mutex::new(file),
        })
    }

    fn write(&self, line: &Value) {
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(file, "{line}");
            let _ = file.flush();
        }
    }
}

/// `oscar batch`.
pub(crate) async fn run(cfg: &Cfg, args: BatchArgs) -> Result<()> {
    let given = matches!(cfg.approve_source, crate::config::Source::Flag(_));
    let mode = batch_mode(cfg.approve, given).map_err(|e| anyhow!(e))?;
    if args.workers == 0 || args.workers > MAX_WORKERS {
        bail!("--workers takes 1 to {MAX_WORKERS}");
    }
    let text = std::fs::read_to_string(&args.prompts)
        .map_err(|e| anyhow!("{}: {e}", args.prompts.display()))?;
    let items = read_items(&text).map_err(|e| anyhow!("{}: {e}", args.prompts.display()))?;
    // `setup` and `check` run on this machine, in the workspace folder. In
    // the host, workspace and docker modes that is the folder the agent
    // works in; over SSH the agent works in the other machine's folder.
    let stepped = items
        .iter()
        .filter(|i| i.setup.is_some() || i.check.is_some())
        .count();
    if stepped > 0 && cfg.sandbox == crate::SandboxMode::Ssh {
        bail!(
            "{}: \"setup\" and \"check\" run on this machine, in the prompt's workspace folder, \
             but with the ssh sandbox the work is done on the other machine. Use --sandbox host, \
             workspace or docker for this batch, or take them out of the prompts",
            args.prompts.display()
        );
    }
    // Found now, not by every check after its turn has been paid for.
    if stepped > 0
        && let Err(e) = std::process::Command::new("bash")
            .args(["-c", "exit 0"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
    {
        bail!(
            "{}: \"setup\" and \"check\" run with bash on this machine, and bash could not be \
             started ({e}). Install bash, or take them out of the prompts",
            args.prompts.display()
        );
    }
    let checked = items.iter().any(|i| i.check.is_some());
    std::fs::create_dir_all(&args.out).map_err(|e| anyhow!("{}: {e}", args.out.display()))?;
    let results_path = args.out.join("results.jsonl");
    let earlier = std::fs::read_to_string(&results_path).unwrap_or_default();
    let finished = finished_ids(&earlier, args.retry_failed);
    let todo: Vec<Item> = items
        .iter()
        .filter(|i| !finished.contains(&i.id))
        .cloned()
        .collect();
    // The real workspace only when `--workspace` named it.
    let explicit = std::env::args_os().any(|a| {
        let a = a.to_string_lossy();
        a == "--workspace" || a.starts_with("--workspace=")
    });
    let shared_workspace = explicit.then(|| cfg.workspace.clone());
    eprintln!(
        "[batch] {} prompt(s), {} already done, {} to run; approvals {}{}; workspace: {}",
        items.len(),
        items.len() - todo.len(),
        todo.len(),
        crate::live::mode_name(mode),
        match mode {
            ApproveMode::Never => " (--approve auto lets calls that are not dangerous run)",
            ApproveMode::Yolo => ", dangerous commands run too",
            _ => ", dangerous commands refused",
        },
        match &shared_workspace {
            Some(w) => w.display().to_string(),
            None => "a fresh temporary folder per prompt".into(),
        }
    );
    if stepped > 0 {
        eprintln!(
            "[batch] {stepped} prompt(s) have a setup or a check: commands from the prompts file, \
             run on this machine in the prompt's workspace, outside approvals and the sandbox"
        );
    }
    // Memory stays out unless `--toolsets` names what to offer.
    let no_tools = match (&args.tools, &args.no_tools) {
        (Some(_), given) => given.clone(),
        (None, Some(given)) => Some(format!("memory,{given}")),
        (None, None) => Some("memory".to_string()),
    };
    let cfg = cfg.with_tool_flags(args.tools.as_deref(), no_tools.as_deref());
    let results = Arc::new(Results::open(&results_path)?);
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    let run_id = chrono::Utc::now().format("%Y%m%d%H%M%S").to_string();
    let interrupted = Arc::new(AtomicBool::new(false));
    let controls: Arc<Mutex<Vec<oscar_core::TurnControl>>> = Arc::default();
    let steps = Arc::new(Steps::new(interrupted.clone()));
    let _watcher = {
        let (interrupted, controls) = (interrupted.clone(), controls.clone());
        let steps = steps.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                interrupted.store(true, Ordering::Relaxed);
                eprintln!("\n[batch] stopping: running prompts end, no new ones start");
                if let Ok(list) = controls.lock() {
                    for control in list.iter() {
                        control.stop();
                    }
                }
                steps.stop();
                if tokio::signal::ctrl_c().await.is_ok() {
                    crate::exit(130);
                }
            }
        })
    };
    let scratch = std::env::temp_dir().join(format!("oscar-batch-{}-{run_id}", std::process::id()));
    let counts: Arc<Mutex<std::collections::BTreeMap<String, usize>>> = Arc::default();
    let totals: Arc<Mutex<(oscar_core::Usage, f64)>> = Arc::default();
    // The results of this run: passed, failed, without a verdict.
    let checks: Arc<Mutex<(usize, usize, usize)>> = Arc::default();
    futures_util::stream::iter(todo)
        .for_each_concurrent(args.workers, |item| {
            let (cfg, store, results) = (cfg.clone(), store.clone(), results.clone());
            let (interrupted, controls) = (interrupted.clone(), controls.clone());
            let (counts, totals, checks) = (counts.clone(), totals.clone(), checks.clone());
            let steps = steps.clone();
            let shared_workspace = shared_workspace.clone();
            let scratch = scratch.clone();
            let run_id = run_id.clone();
            let out = args.out.clone();
            let keep = args.keep_workspaces;
            async move {
                if interrupted.load(Ordering::Relaxed) {
                    return;
                }
                let folder = folder_name(&item.id);
                let dir = match &shared_workspace {
                    Some(w) => w.clone(),
                    None if keep => out.join("workspaces").join(&folder),
                    None => scratch.join(&folder),
                };
                let line = match prepare(&cfg, &dir, shared_workspace.is_none()) {
                    Ok(cfg) => {
                        let session = format!("batch-{run_id}-{folder}");
                        let control = oscar_core::TurnControl::new();
                        if let Ok(mut list) = controls.lock() {
                            list.push(control.clone());
                        }
                        let line =
                            run_one(&cfg, mode, &item, &session, &store, &control, &steps).await;
                        if shared_workspace.is_none() && !keep {
                            let _ = std::fs::remove_dir_all(&dir);
                        }
                        line
                    }
                    Err(e) => json!({
                        "id": item.id, "line": item.line, "outcome": "error",
                        "error": oscar_core::redact(&e),
                    }),
                };
                let outcome = line["outcome"].as_str().unwrap_or("error").to_string();
                let passed = line["passed"].as_bool();
                // A prompt stopped half-way is run again next time.
                if outcome != "interrupted" {
                    results.write(&line);
                    if let Ok(mut c) = checks.lock() {
                        match passed {
                            Some(true) => c.0 += 1,
                            Some(false) => c.1 += 1,
                            None => c.2 += 1,
                        }
                    }
                }
                if let Ok(mut t) = totals.lock() {
                    t.0.prompt_tokens += line["usage"]["prompt_tokens"].as_u64().unwrap_or(0);
                    t.0.completion_tokens +=
                        line["usage"]["completion_tokens"].as_u64().unwrap_or(0);
                    t.1 += line["cost_usd"].as_f64().unwrap_or(0.0);
                }
                eprintln!(
                    "[batch] {}: {outcome}{}",
                    crate::visible_inline(&item.id),
                    match passed {
                        Some(true) => ", passed",
                        Some(false) => ", failed",
                        None => "",
                    }
                );
                if let Ok(mut c) = counts.lock() {
                    *c.entry(outcome).or_default() += 1;
                }
            }
        })
        .await;
    let _ = std::fs::remove_dir_all(&scratch);
    crate::backends::shutdown().await;
    let counts = counts.lock().map(|c| c.clone()).unwrap_or_default();
    let (usage, cost) = totals.lock().map(|t| *t).unwrap_or_default();
    let (passed, failed, unchecked) = checks.lock().map(|c| *c).unwrap_or_default();
    let mut summary = json!({
        "prompts": items.len(),
        "skipped": items.len() - counts.values().sum::<usize>(),
        "outcomes": counts,
        "approvals": crate::live::mode_name(mode),
        "model": cfg.settings.spec_label(),
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "cost_usd": cost,
        "results": results_path.display().to_string(),
        "finished_at": chrono::Utc::now().to_rfc3339(),
        "interrupted": interrupted.load(Ordering::Relaxed),
    });
    // Only a file with a check has verdicts to count.
    if checked {
        summary["checks"] = json!({
            "passed": passed,
            "failed": failed,
            "unchecked": unchecked,
        });
    }
    let summary_path = args.out.join("summary.json");
    std::fs::write(
        &summary_path,
        format!("{}\n", serde_json::to_string_pretty(&summary)?),
    )
    .map_err(|e| anyhow!("{}: {e}", summary_path.display()))?;
    eprintln!(
        "[batch] results in {} ({}){}",
        results_path.display(),
        counts
            .iter()
            .map(|(k, v)| format!("{v} {k}"))
            .collect::<Vec<_>>()
            .join(", "),
        if checked {
            format!("; checks: {passed} passed, {failed} failed, {unchecked} unchecked")
        } else {
            String::new()
        }
    );
    if interrupted.load(Ordering::Relaxed) {
        eprintln!("[batch] interrupted: run the same command again to carry on");
        crate::exit(130);
    }
    Ok(())
}

/// The configuration for one prompt working in `dir` (made empty first when
/// it is a temporary one).
fn prepare(cfg: &Cfg, dir: &Path, fresh: bool) -> Result<Cfg, String> {
    if fresh {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    cfg.with_workspace(dir).map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_are_read_from_json_lines() {
        let items = read_items(
            "{\"id\": \"a\", \"prompt\": \"one\"}\n\n\"two\"\n{\"task\": \"three\", \"id\": 7}\n// a note\n",
        )
        .unwrap();
        assert_eq!(
            items,
            vec![
                Item {
                    id: "a".into(),
                    prompt: "one".into(),
                    line: 1,
                    setup: None,
                    check: None,
                },
                Item {
                    id: "3".into(),
                    prompt: "two".into(),
                    line: 3,
                    setup: None,
                    check: None,
                },
                Item {
                    id: "7".into(),
                    prompt: "three".into(),
                    line: 4,
                    setup: None,
                    check: None,
                },
            ]
        );
        for (text, want) in [
            (
                "{\"id\": \"a\", \"prompt\": \"x\"}\n{\"id\": \"a\", \"prompt\": \"y\"}",
                "used twice",
            ),
            ("{\"id\": \"a\"}", "no \"prompt\""),
            ("not json", "not JSON"),
            ("[1, 2]", "an object or a string"),
            ("\"  \"", "empty"),
            ("", "no prompts"),
        ] {
            let err = read_items(text).unwrap_err();
            assert!(err.contains(want), "{text}: {err}");
        }
    }

    #[test]
    fn setup_and_check_are_read_with_their_time_limits() {
        let items = read_items(
            "{\"prompt\": \"a\", \"setup\": \"make fixture\", \"check\": \"make test\"}\n\
             {\"prompt\": \"b\", \"check\": \"./verify\", \"check_timeout\": 5, \"setup_timeout\": null}\n\
             {\"prompt\": \"c\", \"setup\": \"true\", \"setup_timeout\": 86400, \"check\": null}\n\
             \"d\"\n",
        )
        .unwrap();
        let step = |command: &str, secs: u64| {
            Some(Step {
                command: command.into(),
                timeout: Duration::from_secs(secs),
            })
        };
        assert_eq!(items[0].setup, step("make fixture", 120));
        assert_eq!(items[0].check, step("make test", 120));
        assert_eq!(items[1].setup, None);
        assert_eq!(items[1].check, step("./verify", 5));
        assert_eq!(items[2].setup, step("true", 86_400));
        assert_eq!(items[2].check, None);
        assert_eq!((&items[3].setup, &items[3].check), (&None, &None));
        for (text, want) in [
            // It would pass whatever the agent did.
            (
                "{\"prompt\": \"x\", \"check\": \" \"}",
                "\"check\" is empty",
            ),
            ("{\"prompt\": \"x\", \"setup\": \"\"}", "\"setup\" is empty"),
            (
                "{\"prompt\": \"x\", \"check\": [\"make\", \"test\"]}",
                "\"check\" must be a shell command",
            ),
            (
                "{\"prompt\": \"x\", \"setup\": true}",
                "\"setup\" must be a shell command",
            ),
            (
                "{\"prompt\": \"x\", \"check\": \"true\", \"check_timeout\": 0}",
                "\"check_timeout\" must be a whole number of seconds",
            ),
            (
                "{\"prompt\": \"x\", \"check\": \"true\", \"check_timeout\": \"5\"}",
                "\"check_timeout\" must be",
            ),
            (
                "{\"prompt\": \"x\", \"check\": \"true\", \"check_timeout\": 1.5}",
                "\"check_timeout\" must be",
            ),
            (
                "{\"prompt\": \"x\", \"setup\": \"true\", \"setup_timeout\": 86401}",
                "\"setup_timeout\" must be",
            ),
            // A limit for a command that is not there (a misspelt one, say).
            (
                "{\"prompt\": \"x\", \"chek\": \"true\", \"check_timeout\": 5}",
                "\"check_timeout\" without \"check\"",
            ),
            (
                "{\"prompt\": \"x\", \"check\": \"true\", \"setup_timeout\": \"9\"}",
                "\"setup_timeout\" without \"setup\"",
            ),
        ] {
            let err = read_items(text).unwrap_err();
            assert!(
                err.starts_with("line 1: ") && err.contains(want),
                "{text}: {err}"
            );
        }
    }

    fn step(command: &str, secs: u64) -> Step {
        Step {
            command: command.into(),
            timeout: Duration::from_secs(secs),
        }
    }

    fn no_stop() -> Steps {
        Steps::new(Arc::default())
    }

    #[tokio::test]
    async fn a_step_reports_its_status_its_limit_and_the_end_of_its_output() {
        let dir = oscar_testkit::TempDir::new("batch-step");
        let shell = oscar_tools::host::HostShell::new(&dir, Vec::new(), None);
        let steps = no_stop();
        let fine = step("touch here.txt; echo made", 20);
        let ran = run_step(&shell, &fine, &steps).await;
        assert!(ran.ok(), "{ran:?}");
        assert!(dir.join("here.txt").exists(), "it ran in the workspace");
        let line = ran.json();
        assert_eq!(line["exit_status"], 0);
        assert_eq!(line["timed_out"], false);
        assert_eq!(line["output"], "made");
        assert!(line["duration_ms"].is_u64() && line.get("error").is_none());

        let wrong = step("echo no >&2; exit 7", 20);
        let ran = run_step(&shell, &wrong, &steps).await;
        assert!(!ran.ok());
        assert_eq!(ran.said(&wrong), "exit status 7");
        assert_eq!(ran.json()["exit_status"], 7);
        assert_eq!(ran.json()["output"], "no");

        let slow = step("echo begun; sleep 60", 2);
        let ran = run_step(&shell, &slow, &steps).await;
        assert!(!ran.ok());
        assert!(ran.took < Duration::from_secs(30), "{ran:?}");
        assert_eq!(ran.said(&slow), "timed out after 2s");
        let line = ran.json();
        assert!(line["exit_status"].is_null());
        assert_eq!(line["timed_out"], true);
        assert_eq!(line["output"], "begun");

        // What it printed is redacted, and only its end is kept.
        let noisy = step(
            &format!(
                "printf 'x%.0s' $(seq 1 5000); echo; echo key sk-{}",
                "k9".repeat(12)
            ),
            20,
        );
        let line = run_step(&shell, &noisy, &steps).await.json();
        let output = line["output"].as_str().unwrap();
        assert!(output.starts_with("[… the first "), "{output}");
        assert!(output.contains("key sk-<redacted:"), "{output}");
        assert!(!output.contains("k9k9"), "{output}");
        assert!(steps.groups.lock().unwrap().is_empty(), "none still listed");
    }

    #[tokio::test]
    async fn a_step_is_over_when_its_shell_exits_and_what_it_left_is_stopped() {
        let dir = oscar_testkit::TempDir::new("batch-step-left");
        let shell = oscar_tools::host::HostShell::new(&dir, Vec::new(), None);
        // One helper holds the command's output, the other has let go of
        // it: neither is waited for, neither lives on.
        let leaves = step(
            "sleep 300 & (sleep 3; touch late.txt) >/dev/null 2>&1 & echo asked; exit 4",
            60,
        );
        let ran = run_step(&shell, &leaves, &no_stop()).await;
        assert_eq!(ran.status, Some(4), "{ran:?}");
        assert!(
            !ran.timed_out && ran.took < Duration::from_secs(30),
            "{ran:?}"
        );
        assert_eq!(ran.output, "asked\n");
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert!(!dir.join("late.txt").exists(), "what it started lived on");
    }

    #[tokio::test]
    async fn a_step_that_cannot_start_says_why_and_does_not_pass() {
        let dir = oscar_testkit::TempDir::new("batch-step-gone");
        // The folder is not there (the agent removed it, say).
        let shell = oscar_tools::host::HostShell::new(&dir.join("gone"), Vec::new(), None);
        let check = step("true", 20);
        let ran = run_step(&shell, &check, &no_stop()).await;
        assert!(!ran.ok() && !ran.timed_out, "{ran:?}");
        assert!(ran.said(&check).starts_with("spawn bash: "), "{ran:?}");
        let line = ran.json();
        assert!(line["exit_status"].is_null(), "{line}");
        assert!(
            line["error"].as_str().unwrap().starts_with("spawn bash: "),
            "{line}"
        );
    }

    #[tokio::test]
    async fn stopping_the_batch_stops_a_running_step() {
        let dir = oscar_testkit::TempDir::new("batch-step-stop");
        let shell = oscar_tools::host::HostShell::new(&dir, Vec::new(), None);
        let steps = Arc::new(Steps::new(Arc::default()));
        let stopper = steps.clone();
        let begun = dir.join("begun.txt");
        tokio::spawn(async move {
            while !begun.exists() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            stopper.stopped.store(true, Ordering::Relaxed);
            stopper.stop();
        });
        let long = step("touch begun.txt; sleep 300", 120);
        let ran = run_step(&shell, &long, &steps).await;
        assert!(!ran.ok() && !ran.timed_out, "{ran:?}");
        assert!(ran.took < Duration::from_secs(60), "{ran:?}");
        // One that starts after the stop does not get anywhere.
        let ran = run_step(&shell, &step("sleep 300; touch after.txt", 120), &steps).await;
        assert!(!ran.ok() && ran.took < Duration::from_secs(60), "{ran:?}");
        assert!(!dir.join("after.txt").exists());
    }

    #[tokio::test]
    async fn a_step_that_prints_without_end_is_held_only_in_part() {
        let dir = oscar_testkit::TempDir::new("batch-step-loud");
        let shell = oscar_tools::host::HostShell::new(&dir, Vec::new(), None);
        // 60,000 numbered lines of 26 bytes, then a last line.
        let loud = step(
            "for i in $(seq 1 60000); do printf 'line %06d of the output\n' $i; done; echo the end",
            60,
        );
        let ran = run_step(&shell, &loud, &no_stop()).await;
        assert!(ran.ok(), "{}", ran.said(&loud));
        assert!(
            ran.output.len() <= 2 * STEP_KEPT_BYTES,
            "{}",
            ran.output.len()
        );
        // From the start of a line, and nothing uncounted.
        assert!(ran.output.starts_with("line 0"), "{:.40}", ran.output);
        assert!(ran.output.ends_with("line 060000 of the output\nthe end\n"));
        assert_eq!(
            ran.left_out + ran.output.chars().count(),
            60_000 * 26 + "the end\n".len()
        );
        let line = ran.json();
        let shown = line["output"].as_str().unwrap();
        let hidden = 60_000 * 26 + "the end".len() - STEP_OUTPUT_CHARS;
        assert!(
            shown.starts_with(&format!(
                "[… the first {hidden} characters are not shown …]\n"
            )),
            "{shown:.80}"
        );
        assert!(shown.ends_with("the end"), "{shown}");
    }

    #[test]
    fn what_is_held_of_long_output_is_its_end_from_a_line_start() {
        let mut printed = Printed::default();
        printed.push("é".repeat(10).as_bytes());
        assert_eq!(printed.text(), ("é".repeat(10), 0), "short: all of it");
        // A long line, then short ones, until the start of it is dropped.
        let mut printed = Printed::default();
        let mut sent = 0;
        let line = format!("{}\n", "é".repeat(STEP_KEPT_BYTES - 8));
        printed.push(line.as_bytes());
        sent += line.chars().count();
        while printed.dropped == 0 {
            printed.push("ab é\n".as_bytes());
            sent += 5;
        }
        assert!(printed.bytes.len() <= 2 * STEP_KEPT_BYTES);
        let (text, left_out) = printed.text();
        // The rest of the long line is not kept in part.
        assert!(
            text.starts_with("ab é\n") && !text.contains("éé"),
            "{text:.20}"
        );
        assert_eq!(left_out + text.chars().count(), sent);
        // A single line longer than all that is held is left out whole.
        let mut printed = Printed::default();
        for _ in 0..3 {
            printed.push("x".repeat(STEP_KEPT_BYTES).as_bytes());
        }
        assert_eq!(printed.text(), (String::new(), 3 * STEP_KEPT_BYTES));
    }

    #[test]
    fn long_output_keeps_its_end() {
        assert_eq!(tail("short", 10, 0), "short");
        assert_eq!(tail("", 10, 0), "");
        assert_eq!(
            tail("abcdéfgh", 3, 0),
            "[… the first 5 characters are not shown …]\nfgh"
        );
        // What was not held is counted with what is not shown.
        assert_eq!(
            tail("abcdéfgh", 3, 100),
            "[… the first 105 characters are not shown …]\nfgh"
        );
        assert_eq!(
            tail("fgh", 3, 100),
            "[… the first 100 characters are not shown …]\nfgh"
        );
    }

    #[test]
    fn a_resumed_batch_skips_what_has_a_result() {
        let results = "{\"id\": \"a\", \"outcome\": \"done\"}\n{\"id\": \"b\", \"outcome\": \"error\"}\n{\"id\": \"c\", \"outcome\": \"refused\"}\ngarbage\n";
        let kept = finished_ids(results, false);
        assert_eq!(kept.len(), 3);
        let kept = finished_ids(results, true);
        assert!(kept.contains("a") && kept.contains("c") && !kept.contains("b"));
        // A later success of a retried prompt counts.
        let again = format!("{results}{{\"id\": \"b\", \"outcome\": \"done\"}}\n");
        assert!(finished_ids(&again, true).contains("b"));
        // A failed check is a result: only errors run again.
        let scored = "{\"id\": \"f\", \"outcome\": \"done\", \"passed\": false}\n{\"id\": \"e\", \"outcome\": \"error\", \"passed\": false}\n";
        let kept = finished_ids(scored, true);
        assert!(kept.contains("f") && !kept.contains("e"));
    }

    #[test]
    fn batches_never_ask_and_refuse_by_default() {
        assert_eq!(
            batch_mode(ApproveMode::Auto, false).unwrap(),
            ApproveMode::Never,
            "the configured mode does not count"
        );
        assert_eq!(
            batch_mode(ApproveMode::Auto, true).unwrap(),
            ApproveMode::Auto
        );
        assert_eq!(
            batch_mode(ApproveMode::Never, true).unwrap(),
            ApproveMode::Never
        );
        assert_eq!(
            batch_mode(ApproveMode::Yolo, true).unwrap(),
            ApproveMode::Yolo
        );
        assert_eq!(
            batch_mode(ApproveMode::Yolo, false).unwrap(),
            ApproveMode::Never,
            "a configured yolo does not count either"
        );
        assert!(batch_mode(ApproveMode::Ask, true).is_err());
        assert!(batch_mode(ApproveMode::Smart, true).is_err());
        assert_eq!(folder_name("a/b c"), "a_b_c");
        assert_eq!(folder_name(".."), "prompt");
    }

    fn prompt(dangerous: bool) -> oscar_core::ApprovalPrompt {
        oscar_core::ApprovalPrompt {
            tool: "bash".into(),
            phrase: "run a command".into(),
            detail: "rm -rf build".into(),
            depth: 0,
            dangerous,
            workspace: None,
        }
    }

    #[tokio::test]
    async fn dangerous_calls_are_refused_even_in_auto() {
        let dir = oscar_testkit::TempDir::new("batch-audit");
        let auto = Unattended {
            mode: ApproveMode::Auto,
            audit: dir.join("approvals.jsonl"),
            session: "s".into(),
            refused: Mutex::default(),
        };
        assert!(matches!(auto.ask(&prompt(false)).await, Decision::Allow));
        assert!(matches!(auto.ask(&prompt(true)).await, Decision::Deny(_)));
        let never = Unattended {
            mode: ApproveMode::Never,
            audit: dir.join("approvals.jsonl"),
            session: "s".into(),
            refused: Mutex::default(),
        };
        match never.ask(&prompt(false)).await {
            Decision::Deny(why) => assert!(why.contains("nobody is attached"), "{why}"),
            Decision::Allow => panic!("never mode allowed a call"),
        }
        assert_eq!(never.refused.lock().unwrap().len(), 1);
    }
}

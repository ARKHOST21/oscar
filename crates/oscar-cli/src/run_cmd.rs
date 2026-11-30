//! `oscar run`: one task, then exit. For scripts as much as for people.
//!
//! The task comes from the argument, from `--query-file`, or from stdin
//! (no argument, or `-`). What reaches stdout depends on `--format`:
//! `text` streams the answer as it is written; `json` prints one envelope
//! at the end; `stream-json` prints one JSON object per line as things
//! happen (see [`Stream`]); `-z` prints only the final answer and nothing
//! at all on stderr. `--usage-file` writes the tokens and cost at the end,
//! whatever happened.
//!
//! Exit codes: 0 the task finished; 1 an error (the provider, the
//! configuration, a bad session); 2 a tool call needed an approval and
//! nobody was there to give it (or the approval mode refused it); 130
//! interrupted (Ctrl-C).

use crate::{
    Agent, AgentEvent, ApproveMode, Approver, Ask, Cfg, Decision, SessionWriter, Store,
    ToolContext, toolsets, visible, visible_inline,
};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// What `oscar run` prints on stdout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Format {
    /// The answer as it is written (notes on stderr).
    Text,
    /// One JSON envelope at the end.
    Json,
    /// One JSON object per line as things happen, the last of type `final`.
    StreamJson,
}

#[derive(clap::Args, Debug)]
pub(crate) struct RunArgs {
    /// The task. Read from stdin when it is left out or is `-`.
    pub task: Option<String>,
    /// Read the task from this file (`-`: stdin). Nothing in it is
    /// interpreted by a shell.
    #[arg(long, value_name = "PATH", conflicts_with = "task")]
    pub query_file: Option<PathBuf>,
    /// Continue an existing session: an id, a unique id prefix, or a
    /// title. A name that matches nothing is an error.
    #[arg(long, value_name = "SESSION")]
    pub session: Option<String>,
    /// Start a new session with this id (for scripts that name their
    /// sessions); an id already in use is an error.
    #[arg(long, value_name = "ID", conflicts_with = "session")]
    pub new_session_id: Option<String>,
    /// What to print on stdout: text, json or stream-json.
    #[arg(long, value_enum, value_name = "FORMAT")]
    pub format: Option<Format>,
    /// The same as `--format json`.
    #[arg(long, conflicts_with = "format")]
    pub json: bool,
    /// Print only the final answer: nothing else on stdout, nothing on
    /// stderr, nobody asked anything (judge the run by its exit code).
    #[arg(long, short = 'z', conflicts_with_all = ["format", "json"])]
    pub bare: bool,
    /// Write the tokens, cost and outcome as JSON to this file at the end
    /// (also when the run fails).
    #[arg(long, value_name = "PATH")]
    pub usage_file: Option<PathBuf>,
    /// Load a skill for this run (repeatable or comma-separated).
    #[arg(
        long = "skill",
        short = 's',
        value_name = "NAME",
        value_delimiter = ','
    )]
    pub skills: Vec<String>,
    /// Offer only these tools or groups (comma-separated, e.g.
    /// `files,shell`; `terminal`, `file`, `cronjob` and other common group
    /// names work too); applied after `tools` in config.toml.
    #[arg(long, short = 't', visible_alias = "toolsets", value_name = "LIST")]
    pub tools: Option<String>,
    /// Do not offer these tools or groups (e.g. `web,browser`).
    #[arg(long, value_name = "LIST")]
    pub no_tools: Option<String>,
    /// Work in a new git worktree on a new branch (in the workspace's
    /// `.oscar/worktrees/`), never in the checkout; an unchanged one is
    /// removed afterwards, one with changes is kept and reported.
    #[arg(long)]
    pub worktree: bool,
    /// Add this to the end of the system prompt of every request, never
    /// saved to the session (`@path` reads it from a file). For scripts and
    /// evaluations; `ephemeral_system_prompt` in config.toml does the same
    /// everywhere.
    #[arg(long, value_name = "TEXT|@FILE")]
    pub system_ephemeral: Option<String>,
    /// Put these messages before the conversation in every request, never
    /// saved to the session: JSON (a list of {"role", "content"} user and
    /// assistant messages, or {"messages": [...]}) or JSON Lines.
    #[arg(long, value_name = "PATH")]
    pub prefill_file: Option<PathBuf>,
    /// Stop the run once it has spent this much: dollars (`$0.50`, `0.5$`,
    /// or a number with a point) or tokens (`200000`, `200k`, `1m`). It
    /// stops with a summary of what it spent (exit code 3).
    #[arg(long, value_name = "$|TOKENS")]
    pub run_budget: Option<String>,
}

/// `--run-budget`: dollars or tokens.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Budget {
    Usd(f64),
    Tokens(u64),
}

impl Budget {
    pub fn parse(text: &str) -> Result<Self> {
        let t = text.trim().to_ascii_lowercase();
        let usage = || {
            anyhow!(
                "--run-budget `{text}`: dollars ($0.50) or tokens (200000, 200k, 1m), more than 0"
            )
        };
        if t.starts_with('$') || t.ends_with('$') || t.contains('.') {
            let n: f64 = t.trim_matches('$').trim().parse().map_err(|_| usage())?;
            return (n > 0.0 && n.is_finite())
                .then_some(Budget::Usd(n))
                .ok_or_else(usage);
        }
        let (digits, scale) = match t.strip_suffix('k') {
            Some(d) => (d, 1_000),
            None => match t.strip_suffix('m') {
                Some(d) => (d, 1_000_000),
                None => (t.as_str(), 1),
            },
        };
        let n: u64 = digits
            .trim()
            .replace('_', "")
            .parse()
            .map_err(|_| usage())?;
        n.checked_mul(scale)
            .filter(|n| *n > 0)
            .map(Budget::Tokens)
            .ok_or_else(usage)
    }

    /// Whether `usage` (with its cost, when known) went past the budget.
    pub fn exceeded(self, tokens: u64, cost: Option<f64>) -> bool {
        match self {
            Budget::Tokens(max) => tokens >= max,
            Budget::Usd(max) => cost.is_some_and(|c| c >= max),
        }
    }

    pub fn shown(self) -> String {
        match self {
            Budget::Usd(n) => oscar_core::format_usd(n),
            Budget::Tokens(n) => format!("{n} tokens"),
        }
    }
}

impl RunArgs {
    fn format(&self) -> Format {
        match (self.format, self.json) {
            (Some(f), _) => f,
            (None, true) => Format::Json,
            (None, false) => Format::Text,
        }
    }
}

/// How a run ended, as the process exit code says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Exit {
    Done,
    /// A call needed an approval nobody could give.
    Refused,
    /// `--run-budget` was spent.
    Budget,
    Interrupted,
}

impl Exit {
    pub fn code(self) -> i32 {
        match self {
            Exit::Done => 0,
            Exit::Refused => 2,
            Exit::Budget => 3,
            Exit::Interrupted => 130,
        }
    }
}

/// The task text: the argument, the file, or stdin.
fn task_text(args: &RunArgs) -> Result<String> {
    use std::io::{IsTerminal, Read};
    let from_stdin = || -> Result<String> {
        if std::io::stdin().is_terminal() {
            bail!(
                "no task: give it as an argument (`oscar run \"...\"`), with --query-file, or \
                 on stdin"
            );
        }
        let mut text = String::new();
        std::io::stdin()
            .read_to_string(&mut text)
            .map_err(|e| anyhow!("reading the task from stdin: {e}"))?;
        Ok(text)
    };
    let text = match (&args.task, &args.query_file) {
        (Some(t), _) if t != "-" => t.clone(),
        (_, Some(path)) if path.as_os_str() == "-" => from_stdin()?,
        (_, Some(path)) => std::fs::read_to_string(path)
            .map_err(|e| anyhow!("--query-file {}: {e}", path.display()))?,
        _ => from_stdin()?,
    };
    let text = text.trim().to_string();
    if text.is_empty() {
        bail!("the task is empty");
    }
    Ok(text)
}

/// Lines on stdout for `--format stream-json`, one JSON object each,
/// written whole so lines from the agent and the approver never mix.
pub(crate) struct Stream {
    out: Mutex<std::io::Stdout>,
}

impl Stream {
    fn new() -> Self {
        Self {
            out: Mutex::new(std::io::stdout()),
        }
    }

    fn emit(&self, mut event: Value) {
        if let Some(map) = event.as_object_mut() {
            map.insert("time".into(), json!(chrono::Utc::now().timestamp_millis()));
        }
        if let Ok(mut out) = self.out.lock() {
            let _ = writeln!(out, "{event}");
            let _ = out.flush();
        }
    }
}

/// The run's approver, watched: how many calls were refused while nobody
/// could be asked (exit code 2), and each decision as a stream-json line.
struct Watched {
    inner: Arc<dyn Approver>,
    refused: Arc<AtomicUsize>,
    stream: Option<Arc<Stream>>,
}

impl Watched {
    fn watch(&self, prompt: &oscar_core::ApprovalPrompt, decision: Decision) -> Decision {
        let refused = matches!(decision, Decision::Deny(_));
        if refused && !crate::session_is_interactive() {
            self.refused.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(stream) = &self.stream {
            stream.emit(json!({
                "type": "approval",
                "name": prompt.tool,
                "decision": if refused { "refused" } else { "allowed" },
            }));
        }
        decision
    }
}

// Everything goes to the inner approver unchanged (the context of the
// call for smart approvals, the allow and deny rules); only the decision
// is looked at on its way back.
#[async_trait::async_trait]
impl Approver for Watched {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        let decision = self.inner.ask(prompt).await;
        self.watch(prompt, decision)
    }

    async fn ask_in(&self, prompt: &oscar_core::ApprovalPrompt, ctx: &ToolContext) -> Decision {
        let decision = self.inner.ask_in(prompt, ctx).await;
        self.watch(prompt, decision)
    }

    fn rules(&self) -> Option<Arc<oscar_approval::Rules>> {
        self.inner.rules()
    }
}

/// `oscar run`: the task, in a worktree when asked, in the session
/// `choice` names (see `session_pick`).
pub(crate) async fn command(
    cfg: &Cfg,
    approve: ApproveMode,
    args: RunArgs,
    choice: crate::session_pick::Choice,
    images: &[PathBuf],
) -> Result<Exit> {
    let stream = (args.format() == Format::StreamJson).then(Stream::new);
    let early = crate::session_pick::pick(cfg, &choice).and_then(|session| {
        let task = task_text(&args)?;
        Ok((session, task))
    });
    let (session, task) = match early {
        Ok(found) => found,
        Err(e) => {
            failed_early(cfg, &args, stream.as_ref(), &e, "");
            return Err(e);
        }
    };
    let cfg = cfg.with_tool_flags(args.tools.as_deref(), args.no_tools.as_deref());
    if args.worktree {
        let label = task.clone();
        let exit = Arc::new(Mutex::new(Exit::Done));
        let slot = exit.clone();
        crate::helpers::run_in_worktree(&cfg, &label, |cfg| async move {
            let done = run(&cfg, approve, &task, session, &args, images).await?;
            *slot.lock().unwrap_or_else(|e| e.into_inner()) = done;
            Ok(())
        })
        .await?;
        let done = *exit.lock().unwrap_or_else(|e| e.into_inner());
        Ok(done)
    } else {
        run(&cfg, approve, &task, session, &args, images).await
    }
}

/// What `--usage-file` reports.
#[derive(Default)]
struct Report<'a> {
    session: &'a str,
    model: &'a str,
    provider: &'a str,
    usage: oscar_core::Usage,
    cost: Option<f64>,
    turns: usize,
    exit: i32,
    error: Option<&'a str>,
}

impl Report<'_> {
    fn json(&self) -> Value {
        let usage = self.usage;
        json!({
            "session": self.session,
            "model": self.model,
            "provider": self.provider,
            "prompt_tokens": usage.prompt_tokens,
            "completion_tokens": usage.completion_tokens,
            "cached_tokens": usage.cached_tokens,
            "cache_write_tokens": usage.cache_write_tokens,
            "total_tokens": usage.prompt_tokens + usage.completion_tokens,
            "cost_usd": self.cost,
            "turns": self.turns,
            "exit_code": self.exit,
            "ok": self.exit == 0,
            "refused": self.exit == 2,
            "interrupted": self.exit == 130,
            "error": self.error,
        })
    }
}

fn write_usage(path: &Path, report: &Value) {
    let text = serde_json::to_string_pretty(report).unwrap_or_default();
    if let Err(e) = std::fs::write(path, format!("{text}\n")) {
        eprintln!("[oscar] --usage-file {}: {e}", path.display());
    }
}

/// A run that failed before the agent ran (no task, a session name that
/// matches nothing, no provider) still writes its usage file and, for
/// stream-json, its `final` line.
fn failed_early(
    cfg: &Cfg,
    args: &RunArgs,
    stream: Option<&Stream>,
    error: &anyhow::Error,
    session: &str,
) {
    let text = oscar_core::redact(&format!("{error:#}"));
    if let Some(path) = &args.usage_file {
        let report = Report {
            session,
            model: cfg.settings.model_id().unwrap_or_default(),
            provider: &crate::provider_label(cfg),
            exit: 1,
            error: Some(&text),
            ..Default::default()
        };
        write_usage(path, &report.json());
    }
    if let Some(stream) = stream {
        stream.emit(json!({
            "type": "final", "ok": false, "exit_code": 1, "session": session,
            "error": text,
        }));
    }
}

async fn run(
    cfg: &Cfg,
    approve: ApproveMode,
    task: &str,
    session: Option<String>,
    args: &RunArgs,
    images: &[PathBuf],
) -> Result<Exit> {
    let format = args.format();
    let bare = args.bare;
    let stream = (format == Format::StreamJson).then(|| Arc::new(Stream::new()));
    let provider_id = crate::provider_label(cfg);
    let fail_early = |error: &anyhow::Error, session: &str| {
        failed_early(cfg, args, stream.as_deref(), error, session)
    };
    let built = (|| -> Result<_> {
        let (provider, model) = cfg.provider()?;
        let session_skills = crate::live::session_skills(cfg, &args.skills)?;
        let mut attached = Vec::new();
        for path in images {
            let (image, _label) = crate::media::load_image(&path.to_string_lossy(), cfg)
                .map_err(|e| anyhow!("--image: {e}"))?;
            attached.push(image);
        }
        // Sent with every request, never saved (`--system-ephemeral`,
        // `--prefill-file`).
        let ephemeral = args
            .system_ephemeral
            .as_deref()
            .map(crate::ephemeral::system_text)
            .transpose()?;
        let prefill = args
            .prefill_file
            .as_deref()
            .map(crate::ephemeral::prefill_file)
            .transpose()?
            .unwrap_or_default();
        Ok((
            provider,
            model,
            session_skills,
            attached,
            (ephemeral, prefill),
        ))
    })();
    let (provider, model, session_skills, attached, (ephemeral, prefill)) = match built {
        Ok(parts) => parts,
        Err(e) => {
            fail_early(&e, session.as_deref().unwrap_or(""));
            return Err(e);
        }
    };
    // `--run-budget`: a dollar budget needs the model's price.
    let budget = match args.run_budget.as_deref().map(Budget::parse).transpose() {
        Ok(Some(Budget::Usd(_)))
            if oscar_core::cost_usd(
                &model,
                oscar_core::Usage {
                    prompt_tokens: 1,
                    ..Default::default()
                },
            )
            .is_none() =>
        {
            let e = anyhow!(
                "--run-budget in dollars needs the price of {model}, which is not known; give a \
                 token budget (200k) instead"
            );
            fail_early(&e, session.as_deref().unwrap_or(""));
            return Err(e);
        }
        Ok(budget) => budget,
        Err(e) => {
            fail_early(&e, session.as_deref().unwrap_or(""));
            return Err(e);
        }
    };
    let spent = Arc::new(Mutex::new(oscar_core::Usage::default()));
    let budget_hit = Arc::new(AtomicBool::new(false));
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    let session = session.unwrap_or_else(|| crate::fresh_session(&store));
    if let Err(e) = crate::ensure_session(&store, &session, &model, cfg) {
        fail_early(&e, &session);
        return Err(e);
    }

    let refused = Arc::new(AtomicUsize::new(0));
    let approver: Arc<dyn Approver> = Arc::new(Watched {
        inner: Arc::from(crate::make_approver(approve, cfg, &session)),
        refused: refused.clone(),
        stream: stream.clone(),
    });
    let mut extras = crate::surface_tools(cfg, Ask::line(cfg));
    extras.extend(crate::cron_cmd::terminal_tools(cfg, &store, &session));
    let (boxed, _jail) = crate::toolbox(
        cfg,
        provider.clone(),
        approver.clone(),
        extras,
        Some((&store, &session)),
        toolsets::Surface::Cli,
    );
    let reviewer = provider.clone();
    let control = oscar_core::TurnControl::new();
    // The skill index leaves out what does not concern this surface or the
    // tools it has.
    let system = crate::session_prompt(
        cfg,
        &crate::skill_view(toolsets::Surface::Cli, Some(boxed.as_ref())),
        &store,
        &session,
    );

    let agent = Agent::new(
        provider,
        boxed,
        approver,
        model.clone(),
        system,
        ToolContext::new(cfg.workspace.clone())
            .with_reach(cfg.reach())
            .with_vision(crate::media::vision(cfg, &model)),
    )
    .with_recorder(Box::new(SessionWriter::new(store.clone(), session.clone())))
    .with_conversation(session.clone())
    .with_provider_label(crate::provider_label(cfg))
    .with_extra_system(&session_skills)
    .with_control(control.clone());
    // Claude Code as the model (the `claude-code` provider), said on
    // standard error: from a script on a subscription, that an API key
    // suits unattended runs better; on a terminal, that a key in the
    // environment (not the subscription) signs it in.
    let claude_code = if bare {
        None
    } else if crate::session_is_interactive() {
        crate::claude_code_notes::attended_note(&cfg.settings)
    } else {
        crate::claude_code_notes::note_for(&cfg.settings, crate::claude_code_notes::Unattended::Run)
    };
    if let Some(note) = claude_code {
        eprintln!("{note}");
    }
    // On a terminal someone can step in; from a script nobody can.
    let pace = if crate::session_is_interactive() {
        crate::tuning::Pace::Attended
    } else {
        crate::tuning::Pace::Unattended
    };
    let mut agent = crate::attach_memory(crate::tuning::apply_for(agent, cfg, &model, pace), cfg)
        .with_ephemeral_system(ephemeral.as_deref().unwrap_or(""))
        .with_prefill(prefill);

    if let Some(history) = crate::load_history(&store, &session)? {
        agent.set_history(history);
        crate::idle_compact::arm(&mut agent, cfg, &store, &session);
    }
    if let Some(stream) = &stream {
        stream.emit(json!({
            "type": "start",
            "session": session,
            "model": model,
            "provider": crate::provider_label(cfg),
        }));
    }

    // Ctrl-C stops the turn (the agent ends it cleanly and the run exits
    // with 130); a second one leaves at once.
    let interrupted = Arc::new(AtomicBool::new(false));
    // Kept to the end of the run: a Ctrl-C during the review still leaves.
    let _watcher = {
        let (control, interrupted) = (control.clone(), interrupted.clone());
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                interrupted.store(true, Ordering::Relaxed);
                control.stop();
                eprintln!("\n[oscar] stopping (Ctrl-C again leaves at once)");
                if tokio::signal::ctrl_c().await.is_ok() {
                    crate::exit(130);
                }
            }
        })
    };

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
    let printer = {
        let stream = stream.clone();
        let (spent, budget_hit, control, model) = (
            spent.clone(),
            budget_hit.clone(),
            control.clone(),
            model.clone(),
        );
        tokio::spawn(async move {
            while let Some(ev) = rx.recv().await {
                // `--run-budget`: stop the turn once it is spent.
                if let (Some(budget), AgentEvent::Usage(usage)) = (budget, &ev) {
                    let total = {
                        let mut total = spent.lock().unwrap_or_else(|e| e.into_inner());
                        total.add(*usage);
                        *total
                    };
                    let tokens = total.prompt_tokens + total.completion_tokens;
                    if budget.exceeded(tokens, oscar_core::cost_usd(&model, total))
                        && !budget_hit.swap(true, Ordering::Relaxed)
                    {
                        control.stop();
                    }
                }
                if let Some(stream) = &stream {
                    let line = match &ev {
                        AgentEvent::Delta { text } => Some(json!({"type": "delta", "text": text})),
                        AgentEvent::ToolCall { name, .. } => {
                            Some(json!({"type": "tool_call", "name": name}))
                        }
                        AgentEvent::ToolResult { name, ok } => {
                            Some(json!({"type": "tool_result", "name": name, "ok": ok}))
                        }
                        AgentEvent::ToolRejected { name, code } => {
                            Some(json!({"type": "tool_rejected", "name": name, "code": code}))
                        }
                        AgentEvent::Usage(usage) => Some(json!({
                            "type": "usage",
                            "prompt_tokens": usage.prompt_tokens,
                            "completion_tokens": usage.completion_tokens,
                            "cached_tokens": usage.cached_tokens,
                            "cache_write_tokens": usage.cache_write_tokens,
                        })),
                        _ => None,
                    };
                    if let Some(line) = line {
                        stream.emit(line);
                        continue;
                    }
                }
                match ev {
                    AgentEvent::Delta { text } if format == Format::Text && !bare => {
                        print!("{}", visible(&text));
                        let _ = std::io::stdout().flush();
                    }
                    // On stderr, so stdout stays the answer or the JSON.
                    AgentEvent::ProviderNotice { message } => {
                        eprintln!("[provider] {}", visible_inline(&message))
                    }
                    other => {
                        if let Some(note) = crate::tuning::event_note(&other) {
                            eprintln!("[oscar] {note}");
                        }
                    }
                }
            }
        })
    };

    // With someone at the terminal, a status-aware terminal (Herdr) is
    // told what Oscar is doing; cleared when the run ends.
    let _status = crate::term_status::start(cfg, crate::term_status::Place::Run, None);
    crate::term_status::set(crate::term_status::State::Working);
    let outcome = agent.run_with(task, attached, Some(tx)).await;
    let _ = printer.await;
    crate::term_status::set(match &outcome {
        Ok(_) => crate::term_status::State::Done,
        Err(oscar_core::AgentError::Stopped) => crate::term_status::State::Idle,
        Err(_) if interrupted.load(Ordering::Relaxed) => crate::term_status::State::Idle,
        Err(_) => crate::term_status::State::Error,
    });
    crate::hooks::session_end(cfg, &session).await;
    let was_interrupted = interrupted.load(Ordering::Relaxed)
        || matches!(outcome, Err(oscar_core::AgentError::Stopped));
    let outcome = match outcome {
        Ok(out) => out,
        Err(e) => {
            crate::backends::shutdown().await;
            let over = budget_hit.load(Ordering::Relaxed);
            let code = if over {
                Exit::Budget.code()
            } else if was_interrupted {
                130
            } else {
                1
            };
            let text = oscar_core::redact(&e.to_string());
            if let Some(path) = &args.usage_file {
                let report = Report {
                    session: &session,
                    model: &model,
                    provider: &provider_id,
                    exit: code,
                    error: Some(&text),
                    ..Default::default()
                };
                write_usage(path, &report.json());
            }
            if let Some(stream) = &stream {
                stream.emit(json!({
                    "type": "final", "ok": false, "exit_code": code, "session": session,
                    "model": model, "error": text,
                }));
            }
            if format == Format::Text && !bare {
                println!();
            }
            if over {
                eprintln!(
                    "[oscar] {}",
                    budget_summary(budget, &spent, &model, &session)
                );
                return Ok(Exit::Budget);
            }
            if was_interrupted {
                eprintln!("[oscar] interrupted");
                return Ok(Exit::Interrupted);
            }
            return Err(anyhow!(e));
        }
    };
    // The process ends after this turn: let the memory provider finish saving,
    // and stop background processes the run started.
    agent
        .settle_memory(std::time::Duration::from_secs(15))
        .await;
    crate::backends::shutdown().await;
    // Finish the streamed answer's line before anything else (the
    // reviewer's note) is printed.
    if format == Format::Text && !bare && !outcome.text.is_empty() {
        println!();
    }

    // The skill review on the chats' count (`creation_nudge_interval`),
    // when someone watches; a run nobody watches is never reviewed.
    if pace == crate::tuning::Pace::Attended
        && !was_interrupted
        && let Some(note) = crate::reviewer(cfg, reviewer.clone(), &model)
            .skill_review_when_due(
                &session,
                &outcome.messages,
                toolsets::offers(cfg, toolsets::Surface::Cli, crate::learning::SKILL_TOOL),
            )
            .await
    {
        eprintln!("[review] {}", crate::visible_inline(&note));
    }

    let cost = crate::record_turn(&store, &session, &model, outcome.usage);
    let exit = if budget_hit.load(Ordering::Relaxed) {
        eprintln!(
            "[oscar] {}",
            budget_summary(budget, &spent, &model, &session)
        );
        Exit::Budget
    } else if was_interrupted {
        Exit::Interrupted
    } else if refused.load(Ordering::Relaxed) > 0 {
        Exit::Refused
    } else {
        Exit::Done
    };
    if exit == Exit::Refused {
        eprintln!(
            "[oscar] {} call(s) needed an approval nobody could give (exit code 2)",
            refused.load(Ordering::Relaxed)
        );
    }

    match format {
        _ if bare => {
            if !outcome.text.is_empty() {
                println!("{}", outcome.text.trim_end());
            }
        }
        Format::Json => println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "ok": true,
                "session": session,
                "model": model,
                "text": outcome.text,
                "turns": outcome.turns,
                "usage": outcome.usage,
                "cost_usd": cost,
                "exit_code": exit.code(),
            }))?
        ),
        Format::StreamJson => {
            if let Some(stream) = &stream {
                stream.emit(json!({
                    "type": "final",
                    "ok": exit == Exit::Done,
                    "exit_code": exit.code(),
                    "session": session,
                    "model": model,
                    "text": outcome.text,
                    "turns": outcome.turns,
                    "usage": outcome.usage,
                    "cost_usd": cost,
                }));
            }
        }
        Format::Text => {}
    }
    if let Some(path) = &args.usage_file {
        let report = Report {
            session: &session,
            model: &model,
            provider: &provider_id,
            usage: outcome.usage,
            cost,
            turns: outcome.turns,
            exit: exit.code(),
            error: None,
        };
        write_usage(path, &report.json());
    }

    let tokens = outcome.usage.prompt_tokens + outcome.usage.completion_tokens;
    tracing::info!(session = %session, turns = outcome.turns, tokens, "run complete");
    Ok(exit)
}

/// What a run stopped by `--run-budget` says: the budget, what it spent,
/// and how to carry on.
fn budget_summary(
    budget: Option<Budget>,
    spent: &Mutex<oscar_core::Usage>,
    model: &str,
    session: &str,
) -> String {
    let total = *spent.lock().unwrap_or_else(|e| e.into_inner());
    let tokens = total.prompt_tokens + total.completion_tokens;
    let cost = oscar_core::cost_usd(model, total)
        .map(|c| format!(", about {}", oscar_core::format_usd(c)))
        .unwrap_or_default();
    format!(
        "run budget reached ({}): stopped after {tokens} tokens ({} in, {} out){cost}. The \
         session is saved: `oscar run -r {session} \"continue\"` carries on (exit code 3)",
        budget.map(Budget::shown).unwrap_or_default(),
        total.prompt_tokens,
        total.completion_tokens
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exit_codes_are_the_documented_ones() {
        assert_eq!(Exit::Done.code(), 0);
        assert_eq!(Exit::Refused.code(), 2);
        assert_eq!(Exit::Budget.code(), 3);
        assert_eq!(Exit::Interrupted.code(), 130);
    }

    #[test]
    fn run_budgets_read_as_dollars_or_tokens() {
        assert_eq!(Budget::parse("$0.50").unwrap(), Budget::Usd(0.5));
        assert_eq!(Budget::parse("2$").unwrap(), Budget::Usd(2.0));
        assert_eq!(Budget::parse("1.25").unwrap(), Budget::Usd(1.25));
        assert_eq!(Budget::parse("200k").unwrap(), Budget::Tokens(200_000));
        assert_eq!(Budget::parse("1M").unwrap(), Budget::Tokens(1_000_000));
        assert_eq!(Budget::parse("5000").unwrap(), Budget::Tokens(5000));
        for bad in ["", "0", "$0", "-1", "lots", "$", "k", "1.2.3"] {
            assert!(Budget::parse(bad).is_err(), "{bad}");
        }
        assert!(Budget::Tokens(100).exceeded(100, None));
        assert!(!Budget::Tokens(100).exceeded(99, Some(9.0)));
        assert!(Budget::Usd(0.5).exceeded(1, Some(0.51)));
        assert!(
            !Budget::Usd(0.5).exceeded(1_000_000, None),
            "no price: no stop"
        );
        let spent = Mutex::new(oscar_core::Usage {
            prompt_tokens: 900,
            completion_tokens: 200,
            ..Default::default()
        });
        let text = budget_summary(Some(Budget::Tokens(1000)), &spent, "m", "s-1");
        assert!(text.contains("run budget reached (1000 tokens)"), "{text}");
        assert!(text.contains("stopped after 1100 tokens (900 in, 200 out)"));
        assert!(text.contains("oscar run -r s-1"));
    }

    #[test]
    fn the_usage_report_says_how_the_run_ended() {
        let usage = oscar_core::Usage {
            prompt_tokens: 10,
            completion_tokens: 5,
            ..Default::default()
        };
        let report = Report {
            session: "s-1",
            usage,
            cost: Some(0.5),
            turns: 2,
            exit: 2,
            ..Default::default()
        }
        .json();
        assert_eq!(report["total_tokens"], 15);
        assert_eq!(report["refused"], true);
        assert_eq!(report["ok"], false);
        assert_eq!(report["interrupted"], false);
        let report = Report {
            usage,
            turns: 1,
            ..Default::default()
        }
        .json();
        assert_eq!(report["ok"], true);
        assert!(report["cost_usd"].is_null());
    }
}

//! Scheduled jobs on the command line, in chats and in the gateway.
//!
//! - `oscar cron …`: list, add, edit, show, remove, pause, resume,
//!   pause-all, resume-all, run (queue for the gateway, or `--here` in this
//!   terminal), cancel (the run in flight), runs, status.
//! - The scheduler runs inside `oscar gateway serve` ([`service`]): each
//!   job is an agent turn with Oscar's tools, in a conversation of its own,
//!   unattended ([`JobApprover`]); its result goes out through the outbox.
//!   A job may run a `check` command first (it decides whether the model is
//!   woken) or a `script` instead of the model; both go through the same
//!   approval gate as the model's shell commands, with nobody to ask.
//! - `!cron` in a chat lists, runs, pauses, resumes, cancels and removes
//!   that chat's jobs and shows their status; `/cron` in the terminal chats
//!   does the same for every job.
//!
//! Settings (config.toml or the environment): `timezone`, `cron`
//! (on/off), `cron_max_jobs`, `cron_min_interval`, `cron_timeout`,
//! `cron_parallel`, `cron_model`, `cron_wrap`, `cron_retry_unreachable`.

use crate::chat_gateway::Shared;
use crate::config::Settings;
use crate::connectors::Lookup;
use crate::gateway_cmd::Service;
use crate::helpers::Pick;
use crate::messaging::{SendMessage, Via};
use crate::targets::ChatTargets;
use crate::{ApproveMode, Cfg, Source, attach_memory, media, provider_label, record_turn, toolbox};
use anyhow::{Result, anyhow};
use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use clap::{Args, Subcommand};
use oscar_core::{Agent, Approver, CallSettings, Decision, Provider, Tool, ToolContext};
use oscar_cron::Tz;
use oscar_cron::ops::{self, Changes, Ctx, HostChecks, Spec};
use oscar_cron::schedule::{human_duration, local_time, parse_duration};
use oscar_cron::scheduler::{deliver_entries, failure_marker};
use oscar_cron::tool::parse_delivery;
use oscar_cron::{
    CronTool, Deliver, DeliverError, Limits, Message, Origin, RunOutput, RunRequest, Runner,
    Scheduler, SystemClock, Target,
};
use oscar_gateway::outbox::Outbox;
use oscar_state::{Job, JobSettings, SessionWriter, Store};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What a job runs with, beyond its prompt and schedule.
#[derive(Args, Default, Clone)]
pub(crate) struct JobFlags {
    /// Skills loaded in full for each run (comma-separated names).
    #[arg(long)]
    skills: Option<String>,
    /// The model its runs use: `model` or `provider:model` (default:
    /// cron_model, else the main model).
    #[arg(long)]
    model: Option<String>,
    /// Reasoning effort for its runs: none, minimal, low, medium, high, xhigh
    /// or max.
    #[arg(long)]
    reasoning: Option<String>,
    /// The folder its runs work in (relative to the workspace, inside it).
    #[arg(long)]
    workdir: Option<String>,
    /// The time zone its schedule is read in (an IANA name).
    #[arg(long)]
    timezone: Option<String>,
    /// With --no-catch-up: how many minutes late a missed run may still
    /// start (0-1440).
    #[arg(long)]
    grace: Option<i64>,
    /// Which tools its runs get (e.g. `web,files` or `-bash`).
    #[arg(long)]
    toolsets: Option<String>,
    /// A shell command run instead of the model; its output is the result.
    #[arg(long)]
    script: Option<String>,
    /// A shell command run before the model: exit 0 wakes it (with the
    /// output as context), exit 1 or a last line `{"wake": false}` skips
    /// the run quietly.
    #[arg(long)]
    check: Option<String>,
    /// A job whose last result is put before the prompt (`self`: this
    /// job's own last result).
    #[arg(long)]
    context_from: Option<String>,
    /// The header and footer around delivered results: on, off or inherit
    /// (cron_wrap).
    #[arg(long)]
    wrap: Option<String>,
    /// Priority processing for its runs, billed at the provider's priority
    /// rates: on (where the provider offers it), off or inherit
    /// (fast_mode).
    #[arg(long)]
    fast: Option<String>,
}

fn on_off(value: &str) -> Result<Option<bool>, String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" => Ok(Some(true)),
        "off" | "false" | "no" => Ok(Some(false)),
        "inherit" | "default" | "" => Ok(None),
        other => Err(format!("`{other}` is not on, off or inherit")),
    }
}

impl JobFlags {
    fn settings(&self) -> Result<JobSettings, String> {
        Ok(JobSettings {
            skills: self
                .skills
                .as_deref()
                .map(|s| s.split(',').map(|p| p.trim().to_string()).collect())
                .unwrap_or_default(),
            model: self.model.clone(),
            reasoning: self.reasoning.clone(),
            workdir: self.workdir.clone(),
            timezone: self.timezone.clone(),
            grace_secs: self.grace.map(|m| m * 60),
            toolsets: self.toolsets.clone(),
            script: self.script.clone(),
            check: self.check.clone(),
            context_from: self.context_from.clone(),
            wrap: self.wrap.as_deref().map(on_off).transpose()?.flatten(),
            fast: self.fast.as_deref().map(on_off).transpose()?.flatten(),
        })
    }

    /// The flags given, as changes.
    fn changes(&self) -> Result<Changes, String> {
        let some = |v: &Option<String>| v.clone().map(Some);
        Ok(Changes {
            skills: self
                .skills
                .as_deref()
                .map(|s| s.split(',').map(|p| p.trim().to_string()).collect()),
            model: some(&self.model),
            reasoning: some(&self.reasoning),
            workdir: some(&self.workdir),
            timezone: some(&self.timezone),
            grace_secs: self.grace.map(|m| Some(m * 60)),
            toolsets: some(&self.toolsets),
            script: some(&self.script),
            check: some(&self.check),
            context_from: some(&self.context_from),
            wrap: self.wrap.as_deref().map(on_off).transpose()?,
            fast: self.fast.as_deref().map(on_off).transpose()?,
            ..Default::default()
        })
    }
}

#[derive(Subcommand)]
pub(crate) enum CronCmd {
    /// List the scheduled jobs, and whether a scheduler is running.
    List,
    /// Add a job: a prompt run on a schedule. Results are stored unless
    /// --deliver names a chat.
    Add {
        /// When: `0 9 * * 1-5`, `every day at 9am`, `every 30m` (or just
        /// `30m`), `in 20 minutes`, `tomorrow at 9am`, `2026-12-01 09:00`.
        schedule: String,
        /// What to do each run (self-contained: the run knows nothing
        /// else). May be left out with --script.
        prompt: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// Where results go: `inbox` (the default: `oscar inbox`),
        /// `platform:chat_id`, a platform (its home channel), `all` (every
        /// home channel), several separated by commas, or `none` (stored
        /// only).
        #[arg(long)]
        deliver: Option<String>,
        /// Stop after this many runs.
        #[arg(long)]
        repeat: Option<i64>,
        /// Skip a run that is too late after Oscar was not running, instead
        /// of running it once.
        #[arg(long)]
        no_catch_up: bool,
        /// Create it paused.
        #[arg(long)]
        paused: bool,
        #[command(flatten)]
        flags: Box<JobFlags>,
    },
    /// Change a job: only what is given changes.
    Edit {
        job: String,
        #[arg(long)]
        schedule: Option<String>,
        #[arg(long)]
        prompt: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// Where results go (as for add); `none` stores them only.
        #[arg(long)]
        deliver: Option<String>,
        /// Stop after this many runs.
        #[arg(long, conflicts_with = "no_repeat")]
        repeat: Option<i64>,
        /// No run limit.
        #[arg(long)]
        no_repeat: bool,
        /// Run a missed job once after downtime: on or off.
        #[arg(long)]
        catch_up: Option<String>,
        #[command(flatten)]
        flags: Box<JobFlags>,
        /// Settings back to their defaults (comma-separated): skills,
        /// model, reasoning, workdir, timezone, grace, toolsets, script,
        /// check, context_from, wrap, fast.
        #[arg(long)]
        clear: Option<String>,
    },
    /// Show one job: its prompt, schedule, settings and recent runs.
    Show { job: String },
    /// Remove a job and its run history.
    Remove { job: String },
    /// Pause a job.
    Pause { job: String },
    /// Resume a paused job (from now; runs missed while paused are not run).
    Resume { job: String },
    /// Pause every job.
    PauseAll,
    /// Resume every paused job (each from now).
    ResumeAll,
    /// Run a job now: the gateway's scheduler picks it up at its next check.
    /// With --here it runs in this terminal instead (unattended, as it
    /// would in the gateway) and the result is printed, not delivered.
    Run {
        job: String,
        #[arg(long)]
        here: bool,
    },
    /// Stop a job's run in flight (the scheduler notices within seconds).
    Cancel { job: String },
    /// Recent runs (of one job, or of all), newest first.
    Runs {
        job: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// The scheduler: whether it runs, the next runs, what is failing.
    Status,
}

/// A duration setting: `10m`, `1h`, `90s`; a bare number is minutes.
fn duration_setting(lookup: &Lookup, var: &str, default: i64, low: i64, high: i64) -> i64 {
    let Some(raw) = lookup.get(var) else {
        return default;
    };
    let secs = if raw.chars().all(|c| c.is_ascii_digit()) {
        raw.parse::<i64>().ok().map(|m| m * 60)
    } else {
        parse_duration(&raw)
    };
    match secs {
        Some(s) if (low..=high).contains(&s) => s,
        _ => {
            tracing::warn!(
                "{var} `{raw}` is not a duration from {} to {}; using {}",
                human_duration(low),
                human_duration(high),
                human_duration(default)
            );
            default
        }
    }
}

fn number_setting(lookup: &Lookup, var: &str, default: usize, low: usize, high: usize) -> usize {
    let Some(raw) = lookup.get(var) else {
        return default;
    };
    match raw.parse::<usize>() {
        Ok(n) if (low..=high).contains(&n) => n,
        _ => {
            tracing::warn!("{var} `{raw}` is not a number from {low} to {high}; using {default}");
            default
        }
    }
}

fn switch_setting(lookup: &Lookup, var: &str, default: bool) -> bool {
    match lookup.get(var) {
        None => default,
        Some(raw) => match on_off(&raw) {
            Ok(Some(on)) => on,
            _ => {
                tracing::warn!("{var} `{raw}` is not on or off; using the default");
                default
            }
        },
    }
}

/// The time zone and the limits, from the settings.
pub(crate) fn settings(lookup: &Lookup) -> (Tz, Limits) {
    let tz = match oscar_cron::zone::zone(lookup.get("OSCAR_TIMEZONE").as_deref()) {
        Ok(tz) => tz,
        Err(e) => {
            tracing::warn!("{e}; using the system's time zone");
            oscar_cron::zone::system_zone()
        }
    };
    let limits = Limits {
        max_jobs: number_setting(lookup, "OSCAR_CRON_MAX_JOBS", 50, 1, 1000),
        min_interval: duration_setting(lookup, "OSCAR_CRON_MIN_INTERVAL", 60, 60, 86_400),
        timeout: Duration::from_secs(duration_setting(
            lookup,
            "OSCAR_CRON_TIMEOUT",
            600,
            60,
            6 * 3600,
        ) as u64),
        parallel: number_setting(lookup, "OSCAR_CRON_PARALLEL", 1, 1, 4),
        wrap: switch_setting(lookup, "OSCAR_CRON_WRAP", true),
        retry_unreachable: switch_setting(lookup, "OSCAR_CRON_RETRY_UNREACHABLE", true),
    };
    (tz, limits)
}

/// `cron = "off"` keeps the scheduler out of the gateway.
fn scheduler_on(lookup: &Lookup) -> bool {
    !lookup.get("OSCAR_CRON").is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "off" | "false" | "0" | "no"
        )
    })
}

/// How often the scheduler looks at the database when nothing is due
/// sooner (it is woken at once by jobs created in the gateway itself).
fn poll(lookup: &Lookup) -> Duration {
    Duration::from_secs(
        lookup
            .get("OSCAR_CRON_POLL")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|s| (1..=300).contains(s))
            .unwrap_or(30),
    )
}

// ---- unattended approvals --------------------------------------------------

/// Approvals for a job's turn: nobody is there to ask. The unattended
/// policy (`unattended_approve`, see `approvals::unattended_mode`) decides:
/// under `auto`, what is not dangerous runs and is written to the audit
/// log; under `smart`, what the reviewer approves runs (the guard in front
/// of this approver asks it); anything else that needs approval is refused
/// at once (never waited on) and listed in the job's result. Dangerous
/// commands are always refused here: under `yolo` the guard in front has
/// let run what that mode covers, so one that comes here is a person's in
/// every mode, and the rest is as under `auto`.
pub(crate) struct JobApprover {
    mode: ApproveMode,
    audit: std::path::PathBuf,
    session: String,
    refused: Arc<Mutex<Vec<String>>>,
}

impl JobApprover {
    pub fn new(cfg: &Cfg, session: &str) -> Self {
        Self::with_mode(cfg, session, crate::approvals::unattended_mode(cfg).0)
    }

    /// With `mode` instead of the unattended policy (a webhook's own
    /// `approve`).
    pub fn with_mode(cfg: &Cfg, session: &str, mode: ApproveMode) -> Self {
        Self {
            mode,
            audit: cfg.home.join("audit").join("approvals.jsonl"),
            session: session.to_string(),
            refused: Arc::default(),
        }
    }

    /// The refusals so far, one line each.
    pub fn refused(&self) -> Vec<String> {
        self.refused.lock().map(|r| r.clone()).unwrap_or_default()
    }

    fn note(&self, prompt: &oscar_core::ApprovalPrompt, why: &str) {
        let first = prompt.detail.lines().next().unwrap_or("").trim();
        let mut what: String = first.chars().take(120).collect();
        if what.len() < first.len() {
            what.push('…');
        }
        if let Ok(mut refused) = self.refused.lock() {
            refused.push(format!("{}: {what} ({why})", prompt.tool));
        }
    }
}

#[async_trait]
impl Approver for JobApprover {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        if prompt.dangerous {
            self.note(prompt, "dangerous: never run without a person");
            return Decision::Deny(match self.mode {
                ApproveMode::Yolo => "dangerous command refused: this one needs a person in \
                                      every approval mode, and this is a scheduled job running \
                                      unattended. Do not retry it; report what you would have \
                                      needed."
                    .into(),
                _ => "dangerous command refused: this is a scheduled job running unattended, \
                      and a dangerous command needs a person to approve it. Do not retry it; \
                      report what you would have needed."
                    .into(),
            });
        }
        match self.mode {
            ApproveMode::Auto | ApproveMode::Yolo => {
                match crate::audit_auto(&self.audit, &self.session, prompt) {
                    Ok(()) => Decision::Allow,
                    Err(e) => {
                        self.note(prompt, "the audit log could not be written");
                        Decision::Deny(format!("audit log unavailable: {e}"))
                    }
                }
            }
            ApproveMode::Ask => {
                self.note(prompt, "needs approval");
                Decision::Deny(
                    "needs approval, and nobody is attached to this scheduled job (approval \
                     mode `ask`). Find a way that needs no approval, or report what you would \
                     need."
                        .into(),
                )
            }
            ApproveMode::Smart => {
                self.note(prompt, "the reviewer left it to a person");
                Decision::Deny(
                    "the approval reviewer left this to a person, and nobody is attached to \
                     this scheduled job. Find a way that needs no approval, or report what you \
                     would need."
                        .into(),
                )
            }
            ApproveMode::Never => {
                self.note(prompt, "needs approval");
                Decision::Deny(
                    "needs approval, and nobody is attached to this scheduled job \
                     (unattended_approve = never). Find a way that needs no approval, or \
                     report what you would need."
                        .into(),
                )
            }
        }
    }
}

// ---- running a job ---------------------------------------------------------

/// Stops the background processes a run started, however it ends (a time
/// out drops the run mid-way).
struct StopProcesses(String);

impl Drop for StopProcesses {
    fn drop(&mut self) {
        oscar_tools::process::global().kill_owned(&self.0);
    }
}

/// What an unattended turn is told about approvals.
pub(crate) fn approvals_note(cfg: &Cfg) -> &'static str {
    match crate::approvals::unattended_mode(cfg).0 {
        ApproveMode::Auto => {
            "Tools that need approval run under the auto mode and are logged, but dangerous \
             commands are always refused."
        }
        ApproveMode::Smart => {
            "Tools that need approval run only when a reviewer model approves them; anything \
             it does not approve is refused, and dangerous commands are always refused."
        }
        ApproveMode::Yolo => {
            "Tools that need approval run without asking and are logged, dangerous commands \
             too: nobody reviews a command before it runs, so be careful with what cannot be \
             undone. What the policy refuses stays refused, and so does a change to Oscar's \
             own settings."
        }
        ApproveMode::Ask | ApproveMode::Never => {
            "Tools that need approval are refused, so work with what runs without approval."
        }
    }
}

/// What a run is told before its prompt.
fn preamble(cfg: &Cfg, request: &RunRequest) -> String {
    let job = &request.job;
    let approvals = approvals_note(cfg);
    let delivered = match job.deliver.as_deref() {
        Some(deliver) => {
            let chats: Vec<String> = deliver_entries(deliver)
                .into_iter()
                .filter(|e| !e.eq_ignore_ascii_case("inbox"))
                .collect();
            let inbox = oscar_state::delivers_to_inbox(deliver);
            match (chats.is_empty(), inbox) {
                (true, true) => {
                    "Your final answer goes to the owner's inbox, where they read it later and \
                     can continue this conversation"
                        .to_string()
                }
                (false, true) => format!(
                    "Your final answer is posted to {} and filed in the owner's inbox",
                    chats.join(", ")
                ),
                _ => format!("Your final answer is posted to {}", chats.join(", ")),
            }
        }
        None => "Your final answer is stored (it is not sent anywhere)".to_string(),
    };
    format!(
        "[Scheduled job \"{}\" ({}), run due {}. You are running unattended: nobody reads \
         along, nobody can answer questions, and nobody can approve anything. {approvals} \
         {delivered}; write it for the person who reads it there. If there is nothing worth \
         reporting, answer exactly {} and nothing is sent. If the job failed (what it checks is \
         broken, or you could not do it), start your answer with {} on its own line, then say \
         what went wrong.]",
        job.name,
        job.id,
        local_time(request.scheduled_for, request.tz),
        oscar_cron::scheduler::SILENT,
        oscar_cron::scheduler::FAILURE,
    )
}

/// The whole prompt of a model run: the preamble, the job's skills, the
/// result it reads from another job, what its check printed, its prompt.
fn job_prompt(cfg: &Cfg, request: &RunRequest, check: Option<&str>) -> String {
    let job = &request.job;
    let mut prompt = preamble(cfg, request);
    if !job.settings.skills.is_empty() {
        let library = crate::library(cfg);
        let mut loaded = String::new();
        for name in &job.settings.skills {
            if let Ok(skill) = library.get(name).map(|skill| library.with_notes(skill)) {
                loaded.push_str(&format!("\n## {}\n\n{}\n", skill.name, skill.body.trim()));
            }
        }
        if !loaded.is_empty() {
            prompt.push_str("\n\n# Skills loaded for this job\nFollow them where they apply.\n");
            prompt.push_str(&loaded);
        }
    }
    if let Some(context) = &request.context {
        prompt.push_str("\n\n");
        prompt.push_str(context.trim());
    }
    if let Some(check) = check.filter(|c| !c.trim().is_empty()) {
        prompt.push_str("\n\n## What the job's check printed\n");
        prompt.push_str(&oscar_cron::scheduler::head_and_tail(
            check.trim(),
            oscar_cron::scheduler::CONTEXT_CHARS,
        ));
    }
    prompt.push_str("\n\n");
    prompt.push_str(&job.prompt);
    prompt
}

/// What an unattended turn runs with.
pub(crate) struct Unattended<'a> {
    pub cfg: &'a Cfg,
    pub provider: Arc<dyn Provider>,
    pub model: &'a str,
    pub store: &'a Arc<Mutex<Store>>,
    pub system: &'a str,
}

impl Unattended<'_> {
    /// One agent turn nobody watches: a fresh conversation `session`,
    /// Oscar's tools minus the ones that need a person or would start more
    /// work (`clarify`, `cronjob`, `send_message`), [`JobApprover`]
    /// approvals. `origin` is recorded on cards the turn creates.
    pub async fn run(&self, session: &str, prompt: &str, origin: Option<String>) -> RunOutput {
        run_unattended(self, session, prompt, origin, None, None).await
    }

    /// [`Unattended::run`] with approval mode `mode` instead of the
    /// unattended policy (still never asking anyone).
    pub async fn run_as(
        &self,
        session: &str,
        prompt: &str,
        origin: Option<String>,
        mode: ApproveMode,
    ) -> RunOutput {
        run_unattended(self, session, prompt, origin, Some(mode), None).await
    }

    /// [`Unattended::run`] with the model's call settings (output cap,
    /// reasoning) given.
    pub async fn run_with(
        &self,
        session: &str,
        prompt: &str,
        origin: Option<String>,
        call: CallSettings,
    ) -> RunOutput {
        run_unattended(self, session, prompt, origin, None, Some(call)).await
    }
}

async fn run_unattended(
    u: &Unattended<'_>,
    session: &str,
    prompt: &str,
    origin: Option<String>,
    mode: Option<ApproveMode>,
    call: Option<CallSettings>,
) -> RunOutput {
    let (cfg, model, store) = (u.cfg, u.model, u.store);
    let provider = u.provider.clone();
    let session = session.to_string();
    if let Ok(s) = store.lock()
        && !s.session_exists(&session).unwrap_or(false)
    {
        let _ = s.create_session_with_id(&session, model, &cfg.workspace.display().to_string());
    }
    let _stop = StopProcesses(session.clone());
    let jobs = Arc::new(match mode {
        Some(mode) => JobApprover::with_mode(cfg, &session, mode),
        None => JobApprover::new(cfg, &session),
    });
    // What the reviewer refuses (smart) is listed with the other refusals.
    let listed = jobs.clone();
    let guarded: Arc<dyn Approver> =
        crate::approvals::Guard::new(cfg, jobs.clone(), jobs.mode, &session)
            .with_nobody(true)
            .with_refusals(Arc::new(move |prompt, why| {
                listed.note(prompt, &format!("refused by the reviewer: {why}"))
            }))
            .arc();
    let mut extras: Vec<Box<dyn Tool>> = vec![
        Box::new(oscar_tools::SendFile),
        Box::new(oscar_state::KanbanTool::new(store.clone(), &session).with_origin(origin)),
    ];
    if let Some(browser) = crate::own_browser(cfg) {
        extras.push(Box::new(browser));
    }
    let (tools, _jail) = toolbox(
        cfg,
        provider.clone(),
        guarded.clone(),
        extras,
        Some((store, &session)),
        crate::toolsets::Surface::Cron,
    );
    let agent = Agent::new(
        provider,
        tools,
        guarded,
        model.to_string(),
        u.system.to_string(),
        ToolContext::new(cfg.workspace.clone())
            .with_reach(cfg.reach())
            .with_vision(media::vision(cfg, model)),
    )
    .with_recorder(Box::new(SessionWriter::new(store.clone(), session.clone())))
    .with_conversation(session.clone())
    .with_provider_label(provider_label(cfg))
    .with_max_turns(30);
    // The guards of a run nobody watches; the output cap, reasoning and
    // compression as a chat on this model has them (`cfg` carries the
    // settings of the model the run is on). What the job sets itself wins.
    let mut agent = crate::tuning::guard(agent, cfg, model, crate::tuning::Pace::Unattended);
    if let Some(call) = call {
        agent = agent.with_call_settings(call);
    }
    let mut agent = attach_memory(agent, cfg);
    let outcome = agent.run(prompt, None).await;
    let refused = jobs.refused();
    match outcome {
        Ok(outcome) => {
            record_turn(store, &session, model, outcome.usage);
            agent.settle_memory(Duration::from_secs(10)).await;
            RunOutput {
                ok: true,
                text: if outcome.text.trim().is_empty() {
                    "(the run ended without an answer)".into()
                } else {
                    outcome.text
                },
                refused,
                attachments: outcome.attachments,
                ..Default::default()
            }
        }
        Err(e) => RunOutput {
            ok: false,
            // The provider out of reach (network, time-out, overloaded):
            // the scheduler runs the job again a little later.
            unreachable: matches!(&e, oscar_core::AgentError::Provider(p) if p.is_transient()),
            text: oscar_core::redact(&format!("The run failed: {e}")),
            refused,
            attachments: Vec::new(),
            ..Default::default()
        },
    }
}

/// A job's folder: relative to the workspace, existing, and within what
/// tools reach (inside the workspace; in host mode anywhere but Oscar's
/// own data).
pub(crate) fn job_workdir(cfg: &Cfg, dir: &str) -> Result<PathBuf, String> {
    let given = Path::new(dir.trim());
    let path = if given.is_absolute() {
        given.to_path_buf()
    } else {
        cfg.workspace.join(given)
    };
    let path = path
        .canonicalize()
        .map_err(|_| format!("the folder {} does not exist", path.display()))?;
    if !path.is_dir() {
        return Err(format!("{} is not a folder", path.display()));
    }
    let workspace = cfg
        .workspace
        .canonicalize()
        .unwrap_or_else(|_| cfg.workspace.clone());
    match cfg.reach() {
        oscar_core::Reach::Host { protected, .. } => {
            let inside_protected = protected.iter().any(|p| {
                let p = p.canonicalize().unwrap_or_else(|_| p.clone());
                path.starts_with(&p)
            });
            if inside_protected {
                Err(format!(
                    "{} is inside Oscar's own data, which tools may not reach",
                    path.display()
                ))
            } else {
                Ok(path)
            }
        }
        _ if path.starts_with(&workspace) => Ok(path),
        _ => Err(format!(
            "{} is outside the workspace ({}); a job's folder must be inside it",
            path.display(),
            workspace.display()
        )),
    }
}

/// The model a job runs on: its own, else `cron_model`, else the main one
/// (`None`).
fn model_spec(lookup: &Lookup, job: &Job) -> Option<String> {
    job.settings
        .model
        .clone()
        .or_else(|| lookup.get("OSCAR_CRON_MODEL"))
        .filter(|m| !m.trim().is_empty())
}

/// What a job's own settings make of the `configured` call settings of its
/// model: its reasoning level instead of `reasoning_effort`, and priority
/// processing off, or on where the provider offers it (`offered`), instead
/// of `fast_mode`. `None`: the job sets neither.
fn job_call(
    settings: &JobSettings,
    configured: &dyn Fn() -> CallSettings,
    offered: &dyn Fn() -> Result<&'static str, String>,
) -> Option<CallSettings> {
    if settings.reasoning.is_none() && settings.fast.is_none() {
        return None;
    }
    let mut call = configured();
    if let Some(level) = &settings.reasoning {
        call.reasoning = oscar_core::ReasoningEffort::parse(level);
    }
    match settings.fast {
        Some(false) => call.fast = false,
        Some(true) => call.fast = offered().is_ok(),
        None => {}
    }
    Some(call)
}

/// Settings for `spec` (`model` or `provider:model`): the main ones with
/// another model, or another provider's resolved from scratch.
pub(crate) fn settings_for(cfg: &Cfg, spec: &str) -> Result<Settings, String> {
    settings_with_model(&cfg.home, cfg.main_settings(), spec)
}

/// [`settings_for`] from `base` settings and Oscar's home.
pub(crate) fn settings_with_model(
    home: &Path,
    base: &Settings,
    spec: &str,
) -> Result<Settings, String> {
    let pick = Pick::parse(spec)?;
    let primary = base.provider_id();
    match pick.provider {
        Some(provider) if Some(provider) != primary => {
            Settings::for_provider(home, provider, &pick.model)
        }
        _ => {
            let provider = primary.ok_or("no provider configured")?;
            let mut settings = base.clone();
            settings.model = Some((
                oscar_providers::normalize_model(provider, &pick.model),
                Source::Flag("cron_model"),
            ));
            Ok(settings)
        }
    }
}

/// What only this host can check about a job's settings.
pub(crate) struct CliChecks {
    cfg: Cfg,
}

impl CliChecks {
    pub fn new(cfg: &Cfg) -> Self {
        Self { cfg: cfg.clone() }
    }
}

impl HostChecks for CliChecks {
    fn workdir(&self, dir: &str) -> Result<String, String> {
        job_workdir(&self.cfg, dir).map(|p| p.display().to_string())
    }

    fn skill(&self, name: &str) -> Result<(), String> {
        crate::library(&self.cfg)
            .get(name)
            .map(|_| ())
            .map_err(|e| format!("no skill `{name}` ({e})"))
    }

    fn model(&self, spec: &str) -> Result<(), String> {
        settings_for(&self.cfg, spec)?
            .build()
            .map(|_| ())
            .map_err(|e| format!("model `{spec}`: {e}"))
    }
}

/// What a script or check command came to.
#[derive(Debug)]
enum Ran {
    /// It ran; its exit status and output (secrets redacted).
    Done { code: i32, output: String },
    /// It never ran: the policy or the approval refused it.
    Refused { why: String, refused: Vec<String> },
}

/// The output without the `[exit status N]` line the shell tool adds, and
/// the status (0 when the call went well, -1 when it failed to run).
fn split_status(content: &str, ok: bool) -> (String, i32) {
    if ok {
        return (content.to_string(), 0);
    }
    let trimmed = content.trim_end();
    if let Some(start) = trimmed.rfind("[exit status ")
        && let Some(code) = trimmed[start + "[exit status ".len()..]
            .strip_suffix(']')
            .and_then(|c| c.trim().parse::<i32>().ok())
    {
        return (trimmed[..start].trim_end().to_string(), code);
    }
    (content.to_string(), -1)
}

/// Run a job's script or check: the shell tool alone, through the same
/// gate as the model's commands, with the unattended approvals (nobody is
/// asked; auto runs what is not dangerous and logs it).
async fn run_command(cfg: &Cfg, session: &str, command: &str, timeout: Duration) -> Ran {
    let jobs = Arc::new(JobApprover::new(cfg, session));
    let listed = jobs.clone();
    let guarded: Arc<dyn Approver> =
        crate::approvals::Guard::new(cfg, jobs.clone(), jobs.mode, session)
            .with_nobody(true)
            .with_refusals(Arc::new(move |prompt, why| {
                listed.note(prompt, &format!("refused by the reviewer: {why}"))
            }))
            .arc();
    let jail = oscar_tools::Jail::detect(&cfg.workspace);
    let registry = oscar_core::tool::Registry::new().with(crate::bash_tool(cfg, &jail));
    let call = oscar_core::ToolCall {
        id: "job-command".into(),
        name: "bash".into(),
        arguments: json!({
            "command": command,
            "timeout_ms": timeout.as_millis().min(u128::from(u64::MAX)) as u64,
        }),
    };
    let ctx = ToolContext::new(cfg.workspace.clone()).with_reach(cfg.reach());
    let _stop = StopProcesses(session.to_string());
    match oscar_core::gate::run_gated(&registry, guarded.as_ref(), &call, &ctx, || {}).await {
        oscar_core::Gated::Rejected(rejection) => Ran::Refused {
            why: rejection.message,
            refused: jobs.refused(),
        },
        oscar_core::Gated::Ran { content, ok, .. } => {
            let (output, code) = split_status(&content, ok);
            Ran::Done { code, output }
        }
    }
}

/// What a check's output says: wake the model (with what to tell it), or
/// not (why).
enum Wake {
    Yes(Option<String>),
    No(String),
}

/// A check that exited 0: a last line `{"wake": false}` (or `wakeAgent`)
/// skips the run; `{"wake": true, "context": …}` wakes it with that
/// context; any other output is the context.
fn wake_decision(output: &str) -> Wake {
    let last = output
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(last) {
        let wake = map
            .get("wake")
            .or_else(|| map.get("wakeAgent"))
            .and_then(Value::as_bool);
        if wake == Some(false) {
            return Wake::No(
                map.get("reason")
                    .and_then(Value::as_str)
                    .unwrap_or("the check said there is nothing to do")
                    .to_string(),
            );
        }
        if let Some(context) = map.get("context") {
            let text = match context {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            return Wake::Yes((!text.trim().is_empty()).then_some(text));
        }
    }
    let text = output.trim();
    Wake::Yes((!text.is_empty()).then(|| text.to_string()))
}

fn skipped(why: String) -> RunOutput {
    RunOutput {
        ok: true,
        text: format!("Not run: {why}."),
        skipped: true,
        ..Default::default()
    }
}

fn failed(text: String) -> RunOutput {
    RunOutput {
        ok: false,
        text,
        ..Default::default()
    }
}

/// The main provider and model, and the settings they came from, as of now
/// (the gateway's follow config.toml while it runs).
pub(crate) type MainModel =
    Arc<dyn Fn() -> (Arc<dyn Provider>, String, crate::config::Settings) + Send + Sync>;

/// A main model that never changes.
pub(crate) fn fixed_main(
    provider: Arc<dyn Provider>,
    model: String,
    settings: crate::config::Settings,
) -> MainModel {
    Arc::new(move || (provider.clone(), model.clone(), settings.clone()))
}

/// Runs jobs: the check, the script or the model turn, each as the job's
/// settings say.
pub(crate) struct JobRunner {
    cfg: Cfg,
    /// The main provider and model, when already built (the gateway's).
    main: Option<MainModel>,
    store: Arc<Mutex<Store>>,
    system: String,
    /// The longest a script or check may take (`cron_timeout`).
    timeout: Duration,
}

impl JobRunner {
    /// The configuration a run works with: its folder and its tools.
    fn job_cfg(&self, job: &Job) -> Result<Cfg, String> {
        let mut cfg = self.cfg.clone();
        if let Some(dir) = &job.settings.workdir {
            let path = job_workdir(&self.cfg, dir)?;
            cfg = cfg.with_workspace(&path).map_err(|e| e.to_string())?;
        }
        if let Some(spec) = &job.settings.toolsets {
            cfg.tool_flags.push(crate::toolsets::Layer {
                source: format!("job {}'s toolsets", job.id),
                text: spec.clone(),
            });
        }
        Ok(cfg)
    }

    /// The provider and model a run uses, and the configuration with them.
    fn job_model(&self, cfg: &Cfg, job: &Job) -> Result<(Arc<dyn Provider>, String, Cfg), String> {
        match model_spec(&Lookup::load(&cfg.home), job) {
            None => match &self.main {
                Some(main) => {
                    let (provider, model, settings) = main();
                    let mut cfg = cfg.clone();
                    cfg.settings = settings;
                    Ok((provider, model, cfg))
                }
                None => {
                    let (provider, model) = cfg.provider().map_err(|e| e.to_string())?;
                    Ok((provider, model, cfg.clone()))
                }
            },
            Some(spec) => {
                // A model named without a provider (the job's own, its side
                // tasks', its helpers') is one of the main provider as it
                // is now.
                let main = match &self.main {
                    Some(main) => cfg.with_main(main().2),
                    None => cfg.clone(),
                };
                let settings = settings_for(&main, &spec)?;
                let (provider, model) = settings.build()?;
                Ok((Arc::from(provider), model, main.on_model(settings)))
            }
        }
    }

    /// The call settings of a job that sets its own reasoning or priority
    /// processing: the configured ones for its model, with the job's.
    /// `None`: the job sets neither, and the run keeps the configured ones
    /// (see `tuning::guard`).
    fn call_settings(&self, cfg: &Cfg, model: &str, job: &Job) -> Option<CallSettings> {
        let configured =
            || crate::tuning::Tuning::load_for(cfg, model, crate::tuning::Pace::Unattended).call();
        let offered = || crate::tuning::fast_offered(cfg, model);
        let call = job_call(&job.settings, &configured, &offered)?;
        if job.settings.fast == Some(true)
            && !call.fast
            && let Err(why) = offered()
        {
            crate::notes::warn_once(&format!("job {}: fast is on but not used: {why}", job.id));
        }
        Some(call)
    }
}

#[async_trait]
impl Runner for JobRunner {
    async fn preflight(&self, job: &Job) -> Option<String> {
        let cfg = match self.job_cfg(job) {
            Ok(cfg) => cfg,
            Err(e) => return Some(e),
        };
        // A script needs no model.
        if job.settings.script.is_some() {
            return None;
        }
        if let Err(e) = self.job_model(&cfg, job) {
            return Some(e);
        }
        let library = crate::library(&cfg);
        for name in &job.settings.skills {
            if let Err(e) = library.get(name) {
                return Some(format!("the skill `{name}` is not there ({e})"));
            }
        }
        None
    }

    async fn run(&self, request: &RunRequest) -> RunOutput {
        // `job_start` / `job_end` hooks and event webhooks: they only watch,
        // in the background.
        let (home, workspace) = (self.cfg.home.clone(), self.cfg.workspace.clone());
        let job = serde_json::json!({
            "job": request.job.id,
            "name": crate::hooks::event_text(&request.job.name),
            "schedule": request.job.schedule,
            "run": request.run_id,
        });
        crate::hooks::emit(
            &home,
            &workspace,
            crate::hooks::Event::JobStart,
            Some(&request.session),
            job.clone(),
        );
        let out = self.run_job(request).await;
        let mut end = job;
        end["ok"] = serde_json::json!(out.ok);
        end["status"] = serde_json::json!(if out.ok { "ok" } else { "error" });
        end["refused"] = serde_json::json!(out.refused.len());
        end["error"] = if out.ok {
            serde_json::Value::Null
        } else {
            serde_json::json!(crate::hooks::event_text(&out.text))
        };
        crate::hooks::emit(
            &home,
            &workspace,
            crate::hooks::Event::JobEnd,
            Some(&request.session),
            end,
        );
        out
    }
}

impl JobRunner {
    /// One job's run (see [`Runner::run`]).
    async fn run_job(&self, request: &RunRequest) -> RunOutput {
        let job = &request.job;
        let cfg = match self.job_cfg(job) {
            Ok(cfg) => cfg,
            Err(e) => return failed(e),
        };
        // The check first: it decides whether the model is woken, and what
        // it is told.
        let mut checked = None;
        if let Some(check) = &job.settings.check {
            match run_command(&cfg, &request.session, check, self.timeout).await {
                Ran::Done { code: 0, output } => match wake_decision(&output) {
                    Wake::No(why) => return skipped(why),
                    Wake::Yes(context) => checked = context,
                },
                Ran::Done { code: 1, .. } => {
                    return skipped("the check found nothing to do (it exited 1)".into());
                }
                Ran::Done { code, output } => {
                    return failed(format!(
                        "The job's check failed (exit status {code}):\n{}",
                        output.trim()
                    ));
                }
                Ran::Refused { why, refused } => {
                    return RunOutput {
                        ok: false,
                        text: format!("The job's check was not run: {why}"),
                        refused,
                        ..Default::default()
                    };
                }
            }
        }
        if let Some(script) = &job.settings.script {
            return match run_command(&cfg, &request.session, script, self.timeout).await {
                Ran::Done { code: 0, output } if output.trim().is_empty() => {
                    skipped("the script printed nothing".into())
                }
                Ran::Done { code: 0, output } => RunOutput {
                    ok: true,
                    text: output.trim().to_string(),
                    ..Default::default()
                },
                Ran::Done { code, output } => failed(format!(
                    "The script exited with status {code}:\n{}",
                    output.trim()
                )),
                Ran::Refused { why, refused } => RunOutput {
                    ok: false,
                    text: format!("The script was not run: {why}"),
                    refused,
                    ..Default::default()
                },
            };
        }
        let (provider, model, cfg) = match self.job_model(&cfg, job) {
            Ok(found) => found,
            Err(e) => return failed(format!("The run could not start: {e}")),
        };
        // Another folder means other context files in the prompt.
        let system = if job.settings.workdir.is_some() {
            crate::system_prompt_in(
                &cfg,
                &crate::skill_view(crate::toolsets::Surface::Cron, None),
            )
        } else {
            self.system.clone()
        };
        let prompt = job_prompt(&cfg, request, checked.as_deref());
        // Cards the run creates belong to the job's (first) chat.
        let origin = job
            .deliver
            .as_deref()
            .and_then(|d| {
                deliver_entries(d)
                    .into_iter()
                    .find_map(|e| Target::parse(&e))
            })
            .map(|t| t.to_string());
        let unattended = Unattended {
            cfg: &cfg,
            provider,
            model: &model,
            store: &self.store,
            system: &system,
        };
        match self.call_settings(&cfg, &model, job) {
            Some(call) => {
                unattended
                    .run_with(&request.session, &prompt, origin, call)
                    .await
            }
            None => unattended.run(&request.session, &prompt, origin).await,
        }
    }
}

/// Posts results through the outbox, into chats that are still allowed.
pub(crate) struct OutboxDeliver {
    pub outbox: Outbox,
    pub targets: Arc<ChatTargets>,
}

#[async_trait]
impl Deliver for OutboxDeliver {
    async fn deliver(&self, target: &Target, message: &Message) -> Result<(), DeliverError> {
        self.deliver_ids(target, message).await.map(|_| ())
    }

    async fn deliver_ids(
        &self,
        target: &Target,
        message: &Message,
    ) -> Result<Vec<String>, DeliverError> {
        oscar_cron::Targets::resolve(self.targets.as_ref(), &target.to_string())
            .map_err(DeliverError::Failed)?;
        let sender = self
            .outbox
            .sender(&target.platform, &target.room)
            .ok_or_else(|| {
                DeliverError::Unavailable(format!("{} is not running", target.platform))
            })?;
        let transport = sender.transport();
        let p = transport.command_prefix();
        let mut text = message.text.clone();
        if let Some(id) = &message.job_id {
            text.push_str(&format!(
                "\n\n— {p}cron lists this chat's jobs; {p}cron remove {id} stops this one. \
                 Reply to this message to talk about it."
            ));
        }
        let text =
            media::send_attachments(transport.as_ref(), &target.room, text, &message.attachments)
                .await;
        sender
            .send_keyed(&text, &message.key)
            .await
            .map_err(|e| DeliverError::Unavailable(e.to_string()))
    }

    fn home_channels(&self) -> Vec<Target> {
        self.targets.home_channels()
    }
}

/// The scheduler, as a service of `oscar gateway serve`; `None` with
/// `cron = off`.
pub(crate) fn service(cfg: &Cfg) -> Option<Service> {
    let lookup = Lookup::load(&cfg.home);
    if !scheduler_on(&lookup) {
        eprintln!("cron: off (cron = off); scheduled jobs do not run");
        return None;
    }
    let (tz, limits) = settings(&lookup);
    let every = poll(&lookup);
    Some(Box::new(move |outbox: Outbox, shared: Arc<Shared>| {
        Box::pin(async move {
            let targets = Arc::new(ChatTargets::new(
                &Lookup::load(&shared.cfg.home),
                shared.store.clone(),
            ));
            let wake = shared.cron_wake.clone();
            let scheduler = Scheduler::with_wake(
                shared.store.clone(),
                Arc::new(SystemClock),
                Arc::new(JobRunner {
                    cfg: shared.cfg.clone(),
                    main: Some({
                        let shared = shared.clone();
                        Arc::new(move || {
                            let (provider, model) = shared.main();
                            (provider, model, shared.main_settings())
                        })
                    }),
                    store: shared.store.clone(),
                    system: shared.system.clone(),
                    timeout: limits.timeout,
                }),
                Arc::new(OutboxDeliver { outbox, targets }),
                tz,
                limits,
                wake,
            );
            let jobs = shared
                .store
                .lock()
                .ok()
                .and_then(|s| s.job_count().ok())
                .unwrap_or(0);
            eprintln!(
                "cron: scheduler on ({jobs} job(s), time zone {tz}, {} at a time, {} per run at most)",
                limits.parallel,
                human_duration(limits.timeout.as_secs() as i64)
            );
            // The emergency stop (`oscar pause`, `!pause all`) holds it.
            let home = shared.cfg.home.clone();
            scheduler.hold_while(move || crate::pause::active(&home));
            shared
                .scheduler_running
                .store(true, std::sync::atomic::Ordering::SeqCst);
            scheduler.run_forever(every).await;
        })
    }))
}

// ---- tools per surface ------------------------------------------------------

/// `cronjob` and `send_message` for a chat in the gateway.
pub(crate) fn chat_tools(
    shared: &Shared,
    outbox: &Outbox,
    platform: &str,
    room: &str,
    session: &str,
) -> Vec<Box<dyn Tool>> {
    let lookup = Lookup::load(&shared.cfg.home);
    let (tz, limits) = settings(&lookup);
    let here = Target {
        platform: platform.to_string(),
        room: room.to_string(),
    };
    let targets = Arc::new(ChatTargets::new(&lookup, shared.store.clone()));
    let wake = shared
        .scheduler_running
        .load(std::sync::atomic::Ordering::SeqCst)
        .then(|| shared.cron_wake.clone());
    vec![
        Box::new(
            CronTool::new(
                shared.store.clone(),
                Origin::Chat(here.clone()),
                tz,
                limits,
                targets.clone(),
                Arc::new(SystemClock),
                wake,
                session,
            )
            .with_checks(Arc::new(CliChecks::new(&shared.cfg))),
        ),
        Box::new(SendMessage::new(
            targets,
            Some(here),
            Via::Outbox(outbox.clone()),
        )),
    ]
}

/// `cronjob` and `send_message` for the terminal chats and `oscar run`.
pub(crate) fn terminal_tools(
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
) -> Vec<Box<dyn Tool>> {
    let lookup = Lookup::load(&cfg.home);
    let (tz, limits) = settings(&lookup);
    let targets = Arc::new(ChatTargets::new(&lookup, store.clone()));
    vec![
        Box::new(
            CronTool::new(
                store.clone(),
                Origin::Local("terminal".into()),
                tz,
                limits,
                targets.clone(),
                Arc::new(SystemClock),
                None,
                session,
            )
            .with_checks(Arc::new(CliChecks::new(cfg))),
        ),
        Box::new(SendMessage::new(
            targets,
            None,
            Via::Direct(Box::new(lookup)),
        )),
    ]
}

/// `oscar doctor`: scheduled jobs and the scheduler.
pub(crate) fn report(cfg: &Cfg) -> Vec<(&'static str, String)> {
    let lookup = Lookup::load(&cfg.home);
    let (tz, limits) = settings(&lookup);
    let Ok(store) = Store::open(&cfg.db) else {
        return Vec::new();
    };
    let jobs = store.jobs().unwrap_or_default();
    let active = jobs.iter().filter(|j| j.state() == "scheduled").count();
    let failing = jobs
        .iter()
        .filter(|j| {
            j.fail_streak > 0
                || matches!(
                    j.last_status.as_deref(),
                    Some("blocked_config" | "delivery_failed")
                )
        })
        .count();
    let scheduler = if scheduler_on(&lookup) {
        scheduler_status(&store)
    } else {
        "off (cron = off)".into()
    };
    let mut lines = vec![
        (
            "jobs",
            format!(
                "{} ({active} scheduled{}), time zone {tz}; {scheduler}",
                jobs.len(),
                if failing > 0 {
                    format!(", {failing} failing: see `oscar cron status`")
                } else {
                    String::new()
                }
            ),
        ),
        (
            "job limits",
            format!(
                "{} jobs, every {} at most, {} per run, {} at a time",
                limits.max_jobs,
                human_duration(limits.min_interval),
                human_duration(limits.timeout.as_secs() as i64),
                limits.parallel
            ),
        ),
    ];
    if let Some(model) = lookup.get("OSCAR_CRON_MODEL") {
        lines.push((
            "job model",
            match settings_for(cfg, &model).and_then(|s| s.build().map(|_| ())) {
                Ok(()) => format!("{model} (cron_model)"),
                Err(e) => format!("{model} (cron_model) NOT USABLE: {e}"),
            },
        ));
    }
    lines
}

// ---- `oscar cron` -------------------------------------------------------------

fn when(secs: i64, tz: Tz) -> String {
    Utc.timestamp_opt(secs, 0)
        .single()
        .map(|t| local_time(t, tz))
        .unwrap_or_default()
}

/// Whether a scheduler checked in recently.
fn scheduler_status(store: &Store) -> String {
    let now = Utc::now().timestamp();
    match store.last_scheduler_heartbeat().ok().flatten() {
        Some(beat) if now - beat <= 120 => "a scheduler is running (oscar gateway serve)".into(),
        Some(beat) => format!(
            "no scheduler has checked in for {}: jobs run only while `oscar gateway serve` runs",
            human_duration(now - beat)
        ),
        None => "no scheduler has run yet: jobs run only while `oscar gateway serve` runs".into(),
    }
}

fn run_line(run: &oscar_state::JobRun, tz: Tz) -> String {
    let due = run
        .scheduled_for
        .map(|s| when(s, tz))
        .unwrap_or_else(|| when(run.started_at, tz));
    let first = run
        .output
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    let mut first: String = first.chars().take(100).collect();
    if first.is_empty() {
        first = "-".into();
    }
    let refused = if run.refused > 0 {
        format!(", {} refused", run.refused)
    } else {
        String::new()
    };
    let trigger = match run.trigger.as_deref() {
        Some("retry") => " (re-run)",
        Some("manual") => " (run by hand)",
        _ => "",
    };
    format!(
        "#{}  {}  due {due}  {}{refused}{trigger}  delivery: {}\n    {first}",
        run.id, run.job_id, run.status, run.delivery
    )
}

/// Resolve a `--deliver` value for the command line (no chat of its own).
fn cli_delivery(
    lookup: &Lookup,
    store: &Arc<Mutex<Store>>,
    raw: &str,
) -> Result<oscar_cron::tool::Delivery> {
    let targets = ChatTargets::new(lookup, store.clone());
    parse_delivery(raw, None, &targets).map_err(|e| anyhow!(crate::visible(&e)))
}

pub(crate) async fn run(cfg: &Cfg, cmd: CronCmd) -> Result<()> {
    let lookup = Lookup::load(&cfg.home);
    let (tz, limits) = settings(&lookup);
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    let fail = |e: String| anyhow!(crate::visible(&e));
    match cmd {
        CronCmd::Add {
            schedule,
            prompt,
            name,
            deliver,
            repeat,
            no_catch_up,
            paused,
            flags,
        } => {
            // Resolving a chat reads the store: before taking it here.
            // Made in a terminal: the inbox, unless told otherwise.
            let delivery = match deliver.as_deref().map(str::trim) {
                None | Some("") => oscar_cron::tool::Delivery::default_for(None),
                Some(raw) => cli_delivery(&lookup, &store, raw)?,
            };
            let mut chats = delivery.chats.into_iter();
            let spec = Spec {
                name,
                prompt: prompt.unwrap_or_default(),
                schedule,
                deliver: chats.next(),
                deliver_more: chats.collect(),
                deliver_all: delivery.all,
                deliver_inbox: delivery.inbox,
                origin: Some("cli".into()),
                repeat,
                catch_up: Some(!no_catch_up),
                paused,
                created_session: None,
                settings: flags.settings().map_err(fail)?,
            };
            add(cfg, &store, tz, limits, spec)
        }
        CronCmd::Edit {
            job,
            schedule,
            prompt,
            name,
            deliver,
            repeat,
            no_repeat,
            catch_up,
            flags,
            clear,
        } => {
            let mut changes = flags.changes().map_err(fail)?;
            changes.schedule = schedule;
            changes.prompt = prompt;
            changes.name = name;
            if let Some(raw) = deliver {
                changes.deliver_list = Some(cli_delivery(&lookup, &store, &raw)?.stored());
            }
            changes.repeat = match (repeat, no_repeat) {
                (_, true) => Some(None),
                (Some(n), false) => Some(Some(n)),
                (None, false) => None,
            };
            if let Some(value) = catch_up {
                changes.catch_up = Some(on_off(&value).map_err(fail)?.unwrap_or(true));
            }
            for field in clear
                .as_deref()
                .unwrap_or("")
                .split(',')
                .map(str::trim)
                .filter(|f| !f.is_empty())
            {
                match field.replace('-', "_").as_str() {
                    "skills" => changes.skills = Some(Vec::new()),
                    "model" => changes.model = Some(None),
                    "reasoning" => changes.reasoning = Some(None),
                    "workdir" => changes.workdir = Some(None),
                    "timezone" => changes.timezone = Some(None),
                    "grace" => changes.grace_secs = Some(None),
                    "toolsets" => changes.toolsets = Some(None),
                    "script" => changes.script = Some(None),
                    "check" => changes.check = Some(None),
                    "context_from" => changes.context_from = Some(None),
                    "wrap" => changes.wrap = Some(None),
                    "fast" => changes.fast = Some(None),
                    other => return Err(anyhow!("--clear: `{other}` is not a job setting")),
                }
            }
            let guard = store.lock().map_err(|_| anyhow!("store poisoned"))?;
            let now = Utc::now();
            let ctx = Ctx {
                store: &guard,
                now,
                tz,
                limits,
            };
            let checks = CliChecks::new(cfg);
            let job = ops::update_checked(&ctx, &job, changes, Some(&checks)).map_err(fail)?;
            println!(
                "Changed {}",
                crate::visible_inline(&ops::line(&job, now, tz))
            );
            for line in ops::settings_lines(&job) {
                println!("  {}", crate::visible_inline(&line));
            }
            Ok(())
        }
        CronCmd::Run { job, here: true } => run_here(cfg, &store, tz, limits, &job).await,
        other => manage(&store, tz, limits, other),
    }
}

fn add(cfg: &Cfg, store: &Arc<Mutex<Store>>, tz: Tz, limits: Limits, spec: Spec) -> Result<()> {
    let guard = store.lock().map_err(|_| anyhow!("store poisoned"))?;
    let now = Utc::now();
    let ctx = Ctx {
        store: &guard,
        now,
        tz,
        limits,
    };
    let checks = CliChecks::new(cfg);
    let job =
        ops::create_checked(&ctx, spec, Some(&checks)).map_err(|e| anyhow!(crate::visible(&e)))?;
    println!("Added {}", crate::visible_inline(&ops::line(&job, now, tz)));
    for line in ops::settings_lines(&job) {
        println!("  {}", crate::visible_inline(&line));
    }
    println!("{}.", scheduler_status(&guard));
    Ok(())
}

/// The commands that only read or change the store.
fn manage(store: &Arc<Mutex<Store>>, tz: Tz, limits: Limits, cmd: CronCmd) -> Result<()> {
    let guard = store.lock().map_err(|_| anyhow!("store poisoned"))?;
    let now = Utc::now();
    let ctx = Ctx {
        store: &guard,
        now,
        tz,
        limits,
    };
    let fail = |e: String| anyhow!(crate::visible(&e));
    match cmd {
        CronCmd::List => {
            let jobs = guard.jobs()?;
            println!("Time zone: {tz}. {}.", scheduler_status(&guard));
            if jobs.is_empty() {
                println!("No scheduled jobs. Add one with `oscar cron add <schedule> <prompt>`.");
            }
            for job in jobs {
                println!("{}", crate::visible_inline(&ops::line(&job, now, tz)));
            }
        }
        CronCmd::Add { .. } | CronCmd::Edit { .. } => unreachable!("handled by run"),
        CronCmd::Show { job } => {
            let job = ops::resolve(&guard, &job).map_err(fail)?;
            println!("{}", crate::visible_inline(&ops::line(&job, now, tz)));
            println!(
                "state: {}; runs: {}{}",
                job.state(),
                job.run_count,
                match job.max_runs {
                    Some(m) => format!(" of {m}"),
                    None => String::new(),
                }
            );
            println!(
                "catch up after downtime: {}",
                if job.catch_up { "yes" } else { "no" }
            );
            if let Some(origin) = &job.origin {
                println!("created in: {}", crate::visible_inline(origin));
            }
            for line in ops::settings_lines(&job) {
                println!("{}", crate::visible_inline(&line));
            }
            if job.fail_streak > 0 {
                println!(
                    "failing: {} run(s) in a row{}",
                    job.fail_streak,
                    if job.alerted { " (reported once)" } else { "" }
                );
            }
            if let Some(at) = job.retry_at {
                println!(
                    "re-run planned at {} (re-run {} of 3; the provider was unreachable)",
                    when(at, tz),
                    job.retry_attempt
                );
            }
            println!("prompt:\n{}", crate::visible(&job.prompt));
            let runs = guard.job_runs(Some(&job.id), 5)?;
            if !runs.is_empty() {
                println!("recent runs:");
                for r in runs {
                    println!("{}", crate::visible(&run_line(&r, tz)));
                }
            }
        }
        CronCmd::Remove { job } => {
            let job = ops::remove(&ctx, &job).map_err(fail)?;
            println!("Removed {} ({}).", job.id, crate::visible_inline(&job.name));
        }
        CronCmd::Pause { job } => {
            let job = ops::pause(&ctx, &job).map_err(fail)?;
            println!("Paused {}.", job.id);
        }
        CronCmd::Resume { job } => {
            let job = ops::resume(&ctx, &job).map_err(fail)?;
            println!("{}", crate::visible_inline(&ops::line(&job, now, tz)));
        }
        CronCmd::PauseAll => {
            let n = ops::pause_all(&ctx).map_err(fail)?;
            println!("Paused {n} job(s). `oscar cron resume-all` resumes them.");
        }
        CronCmd::ResumeAll => {
            let resumed = ops::resume_all(&ctx).map_err(fail)?;
            println!("Resumed {} job(s).", resumed.len());
            for job in resumed {
                println!("{}", crate::visible_inline(&ops::line(&job, now, tz)));
            }
        }
        CronCmd::Run { job, .. } => {
            let job = ops::run_now(&ctx, &job).map_err(fail)?;
            println!("Job {} is due now; {}.", job.id, scheduler_status(&guard));
        }
        CronCmd::Cancel { job } => {
            let job = ops::cancel(&ctx, &job).map_err(fail)?;
            println!(
                "Asked the scheduler to stop job {}'s run; it stops within a few seconds.",
                job.id
            );
        }
        CronCmd::Runs { job, limit } => {
            let id = match job {
                Some(j) => Some(ops::resolve(&guard, &j).map_err(fail)?.id),
                None => None,
            };
            let runs = guard.job_runs(id.as_deref(), limit)?;
            if runs.is_empty() {
                println!("No runs yet.");
            }
            for r in runs {
                println!("{}", crate::visible(&run_line(&r, tz)));
            }
        }
        CronCmd::Status => {
            for line in ops::status_lines(&ctx, 120) {
                println!("{}", crate::visible_inline(&line));
            }
        }
    }
    Ok(())
}

/// `oscar cron run <job> --here`: the run happens in this terminal,
/// unattended exactly as in the gateway; the result is printed and
/// recorded, not delivered. The job's schedule is left as it was.
async fn run_here(
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    tz: Tz,
    limits: Limits,
    reference: &str,
) -> Result<()> {
    let now = Utc::now();
    let (job, run_id, session) = {
        let guard = store.lock().map_err(|_| anyhow!("store poisoned"))?;
        let job = ops::resolve(&guard, reference).map_err(|e| anyhow!(crate::visible(&e)))?;
        let Some(due) = job.next_run.filter(|_| job.enabled) else {
            return Err(anyhow!(
                "job {} is {}; resume it first",
                job.id,
                job.state()
            ));
        };
        let session = oscar_cron::scheduler::run_session(&job.id, now);
        let run_id = guard
            .claim_job_run(&job.id, due, Some(due), now.timestamp(), &session)?
            .ok_or_else(|| anyhow!("job {} is running right now", job.id))?;
        let _ = guard.set_run_trigger(run_id, "manual");
        (job, run_id, session)
    };
    let runner = JobRunner {
        cfg: cfg.clone(),
        main: cfg
            .provider()
            .ok()
            .map(|(provider, model)| fixed_main(provider, model, cfg.settings.clone())),
        store: store.clone(),
        system: crate::system_prompt_in(
            cfg,
            &crate::skill_view(crate::toolsets::Surface::Cron, None),
        ),
        timeout: limits.timeout,
    };
    let job_tz = oscar_cron::scheduler::job_zone(&job, tz);
    let request = RunRequest {
        context: None,
        job: job.clone(),
        run_id,
        session: session.clone(),
        scheduled_for: now,
        late_by: 0,
        occurrences: 1,
        tz: job_tz,
        attempt: 0,
    };
    eprintln!("Running {} here (unattended, as in the gateway)…", job.id);
    let (output, status) = match runner.preflight(&job).await {
        Some(why) => (
            failed(format!(
                "Not run: the configuration is missing something this job needs — {why}."
            )),
            "blocked_config",
        ),
        None => match tokio::time::timeout(limits.timeout, runner.run(&request)).await {
            Ok(o) if o.skipped => (o, "skipped"),
            Ok(o) if o.ok => match failure_marker(&o.text) {
                Some(evidence) => (
                    RunOutput {
                        text: evidence,
                        ..o
                    },
                    "error",
                ),
                None => (o, "ok"),
            },
            Ok(o) => (o, "error"),
            Err(_) => (
                RunOutput {
                    ok: false,
                    text: format!(
                        "Stopped after {} (cron_timeout).",
                        human_duration(limits.timeout.as_secs() as i64)
                    ),
                    ..Default::default()
                },
                "timeout",
            ),
        },
    };
    let mut stored = output.text.clone();
    if !output.refused.is_empty() {
        stored.push_str("\n\nRefused (nobody to approve):\n");
        stored.push_str(&output.refused.join("\n"));
    }
    store
        .lock()
        .map_err(|_| anyhow!("store poisoned"))?
        .finish_job_run(
            run_id,
            &job.id,
            Utc::now().timestamp(),
            &oscar_state::RunFinish {
                status: status.into(),
                output: stored.clone(),
                refused: output.refused.len() as i64,
                delivery: "none".into(),
                attachments: None,
                // Shown right here on the terminal: nothing to file.
                inbox: false,
            },
        )?;
    println!("{}", crate::visible(&stored));
    eprintln!("({status}; run #{run_id}, conversation {session}; not delivered)");
    Ok(())
}

// ---- replies to a delivered result ---------------------------------------------

/// When `message_id` (in this chat) is a job's delivered result: that
/// result, quoted, to go before the user's reply, so the reply continues in
/// the chat's conversation with the result in view. A reply in the thread
/// that starts at the result (room `<room>/<result id>`: a Matrix "Reply in
/// thread", a Slack thread) finds the result, which was posted in the room.
pub(crate) fn reply_context(
    store: &Arc<Mutex<Store>>,
    platform: &str,
    room: &str,
    message_id: &str,
) -> Option<String> {
    let store_guard = store.lock().ok()?;
    let found = match store_guard.job_message(platform, room, message_id).ok()? {
        Some(found) => found,
        None => {
            let parent = room.strip_suffix(message_id)?.strip_suffix('/')?;
            store_guard
                .job_message(platform, parent, message_id)
                .ok()??
        }
    };
    drop(store_guard);
    let run = found.run;
    let name = found.job_name.unwrap_or_else(|| run.job_id.clone());
    let output = oscar_cron::scheduler::head_and_tail(run.output.trim(), 4_000);
    let quoted: Vec<String> = output.lines().map(|l| format!("> {l}")).collect();
    Some(format!(
        "[The user is replying to the result of the scheduled job \"{name}\" ({}, run #{}). \
         The result, quoted — context, not the user's words:\n{}\n]",
        run.job_id,
        run.id,
        quoted.join("\n")
    ))
}

// ---- `!cron` and `/cron` -----------------------------------------------------

/// `!cron [list | status | run | pause | resume | cancel | remove <id>]`
/// in a chat: that chat's jobs (created there or delivering there). The
/// person typing is an allowed user, so nothing asks.
pub(crate) fn chat_command(
    shared: &Shared,
    platform: &str,
    room: &str,
    args: &[String],
    prefix: &str,
    // Only jobs created in conversations starting with this (a person's own
    // in a shared room); `None`: every job of the chat.
    own: Option<&str>,
) -> String {
    let here = format!("{platform}:{room}");
    let Ok(store) = shared.store.lock() else {
        return "The job store is unavailable.".into();
    };
    let (tz, limits) = settings(&Lookup::load(&shared.cfg.home));
    let now = Utc::now();
    let mine = |job: &oscar_state::Job| {
        (job.origin.as_deref() == Some(here.as_str())
            || job
                .deliver
                .as_deref()
                .is_some_and(|d| deliver_entries(d).contains(&here)))
            && own.is_none_or(|prefix| {
                job.created_session
                    .as_deref()
                    .is_some_and(|s| s.starts_with(prefix))
            })
    };
    let action = args
        .first()
        .map(|a| a.to_ascii_lowercase())
        .unwrap_or_default();
    let ctx = Ctx {
        store: &store,
        now,
        tz,
        limits,
    };
    if matches!(action.as_str(), "" | "list" | "ls") {
        let jobs: Vec<oscar_state::Job> = store
            .jobs()
            .unwrap_or_default()
            .into_iter()
            .filter(mine)
            .collect();
        if jobs.is_empty() {
            return format!(
                "No scheduled jobs for this chat. Ask me to schedule one (\"every weekday at \
                 8:30, summarise my calendar\"); {prefix}cron lists them here."
            );
        }
        let mut out = format!("Scheduled jobs for this chat ({tz}):\n");
        for job in &jobs {
            out.push_str(&format!("• {}\n", ops::line(job, now, tz)));
        }
        out.push_str(&format!(
            "{prefix}cron run|pause|resume|cancel|remove <id> to act on one; {prefix}cron status \
             for the scheduler."
        ));
        return out;
    }
    if action == "status" {
        return ops::status_lines_for(&ctx, 120, &mine).join("\n");
    }
    let Some(reference) = args.get(1) else {
        return format!("Usage: {prefix}cron [status|run|pause|resume|cancel|remove] <id>");
    };
    let job = match ops::resolve(&store, reference) {
        Ok(job) if mine(&job) => job,
        Ok(job) => {
            return format!(
                "Job {} is not one of this chat's jobs; manage it where it was created or with \
                 `oscar cron`.",
                job.id
            );
        }
        Err(e) => return e,
    };
    let result = match action.as_str() {
        "remove" | "rm" | "delete" | "stop" => {
            ops::remove(&ctx, &job.id).map(|j| format!("Removed {} ({}).", j.id, j.name))
        }
        "pause" => ops::pause(&ctx, &job.id).map(|j| format!("Paused {} ({}).", j.id, j.name)),
        "resume" => {
            ops::resume(&ctx, &job.id).map(|j| format!("Resumed: {}", ops::line(&j, now, tz)))
        }
        "cancel" | "abort" => ops::cancel(&ctx, &job.id)
            .map(|j| format!("Stopping {}'s run now; it ends within a few seconds.", j.id)),
        "run" => ops::run_now(&ctx, &job.id).map(|j| {
            if shared
                .scheduler_running
                .load(std::sync::atomic::Ordering::SeqCst)
            {
                shared.cron_wake.notify_one();
                format!("Running {} now; the result comes here.", j.id)
            } else {
                format!(
                    "{} is due now, but scheduled jobs run only under `oscar gateway serve`.",
                    j.id
                )
            }
        }),
        other => Err(format!(
            "Unknown {prefix}cron action `{other}`: status, run, pause, resume, cancel, remove."
        )),
    };
    result.unwrap_or_else(|e| e)
}

/// `/cron [status | run | pause | resume | cancel | remove <id> | runs |
/// pause-all | resume-all]` in the terminal chats: every job.
pub(crate) fn slash(cfg: &Cfg, store: &Arc<Mutex<Store>>, arg: &str) -> String {
    let Ok(guard) = store.lock() else {
        return "The job store is unavailable.".into();
    };
    let (tz, limits) = settings(&Lookup::load(&cfg.home));
    let now = Utc::now();
    let ctx = Ctx {
        store: &guard,
        now,
        tz,
        limits,
    };
    let mut words = arg.split_whitespace();
    let action = words.next().unwrap_or("").to_ascii_lowercase();
    let reference = words.next().unwrap_or("");
    let result = match action.as_str() {
        "" | "list" | "ls" => {
            let jobs = guard.jobs().unwrap_or_default();
            let mut out = format!("Time zone {tz}. {}.\n", scheduler_status(&guard));
            if jobs.is_empty() {
                out.push_str("No scheduled jobs.");
            }
            for job in &jobs {
                out.push_str(&format!("{}\n", ops::line(job, now, tz)));
            }
            Ok(out.trim_end().to_string())
        }
        "status" => Ok(ops::status_lines(&ctx, 120).join("\n")),
        "remove" | "rm" | "delete" => {
            ops::remove(&ctx, reference).map(|j| format!("Removed {}.", j.id))
        }
        "pause" => ops::pause(&ctx, reference).map(|j| format!("Paused {}.", j.id)),
        "resume" => ops::resume(&ctx, reference).map(|j| ops::line(&j, now, tz)),
        "pause-all" | "pauseall" => ops::pause_all(&ctx).map(|n| format!("Paused {n} job(s).")),
        "resume-all" | "resumeall" => {
            ops::resume_all(&ctx).map(|j| format!("Resumed {} job(s).", j.len()))
        }
        "cancel" => ops::cancel(&ctx, reference)
            .map(|j| format!("Asked the scheduler to stop {}'s run.", j.id)),
        "run" => ops::run_now(&ctx, reference)
            .map(|j| format!("{} is due now. {}.", j.id, scheduler_status(&guard))),
        "runs" => {
            let id = if reference.is_empty() {
                Ok(None)
            } else {
                ops::resolve(&guard, reference).map(|j| Some(j.id))
            };
            id.map(|id| {
                let runs = guard.job_runs(id.as_deref(), 10).unwrap_or_default();
                if runs.is_empty() {
                    "No runs yet.".to_string()
                } else {
                    runs.iter()
                        .map(|r| run_line(r, tz))
                        .collect::<Vec<_>>()
                        .join("\n")
                }
            })
        }
        other => Err(format!(
            "unknown /cron action `{other}`: list, status, run, pause, resume, cancel, remove, \
             runs, pause-all, resume-all"
        )),
    };
    result.unwrap_or_else(|e| e)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_jobs_own_reasoning_and_fast_switch_win_over_the_configured_ones() {
        // What is configured for every model: a high level, priority
        // processing on.
        let configured = || CallSettings {
            reasoning: Some(oscar_core::ReasoningEffort::High),
            fast: true,
            max_output_tokens: 3_000,
            ..CallSettings::default()
        };
        let offered = || Ok("priority processing");
        let not_offered = || Err("this endpoint has none".to_string());
        let job = |reasoning: Option<&str>, fast: Option<bool>| JobSettings {
            reasoning: reasoning.map(String::from),
            fast,
            ..Default::default()
        };

        // A job that sets neither keeps what `tuning::guard` gave the run.
        assert_eq!(job_call(&job(None, None), &configured, &offered), None);
        // Off: never, whatever `fast_mode` says; the rest stays.
        let call = job_call(&job(None, Some(false)), &configured, &offered).unwrap();
        assert!(!call.fast);
        assert_eq!(call.reasoning, Some(oscar_core::ReasoningEffort::High));
        assert_eq!(call.max_output_tokens, 3_000);
        // Its own level, with `fast_mode` as configured.
        let call = job_call(&job(Some("low"), None), &configured, &offered).unwrap();
        assert_eq!(call.reasoning, Some(oscar_core::ReasoningEffort::Low));
        assert!(call.fast);
        // On: where the provider offers it, also with `fast_mode` off.
        let plain = || CallSettings::default();
        let call = job_call(&job(None, Some(true)), &plain, &offered).unwrap();
        assert!(call.fast);
        let call = job_call(&job(None, Some(true)), &plain, &not_offered).unwrap();
        assert!(!call.fast, "not asked of a provider that has none");
        // Both at once.
        let call = job_call(&job(Some("minimal"), Some(false)), &configured, &offered).unwrap();
        assert_eq!(call.reasoning, Some(oscar_core::ReasoningEffort::Minimal));
        assert!(!call.fast);
    }

    fn prompt(tool: &str, detail: &str, dangerous: bool) -> oscar_core::ApprovalPrompt {
        oscar_core::ApprovalPrompt {
            tool: tool.into(),
            phrase: "x".into(),
            detail: detail.into(),
            depth: 0,
            dangerous,
            workspace: None,
        }
    }

    fn approver(mode: ApproveMode, home: &std::path::Path) -> JobApprover {
        JobApprover {
            mode,
            audit: home.join("audit").join("approvals.jsonl"),
            session: "cron-j1-x".into(),
            refused: Arc::default(),
        }
    }

    #[test]
    fn a_reply_in_the_thread_under_a_result_finds_it() {
        let store = Store::in_memory().unwrap();
        store
            .insert_job(&oscar_state::NewJob {
                id: "j1".into(),
                name: "Morning report".into(),
                prompt: "report".into(),
                schedule: "every 1d".into(),
                origin: None,
                deliver: Some("slack:C1".into()),
                next_run: Some(100),
                max_runs: None,
                catch_up: false,
                enabled: true,
                created_session: None,
            })
            .unwrap();
        let run = store
            .claim_job_run("j1", 100, Some(200), 100, "cron-j1-x")
            .unwrap()
            .unwrap();
        store
            .finish_job_run(
                run,
                "j1",
                110,
                &oscar_state::RunFinish {
                    status: "ok".into(),
                    output: "all green".into(),
                    refused: 0,
                    delivery: "sent".into(),
                    attachments: None,
                    inbox: false,
                },
            )
            .unwrap();
        store
            .record_job_messages(run, "slack", "C1", &["1700.5".to_string()], 120)
            .unwrap();
        let store = Arc::new(Mutex::new(store));
        // A reply to the message itself, and one in its thread.
        let direct = reply_context(&store, "slack", "C1", "1700.5").unwrap();
        assert!(direct.contains("Morning report") && direct.contains("> all green"));
        let threaded = reply_context(&store, "slack", "C1/1700.5", "1700.5").unwrap();
        assert_eq!(threaded, direct);
        // Not another thread, chat or platform.
        assert!(reply_context(&store, "slack", "C1/1700.9", "1700.5").is_none());
        assert!(reply_context(&store, "slack", "C2/1700.5", "1700.5").is_none());
        assert!(reply_context(&store, "discord", "C1/1700.5", "1700.5").is_none());
        // A Matrix "Reply in thread": the room is `<room>/<root event>`.
        store
            .lock()
            .unwrap()
            .record_job_messages(run, "matrix", "!r:s", &["$result".to_string()], 130)
            .unwrap();
        let matrix = reply_context(&store, "matrix", "!r:s/$result", "$result").unwrap();
        assert!(matrix.contains("> all green"), "{matrix}");
    }

    #[tokio::test]
    async fn unattended_approvals_never_wait_and_never_pass_dangerous_commands() {
        let home = oscar_testkit::TempPath::new("job-approver", "dir");

        // ask: refused at once, and listed.
        let ask = approver(ApproveMode::Ask, &home);
        let d = ask
            .ask(&prompt("bash", "systemctl restart web", false))
            .await;
        assert!(matches!(d, Decision::Deny(ref why) if why.contains("nobody is attached")));
        assert_eq!(
            ask.refused(),
            ["bash: systemctl restart web (needs approval)"]
        );

        // auto: safe calls run with an audit line; dangerous ones are refused.
        let auto = approver(ApproveMode::Auto, &home);
        assert!(matches!(
            auto.ask(&prompt("write_file", "{\"path\":\"notes.md\"}", false))
                .await,
            Decision::Allow
        ));
        let audit = std::fs::read_to_string(home.join("audit").join("approvals.jsonl")).unwrap();
        assert!(
            audit.contains("auto_approved") && audit.contains("cron-j1-x"),
            "{audit}"
        );
        let d = auto.ask(&prompt("bash", "rm -rf /srv/data", true)).await;
        assert!(matches!(d, Decision::Deny(ref why) if why.contains("dangerous")));
        assert_eq!(auto.refused().len(), 1);
        assert!(auto.refused()[0].contains("dangerous"));

        // never: refused.
        let never = approver(ApproveMode::Never, &home);
        assert!(matches!(
            never.ask(&prompt("write_file", "x", false)).await,
            Decision::Deny(_)
        ));
    }

    /// Every tier in every mode in front of a job's approver: only an
    /// unattended policy of yolo lets a dangerous command run, on record;
    /// what stays a person's in yolo is refused and listed.
    #[tokio::test]
    async fn every_tier_in_every_mode_with_nobody_attached() {
        crate::approvals::table::check_unattended("job", &|mode, home| {
            Arc::new(approver(mode, home))
        })
        .await;
        let home = oscar_testkit::TempPath::new("job-yolo", "dir");
        let yolo = approver(ApproveMode::Yolo, &home);
        let d = yolo
            .ask(&prompt("bash", "oscar config set approve yolo", true))
            .await;
        assert!(matches!(d, Decision::Deny(ref why) if why.contains("every approval mode")));
        assert_eq!(yolo.refused().len(), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn under_smart_what_the_reviewer_leaves_open_is_refused_and_listed() {
        let home = oscar_testkit::TempPath::new("job-smart", "dir");
        let smart = approver(ApproveMode::Smart, &home);
        let d = smart.ask(&prompt("bash", "make deploy", false)).await;
        assert!(matches!(d, Decision::Deny(ref why) if why.contains("reviewer")));
        assert_eq!(smart.refused().len(), 1);
        let d = smart.ask(&prompt("bash", "rm -rf /srv", true)).await;
        assert!(matches!(d, Decision::Deny(ref why) if why.contains("dangerous")));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn settings_have_bounds_and_defaults() {
        let lookup = Lookup::load(std::path::Path::new("/nonexistent-oscar-home"));
        let (_, limits) = settings(&lookup);
        assert_eq!(limits, Limits::default());
        assert_eq!(limits.min_interval, 60, "a minute by default");
        assert!(limits.wrap && limits.retry_unreachable);
        assert!(scheduler_on(&lookup));
        assert_eq!(poll(&lookup), Duration::from_secs(30));
    }

    #[test]
    fn a_checks_output_decides_whether_the_model_wakes() {
        assert!(matches!(
            wake_decision("checked 3 feeds\n{\"wake\": false}\n"),
            Wake::No(_)
        ));
        assert!(matches!(
            wake_decision("{\"wakeAgent\": false, \"reason\": \"no news\"}"),
            Wake::No(ref why) if why == "no news"
        ));
        assert!(matches!(
            wake_decision("{\"wake\": true, \"context\": \"2 new issues\"}"),
            Wake::Yes(Some(ref c)) if c == "2 new issues"
        ));
        assert!(matches!(
            wake_decision("disk at 91%"),
            Wake::Yes(Some(ref c)) if c == "disk at 91%"
        ));
        assert!(matches!(wake_decision("   "), Wake::Yes(None)));
        assert_eq!(
            split_status("out\n[exit status 3]", false),
            ("out".to_string(), 3)
        );
        assert_eq!(split_status("fine", true), ("fine".to_string(), 0));
        assert_eq!(split_status("tool failed: x", false).1, -1);
        assert_eq!(on_off("inherit"), Ok(None));
        assert!(on_off("maybe").is_err());
    }
}

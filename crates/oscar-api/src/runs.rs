//! Runs: `POST /v1/runs` starts a turn in the background and answers at
//! once with its id; the run's events are read as server-sent events
//! (`GET /v1/runs/{id}/events`, from the start or from an event id), its
//! state polled (`GET /v1/runs/{id}`), and what it waits for answered over
//! HTTP (`approve`, `deny`, `clarify`) or the run stopped (`stop`).
//!
//! Approvals: an answer given over the API is a person's answer only when
//! the server has a key, so the caller proved to be its owner. Without a
//! key nothing is ever pending: the backend's unattended policy decides, as
//! for the other endpoints. An answer resolves only an item this run is
//! waiting for, and it goes back through the backend's approval gate (the
//! rules, the audit log); the backend still decides what may be asked.
//!
//! Everything a run sends is redacted (known secrets and token shapes); a
//! tool call shows its name and a short preview, never a whole payload.
//! Runs live in memory: a finished run is kept for an hour (at most
//! [`MAX_RUNS`]), and a restart forgets them (sessions stay).

use crate::{Body, Refusal, State, error, full, invalid};
use async_trait::async_trait;
use bytes::Bytes;
use hyper::StatusCode;
use oscar_core::clarify::{Answer as ClarifyAnswer, Clarifier, Outcome, Question};
use oscar_core::{AgentEvent, ApprovalPrompt, Attachment, Usage};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot, watch};

/// Finished runs kept for polling at most this long.
pub const RUN_RETENTION: Duration = Duration::from_secs(3600);
/// Runs remembered at once (running ones are never dropped).
pub const MAX_RUNS: usize = 256;
/// Events one run keeps for late readers; later deltas are not kept (the
/// whole reply is in `run.completed`).
const MAX_EVENTS: usize = 20_000;
/// Characters of a tool preview.
const PREVIEW: usize = 500;
/// Characters of a command an approval request carries: all of it (with
/// secrets masked) up to this; past it, the request says it is cut and how
/// long the whole is (`detail_cut`, `detail_chars`).
const APPROVAL_DETAIL: usize = 64_000;

/// A run's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunStatus {
    Running,
    WaitingForApproval,
    WaitingForInput,
    Stopping,
    Completed,
    Failed,
    Cancelled,
}

impl RunStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::WaitingForApproval => "waiting_for_approval",
            Self::WaitingForInput => "waiting_for_input",
            Self::Stopping => "stopping",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }

    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

/// The answer to an approval asked over the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalAnswer {
    Allow,
    /// Allow this and the same again for the rest of the session (only
    /// offered where the backend allows it; never for dangerous commands).
    AllowSession,
    Deny(String),
}

/// What a pending item resolves with.
enum Waiter {
    Approval {
        tx: oneshot::Sender<ApprovalAnswer>,
        offer_session: bool,
    },
    Clarify {
        tx: oneshot::Sender<Vec<String>>,
    },
}

struct Pending {
    waiter: Waiter,
    /// As `GET /v1/runs/{id}` shows it.
    shown: Value,
}

#[derive(Default)]
struct Inner {
    events: Vec<(u64, Value)>,
    /// Events pushed in all (the next event's id).
    pushed: u64,
    pending: HashMap<String, Pending>,
    /// Pending items made so far (for their ids).
    asked: u64,
    output: Option<String>,
    /// The streamed text, redacted as it comes (a secret split across
    /// deltas is masked whole).
    redactor: oscar_core::StreamRedactor,
    usage: Option<Usage>,
    attachments: Vec<Attachment>,
    error: Option<String>,
    finished: Option<Instant>,
    finished_at: Option<u64>,
    abort: Option<tokio::task::AbortHandle>,
    stopping: bool,
}

/// One run.
pub(crate) struct Run {
    pub id: String,
    pub session: String,
    pub model: String,
    pub created: u64,
    /// Approvals may be answered over the API (keyed server, and the
    /// client did not ask for the unattended policy).
    answerable: bool,
    /// How long a pending item waits for its answer.
    wait: Duration,
    status: Mutex<RunStatus>,
    inner: Mutex<Inner>,
    /// The number of events pushed, for readers waiting on more.
    seq: watch::Sender<u64>,
}

fn clean_name(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
        .take(64)
        .collect()
}

fn clean_mime(mime: &str) -> String {
    mime.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '+' | '-' | '.'))
        .take(100)
        .collect()
}

/// Redacted, then cut to `max` characters.
fn clip(text: &str, max: usize) -> String {
    let text = oscar_core::redact(text);
    if text.chars().count() <= max {
        return text;
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

impl Run {
    pub fn new(
        id: String,
        session: String,
        model: String,
        answerable: bool,
        wait: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            id,
            session,
            model,
            created: crate::wire::now(),
            answerable,
            wait,
            status: Mutex::new(RunStatus::Running),
            inner: Mutex::default(),
            seq: watch::channel(0).0,
        })
    }

    pub fn status(&self) -> RunStatus {
        self.status.lock().map(|s| *s).unwrap_or(RunStatus::Failed)
    }

    fn set_status(&self, status: RunStatus) {
        if let Ok(mut s) = self.status.lock()
            && !s.terminal()
        {
            *s = status;
        }
    }

    /// The status after a pending item was resolved: waiting for the next
    /// one, else running again.
    fn after_pending(&self, inner: &Inner) {
        let next = if inner.stopping {
            RunStatus::Stopping
        } else if inner
            .pending
            .values()
            .any(|p| matches!(p.waiter, Waiter::Approval { .. }))
        {
            RunStatus::WaitingForApproval
        } else if !inner.pending.is_empty() {
            RunStatus::WaitingForInput
        } else {
            RunStatus::Running
        };
        self.set_status(next);
    }

    /// Add an event (`kind` plus fields); every reader is woken.
    fn push(&self, kind: &str, mut fields: Value) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let seq = inner.pushed;
        inner.pushed += 1;
        fields["type"] = json!(kind);
        fields["seq"] = json!(seq);
        fields["run_id"] = json!(self.id);
        // Late deltas are dropped once the buffer is full; everything else
        // (tool items, questions, the end) is always kept.
        if inner.events.len() < MAX_EVENTS || kind != "message.delta" {
            inner.events.push((seq, fields));
        }
        let pushed = inner.pushed;
        drop(inner);
        self.seq.send_replace(pushed);
    }

    pub fn started(&self) {
        self.push(
            "run.started",
            json!({"session_id": self.session, "model": self.model,
                   "approvals": if self.answerable { "api" } else { "unattended" }}),
        );
    }

    /// An agent event, as the run shows it.
    pub fn agent_event(&self, event: AgentEvent) {
        match event {
            AgentEvent::Delta { text } if !text.is_empty() => {
                let ready = match self.inner.lock() {
                    Ok(mut inner) => inner.redactor.push(&text),
                    Err(_) => return,
                };
                if !ready.is_empty() {
                    self.push("message.delta", json!({"text": ready}));
                }
            }
            AgentEvent::ToolCall { name, summary, .. } => self.push(
                "tool.started",
                json!({"tool": clean_name(&name), "preview": clip(&summary, 300)}),
            ),
            AgentEvent::ToolResult { name, ok } => self.push(
                "tool.completed",
                json!({"tool": clean_name(&name), "ok": ok}),
            ),
            AgentEvent::ToolOutput {
                name, ok, output, ..
            } => self.push(
                "tool.output",
                json!({"tool": clean_name(&name), "ok": ok, "preview": clip(&output, PREVIEW)}),
            ),
            AgentEvent::ToolRejected { name, code } => self.push(
                "tool.refused",
                json!({"tool": clean_name(&name), "code": clean_name(&code)}),
            ),
            AgentEvent::Attachment { tool, path, mime } => self.push(
                "file",
                json!({"tool": clean_name(&tool), "path": path.display().to_string(),
                       "mime": clean_mime(&mime)}),
            ),
            AgentEvent::ProviderNotice { message } => {
                self.push("notice", json!({"message": clip(&message, 500)}))
            }
            AgentEvent::ContextCompressed {
                summarized,
                replaced,
                ..
            } => self.push(
                "context.compressed",
                json!({"summarized": summarized, "replaced": replaced}),
            ),
            AgentEvent::TurnBudget { used, max, stopped } => self.push(
                "turn.budget",
                json!({"used": used, "max": max, "stopped": stopped}),
            ),
            // Private reasoning, usage (in `run.completed`), and the rest.
            _ => {}
        }
    }

    pub fn set_abort(&self, handle: tokio::task::AbortHandle) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.abort = Some(handle);
        }
    }

    /// Ask the run to stop: `false` when it already ended.
    pub fn stop(&self) -> bool {
        if self.status().terminal() {
            return false;
        }
        if let Ok(mut inner) = self.inner.lock() {
            inner.stopping = true;
            // Whatever waits is answered "no" by the run ending.
            inner.pending.clear();
            if let Some(handle) = &inner.abort {
                handle.abort();
            }
        }
        self.set_status(RunStatus::Stopping);
        true
    }

    /// The turn ended: `None` when it was stopped.
    pub fn finish(&self, outcome: Option<Result<crate::Reply, String>>) {
        // What the stream held back (the end of the text).
        let rest = match self.inner.lock() {
            Ok(mut inner) => inner.redactor.finish(),
            Err(_) => String::new(),
        };
        if !rest.is_empty() && matches!(outcome, Some(Ok(_))) {
            self.push("message.delta", json!({"text": rest}));
        }
        let (status, kind, fields) = match outcome {
            Some(Ok(reply)) => {
                let fields = json!({
                    "output": oscar_core::redact(&reply.text),
                    "usage": usage_json(&reply.usage),
                    "attachments": crate::attachments(&reply.attachments),
                    "session_id": self.session,
                });
                if let Ok(mut inner) = self.inner.lock() {
                    inner.output = Some(oscar_core::redact(&reply.text));
                    inner.usage = Some(reply.usage);
                    inner.attachments = reply.attachments;
                }
                (RunStatus::Completed, "run.completed", fields)
            }
            Some(Err(why)) => {
                let why = oscar_core::redact(&why);
                if let Ok(mut inner) = self.inner.lock() {
                    inner.error = Some(why.clone());
                }
                (RunStatus::Failed, "run.failed", json!({"error": why}))
            }
            None => (
                RunStatus::Cancelled,
                "run.cancelled",
                json!({"reason": "stopped"}),
            ),
        };
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending.clear();
            inner.abort = None;
            inner.finished = Some(Instant::now());
            inner.finished_at = Some(crate::wire::now());
        }
        // The last event goes out before the status turns terminal, so a
        // reader that sees a terminal status has every event.
        self.push(kind, fields);
        if let Ok(mut s) = self.status.lock() {
            *s = status;
        }
        let pushed = self.inner.lock().map(|i| i.pushed).unwrap_or(0);
        self.seq.send_replace(pushed);
    }

    /// Whether a finished run may be forgotten.
    fn expired(&self, now: Instant) -> bool {
        self.inner
            .lock()
            .ok()
            .and_then(|i| i.finished)
            .is_some_and(|at| now.duration_since(at) >= RUN_RETENTION)
    }

    fn finished_at(&self) -> Option<Instant> {
        self.inner.lock().ok().and_then(|i| i.finished)
    }

    /// `GET /v1/runs/{id}`.
    pub fn shown(&self) -> Value {
        let status = self.status();
        let mut out = json!({
            "object": "oscar.run",
            "run_id": self.id,
            "status": status.as_str(),
            "session_id": self.session,
            "model": self.model,
            "created_at": self.created,
            "approvals": if self.answerable { "api" } else { "unattended" },
        });
        if let Ok(inner) = self.inner.lock() {
            out["events"] = json!(inner.pushed);
            let mut pending: Vec<&Value> = inner.pending.values().map(|p| &p.shown).collect();
            pending.sort_by_key(|p| p["request_id"].as_str().unwrap_or("").to_string());
            out["pending"] = json!(pending);
            if let Some(output) = &inner.output {
                out["output"] = json!(output);
            }
            if let Some(usage) = &inner.usage {
                out["usage"] = usage_json(usage);
            }
            if !inner.attachments.is_empty() {
                out["attachments"] = crate::attachments(&inner.attachments);
            }
            if let Some(error) = &inner.error {
                out["error"] = json!(error);
            }
            if let Some(at) = inner.finished_at {
                out["finished_at"] = json!(at);
            }
        }
        out
    }

    /// Register something to wait for; its id.
    fn add_pending(&self, kind: &str, mut shown: Value, waiter: Waiter) -> String {
        let id = {
            let Ok(mut inner) = self.inner.lock() else {
                return String::new();
            };
            inner.asked += 1;
            let id = format!(
                "{}-{}",
                if kind == "approval" { "apr" } else { "ask" },
                inner.asked
            );
            shown["request_id"] = json!(id);
            shown["kind"] = json!(kind);
            inner.pending.insert(
                id.clone(),
                Pending {
                    waiter,
                    shown: shown.clone(),
                },
            );
            self.after_pending(&inner);
            id
        };
        self.push(&format!("{kind}.request"), shown);
        id
    }

    /// Forget a pending item that is no longer waited for.
    fn drop_pending(&self, id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.pending.remove(id);
            self.after_pending(&inner);
        }
    }

    /// Answer approval `id` (or the only one waiting when `None`).
    pub fn answer_approval(
        &self,
        id: Option<&str>,
        answer: ApprovalAnswer,
    ) -> Result<String, (StatusCode, String)> {
        let mut inner = self.inner.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "run state poisoned".into(),
            )
        })?;
        let id = pick(&inner, id, true, self.answerable)?;
        let Some(pending) = inner.pending.remove(&id) else {
            return Err((StatusCode::CONFLICT, format!("{id} is not waiting")));
        };
        let Waiter::Approval { tx, offer_session } = pending.waiter else {
            inner.pending.insert(id.clone(), pending);
            return Err((
                StatusCode::CONFLICT,
                format!("{id} is a question: answer it with /clarify"),
            ));
        };
        let answer = match answer {
            ApprovalAnswer::AllowSession if !offer_session => {
                inner.pending.insert(
                    id.clone(),
                    Pending {
                        waiter: Waiter::Approval { tx, offer_session },
                        shown: pending.shown,
                    },
                );
                return Err((
                    StatusCode::BAD_REQUEST,
                    format!("{id} cannot be allowed for the session (once only)"),
                ));
            }
            other => other,
        };
        let _ = tx.send(answer);
        self.after_pending(&inner);
        Ok(id)
    }

    /// Answer question `id` (or the only one waiting when `None`).
    pub fn answer_question(
        &self,
        id: Option<&str>,
        answers: Vec<String>,
    ) -> Result<String, (StatusCode, String)> {
        let mut inner = self.inner.lock().map_err(|_| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "run state poisoned".into(),
            )
        })?;
        let id = pick(&inner, id, false, true)?;
        let Some(pending) = inner.pending.remove(&id) else {
            return Err((StatusCode::CONFLICT, format!("{id} is not waiting")));
        };
        let Waiter::Clarify { tx } = pending.waiter else {
            inner.pending.insert(id.clone(), pending);
            return Err((
                StatusCode::CONFLICT,
                format!("{id} is an approval: answer it with /approve or /deny"),
            ));
        };
        let _ = tx.send(answers);
        self.after_pending(&inner);
        Ok(id)
    }

    /// Events from `from` on, and whether the run has ended.
    fn events_from(&self, from: u64) -> (Vec<Value>, bool) {
        let terminal = self.status().terminal();
        let events = self
            .inner
            .lock()
            .map(|i| {
                i.events
                    .iter()
                    .filter(|(seq, _)| *seq >= from)
                    .map(|(_, e)| e.clone())
                    .collect()
            })
            .unwrap_or_default();
        (events, terminal)
    }
}

/// The pending item an answer is for: the one named, which must be this
/// run's and of the right kind, or the only one of that kind.
fn pick(
    inner: &Inner,
    id: Option<&str>,
    approval: bool,
    answerable: bool,
) -> Result<String, (StatusCode, String)> {
    let of_kind = |p: &Pending| matches!(p.waiter, Waiter::Approval { .. }) == approval;
    if let Some(id) = id {
        return match inner.pending.get(id) {
            Some(_) => Ok(id.to_string()),
            None => Err((
                StatusCode::CONFLICT,
                format!("this run is not waiting for {}", clean_name(id)),
            )),
        };
    }
    let mut ids: Vec<&String> = inner
        .pending
        .iter()
        .filter(|(_, p)| of_kind(p))
        .map(|(id, _)| id)
        .collect();
    ids.sort();
    match ids.as_slice() {
        [one] => Ok((*one).clone()),
        [] if approval && !answerable => Err((
            StatusCode::CONFLICT,
            "this run takes no approvals over the API: the server has no key \
             (OSCAR_API_SERVER_KEY), or the run asked for the unattended policy, so \
             unattended_approve decides"
                .into(),
        )),
        [] => Err((
            StatusCode::CONFLICT,
            format!(
                "this run is not waiting for {}",
                if approval { "an approval" } else { "an answer" }
            ),
        )),
        _ => Err((
            StatusCode::BAD_REQUEST,
            "several items are waiting: name one with request_id".into(),
        )),
    }
}

fn usage_json(usage: &Usage) -> Value {
    json!({
        "input_tokens": usage.prompt_tokens,
        "output_tokens": usage.completion_tokens,
        "total_tokens": usage.prompt_tokens + usage.completion_tokens,
        "cache_read_tokens": usage.cached_tokens,
        "cache_write_tokens": usage.cache_write_tokens,
    })
}

/// What a backend's approver and `clarify` use to ask the API caller of a
/// run. Cheap to clone.
#[derive(Clone)]
pub struct RunLink {
    run: Arc<Run>,
}

impl RunLink {
    pub(crate) fn new(run: Arc<Run>) -> Self {
        Self { run }
    }

    /// The run's id.
    pub fn run_id(&self) -> &str {
        &self.run.id
    }

    /// Whether approvals are asked of the API caller (the server has a key
    /// and the client did not ask for the unattended policy). When `false`
    /// the backend decides with its unattended policy.
    pub fn approvals_answerable(&self) -> bool {
        self.run.answerable
    }

    /// Ask the API caller whether `prompt` may run, and wait for the answer
    /// (refused after the wait limit). `None` when approvals are not asked
    /// over the API for this run. `session` is what "for the session"
    /// would cover and for how long, where it may be allowed: the request
    /// says so (`session_scope`, `session_minutes`), for a dangerous call
    /// too.
    pub async fn approval(
        &self,
        prompt: &ApprovalPrompt,
        session: Option<&oscar_core::SessionOffer>,
    ) -> Option<ApprovalAnswer> {
        if !self.run.answerable {
            return None;
        }
        let offer_session = session.is_some();
        let (tx, rx) = oneshot::channel();
        let detail = oscar_core::redact(&prompt.detail);
        let total = detail.chars().count();
        let shown = json!({
            "tool": clean_name(&prompt.tool),
            "reason": clip(&prompt.phrase, 300),
            "detail": if total > APPROVAL_DETAIL {
                format!(
                    "{}\n… (cut short: the first {APPROVAL_DETAIL} of {total} characters)",
                    detail.chars().take(APPROVAL_DETAIL).collect::<String>()
                )
            } else {
                detail
            },
            "detail_chars": total,
            "detail_cut": total > APPROVAL_DETAIL,
            "dangerous": prompt.dangerous,
            "depth": prompt.depth,
            "offer_session": offer_session,
            "session_scope": session.map(|offer| clip(&offer.covers, 300)),
            "session_minutes": session.and_then(|offer| offer.minutes),
        });
        let id = self
            .run
            .add_pending("approval", shown, Waiter::Approval { tx, offer_session });
        let (answer, by) = match tokio::time::timeout(self.run.wait, rx).await {
            Ok(Ok(answer)) => (answer, "api"),
            Ok(Err(_)) => (ApprovalAnswer::Deny("the run ended".into()), "run"),
            Err(_) => {
                self.run.drop_pending(&id);
                (
                    ApprovalAnswer::Deny(format!(
                        "no answer over the API within {}s",
                        self.run.wait.as_secs()
                    )),
                    "timeout",
                )
            }
        };
        let decision = match &answer {
            ApprovalAnswer::Allow => "allow",
            ApprovalAnswer::AllowSession => "allow_session",
            ApprovalAnswer::Deny(_) => "deny",
        };
        self.run.push(
            "approval.resolved",
            json!({"request_id": id, "decision": decision, "by": by}),
        );
        Some(answer)
    }
}

#[async_trait]
impl Clarifier for RunLink {
    async fn ask(&self, questions: &[Question]) -> (Vec<ClarifyAnswer>, Outcome) {
        let (tx, rx) = oneshot::channel();
        let shown = json!({
            "questions": questions.iter().map(|q| json!({
                "question": oscar_core::redact(&q.question),
                "choices": q.choices.iter().map(|c| oscar_core::redact(c)).collect::<Vec<_>>(),
                "multi_select": q.multi_select,
            })).collect::<Vec<_>>(),
        });
        let id = self
            .run
            .add_pending("clarify", shown, Waiter::Clarify { tx });
        let (answers, outcome, by) = match tokio::time::timeout(self.run.wait, rx).await {
            Ok(Ok(texts)) => (
                questions
                    .iter()
                    .enumerate()
                    .map(|(i, q)| match texts.get(i) {
                        Some(text) => oscar_core::clarify::parse_reply(q, text),
                        None => ClarifyAnswer::Skipped,
                    })
                    .collect(),
                Outcome::Submitted,
                "api",
            ),
            Ok(Err(_)) => (
                vec![ClarifyAnswer::Unanswered; questions.len()],
                Outcome::Cancelled,
                "run",
            ),
            Err(_) => {
                self.run.drop_pending(&id);
                (
                    vec![ClarifyAnswer::Unanswered; questions.len()],
                    Outcome::TimedOut,
                    "timeout",
                )
            }
        };
        self.run
            .push("clarify.resolved", json!({"request_id": id, "by": by}));
        (answers, outcome)
    }
}

/// The runs a server knows.
#[derive(Default)]
pub(crate) struct Runs(Mutex<HashMap<String, Arc<Run>>>);

impl Runs {
    pub fn get(&self, id: &str) -> Option<Arc<Run>> {
        self.0.lock().ok().and_then(|m| m.get(id).cloned())
    }

    /// Remember `run`, forgetting expired runs and, past [`MAX_RUNS`], the
    /// oldest finished ones.
    pub fn insert(&self, run: Arc<Run>) {
        let Ok(mut map) = self.0.lock() else {
            return;
        };
        let now = Instant::now();
        map.retain(|_, r| !r.expired(now));
        if map.len() >= MAX_RUNS {
            let mut finished: Vec<(Instant, String)> = map
                .values()
                .filter_map(|r| r.finished_at().map(|at| (at, r.id.clone())))
                .collect();
            finished.sort();
            for (_, id) in finished.into_iter().take(map.len() + 1 - MAX_RUNS) {
                map.remove(&id);
            }
        }
        map.insert(run.id.clone(), run);
    }

    /// Recent runs, newest first.
    pub fn list(&self) -> Vec<Arc<Run>> {
        let mut runs: Vec<Arc<Run>> = self
            .0
            .lock()
            .map(|m| m.values().cloned().collect())
            .unwrap_or_default();
        runs.sort_by(|a, b| b.created.cmp(&a.created).then(b.id.cmp(&a.id)));
        runs
    }
}

/// Drive a run's turn to its end: events into the run, the outcome at the
/// end. The permit and the session claim are held until it ends.
pub(crate) async fn drive(
    run: Arc<Run>,
    backend: Arc<dyn crate::Backend>,
    turn: crate::Turn,
    held: impl Send + 'static,
) {
    let _held = held;
    let (tx, mut rx) = mpsc::unbounded_channel();
    let link = RunLink::new(run.clone());
    let mut task = tokio::spawn(async move { backend.run_turn(turn, tx, link).await });
    run.set_abort(task.abort_handle());
    let mut open = true;
    let outcome = loop {
        tokio::select! {
            event = rx.recv(), if open => match event {
                Some(event) => run.agent_event(event),
                None => open = false,
            },
            joined = &mut task => {
                while let Ok(event) = rx.try_recv() {
                    run.agent_event(event);
                }
                break match joined {
                    Ok(result) => Some(result),
                    Err(e) if e.is_cancelled() => None,
                    Err(e) => Some(Err(format!("the turn stopped: {e}"))),
                };
            }
        }
    };
    run.finish(outcome);
}

// ---- HTTP -------------------------------------------------------------------

fn not_found(id: &str) -> Response {
    error(
        StatusCode::NOT_FOUND,
        &format!(
            "no run {} (finished runs are kept for an hour, and not across restarts)",
            clean_name(id)
        ),
        "invalid_request_error",
        Some("run_not_found"),
    )
}

type Response = hyper::Response<Body>;

fn refused((status, message): (StatusCode, String)) -> Response {
    let code = match status {
        StatusCode::CONFLICT => "nothing_pending",
        StatusCode::BAD_REQUEST => "invalid_request",
        _ => "server_error",
    };
    error(status, &message, "invalid_request_error", Some(code))
}

/// `GET /v1/runs`: recent runs, newest first.
pub(crate) fn list(state: &State) -> Response {
    let data: Vec<Value> = state.runs.list().iter().map(|r| r.shown()).collect();
    full(StatusCode::OK, json!({"object": "list", "data": data}))
}

/// `GET /v1/runs/{id}`.
pub(crate) fn show(state: &State, id: &str) -> Response {
    match state.runs.get(id) {
        Some(run) => full(StatusCode::OK, run.shown()),
        None => not_found(id),
    }
}

/// `POST /v1/runs/{id}/stop`.
pub(crate) fn stop(state: &State, id: &str) -> Response {
    let Some(run) = state.runs.get(id) else {
        return not_found(id);
    };
    if run.stop() {
        full(
            StatusCode::OK,
            json!({"run_id": run.id, "status": "stopping"}),
        )
    } else {
        full(
            StatusCode::CONFLICT,
            json!({"run_id": run.id, "status": run.status().as_str(),
                   "error": {"message": "the run has already ended", "type": "invalid_request_error",
                             "code": "run_finished"}}),
        )
    }
}

/// `POST /v1/runs/{id}/approve` and `/deny`.
pub(crate) fn approve(state: &State, id: &str, body: &Value, allow: bool) -> Response {
    let Some(run) = state.runs.get(id) else {
        return not_found(id);
    };
    let request = body["request_id"].as_str().filter(|s| !s.is_empty());
    let answer = if allow {
        match body["scope"].as_str().unwrap_or("once") {
            "once" => ApprovalAnswer::Allow,
            "session" => ApprovalAnswer::AllowSession,
            other => {
                return invalid(&format!(
                    "scope must be \"once\" or \"session\" (got {})",
                    clean_name(other)
                ));
            }
        }
    } else {
        let reason = body["reason"]
            .as_str()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(|r| format!("denied over the API: {}", clip(r, 300)))
            .unwrap_or_else(|| "denied over the API".into());
        ApprovalAnswer::Deny(reason)
    };
    match run.answer_approval(request, answer) {
        Ok(request_id) => full(
            StatusCode::OK,
            json!({"run_id": run.id, "request_id": request_id,
                   "status": if allow { "approved" } else { "denied" }}),
        ),
        Err(why) => refused(why),
    }
}

/// `POST /v1/runs/{id}/clarify`: `answers` (one per question) or `answer`.
pub(crate) fn clarify(state: &State, id: &str, body: &Value) -> Response {
    let Some(run) = state.runs.get(id) else {
        return not_found(id);
    };
    let request = body["request_id"].as_str().filter(|s| !s.is_empty());
    let answers: Vec<String> = match (&body["answers"], &body["answer"]) {
        (Value::Array(items), _) => {
            let mut out = Vec::new();
            for item in items {
                match item {
                    Value::String(s) => out.push(s.clone()),
                    Value::Null => out.push(String::new()),
                    _ => return invalid("answers must be a list of strings"),
                }
            }
            out
        }
        (_, Value::String(s)) => vec![s.clone()],
        _ => return invalid("give `answers` (a list of strings) or `answer` (a string)"),
    };
    if answers.iter().any(|a| a.len() > 16 * 1024) {
        return invalid("an answer is longer than 16 KiB");
    }
    match run.answer_question(request, answers) {
        Ok(request_id) => full(
            StatusCode::OK,
            json!({"run_id": run.id, "request_id": request_id, "status": "answered"}),
        ),
        Err(why) => refused(why),
    }
}

/// `GET /v1/runs/{id}/events`: from the start, or after the event id in
/// `Last-Event-ID` / `?after=N`; ends after the run's last event.
pub(crate) fn events(state: &State, id: &str, after: Option<u64>) -> Response {
    let Some(run) = state.runs.get(id) else {
        return not_found(id);
    };
    let (tx, body) = crate::channel_body();
    let mut seen = run.seq.subscribe();
    tokio::spawn(async move {
        let mut next = after.map(|n| n + 1).unwrap_or(0);
        let mut keepalive = tokio::time::interval(crate::KEEPALIVE);
        keepalive.tick().await;
        loop {
            seen.borrow_and_update();
            let (events, ended) = run.events_from(next);
            for event in events {
                let seq = event["seq"].as_u64().unwrap_or(next);
                let kind = event["type"].as_str().unwrap_or("message").to_string();
                let frame = format!("id: {seq}\nevent: {kind}\ndata: {event}\n\n");
                if tx.send(Bytes::from(frame)).await.is_err() {
                    return;
                }
                next = seq + 1;
            }
            if ended {
                return;
            }
            tokio::select! {
                changed = seen.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = keepalive.tick() => {
                    if tx.send(Bytes::from_static(b": keepalive\n\n")).await.is_err() {
                        return;
                    }
                }
            }
        }
    });
    crate::sse_response(body)
}

/// The event id a reader resumes after: `Last-Event-ID`, else `?after=N`.
pub(crate) fn resume_point(
    headers: &hyper::HeaderMap,
    query: &HashMap<String, String>,
) -> Result<Option<u64>, Refusal> {
    let raw = headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
        .or_else(|| query.get("after").cloned());
    match raw.map(|r| r.trim().to_string()) {
        None => Ok(None),
        Some(r) if r.is_empty() => Ok(None),
        Some(r) => r
            .parse::<u64>()
            .map(Some)
            .map_err(|_| Box::new(invalid("Last-Event-ID / after must be an event number"))),
    }
}

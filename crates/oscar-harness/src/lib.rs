//! Oscar harness protocol: one JSON object per line over stdio.
//!
//! This is **Oscar's** protocol, not Pi's RPC. A thin Pi-side adapter speaks it
//! on Pi's behalf (see docs/harness.md). Framing rules are deliberately the same as
//! Pi's RPC: LF-delimited JSON objects, protocol records on stdout, logs on
//! stderr, `U+2028`/`U+2029` are not record boundaries.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use oscar_core::{AgentEvent, Decision};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};

pub const APPROVAL_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Deserialize)]
pub struct Command {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub approval_id: Option<String>,
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Record(pub serde_json::Value);

#[derive(Debug, thiserror::Error)]
#[error("{code}: {message}")]
pub struct RunError {
    pub code: &'static str,
    pub message: String,
}

impl RunError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[async_trait]
pub trait Runner: Send + Sync {
    async fn run(&self, task: String, emit: Arc<Emitter>) -> Result<String, RunError>;
}

/// Emitter handed to the runner. Owns the outbound record queue and the
/// table of in-flight approvals.
pub struct Emitter {
    out: mpsc::UnboundedSender<serde_json::Value>,
    pending: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>>,
    counter: AtomicU64,
    turn_id: String,
}

impl Emitter {
    /// Used by tests and by servers that already have a turn id.
    pub fn for_test(out: mpsc::UnboundedSender<serde_json::Value>, turn_id: &str) -> Self {
        Self {
            out,
            pending: Arc::new(Mutex::new(HashMap::new())),
            counter: AtomicU64::new(0),
            turn_id: turn_id.to_string(),
        }
    }

    pub fn emit(&self, event: AgentEvent) {
        let turn = &self.turn_id;
        let rec = match event {
            AgentEvent::Delta { text } => {
                json!({"type":"event","id":turn,"event":"delta","text":text})
            }
            AgentEvent::ToolCall { name, .. } => {
                // Never forward the command text: `summary` from the loop is a
                // slice of the model's input and can carry credentials.
                json!({"type":"event","id":turn,"event":"tool.call","name":name,"summary":name})
            }
            AgentEvent::ToolResult { name, ok } => {
                json!({"type":"event","id":turn,"event":"tool.result","name":name,"ok":ok})
            }
            AgentEvent::ToolRejected { name, code } => {
                json!({"type":"event","id":turn,"event":"tool.result","name":name,"ok":false,"code":code})
            }
            // The approver emits the authoritative `approval.request` with its
            // own `approval_id`. Forwarding the loop's mirror of it produced a
            // second, unanswerable request carrying the raw command.
            AgentEvent::ApprovalRequested { .. } => return,
            // A surface's own line (its approver's); the harness has its own.
            AgentEvent::Note { .. } => return,
            AgentEvent::ContextCompressed {
                elided_tool_outputs,
                summarized,
                replaced,
                tokens_before,
                tokens_after,
            } => json!({
                "type":"event","id":turn,"event":"context.compressed",
                "elided_tool_outputs": elided_tool_outputs,
                "summarized": summarized,
                "replaced": replaced,
                "tokens_before": tokens_before,
                "tokens_after": tokens_after
            }),
            AgentEvent::Usage(u) => json!({
                "type":"event","id":turn,"event":"usage",
                "prompt_tokens": u.prompt_tokens,
                "completion_tokens": u.completion_tokens,
                "cached_tokens": u.cached_tokens,
                "cache_write_tokens": u.cache_write_tokens
            }),
            // Reasoning is private working, not a client event.
            AgentEvent::Reasoning { .. } => return,
            AgentEvent::OutputTruncated {
                tool_call,
                continued,
                limit,
            } => json!({
                "type":"event","id":turn,"event":"output.truncated",
                "tool_call": tool_call, "continued": continued, "limit": limit
            }),
            AgentEvent::TurnBudget { used, max, stopped } => json!({
                "type":"event","id":turn,"event":"turn.budget",
                "used": used, "max": max, "stopped": stopped
            }),
            // Counts only: recalled text is private context, not a client event.
            AgentEvent::MemoryRecalled { provider, items } => json!({
                "type":"event","id":turn,"event":"memory.recalled",
                "provider": provider, "items": items
            }),
            AgentEvent::MemoryError { provider, .. } => json!({
                "type":"event","id":turn,"event":"memory.error","provider": provider
            }),
            // The provider's error body is not forwarded: it can echo input.
            AgentEvent::ImagesRefused { .. } => json!({
                "type":"event","id":turn,"event":"images.refused"
            }),
            AgentEvent::Attachment { tool, path, mime } => json!({
                "type":"event","id":turn,"event":"attachment",
                "tool": tool, "path": path, "mime": mime
            }),
            // Provider and model ids and a status in plain words; no bodies.
            AgentEvent::ProviderNotice { message } => json!({
                "type":"event","id":turn,"event":"provider.notice","message": message
            }),
            // Arguments and output are the model's input and the tool's
            // output: never forwarded (see `tool.call`).
            AgentEvent::ToolOutput { .. } => return,
            AgentEvent::Redirected { cut, .. } => json!({
                "type":"event","id":turn,"event":"turn.redirected","cut": cut
            }),
            AgentEvent::Steered { .. } => json!({
                "type":"event","id":turn,"event":"turn.steered"
            }),
        };
        let _ = self.out.send(rec);
    }

    pub async fn approve(&self, name: &str, summary: &str) -> Decision {
        self.approve_full(name, summary, None).await
    }

    /// `detail` is the exact command, for the human deciding. It is a separate
    /// field so the short `summary` stays free of arguments.
    pub async fn approve_full(&self, name: &str, summary: &str, detail: Option<&str>) -> Decision {
        let id = format!("a{}", self.counter.fetch_add(1, Ordering::Relaxed) + 1);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id.clone(), tx);
        }
        let mut record = json!({
            "type":"event","id":self.turn_id,"event":"approval.request",
            "approval_id": id, "name": name, "summary": summary
        });
        if let Some(detail) = detail {
            record["detail"] = serde_json::Value::String(detail.to_string());
        }
        let _ = self.out.send(record);

        match tokio::time::timeout(APPROVAL_TIMEOUT, rx).await {
            Ok(Ok(true)) => Decision::Allow,
            Ok(Ok(false)) => Decision::Deny("denied by client".into()),
            Ok(Err(_)) => Decision::Deny("approval channel closed".into()),
            Err(_) => {
                if let Ok(mut pending) = self.pending.lock() {
                    pending.remove(&id);
                }
                Decision::Deny("approval timed out".into())
            }
        }
    }
}

/// Adapter so the agent loop can use an `Emitter` as its approver.
pub struct EmitterApprover {
    pub emitter: Arc<Emitter>,
}

#[async_trait]
impl oscar_core::Approver for EmitterApprover {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        // The gate already decided tier and built the detail. The harness only
        // transports it: summary is the fixed phrase, detail is verbatim.
        let detail = truncate(&prompt.detail);
        self.emitter
            .approve_full(&prompt.tool, &prompt.phrase, Some(&detail))
            .await
    }
}

/// Serve the protocol on stdin/stdout until EOF.
pub async fn serve_stdio(runner: Arc<dyn Runner>) -> std::io::Result<()> {
    serve(runner, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Serve the protocol over arbitrary streams. Used by tests with `duplex`.
pub async fn serve<R, W>(runner: Arc<dyn Runner>, reader: R, mut writer: W) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<serde_json::Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(rec) = out_rx.recv().await {
            let line = serde_json::to_string(&rec).unwrap_or_else(|_| "{}".into());
            if writer.write_all(line.as_bytes()).await.is_err() {
                break;
            }
            if writer.write_all(b"\n").await.is_err() {
                break;
            }
            let _ = writer.flush().await;
        }
    });

    let pending: Arc<Mutex<HashMap<String, oneshot::Sender<bool>>>> =
        Arc::new(Mutex::new(HashMap::new()));
    let counter = Arc::new(AtomicU64::new(0));
    let busy = Arc::new(std::sync::atomic::AtomicBool::new(false));

    // Read bytes, not lines: invalid UTF-8 must produce a parse-error record,
    // not terminate the server.
    let mut reader = BufReader::new(reader);
    let mut run_task: Option<tokio::task::JoinHandle<()>> = None;
    let mut buf: Vec<u8> = Vec::new();

    loop {
        buf.clear();
        let read = reader.read_until(b'\n', &mut buf).await?;
        if read == 0 {
            break;
        }
        let line = String::from_utf8_lossy(&buf).trim().to_string();
        if line.is_empty() {
            continue;
        }
        let cmd: Command = match serde_json::from_str(&line) {
            Ok(c) => c,
            Err(e) => {
                let _ = out_tx.send(json!({
                    "type":"response","command":"parse","success":false,
                    "error": format!("failed to parse command: {e}")
                }));
                continue;
            }
        };

        // Approval response path: resolve the waiting runner.
        if let (Some(approval_id), Some(decision)) = (&cmd.approval_id, &cmd.decision) {
            let allow = decision == "allow";
            if let Ok(mut map) = pending.lock()
                && let Some(tx) = map.remove(approval_id)
            {
                let _ = tx.send(allow);
            }
            continue;
        }

        match cmd.command.as_deref() {
            Some("task.run") => {
                if busy.load(Ordering::SeqCst) {
                    let id = cmd.id.clone().unwrap_or_default();
                    let _ = out_tx.send(json!({
                        "type":"response","id":id,"event":"done","ok":false,
                        "code":"busy","message":"a task is already running"
                    }));
                    continue;
                }
                busy.store(true, Ordering::SeqCst);
                let id = cmd.id.clone().unwrap_or_else(|| "t0".into());
                let task = cmd.task.clone().unwrap_or_default();
                let emitter = Arc::new(Emitter {
                    out: out_tx.clone(),
                    pending: pending.clone(),
                    counter: AtomicU64::new(counter.fetch_add(1, Ordering::Relaxed) * 100),
                    turn_id: id.clone(),
                });
                let runner = runner.clone();
                let out = out_tx.clone();
                let busy = busy.clone();
                run_task = Some(tokio::spawn(async move {
                    let result = runner.run(task, emitter).await;
                    busy.store(false, Ordering::SeqCst);
                    let rec = match result {
                        Ok(text) => {
                            json!({"type":"response","id":id,"event":"done","ok":true,"text":text})
                        }
                        Err(e) => {
                            json!({"type":"response","id":id,"event":"done","ok":false,"code":e.code,"message":e.message})
                        }
                    };
                    let _ = out.send(rec);
                }));
            }
            Some("ping") => {
                let id = cmd.id.clone().unwrap_or_default();
                let _ = out_tx.send(
                    json!({"type":"response","id":id,"event":"done","ok":true,"text":"pong"}),
                );
            }
            Some(other) => {
                let id = cmd.id.clone().unwrap_or_default();
                let _ = out_tx.send(json!({
                    "type":"response","id":id,"event":"done","ok":false,
                    "code":"unknown_command","message":format!("unknown command '{other}'")
                }));
            }
            None => {}
        }
    }

    // EOF: do not leave an agent running unattended after the client left.
    if let Some(task) = &run_task {
        task.abort();
    }
    drop(out_tx);
    let _ = writer_task.await;
    Ok(())
}

fn truncate(text: &str) -> String {
    const MAX: usize = 4000;
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    let mut out: String = text.chars().take(MAX).collect();
    out.push_str("\n… [truncated; full command omitted]");
    out
}

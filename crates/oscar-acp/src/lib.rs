//! The Agent Client Protocol (ACP): JSON-RPC 2.0 over stdio, one message
//! per line, as editors such as Zed speak it to an agent they start.
//!
//! Served: `initialize`, `authenticate` (nothing to do: Oscar uses its own
//! configured provider), `session/new` (the editor's folder becomes the
//! workspace, after the backend's checks), `session/load` (an Oscar session
//! replayed into the editor), `session/prompt` with `session/update`
//! notifications (reply chunks, tool call items with their status),
//! `session/cancel`, and the mode and model pickers (`session/set_mode`,
//! `session/set_model`, offered in the answer to `session/new` and
//! `session/load` when the session has [`Controls`]). Approvals become
//! `session/request_permission` requests; an editor that cannot answer one
//! gets the call refused.
//!
//! MCP servers the editor offers with `session/new` / `session/load`
//! (`mcpServers`: local commands, or remote servers over HTTP) are read into
//! [`McpServer`]s and handed to the backend through the [`Client`]; the
//! backend decides what to do with them (Oscar adds them untrusted).
//!
//! This crate knows the protocol; what runs a turn is the [`Backend`].

#![forbid(unsafe_code)]

pub mod updates;

use async_trait::async_trait;
use oscar_core::{AgentEvent, ImagePart, Message, Role, Usage};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use updates::Tracker;

/// The protocol version spoken.
pub const PROTOCOL_VERSION: u64 = 1;
/// How long the editor has to answer a permission request.
pub const PERMISSION_TIMEOUT: Duration = Duration::from_secs(600);
/// Longest line read from the editor.
const MAX_LINE: usize = 64 * 1024 * 1024;
/// The image types model APIs accept.
const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];

/// How a prompt turn ended.
#[derive(Debug, Clone)]
pub enum Ended {
    Done,
    /// The agent gave up after its limit of model calls.
    TurnLimit,
    /// Failed; the message is for the editor.
    Failed(String),
}

/// One editor session: runs prompts in its workspace.
#[async_trait]
pub trait Session: Send {
    /// One prompt turn; events go to `events`.
    async fn prompt(
        &mut self,
        input: String,
        images: Vec<ImagePart>,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Ended;
    /// The editor is gone or replaced the session.
    async fn close(&mut self);

    /// The session's mode and model pickers, if it has them. Asked once,
    /// when the session is made; used while a prompt runs too, so they
    /// must not need the session itself.
    fn controls(&self) -> Option<Arc<dyn Controls>> {
        None
    }
}

/// One choice of a picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
}

/// A picker: what is chosen now, and what may be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choices {
    pub current: String,
    pub available: Vec<Choice>,
}

/// A session's mode and model pickers. A change holds from the next model
/// call or prompt on.
pub trait Controls: Send + Sync {
    /// Modes (Oscar: the approval modes); `None`: no mode picker.
    fn modes(&self) -> Option<Choices> {
        None
    }
    fn set_mode(&self, id: &str) -> Result<(), String> {
        let _ = id;
        Err("this session has no modes".into())
    }
    /// Models; `None`: no model picker.
    fn models(&self) -> Option<Choices> {
        None
    }
    fn set_model(&self, id: &str) -> Result<(), String> {
        let _ = id;
        Err("this session has no model picker".into())
    }
}

/// An MCP server the editor offers for a session.
#[derive(Clone, PartialEq, Eq)]
pub struct McpServer {
    pub name: String,
    pub transport: McpTransport,
}

/// How an editor's MCP server is reached. Environment values and headers
/// may be credentials: `Debug` names them only.
#[derive(Clone, PartialEq, Eq)]
pub enum McpTransport {
    /// A local command (`env` as name/value pairs).
    Stdio {
        command: String,
        args: Vec<String>,
        env: Vec<(String, String)>,
    },
    /// A remote server over streamable HTTP.
    Http {
        url: String,
        headers: Vec<(String, String)>,
    },
}

impl std::fmt::Debug for McpServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let names = |pairs: &[(String, String)]| -> Vec<String> {
            pairs.iter().map(|(k, _)| k.clone()).collect()
        };
        match &self.transport {
            McpTransport::Stdio { command, args, env } => f
                .debug_struct("McpServer")
                .field("name", &self.name)
                .field("command", command)
                .field("args", &args.len())
                .field("env", &names(env))
                .finish(),
            McpTransport::Http { url, headers } => f
                .debug_struct("McpServer")
                .field("name", &self.name)
                .field("url", url)
                .field("headers", &names(headers))
                .finish(),
        }
    }
}

/// Servers offered at once, at most.
pub const MAX_MCP_SERVERS: usize = 16;

/// `mcpServers` from `session/new` / `session/load`. Kinds this agent
/// does not speak (`sse`) and malformed entries are left out with a note.
pub fn mcp_servers(params: &Value) -> (Vec<McpServer>, Vec<String>) {
    let mut servers = Vec::new();
    let mut notes = Vec::new();
    let pairs = |value: &Value| -> Vec<(String, String)> {
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| {
                Some((
                    p["name"].as_str()?.to_string(),
                    p["value"].as_str()?.to_string(),
                ))
            })
            .collect()
    };
    for entry in params["mcpServers"].as_array().into_iter().flatten() {
        let name = entry["name"].as_str().unwrap_or("").trim().to_string();
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !valid {
            notes.push("an MCP server without a usable name was left out".to_string());
            continue;
        }
        if servers.len() >= MAX_MCP_SERVERS {
            notes.push(format!(
                "MCP server {name} left out: at most {MAX_MCP_SERVERS}"
            ));
            continue;
        }
        let transport = match entry["type"].as_str().unwrap_or("stdio") {
            "stdio" => match entry["command"].as_str().map(str::trim) {
                Some(command) if !command.is_empty() => McpTransport::Stdio {
                    command: command.to_string(),
                    args: entry["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|a| a.as_str().map(str::to_string))
                        .collect(),
                    env: pairs(&entry["env"]),
                },
                _ => {
                    notes.push(format!("MCP server {name} left out: no command"));
                    continue;
                }
            },
            "http" => match entry["url"].as_str().map(str::trim) {
                Some(url) if url.starts_with("http://") || url.starts_with("https://") => {
                    McpTransport::Http {
                        url: url.to_string(),
                        headers: pairs(&entry["headers"]),
                    }
                }
                _ => {
                    notes.push(format!("MCP server {name} left out: no http(s) url"));
                    continue;
                }
            },
            other => {
                notes.push(format!(
                    "MCP server {name} left out: {} servers are not supported",
                    other.chars().take(20).collect::<String>()
                ));
                continue;
            }
        };
        servers.push(McpServer { name, transport });
    }
    (servers, notes)
}

/// Name and version the agent gives in `initialize`.
#[derive(Debug, Clone)]
pub struct AgentInfo {
    pub name: String,
    pub title: String,
    pub version: String,
}

/// Makes and loads sessions.
#[async_trait]
pub trait Backend: Send + Sync + 'static {
    fn info(&self) -> AgentInfo;
    /// A new session `id` working in `cwd`. `Err` is a message for the
    /// editor (the folder was refused, no provider is configured, ...).
    async fn new_session(
        &self,
        id: &str,
        cwd: &Path,
        client: Client,
    ) -> Result<Box<dyn Session>, String>;
    /// Session `id`, stored earlier, continued in `cwd`, with its messages
    /// for the editor to show.
    async fn load_session(
        &self,
        id: &str,
        cwd: &Path,
        client: Client,
    ) -> Result<(Box<dyn Session>, Vec<Message>), String>;
}

/// The editor's answer to a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    AllowOnce,
    /// Allow this and the same again for the rest of the session.
    AllowSession,
    Deny(String),
}

/// The JSON-RPC connection: outgoing messages and requests awaiting their
/// response.
struct Peer {
    out: mpsc::UnboundedSender<Value>,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    next: AtomicU64,
}

impl Peer {
    fn send(&self, message: Value) {
        let _ = self.out.send(message);
    }

    fn respond(&self, id: &Value, result: Result<Value, (i64, String)>) {
        self.send(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({"jsonrpc": "2.0", "id": id,
                "error": {"code": code, "message": message}}),
        });
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        /// Forgets the waiter however the request ends, a cancelled prompt
        /// (the future dropped) included.
        struct Forget<'a>(&'a Peer, u64);
        impl Drop for Forget<'_> {
            fn drop(&mut self) {
                if let Ok(mut pending) = self.0.pending.lock() {
                    pending.remove(&self.1);
                }
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        if let Ok(mut pending) = self.pending.lock() {
            pending.insert(id, tx);
        }
        let _forget = Forget(self, id);
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        let answer = tokio::time::timeout(timeout, rx).await;
        match answer {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("the editor went away".into()),
            Err(_) => Err(format!("no answer within {}s", timeout.as_secs())),
        }
    }

    fn resolve(&self, message: &Value) {
        let Some(id) = message["id"].as_u64() else {
            return;
        };
        let waiter = self.pending.lock().ok().and_then(|mut p| p.remove(&id));
        if let Some(waiter) = waiter {
            let result = match message.get("error") {
                Some(error) => Err(error["message"]
                    .as_str()
                    .unwrap_or("error")
                    .chars()
                    .take(300)
                    .collect()),
                None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = waiter.send(result);
        }
    }
}

/// A session's item state and the events of its running prompt, under one
/// lock: a permission request first takes in every event the agent sent
/// before it, so items line up exactly with what happened.
struct Shared {
    tracker: Tracker,
    events: Option<mpsc::UnboundedReceiver<AgentEvent>>,
}

impl Shared {
    fn drain(&mut self) {
        while let Some(event) = self.events.as_mut().and_then(|rx| rx.try_recv().ok()) {
            self.tracker.event(event);
        }
    }
}

/// What a session's backend gets to talk to the editor: permission
/// requests, tied to the session's items.
#[derive(Clone)]
pub struct Client {
    peer: Arc<Peer>,
    session: String,
    shared: Arc<Mutex<Shared>>,
    /// The MCP servers the editor offered for this session.
    mcp: Arc<Vec<McpServer>>,
}

impl Client {
    /// The MCP servers the editor offered for this session (see
    /// [`mcp_servers`]).
    pub fn mcp_servers(&self) -> &[McpServer] {
        &self.mcp
    }

    /// Tell the editor the session's mode changed (the agent changed it,
    /// not the editor).
    pub fn mode_changed(&self, mode: &str) {
        self.peer.send(json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": self.session,
                       "update": {"sessionUpdate": "current_mode_update", "currentModeId": mode}}}));
    }

    fn flush(&self, shared: &mut Shared) {
        for message in shared.tracker.take() {
            self.peer.send(message);
        }
    }

    /// Ask the user, in the editor, whether a call may run. `session` adds
    /// "allow for this session", with what that would cover. An editor
    /// that cannot or does not answer gets a refusal.
    pub async fn ask(
        &self,
        prompt: &oscar_core::ApprovalPrompt,
        session: Option<&oscar_core::SessionOffer>,
    ) -> Answer {
        let (id, nested, question) = {
            let Ok(mut shared) = self.shared.lock() else {
                return Answer::Deny("session state unavailable".into());
            };
            shared.drain();
            let (id, nested) =
                shared
                    .tracker
                    .ask(&prompt.tool, &prompt.phrase, &prompt.detail, prompt.depth);
            let question =
                shared
                    .tracker
                    .question(&id, &prompt.tool, &prompt.phrase, &prompt.detail);
            self.flush(&mut shared);
            (id, nested, question)
        };
        let mut options =
            vec![json!({"optionId": "allow_once", "name": "Allow once", "kind": "allow_once"})];
        // The protocol has no kind for "this session". For an ordinary
        // call the option goes out as `allow_always`. For a dangerous one
        // it goes out as `allow_once`, named with what it covers and for
        // how long: an editor may remember an "always" answer for good on
        // its side, and the grant is Oscar's to keep and to end. What is
        // not offered is not taken either, whatever the editor sends back.
        let offer_session = session.is_some();
        if let Some(offer) = session {
            options.push(match prompt.dangerous {
                true => json!({"optionId": "allow_session", "name": format!("Allow {offer}"),
                    "kind": "allow_once"}),
                false => json!({"optionId": "allow_session", "name": "Allow for this session",
                    "kind": "allow_always"}),
            });
        }
        options.push(json!({"optionId": "deny", "name": "Deny", "kind": "reject_once"}));
        let reply = self
            .peer
            .request(
                "session/request_permission",
                json!({"sessionId": self.session, "toolCall": question, "options": options}),
                PERMISSION_TIMEOUT,
            )
            .await;
        let answer = match reply {
            Ok(result) => match (
                result["outcome"]["outcome"].as_str(),
                result["outcome"]["optionId"].as_str(),
            ) {
                (Some("selected"), Some("allow_once")) => Answer::AllowOnce,
                (Some("selected"), Some("allow_session")) if offer_session => Answer::AllowSession,
                (Some("selected"), Some("deny")) => Answer::Deny("denied in the editor".into()),
                (Some("cancelled"), _) => Answer::Deny("the prompt was cancelled".into()),
                _ => Answer::Deny("the editor gave no answer Oscar understands".into()),
            },
            Err(why) => Answer::Deny(format!("the editor could not ask: {why}")),
        };
        if let Ok(mut shared) = self.shared.lock() {
            shared.tracker.answered(
                &prompt.tool,
                &id,
                nested,
                !matches!(answer, Answer::Deny(_)),
            );
            self.flush(&mut shared);
        }
        answer
    }
}

/// One session as the connection holds it.
struct Slot {
    id: String,
    client: Client,
    session: Arc<tokio::sync::Mutex<Box<dyn Session>>>,
    /// Its pickers, usable while a prompt holds the session.
    controls: Option<Arc<dyn Controls>>,
    /// The running prompt, to cancel.
    running: Mutex<Option<tokio::task::AbortHandle>>,
}

struct Conn {
    backend: Arc<dyn Backend>,
    peer: Arc<Peer>,
    sessions: Mutex<HashMap<String, Arc<Slot>>>,
}

type RpcResult = Result<Value, (i64, String)>;

const INVALID_PARAMS: i64 = -32602;
const INTERNAL: i64 = -32603;
const NOT_FOUND: i64 = -32601;

/// Serve the protocol on stdin/stdout until the editor closes it.
pub async fn serve_stdio(backend: Arc<dyn Backend>) -> std::io::Result<()> {
    serve(backend, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Serve the protocol over any streams (tests use in-memory pipes).
pub async fn serve<R, W>(backend: Arc<dyn Backend>, reader: R, mut writer: W) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
    W: tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer_task = tokio::spawn(async move {
        while let Some(message) = out_rx.recv().await {
            let mut line = serde_json::to_vec(&message).unwrap_or_default();
            line.push(b'\n');
            if writer.write_all(&line).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
    });
    let conn = Arc::new(Conn {
        backend,
        peer: Arc::new(Peer {
            out: out_tx,
            pending: Mutex::default(),
            next: AtomicU64::new(1),
        }),
        sessions: Mutex::default(),
    });
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf).await? == 0 {
            break;
        }
        if buf.len() > MAX_LINE {
            conn.peer
                .respond(&Value::Null, Err((-32600, "message too large".into())));
            continue;
        }
        let text = String::from_utf8_lossy(&buf);
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        let message: Value = match serde_json::from_str(text) {
            Ok(m) => m,
            Err(e) => {
                conn.peer
                    .respond(&Value::Null, Err((-32700, format!("parse error: {e}"))));
                continue;
            }
        };
        let id = message.get("id").cloned().filter(|id| !id.is_null());
        match (message["method"].as_str(), id) {
            (Some(method), Some(id)) => {
                let conn = conn.clone();
                let method = method.to_string();
                let params = message.get("params").cloned().unwrap_or(json!({}));
                // A prompt runs for long; everything else answers at once.
                // Each runs in its own task so cancels and permission answers
                // keep flowing.
                tokio::spawn(async move {
                    let result = request(&conn, &method, params).await;
                    conn.peer.respond(&id, result);
                });
            }
            (Some(method), None) => notification(&conn, method, &message["params"]),
            (None, Some(_)) => conn.peer.resolve(&message),
            (None, None) => conn
                .peer
                .respond(&Value::Null, Err((-32600, "invalid request".into()))),
        }
    }

    // The editor is gone: stop what runs and close every session.
    let slots: Vec<Arc<Slot>> = conn
        .sessions
        .lock()
        .map(|mut s| s.drain().map(|(_, slot)| slot).collect())
        .unwrap_or_default();
    for slot in slots {
        if let Some(handle) = slot.running.lock().ok().and_then(|mut r| r.take()) {
            handle.abort();
        }
        slot.session.lock().await.close().await;
    }
    drop(conn);
    let _ = writer_task.await;
    Ok(())
}

fn notification(conn: &Arc<Conn>, method: &str, params: &Value) {
    if method == "session/cancel"
        && let Some(id) = params["sessionId"].as_str()
        && let Some(slot) = conn.sessions.lock().ok().and_then(|s| s.get(id).cloned())
        && let Some(handle) = slot.running.lock().ok().and_then(|mut r| r.take())
    {
        handle.abort();
    }
}

async fn request(conn: &Arc<Conn>, method: &str, params: Value) -> RpcResult {
    match method {
        "initialize" => {
            let info = conn.backend.info();
            Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "agentCapabilities": {
                    "loadSession": true,
                    "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
                    "mcpCapabilities": {"http": true, "sse": false},
                },
                "authMethods": [],
                "agentInfo": {"name": info.name, "title": info.title, "version": info.version},
            }))
        }
        // No sign-in through the editor: Oscar uses its configured provider.
        "authenticate" => Ok(json!({})),
        "session/new" => new_session(conn, &params).await,
        "session/load" => load_session(conn, &params).await,
        "session/prompt" => prompt(conn, &params).await,
        "session/set_mode" => set_control(conn, &params, "modeId", true),
        "session/set_model" => set_control(conn, &params, "modelId", false),
        other => Err((NOT_FOUND, format!("method not found: {other}"))),
    }
}

fn cwd(params: &Value) -> Result<PathBuf, (i64, String)> {
    let cwd = params["cwd"]
        .as_str()
        .ok_or((INVALID_PARAMS, "cwd is required".to_string()))?;
    let path = PathBuf::from(cwd);
    if !path.is_absolute() {
        return Err((
            INVALID_PARAMS,
            format!("cwd must be an absolute path (got {cwd})"),
        ));
    }
    Ok(path)
}

fn slot_for(
    conn: &Arc<Conn>,
    id: &str,
    cwd: &Path,
    params: &Value,
) -> (Client, Arc<Mutex<Shared>>) {
    let shared = Arc::new(Mutex::new(Shared {
        tracker: Tracker::new(id, cwd),
        events: None,
    }));
    let (mcp, notes) = mcp_servers(params);
    for note in notes {
        tracing::warn!("{note}");
    }
    (
        Client {
            peer: conn.peer.clone(),
            session: id.to_string(),
            shared: shared.clone(),
            mcp: Arc::new(mcp),
        },
        shared,
    )
}

/// The pickers for the answer to `session/new` / `session/load`.
fn pickers(controls: Option<&Arc<dyn Controls>>, answer: &mut Value) {
    let Some(controls) = controls else {
        return;
    };
    if let Some(modes) = controls.modes() {
        answer["modes"] = json!({
            "currentModeId": modes.current,
            "availableModes": modes.available.iter().map(|c| json!({
                "id": c.id, "name": c.name, "description": c.description,
            })).collect::<Vec<_>>(),
        });
    }
    if let Some(models) = controls.models() {
        answer["models"] = json!({
            "currentModelId": models.current,
            "availableModels": models.available.iter().map(|c| json!({
                "modelId": c.id, "name": c.name, "description": c.description,
            })).collect::<Vec<_>>(),
        });
    }
}

/// `session/set_mode` (`mode`) and `session/set_model`.
fn set_control(conn: &Arc<Conn>, params: &Value, key: &str, mode: bool) -> RpcResult {
    let id = params["sessionId"]
        .as_str()
        .ok_or((INVALID_PARAMS, "sessionId is required".to_string()))?;
    let choice = params[key]
        .as_str()
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .ok_or((INVALID_PARAMS, format!("{key} is required")))?;
    let slot = conn
        .sessions
        .lock()
        .ok()
        .and_then(|s| s.get(id).cloned())
        .ok_or((INVALID_PARAMS, format!("unknown session {id}")))?;
    let controls = slot.controls.clone().ok_or((
        NOT_FOUND,
        format!(
            "session {id} has no {}",
            if mode { "modes" } else { "model picker" }
        ),
    ))?;
    let changed = if mode {
        controls.set_mode(choice)
    } else {
        controls.set_model(choice)
    };
    changed.map_err(|why| (INVALID_PARAMS, oscar_core::redact(&why)))?;
    Ok(json!({}))
}

async fn install(conn: &Arc<Conn>, id: &str, client: Client, session: Box<dyn Session>) {
    let controls = session.controls();
    let slot = Arc::new(Slot {
        id: id.to_string(),
        client,
        session: Arc::new(tokio::sync::Mutex::new(session)),
        controls,
        running: Mutex::new(None),
    });
    let replaced = conn
        .sessions
        .lock()
        .ok()
        .and_then(|mut s| s.insert(id.to_string(), slot));
    if let Some(old) = replaced {
        if let Some(handle) = old.running.lock().ok().and_then(|mut r| r.take()) {
            handle.abort();
        }
        old.session.lock().await.close().await;
    }
}

async fn new_session(conn: &Arc<Conn>, params: &Value) -> RpcResult {
    let cwd = cwd(params)?;
    let id = format!(
        "acp-{}",
        uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .get(..16)
            .unwrap_or("0")
    );
    let (client, _) = slot_for(conn, &id, &cwd, params);
    let session = conn
        .backend
        .new_session(&id, &cwd, client.clone())
        .await
        .map_err(|why| (INTERNAL, why))?;
    let mut answer = json!({"sessionId": id});
    pickers(session.controls().as_ref(), &mut answer);
    install(conn, &id, client, session).await;
    Ok(answer)
}

async fn load_session(conn: &Arc<Conn>, params: &Value) -> RpcResult {
    let cwd = cwd(params)?;
    let id = params["sessionId"]
        .as_str()
        .ok_or((INVALID_PARAMS, "sessionId is required".to_string()))?
        .to_string();
    let (client, _) = slot_for(conn, &id, &cwd, params);
    let (session, history) = conn
        .backend
        .load_session(&id, &cwd, client.clone())
        .await
        .map_err(|why| (INTERNAL, why))?;
    // The conversation so far, before the answer, as editors expect.
    replay(conn, &id, &history);
    let mut answer = json!({});
    pickers(session.controls().as_ref(), &mut answer);
    install(conn, &id, client, session).await;
    Ok(answer)
}

fn replay(conn: &Arc<Conn>, session: &str, history: &[Message]) {
    let update = |update: Value| {
        conn.peer
            .send(json!({"jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": session, "update": update}}));
    };
    for message in history {
        match message.role {
            Role::User if !message.content.is_empty() => update(json!({
                "sessionUpdate": "user_message_chunk",
                "content": {"type": "text", "text": oscar_core::redact(&message.content)},
            })),
            Role::Assistant => {
                if !message.content.is_empty() {
                    update(json!({
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": oscar_core::redact(&message.content)},
                    }));
                }
                for call in &message.tool_calls {
                    update(json!({
                        "sessionUpdate": "tool_call",
                        "toolCallId": format!("past-{}", call.id),
                        "title": call.name,
                        "kind": updates::kind(&call.name),
                        "status": "completed",
                    }));
                }
            }
            _ => {}
        }
    }
}

/// The prompt's blocks as text and images.
fn prompt_input(blocks: &[Value]) -> Result<(String, Vec<ImagePart>), (i64, String)> {
    let mut text = Vec::new();
    let mut images = Vec::new();
    for block in blocks {
        match block["type"].as_str().unwrap_or("") {
            "text" => text.push(block["text"].as_str().unwrap_or("").to_string()),
            "image" => {
                let mime = block["mimeType"]
                    .as_str()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let data = block["data"].as_str().unwrap_or("");
                if !IMAGE_TYPES.contains(&mime.as_str()) || data.is_empty() {
                    return Err((
                        INVALID_PARAMS,
                        format!("image type {mime} is not one of {}", IMAGE_TYPES.join(", ")),
                    ));
                }
                images.push(ImagePart::new(mime, data).with_source("editor"));
            }
            "resource_link" => {
                let uri = block["uri"].as_str().unwrap_or("");
                let name = block["name"].as_str().unwrap_or(uri);
                text.push(format!("[The user referenced {name}: {uri}]"));
            }
            "resource" => {
                let resource = &block["resource"];
                let uri = resource["uri"].as_str().unwrap_or("");
                match resource["text"].as_str() {
                    Some(body) => text.push(format!(
                        "[Context the user attached, {uri}:]\n```\n{body}\n```"
                    )),
                    None => text.push(format!("[The user attached {uri} (binary, not shown)]")),
                }
            }
            "audio" => text.push("[The user sent audio, which Oscar cannot take here]".into()),
            other => {
                return Err((
                    INVALID_PARAMS,
                    format!("unknown content block type `{other}`"),
                ));
            }
        }
    }
    let text = text.join("\n");
    if text.trim().is_empty() && images.is_empty() {
        return Err((INVALID_PARAMS, "the prompt is empty".to_string()));
    }
    Ok((text, images))
}

fn usage_json(usage: &Usage) -> Value {
    json!({
        "inputTokens": usage.prompt_tokens,
        "outputTokens": usage.completion_tokens,
        "totalTokens": usage.prompt_tokens + usage.completion_tokens,
        "cachedReadTokens": usage.cached_tokens,
    })
}

async fn prompt(conn: &Arc<Conn>, params: &Value) -> RpcResult {
    let id = params["sessionId"]
        .as_str()
        .ok_or((INVALID_PARAMS, "sessionId is required".to_string()))?;
    let slot = conn
        .sessions
        .lock()
        .ok()
        .and_then(|s| s.get(id).cloned())
        .ok_or((INVALID_PARAMS, format!("unknown session {id}")))?;
    let blocks = params["prompt"].as_array().ok_or((
        INVALID_PARAMS,
        "prompt must be a list of content blocks".to_string(),
    ))?;
    let (input, images) = prompt_input(blocks)?;

    let (tx, rx) = mpsc::unbounded_channel();
    let shared = slot.client.shared.clone();
    let task = {
        let mut running = slot
            .running
            .lock()
            .map_err(|_| (INTERNAL, "poisoned".to_string()))?;
        if running.is_some() {
            return Err((
                INTERNAL,
                "a prompt is already running in this session".to_string(),
            ));
        }
        if let Ok(mut s) = shared.lock() {
            s.events = Some(rx);
            s.tracker.usage = Usage::default();
        }
        let session = slot.session.clone();
        let client = slot.client.clone();
        let pump_shared = shared.clone();
        let task = tokio::spawn(async move {
            let mut session = session.lock().await;
            let turn = session.prompt(input, images, tx);
            tokio::pin!(turn);
            let mut open = true;
            loop {
                tokio::select! {
                    biased;
                    ended = &mut turn => break ended,
                    more = std::future::poll_fn(|cx| {
                        let Ok(mut s) = pump_shared.lock() else {
                            return std::task::Poll::Ready(false);
                        };
                        let polled = match s.events.as_mut() {
                            Some(rx) => rx.poll_recv(cx),
                            None => std::task::Poll::Ready(None),
                        };
                        match polled {
                            std::task::Poll::Ready(Some(event)) => {
                                s.tracker.event(event);
                                client.flush(&mut s);
                                std::task::Poll::Ready(true)
                            }
                            std::task::Poll::Ready(None) => std::task::Poll::Ready(false),
                            std::task::Poll::Pending => std::task::Poll::Pending,
                        }
                    }), if open => open = more,
                }
            }
        });
        *running = Some(task.abort_handle());
        task
    };
    let joined = task.await;
    if let Ok(mut running) = slot.running.lock() {
        *running = None;
    }
    let mut s = shared
        .lock()
        .map_err(|_| (INTERNAL, "poisoned".to_string()))?;
    s.drain();
    s.events = None;
    let usage = s.tracker.usage;
    let result = match joined {
        Ok(Ended::Done) => Ok(json!({"stopReason": "end_turn", "usage": usage_json(&usage)})),
        Ok(Ended::TurnLimit) => {
            s.tracker.close_open("stopped at the turn limit");
            Ok(json!({"stopReason": "max_turn_requests", "usage": usage_json(&usage)}))
        }
        Ok(Ended::Failed(why)) => {
            s.tracker.close_open("the turn failed");
            Err((INTERNAL, oscar_core::redact(&why)))
        }
        Err(e) if e.is_cancelled() => {
            s.tracker.close_open("cancelled");
            Ok(json!({"stopReason": "cancelled", "usage": usage_json(&usage)}))
        }
        Err(e) => {
            s.tracker.close_open("the turn stopped");
            Err((INTERNAL, format!("the turn stopped: {e}")))
        }
    };
    slot.client.flush(&mut s);
    tracing::debug!(session = %slot.id, "prompt ended");
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editor_mcp_servers_are_read_and_their_secrets_kept_out_of_debug() {
        let (servers, notes) = mcp_servers(&json!({"mcpServers": [
            {"name": "files", "command": "/usr/bin/mcp-files", "args": ["--root", "."],
             "env": [{"name": "TOKEN", "value": "secret-value-123"}]},
            {"type": "http", "name": "docs", "url": "https://mcp.example.com/mcp",
             "headers": [{"name": "Authorization", "value": "Bearer hidden"}]},
            {"type": "sse", "name": "old", "url": "https://x"},
            {"name": "bad name!", "command": "x"},
            {"name": "nocmd"},
        ]}));
        assert_eq!(servers.len(), 2);
        assert_eq!(notes.len(), 3, "{notes:?}");
        let shown = format!("{servers:?}");
        assert!(shown.contains("TOKEN") && shown.contains("Authorization"));
        assert!(
            !shown.contains("secret-value-123") && !shown.contains("hidden"),
            "{shown}"
        );
        match &servers[0].transport {
            McpTransport::Stdio { command, args, env } => {
                assert_eq!(command, "/usr/bin/mcp-files");
                assert_eq!(args.len(), 2);
                assert_eq!(env[0].0, "TOKEN");
            }
            McpTransport::Http { .. } => panic!("expected a local server"),
        }
        assert!(mcp_servers(&json!({})).0.is_empty());
    }

    #[test]
    fn prompt_blocks_become_text_and_images() {
        let (text, images) = prompt_input(&[
            json!({"type": "text", "text": "fix this"}),
            json!({"type": "resource_link", "uri": "file:///p/a.rs", "name": "a.rs"}),
            json!({"type": "resource", "resource": {"uri": "file:///p/b.rs", "text": "fn b() {}"}}),
            json!({"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}),
        ])
        .unwrap();
        assert!(text.starts_with("fix this\n[The user referenced a.rs: file:///p/a.rs]"));
        assert!(text.contains("fn b() {}"));
        assert_eq!(images.len(), 1);
        assert!(prompt_input(&[]).is_err());
        assert!(
            prompt_input(&[json!({"type": "image", "data": "x", "mimeType": "image/tiff"})])
                .is_err()
        );
        assert!(prompt_input(&[json!({"type": "video"})]).is_err());
    }
}

//! MCP client: JSON-RPC 2.0, one request at a time, over stdio or
//! Streamable HTTP.
//!
//! The byte-stream transport is generic so tests can drive an in-process
//! peer over a duplex pipe; `spawn` wires the same client to a child
//! process's stdio. `connect_http` speaks Streamable HTTP to a remote server,
//! optionally with an OAuth bearer token (see [`oauth`]), extra headers, an
//! identity header and a client certificate.
//!
//! Scope: `initialize`, `tools/list`, `tools/call` (text, images and
//! embedded resources in results), `resources/list`, `resources/read`,
//! `prompts/list`, `prompts/get`. While a request waits for its answer the
//! server may ask things of Oscar: `ping` and `roots/list` are answered,
//! `sampling/createMessage` goes to a [`ClientHandler`] when the server's
//! `sampling` setting allows it, `elicitation/create` is passed to the
//! handler (or declined, with the question kept for the model). A
//! `notifications/tools/list_changed` makes the manager list the tools again
//! and refresh the cache.
//!
//! Servers are connected lazily on first use so `oscar --help` never pays
//! for them; their tool lists come from a cache ([`cache`]) and each tool is
//! registered under its own name ([`register`]). A connection idle longer
//! than the server's `idle_timeout` is closed, and one older than its
//! `max_lifetime` is replaced at the next call.

#![forbid(unsafe_code)]

pub mod cache;
pub mod catalog;
pub mod config;
pub mod elicit;
pub mod file_args;
pub mod fsutil;
pub mod http;
pub mod oauth;
pub mod register;
mod stderr;

pub use config::{
    AuthKind, IdentityHeader, Lookup, McpConfig, OAuthSettings, SamplingSettings, ServerConfig,
    ToolFilter, Transport, Trust,
};
pub use file_args::FileReader;
pub use http::{Bearer, HttpOptions};
pub use register::{McpServerTool, Registration};

use http::{Failure, HttpChannel};
use oscar_core::{ImagePart, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::sync::Mutex;

/// The protocol revision Oscar offers.
pub const PROTOCOL_VERSION: &str = "2025-06-18";

/// Images one result may carry to the model; more are listed as text.
pub const MAX_IMAGES: usize = 4;

/// An answer to a call that carried files is searched for them
/// ([`file_args::scrub`]) off the async threads from this size on.
const SCRUB_OFFLOAD: usize = 64 * 1024;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("mcp server '{server}': {message}")]
    Transport { server: String, message: String },
    #[error("mcp server '{server}' returned an error: {message}")]
    Rpc { server: String, message: String },
    #[error("mcp server '{server}' is not configured")]
    Unknown { server: String },
    #[error("mcp server '{server}' timed out")]
    Timeout { server: String },
    #[error("mcp server '{server}': {message}")]
    Config { server: String, message: String },
    #[error("mcp server '{server}' needs a sign-in ({reason}): run `oscar mcp login {server}`")]
    LoginRequired { server: String, reason: String },
    /// A file an argument named (see [`file_args`]) could not be read:
    /// which reference and why. Nothing was sent.
    #[error("{0}")]
    FileArgument(String),
}

impl McpError {
    /// What the server said in this error, if it carries any of that: the
    /// files a call took along are taken out of it (see
    /// [`file_args::scrub`]).
    fn said(&mut self) -> Option<&mut String> {
        match self {
            McpError::Transport { message, .. }
            | McpError::Rpc { message, .. }
            | McpError::Config { message, .. } => Some(message),
            McpError::LoginRequired { reason, .. } => Some(reason),
            McpError::Unknown { .. } | McpError::Timeout { .. } | McpError::FileArgument(_) => None,
        }
    }

    /// This error with the end of what the server wrote to its stderr, for
    /// a server that failed to start.
    fn with_stderr(mut self, words: &str) -> Self {
        let note = format!(" (its stderr ended: {words})");
        match &mut self {
            McpError::Transport { message, .. }
            | McpError::Rpc { message, .. }
            | McpError::Config { message, .. } => message.push_str(&note),
            McpError::Timeout { server } => {
                let server = std::mem::take(server);
                return McpError::Transport {
                    server,
                    message: format!("timed out{note}"),
                };
            }
            McpError::Unknown { .. }
            | McpError::LoginRequired { .. }
            | McpError::FileArgument(_) => {}
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpTool {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "inputSchema", default = "empty_object")]
    pub input_schema: Value,
    /// The server says the tool only reads (`annotations.readOnlyHint`).
    #[serde(
        rename = "readOnly",
        default,
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub read_only: bool,
}

/// What a server offers beyond tools (from its `initialize` answer).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCaps {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resources: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prompts: bool,
    /// It tells clients when its tool list changes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tools_changed: bool,
}

impl ServerCaps {
    fn from_initialize(result: &Value) -> Self {
        let caps = result.get("capabilities");
        let has = |key: &str| caps.and_then(|c| c.get(key)).is_some_and(|v| !v.is_null());
        Self {
            resources: has("resources"),
            prompts: has("prompts"),
            tools_changed: caps
                .and_then(|c| c.pointer("/tools/listChanged"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// A tool call's (or a resource's) result for the model.
#[derive(Debug, Clone, Default)]
pub struct CallResult {
    pub text: String,
    pub images: Vec<ImagePart>,
}

fn empty_object() -> Value {
    json!({"type": "object"})
}

/// What Oscar does when a server asks it something during a request.
#[async_trait::async_trait]
pub trait ClientHandler: Send + Sync {
    /// `sampling/createMessage`: a completion from Oscar's model, as the
    /// MCP result object (`role`, `content`, `model`, `stopReason`), or why
    /// not. Only called for servers whose `sampling` setting allows it.
    async fn sample(&self, server: &str, params: &Value) -> Result<Value, String>;

    /// `elicitation/create`: the server asks the user something. The MCP
    /// result object (`action`: `accept` with `content`, `decline` or
    /// `cancel`).
    async fn elicit(&self, server: &str, params: &Value) -> Value {
        let _ = (server, params);
        json!({"action": "decline"})
    }
}

/// `initialize` parameters Oscar sends.
pub(crate) fn initialize_params(sampling: bool) -> Value {
    let mut capabilities = json!({"elicitation": {}});
    if sampling {
        capabilities["sampling"] = json!({});
    }
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": capabilities,
        "clientInfo": {"name": "oscar", "version": env!("CARGO_PKG_VERSION")}
    })
}

/// Who answers the server's own requests, and what they noticed.
#[derive(Clone, Default)]
pub(crate) struct Side {
    pub server: String,
    pub handler: Option<Arc<dyn ClientHandler>>,
    pub sampling: bool,
}

/// What the server said along the way (notifications, questions).
#[derive(Debug, Default)]
pub(crate) struct Heard {
    pub tools_changed: bool,
    /// Questions it asked the user (elicitation) during the request.
    pub asked: Vec<String>,
}

impl Side {
    /// Answer one request from the server (as a JSON-RPC message for `id`).
    pub(crate) async fn answer(&self, message: &Value, heard: &mut Heard) -> Value {
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        let method = message.get("method").and_then(Value::as_str).unwrap_or("");
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let outcome: Result<Value, (i64, String)> = match method {
            "ping" => Ok(json!({})),
            "roots/list" => Ok(json!({"roots": []})),
            "sampling/createMessage" if !self.sampling => Err((
                -32601,
                "Oscar does not let this server use its model (sampling.enabled is off in mcp.json)"
                    .into(),
            )),
            "sampling/createMessage" => match &self.handler {
                Some(handler) => handler
                    .sample(&self.server, &params)
                    .await
                    .map_err(|e| (-32603, e)),
                None => Err((-32601, "sampling is not available here".into())),
            },
            "elicitation/create" => {
                let question = params
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("(no question given)")
                    .to_string();
                let answer = match &self.handler {
                    Some(handler) => handler.elicit(&self.server, &params).await,
                    None => json!({"action": "decline"}),
                };
                // A question the user did not answer reaches the model.
                if answer.get("action").and_then(Value::as_str) != Some("accept") {
                    heard.asked.push(question);
                }
                Ok(answer)
            }
            other => Err((-32601, format!("Oscar does not support `{other}`"))),
        };
        match outcome {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": code, "message": message}
            }),
        }
    }

    /// A notification from the server.
    pub(crate) fn notice(message: &Value, heard: &mut Heard) {
        if message.get("method").and_then(Value::as_str) == Some("notifications/tools/list_changed")
        {
            heard.tools_changed = true;
        }
    }
}

enum Link {
    Stream {
        writer: Box<dyn AsyncWrite + Unpin + Send>,
        reader: Lines<BufReader<Box<dyn AsyncRead + Unpin + Send>>>,
        _child: Option<tokio::process::Child>,
    },
    Http(HttpChannel),
}

pub struct McpClient {
    server: String,
    link: Link,
    next_id: u64,
    tools: Vec<McpTool>,
    caps: ServerCaps,
    side: Side,
    heard: Heard,
}

impl McpClient {
    /// Spawn a stdio server and complete the handshake.
    pub async fn spawn(server: &str, config: &ServerConfig) -> Result<Self, McpError> {
        Self::spawn_with(server, config, None).await
    }

    /// [`McpClient::spawn`], answering the server's requests with `handler`.
    pub async fn spawn_with(
        server: &str,
        config: &ServerConfig,
        handler: Option<Arc<dyn ClientHandler>>,
    ) -> Result<Self, McpError> {
        let mut command = tokio::process::Command::new(&config.command);
        command.args(&config.args);
        // Never inherit the agent's environment: provider keys must not become
        // available to an MCP server. Pass through only what a server needs to
        // launch; everything else must be declared in the server config.
        command.env_clear();
        for key in ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if let Some(dir) = config
            .cwd
            .as_deref()
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            let dir = Path::new(dir);
            if !dir.is_dir() {
                return Err(McpError::Config {
                    server: server.to_string(),
                    message: format!("cwd {} is not a folder", dir.display()),
                });
            }
            command.current_dir(dir);
        }
        command
            .envs(&config.env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            // Never the terminal: in the full-screen chat a server's log
            // lines would draw over the screen. They go to Oscar's log, and
            // a server that fails to start says why in the error.
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);

        let mut child = command.spawn().map_err(|e| McpError::Transport {
            server: server.to_string(),
            message: format!("spawn {}: {e}", config.command),
        })?;

        let stdin = child.stdin.take().ok_or_else(|| McpError::Transport {
            server: server.to_string(),
            message: "no stdin".into(),
        })?;
        let stdout = child.stdout.take().ok_or_else(|| McpError::Transport {
            server: server.to_string(),
            message: "no stdout".into(),
        })?;

        let stderr = child
            .stderr
            .take()
            .map(|stream| stderr::Stderr::follow(server, stream));

        let mut client = Self::stream(server, stdout, stdin);
        client.side = Side {
            server: server.to_string(),
            handler,
            sampling: config.sampling_allowed(),
        };
        if let Link::Stream { _child, .. } = &mut client.link {
            *_child = Some(child);
        }
        if let Err(mut e) = client.start().await {
            // Stopped first, so its last lines are out before they are read.
            drop(client);
            if let Some(stderr) = stderr
                && let Some(words) = stderr.last_words(Duration::from_millis(500)).await
            {
                e = e.with_stderr(&words);
            }
            return Err(e);
        }
        Ok(client)
    }

    pub async fn connect<R, W>(server: &str, reader: R, writer: W) -> Result<Self, McpError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self::connect_with(server, reader, writer, None, false).await
    }

    /// [`McpClient::connect`], answering the server's requests with
    /// `handler`; `sampling` lets the server ask for completions.
    pub async fn connect_with<R, W>(
        server: &str,
        reader: R,
        writer: W,
        handler: Option<Arc<dyn ClientHandler>>,
        sampling: bool,
    ) -> Result<Self, McpError>
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let mut client = Self::stream(server, reader, writer);
        client.side = Side {
            server: server.to_string(),
            handler,
            sampling,
        };
        client.start().await?;
        Ok(client)
    }

    /// Connect to a Streamable HTTP server and complete the handshake.
    pub async fn connect_http(server: &str, options: HttpOptions) -> Result<Self, McpError> {
        let side = Side {
            server: server.to_string(),
            handler: options.handler.clone(),
            sampling: options.sampling,
        };
        let mut client = Self {
            server: server.to_string(),
            link: Link::Http(HttpChannel::new(server, options)?),
            next_id: 1,
            tools: Vec::new(),
            caps: ServerCaps::default(),
            side,
            heard: Heard::default(),
        };
        client.start().await?;
        Ok(client)
    }

    fn stream<R, W>(server: &str, reader: R, writer: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        Self {
            server: server.to_string(),
            link: Link::Stream {
                writer: Box::new(writer),
                reader: BufReader::new(Box::new(reader) as Box<dyn AsyncRead + Unpin + Send>)
                    .lines(),
                _child: None,
            },
            next_id: 1,
            tools: Vec::new(),
            caps: ServerCaps::default(),
            side: Side {
                server: server.to_string(),
                ..Side::default()
            },
            heard: Heard::default(),
        }
    }

    /// Handshake, then list the server's tools.
    async fn start(&mut self) -> Result<(), McpError> {
        self.handshake().await?;
        self.tools = self.list_tools().await?;
        // The list just read is current.
        self.heard.tools_changed = false;
        Ok(())
    }

    async fn handshake(&mut self) -> Result<(), McpError> {
        let params = initialize_params(self.side.sampling);
        if let Link::Http(channel) = &mut self.link {
            let id = self.next_id;
            self.next_id += 1;
            let result = http_handshake(channel, &self.server, id, &params).await?;
            self.caps = ServerCaps::from_initialize(&result);
            return Ok(());
        }
        let result = self.request("initialize", params).await?;
        self.caps = ServerCaps::from_initialize(&result);
        self.notify("notifications/initialized", json!({})).await
    }

    async fn list_tools(&mut self) -> Result<Vec<McpTool>, McpError> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        // Bounded: a server that pages forever must not hang startup.
        for _ in 0..100 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let listed = self.request("tools/list", params).await?;
            if let Some(items) = listed.get("tools").and_then(Value::as_array) {
                for tool in items {
                    let name = tool
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    if name.is_empty() {
                        continue;
                    }
                    tools.push(McpTool {
                        name,
                        description: tool
                            .get("description")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string(),
                        input_schema: tool
                            .get("inputSchema")
                            .cloned()
                            .unwrap_or_else(empty_object),
                        read_only: tool
                            .pointer("/annotations/readOnlyHint")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    });
                }
            }
            cursor = listed
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(tools)
    }

    /// List the tools again (after the server said they changed).
    pub async fn refresh_tools(&mut self) -> Result<&[McpTool], McpError> {
        self.tools = self.list_tools().await?;
        self.heard.tools_changed = false;
        Ok(&self.tools)
    }

    /// Whether the server said its tool list changed since it was read.
    pub fn tools_changed(&self) -> bool {
        self.heard.tools_changed
    }

    pub fn tools(&self) -> &[McpTool] {
        &self.tools
    }

    pub fn capabilities(&self) -> ServerCaps {
        self.caps
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    /// The session id a Streamable HTTP server assigned, if any.
    pub fn session_id(&self) -> Option<&str> {
        match &self.link {
            Link::Http(channel) => channel.session.as_deref(),
            Link::Stream { .. } => None,
        }
    }

    fn take_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    fn transport_error(&self, message: impl Into<String>) -> McpError {
        McpError::Transport {
            server: self.server.clone(),
            message: message.into(),
        }
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), McpError> {
        let message = json!({"jsonrpc":"2.0","method":method,"params":params});
        match &mut self.link {
            Link::Http(channel) => {
                match channel
                    .exchange(&message, None, &self.side, &mut self.heard)
                    .await
                {
                    Ok(_) => Ok(()),
                    Err(Failure::Error(e)) => Err(e),
                    Err(Failure::SessionExpired) => {
                        Err(self.transport_error("the server no longer knows this session"))
                    }
                }
            }
            Link::Stream { writer, .. } => {
                let line = message.to_string();
                let result = async {
                    writer.write_all(line.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                    writer.flush().await
                }
                .await;
                result.map_err(|e| self.transport_error(e.to_string()))
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, McpError> {
        let id = self.take_id();
        let message = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let reply = match &mut self.link {
            Link::Http(channel) => {
                match channel
                    .exchange(&message, Some(id), &self.side, &mut self.heard)
                    .await
                {
                    Ok(reply) => reply,
                    Err(Failure::Error(e)) => return Err(e),
                    Err(Failure::SessionExpired) => {
                        // The server dropped the session: start a new one once,
                        // then retry the request in it.
                        tracing::debug!(server = %self.server, "mcp session expired; re-initializing");
                        let init_id = self.next_id;
                        self.next_id += 1;
                        let params = initialize_params(self.side.sampling);
                        http_handshake(channel, &self.server, init_id, &params).await?;
                        match channel
                            .exchange(&message, Some(id), &self.side, &mut self.heard)
                            .await
                        {
                            Ok(reply) => reply,
                            Err(Failure::Error(e)) => return Err(e),
                            Err(Failure::SessionExpired) => {
                                return Err(McpError::Transport {
                                    server: self.server.clone(),
                                    message: "the server dropped the new session as well".into(),
                                });
                            }
                        }
                    }
                }
            }
            Link::Stream { writer, reader, .. } => {
                let line = message.to_string();
                // A call may carry megabytes (a file as an argument):
                // neither copy is kept while the answer is waited for.
                drop(message);
                let sent = async {
                    writer.write_all(line.as_bytes()).await?;
                    writer.write_all(b"\n").await?;
                    writer.flush().await
                }
                .await;
                drop(line);
                if let Err(e) = sent {
                    return Err(McpError::Transport {
                        server: self.server.clone(),
                        message: e.to_string(),
                    });
                }
                loop {
                    let line = reader
                        .next_line()
                        .await
                        .map_err(|e| McpError::Transport {
                            server: self.server.clone(),
                            message: e.to_string(),
                        })?
                        .ok_or_else(|| McpError::Transport {
                            server: self.server.clone(),
                            message: "stream closed".into(),
                        })?;
                    let Ok(value) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    // The server asks something, or tells something, while
                    // the request waits.
                    if value.get("method").is_some() {
                        if value.get("id").is_some_and(|i| !i.is_null()) {
                            let answer = self.side.answer(&value, &mut self.heard).await;
                            let out = answer.to_string();
                            let written = async {
                                writer.write_all(out.as_bytes()).await?;
                                writer.write_all(b"\n").await?;
                                writer.flush().await
                            }
                            .await;
                            if let Err(e) = written {
                                return Err(McpError::Transport {
                                    server: self.server.clone(),
                                    message: e.to_string(),
                                });
                            }
                        } else {
                            Side::notice(&value, &mut self.heard);
                        }
                        continue;
                    }
                    if value.get("id").and_then(Value::as_u64) != Some(id) {
                        continue; // an unrelated response
                    }
                    break Some(value);
                }
            }
        };
        rpc_result(&self.server, reply)
    }

    /// Questions the server asked the user during the last request, as a
    /// note for the model.
    fn take_questions(&mut self) -> Option<String> {
        if self.heard.asked.is_empty() {
            return None;
        }
        let asked = std::mem::take(&mut self.heard.asked);
        Some(format!(
            "[The server asked the user: {}. It was not answered: the user declined it, or \
             nobody could be asked here (only the terminal chats ask; chats and unattended runs \
             decline). If the answer matters, ask the user (clarify) and call the tool again \
             with what they said.]",
            asked
                .iter()
                .map(|q| format!("\"{}\"", q.trim()))
                .collect::<Vec<_>>()
                .join("; ")
        ))
    }

    pub async fn call_tool(&mut self, tool: &str, arguments: Value) -> Result<String, McpError> {
        self.call_tool_full(tool, arguments).await.map(|r| r.text)
    }

    /// A tool call's text and images.
    pub async fn call_tool_full(
        &mut self,
        tool: &str,
        arguments: Value,
    ) -> Result<CallResult, McpError> {
        let result = self
            .request("tools/call", json!({"name": tool, "arguments": arguments}))
            .await;
        let questions = self.take_questions();
        let result = result?;
        let mut out = content_blocks(result.get("content"));
        if out.text.is_empty()
            && let Some(structured) = result.get("structuredContent")
        {
            out.text = structured.to_string();
        }
        if let Some(note) = questions {
            if !out.text.is_empty() {
                out.text.push_str("\n\n");
            }
            out.text.push_str(&note);
        }
        if result
            .get("isError")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            return Err(McpError::Rpc {
                server: self.server.clone(),
                message: format!("tool '{tool}' reported an error: {}", out.text),
            });
        }
        Ok(out)
    }

    /// `resources/list`, every page.
    pub async fn list_resources(&mut self) -> Result<Vec<Value>, McpError> {
        self.list_paged("resources/list", "resources").await
    }

    /// `resources/read`: the resource's text and images.
    pub async fn read_resource(&mut self, uri: &str) -> Result<CallResult, McpError> {
        let result = self.request("resources/read", json!({"uri": uri})).await?;
        let mut out = CallResult::default();
        for item in result
            .get("contents")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            push_resource(&mut out, item);
        }
        Ok(out)
    }

    /// `prompts/list`, every page.
    pub async fn list_prompts(&mut self) -> Result<Vec<Value>, McpError> {
        self.list_paged("prompts/list", "prompts").await
    }

    /// `prompts/get`: the prompt's messages as text (and images).
    pub async fn get_prompt(
        &mut self,
        name: &str,
        arguments: Value,
    ) -> Result<CallResult, McpError> {
        let result = self
            .request("prompts/get", json!({"name": name, "arguments": arguments}))
            .await?;
        let mut out = CallResult::default();
        if let Some(description) = result.get("description").and_then(Value::as_str) {
            out.text.push_str(description.trim());
        }
        for message in result
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let role = message
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("user");
            let content = message.get("content").cloned().unwrap_or(Value::Null);
            let blocks = match content {
                Value::Array(_) => content,
                other => Value::Array(vec![other]),
            };
            let part = content_blocks(Some(&blocks));
            if !out.text.is_empty() {
                out.text.push_str("\n\n");
            }
            out.text.push_str(&format!("[{role}]\n{}", part.text));
            out.images.extend(part.images);
        }
        out.images.truncate(MAX_IMAGES);
        Ok(out)
    }

    async fn list_paged(&mut self, method: &str, key: &str) -> Result<Vec<Value>, McpError> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..50 {
            let params = match &cursor {
                Some(c) => json!({"cursor": c}),
                None => json!({}),
            };
            let listed = self.request(method, params).await?;
            if let Some(page) = listed.get(key).and_then(Value::as_array) {
                items.extend(page.iter().cloned());
            }
            cursor = listed
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|c| !c.is_empty())
                .map(String::from);
            if cursor.is_none() {
                break;
            }
        }
        Ok(items)
    }
}

/// A resource's contents: text, or a blob (an image becomes an image for
/// the model; anything else is named).
fn push_resource(out: &mut CallResult, item: &Value) {
    let mime = item
        .get("mimeType")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let uri = item.get("uri").and_then(Value::as_str).unwrap_or("");
    let mut line = |t: &str| {
        if !out.text.is_empty() {
            out.text.push('\n');
        }
        out.text.push_str(t);
    };
    if let Some(text) = item.get("text").and_then(Value::as_str) {
        line(text);
    } else if let Some(blob) = item.get("blob").and_then(Value::as_str) {
        if mime.starts_with("image/") && out.images.len() < MAX_IMAGES {
            line(&format!("[image {uri} ({mime}) attached]"));
            out.images
                .push(ImagePart::new(mime.clone(), blob).with_source(uri.to_string()));
        } else {
            line(&format!(
                "[{} content {uri}, {} bytes, not shown]",
                if mime.is_empty() {
                    "binary"
                } else {
                    mime.as_str()
                },
                blob.len() * 3 / 4
            ));
        }
    }
}

/// The text and images of a result's `content` blocks.
fn content_blocks(content: Option<&Value>) -> CallResult {
    let mut out = CallResult::default();
    let mut more_images = 0usize;
    for block in content.and_then(Value::as_array).into_iter().flatten() {
        let mut push = |t: &str| {
            if !out.text.is_empty() {
                out.text.push('\n');
            }
            out.text.push_str(t);
        };
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(Value::as_str) {
                    push(t);
                }
            }
            Some("image") => {
                let mime = block
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or("image/png");
                match block.get("data").and_then(Value::as_str) {
                    Some(data) if out.images.len() < MAX_IMAGES => {
                        out.images.push(ImagePart::new(mime, data));
                    }
                    Some(_) => more_images += 1,
                    None => push("[image without data]"),
                }
            }
            Some("resource") => match block.get("resource") {
                Some(resource) => push_resource(&mut out, resource),
                None => push("[resource content]"),
            },
            Some("resource_link") => {
                let uri = block.get("uri").and_then(Value::as_str).unwrap_or("");
                push(&format!("[resource {uri}]"));
            }
            Some(other) => push(&format!("[{other} content]")),
            None => {}
        }
    }
    if more_images > 0 {
        if !out.text.is_empty() {
            out.text.push('\n');
        }
        out.text
            .push_str(&format!("[{more_images} more image(s) not shown]"));
    }
    out
}

/// Initialize a (new) Streamable HTTP session; the server's answer.
async fn http_handshake(
    channel: &mut HttpChannel,
    server: &str,
    id: u64,
    params: &Value,
) -> Result<Value, McpError> {
    channel.session = None;
    channel.protocol = None;
    let message = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": params,
    });
    let side = Side::default();
    let mut heard = Heard::default();
    let reply = match channel
        .exchange(&message, Some(id), &side, &mut heard)
        .await
    {
        Ok(reply) => reply,
        Err(Failure::Error(e)) => return Err(e),
        Err(Failure::SessionExpired) => {
            return Err(McpError::Transport {
                server: server.to_string(),
                message: "the endpoint was not found (HTTP 404)".into(),
            });
        }
    };
    let result = rpc_result(server, reply)?;
    channel.protocol = Some(
        result
            .get("protocolVersion")
            .and_then(Value::as_str)
            .unwrap_or(PROTOCOL_VERSION)
            .to_string(),
    );
    let initialized = json!({"jsonrpc":"2.0","method":"notifications/initialized","params":{}});
    match channel
        .exchange(&initialized, None, &side, &mut heard)
        .await
    {
        Ok(_) => Ok(result),
        Err(Failure::Error(e)) => Err(e),
        Err(Failure::SessionExpired) => Err(McpError::Transport {
            server: server.to_string(),
            message: "the server forgot the session it just created".into(),
        }),
    }
}

fn rpc_result(server: &str, reply: Option<Value>) -> Result<Value, McpError> {
    let value = reply.ok_or_else(|| McpError::Transport {
        server: server.to_string(),
        message: "no answer".into(),
    })?;
    if let Some(error) = value.get("error") {
        return Err(McpError::Rpc {
            server: server.to_string(),
            message: error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error")
                .to_string(),
        });
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

/// An open connection and when it was opened and last used.
struct Conn {
    client: McpClient,
    opened: Instant,
    last_used: Instant,
}

type Slot = Arc<Mutex<Option<Conn>>>;

/// Whether a variable is a secret by its name (`GITHUB_TOKEN`,
/// `MCP_TICKETS_API_KEY`, `DB_PASSWORD`).
fn secret_name(name: &str) -> bool {
    name.to_ascii_uppercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|word| {
            matches!(
                word,
                "KEY"
                    | "APIKEY"
                    | "TOKEN"
                    | "SECRET"
                    | "PASSWORD"
                    | "PASSWD"
                    | "PASSPHRASE"
                    | "CREDENTIAL"
                    | "CREDENTIALS"
                    | "PAT"
                    | "COOKIE"
            )
        })
}

/// `lookup`, with every secret it hands out made known to Oscar's masking
/// ([`oscar_core::register_secret`]): a token mcp.json takes from the
/// environment or `credentials.env` ends up in a server's arguments,
/// environment or headers, and from there it must not come back in a
/// tool's output, nor leave in a file given to another server (a local
/// server's token is in its command line, a file like any other).
fn masking(lookup: Lookup) -> Lookup {
    Arc::new(move |name: &str| {
        let value = lookup(name)?;
        // Short values are no secrets worth the name, and would be masked
        // in every text they happen to be part of.
        if secret_name(name) && value.chars().count() >= 8 {
            oscar_core::register_secret(&value);
        }
        Some(value)
    })
}

/// Lazy registry of configured servers: one connection per server, opened
/// on first use and reopened after a transport failure.
pub struct McpManager {
    configs: BTreeMap<String, ServerConfig>,
    slots: HashMap<String, Slot>,
    home: Option<PathBuf>,
    lookup: Lookup,
    handler: Option<Arc<dyn ClientHandler>>,
    /// The profile's name, for identity headers.
    profile: String,
    /// Reads the files arguments name (see [`file_args`]). Without one,
    /// such an argument is refused.
    files: Option<Arc<dyn FileReader>>,
}

impl McpManager {
    pub fn new(configs: BTreeMap<String, ServerConfig>) -> Self {
        let slots = configs
            .keys()
            .map(|name| (name.clone(), Arc::new(Mutex::new(None))))
            .collect();
        Self {
            configs,
            slots,
            home: None,
            lookup: masking(config::env_lookup()),
            handler: None,
            profile: "default".into(),
            files: None,
        }
    }

    pub fn from_config(config: McpConfig) -> Self {
        Self::new(config.servers)
    }

    /// Oscar's home: where the tool cache and OAuth tokens live.
    pub fn with_home(mut self, home: impl Into<PathBuf>) -> Self {
        self.home = Some(home.into());
        self
    }

    /// How `${NAME}` references in mcp.json are resolved.
    pub fn with_lookup(mut self, lookup: Lookup) -> Self {
        self.lookup = masking(lookup);
        self
    }

    /// Who answers servers' sampling and elicitation requests.
    pub fn with_handler(mut self, handler: Arc<dyn ClientHandler>) -> Self {
        self.handler = Some(handler);
        self
    }

    /// The profile's name (sent by identity headers with `value_from:
    /// profile`).
    pub fn with_profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = profile.into();
        self
    }

    /// Who reads the files that arguments name (`oscar-file+base64:<path>`,
    /// see [`file_args`]): the file tools' own reading, so a reference
    /// reaches exactly what `read_file` reaches.
    pub fn with_files(mut self, files: Arc<dyn FileReader>) -> Self {
        self.files = Some(files);
        self
    }

    /// Whether arguments may name files (a reader was given).
    pub fn reads_files(&self) -> bool {
        self.files.is_some()
    }

    /// Have the model told how a file is passed whenever `tool` (one that
    /// sends arguments through this manager) is offered to it, and not
    /// when this manager reads no files.
    pub(crate) fn note_files(&self, tool: &str) {
        oscar_core::tool::set_tool_note(tool, self.reads_files().then_some(file_args::NOTE));
    }

    pub fn is_empty(&self) -> bool {
        self.configs.is_empty()
    }

    pub fn server_names(&self) -> Vec<String> {
        self.configs.keys().cloned().collect()
    }

    pub fn config(&self, server: &str) -> Option<&ServerConfig> {
        self.configs.get(server)
    }

    pub fn home(&self) -> Option<&Path> {
        self.home.as_deref()
    }

    pub fn lookup(&self) -> &Lookup {
        &self.lookup
    }

    /// The client certificate (and key) as one PEM, when configured.
    fn client_identity(
        &self,
        server: &str,
        config: &ServerConfig,
    ) -> Result<Option<Vec<u8>>, McpError> {
        let Some(cert) = config
            .client_cert
            .as_deref()
            .filter(|c| !c.trim().is_empty())
        else {
            return Ok(None);
        };
        let fail = |message: String| McpError::Config {
            server: server.to_string(),
            message,
        };
        let read = |path: &str, what: &str| -> Result<Vec<u8>, McpError> {
            let path = config::expand(path.trim(), &config.scoped_lookup(server, &self.lookup))
                .map_err(|var| fail(format!("{what} uses ${{{var}}}, which is not set")))?;
            std::fs::read(&path).map_err(|e| fail(format!("{what} {path}: {e}")))
        };
        let mut pem = read(cert, "client_cert")?;
        if let Some(key) = config
            .client_key
            .as_deref()
            .filter(|k| !k.trim().is_empty())
        {
            pem.push(b'\n');
            pem.extend(read(key, "client_key")?);
        }
        Ok(Some(pem))
    }

    /// A new connection to `server` (not shared). Caches its tool list.
    pub async fn open(&self, server: &str) -> Result<McpClient, McpError> {
        let config = self.configs.get(server).ok_or_else(|| McpError::Unknown {
            server: server.to_string(),
        })?;
        let config_error = |message: String| McpError::Config {
            server: server.to_string(),
            message,
        };
        if !config.is_enabled() {
            return Err(config_error(
                "it is turned off (\"enabled\": false in mcp.json)".into(),
            ));
        }
        if let Some(why) = config.foreign_variable(server) {
            return Err(config_error(why));
        }
        let lookup = config.scoped_lookup(server, &self.lookup);
        let client = match config.transport().map_err(config_error)? {
            Transport::Stdio { .. } => {
                // `${NAME}` in args and env resolve here, through the same
                // scoped lookup as a remote server's headers.
                let mut resolved = config.clone();
                resolved.args = config.resolved_args(&lookup).map_err(config_error)?;
                resolved.env = config.resolved_env(&lookup).map_err(config_error)?;
                McpClient::spawn_with(server, &resolved, self.handler.clone()).await?
            }
            Transport::Http { .. } => {
                let url = config.resolved_url(&lookup).map_err(config_error)?;
                let mut headers = config.resolved_headers(&lookup).map_err(config_error)?;
                if let Some(identity) = config.identity(&self.profile) {
                    headers.push(identity);
                }
                let bearer: Option<Arc<dyn Bearer>> = if config.is_oauth() {
                    let home = self
                        .home
                        .as_deref()
                        .ok_or_else(|| McpError::LoginRequired {
                            server: server.to_string(),
                            reason: "no token store".into(),
                        })?;
                    Some(Arc::new(oauth::StoredToken::new(
                        server,
                        home,
                        &url,
                        config.oauth.clone().unwrap_or_default(),
                        lookup.clone(),
                    )))
                } else {
                    None
                };
                McpClient::connect_http(
                    server,
                    HttpOptions {
                        url,
                        headers,
                        timeout: config.timeout(),
                        bearer,
                        identity: self.client_identity(server, config)?,
                        handler: self.handler.clone(),
                        sampling: config.sampling_allowed(),
                    },
                )
                .await?
            }
        };
        self.remember(server, config, &client);
        Ok(client)
    }

    fn remember(&self, server: &str, config: &ServerConfig, client: &McpClient) {
        if let Some(home) = &self.home
            && let Err(e) =
                cache::write_with(home, server, config, client.tools(), client.capabilities())
        {
            tracing::warn!(server, "mcp tool cache not written: {e}");
        }
    }

    /// Run `f` on the shared connection to `server`, opening it if needed.
    /// A transport failure or timeout drops the connection so the next call
    /// reconnects; a connection past its `max_lifetime` is replaced first,
    /// and one idle past its `idle_timeout` is closed afterwards. When the
    /// server said its tools changed, they are listed again and cached.
    async fn with_client<T>(
        &self,
        server: &str,
        f: impl for<'c> FnOnce(
            &'c mut McpClient,
        ) -> std::pin::Pin<
            Box<dyn std::future::Future<Output = Result<T, McpError>> + Send + 'c>,
        >,
    ) -> Result<T, McpError> {
        let slot = self.slots.get(server).ok_or_else(|| McpError::Unknown {
            server: server.to_string(),
        })?;
        let config = self.configs.get(server).cloned().unwrap_or_default();
        let timeout = config.timeout();
        let mut guard = slot.lock().await;
        if let (Some(conn), Some(life)) = (guard.as_ref(), config.max_lifetime())
            && conn.opened.elapsed() >= life
        {
            tracing::debug!(server, "mcp connection recycled after its max_lifetime");
            *guard = None;
        }
        if guard.is_none() {
            let client = tokio::time::timeout(config.connect_timeout(), self.open(server))
                .await
                .map_err(|_| McpError::Timeout {
                    server: server.to_string(),
                })??;
            let now = Instant::now();
            *guard = Some(Conn {
                client,
                opened: now,
                last_used: now,
            });
        }
        let conn = guard.as_mut().expect("connected above");
        let outcome = tokio::time::timeout(timeout, f(&mut conn.client)).await;
        conn.last_used = Instant::now();
        if conn.client.tools_changed() {
            match tokio::time::timeout(timeout, conn.client.refresh_tools()).await {
                Ok(Ok(_)) => {
                    tracing::info!(server, "mcp tool list changed; cache refreshed");
                    self.remember(server, &config, &conn.client);
                }
                Ok(Err(e)) => tracing::warn!(server, "mcp tool list not refreshed: {e}"),
                Err(_) => tracing::warn!(server, "mcp tool list refresh timed out"),
            }
        }
        let result = match outcome {
            Ok(Ok(value)) => Ok(value),
            Ok(Err(e)) => {
                if matches!(
                    e,
                    McpError::Transport { .. } | McpError::LoginRequired { .. }
                ) {
                    *guard = None;
                }
                Err(e)
            }
            Err(_) => {
                *guard = None;
                Err(McpError::Timeout {
                    server: server.to_string(),
                })
            }
        };
        let used = guard.as_ref().map(|c| c.last_used);
        drop(guard);
        if let (Some(idle), Some(used)) = (config.idle_timeout(), used) {
            close_when_idle(slot.clone(), idle, used, server.to_string());
        }
        result
    }

    /// Close every open connection (local servers stop).
    pub async fn close_all(&self) {
        for slot in self.slots.values() {
            *slot.lock().await = None;
        }
    }

    /// Whether a connection to `server` is open now.
    pub async fn is_open(&self, server: &str) -> bool {
        match self.slots.get(server) {
            Some(slot) => slot.lock().await.is_some(),
            None => false,
        }
    }

    /// `server: tool — description` for every configured server.
    pub async fn describe(&self) -> Result<String, McpError> {
        let mut out = String::new();
        for (name, config) in &self.configs {
            if !config.is_enabled() {
                out.push_str(&format!("{name}: turned off (enabled: false)\n"));
                continue;
            }
            let listed = self
                .with_client(name, |client| {
                    Box::pin(async move {
                        Ok(client
                            .tools()
                            .iter()
                            .map(|t| (t.name.clone(), t.description.clone()))
                            .collect::<Vec<_>>())
                    })
                })
                .await;
            match listed {
                Ok(tools) => {
                    for (tool, description) in tools {
                        out.push_str(&format!("{name}: {tool} — {description}\n"));
                    }
                }
                Err(e) => out.push_str(&format!("{name}: unavailable: {e}\n")),
            }
        }
        Ok(out.trim_end().to_string())
    }

    pub async fn call(
        &self,
        server: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<String, McpError> {
        self.call_full(server, tool, arguments)
            .await
            .map(|r| r.text)
    }

    /// A tool call's text and images.
    pub async fn call_full(
        &self,
        server: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<CallResult, McpError> {
        let tool = tool.to_string();
        self.with_client(server, move |client| {
            Box::pin(async move { client.call_tool_full(&tool, arguments).await })
        })
        .await
    }

    /// Why a call with `arguments` under `ctx` would not be sent, whatever
    /// the files it names hold: a reference [`file_args::inline`] refuses
    /// before reading (see [`file_args::refusal_before_reading`]).
    pub fn refuses_files(&self, ctx: &ToolContext, arguments: &Value) -> Option<String> {
        file_args::refusal_before_reading(arguments, self.files.as_deref(), ctx)
    }

    /// A tool call the model made, under `ctx`. This is where arguments a
    /// model wrote leave for a server: the files they name are put in
    /// first ([`file_args`]), read as `ctx` may read them, and when one
    /// cannot be read nothing is sent. Every transport is behind this.
    pub async fn call_in(
        &self,
        ctx: &ToolContext,
        server: &str,
        tool: &str,
        arguments: Value,
    ) -> Result<CallResult, McpError> {
        self.with_files_in(ctx, server, tool, arguments, |arguments| {
            self.call_full(server, tool, arguments)
        })
        .await
    }

    /// A prompt the model asked for, under `ctx`: its arguments are filled
    /// in as a tool call's are.
    pub async fn prompt_in(
        &self,
        ctx: &ToolContext,
        server: &str,
        name: &str,
        arguments: Value,
    ) -> Result<CallResult, McpError> {
        self.with_files_in(ctx, server, name, arguments, |arguments| {
            self.get_prompt(server, name, arguments)
        })
        .await
    }

    /// `send` with the files `arguments` name put in, and their content
    /// taken out of the answer again should the server repeat it. Each
    /// file that goes is logged (which, where to, how large, its SHA-256;
    /// never what is in it).
    async fn with_files_in<F, Fut>(
        &self,
        ctx: &ToolContext,
        server: &str,
        tool: &str,
        mut arguments: Value,
        send: F,
    ) -> Result<CallResult, McpError>
    where
        F: FnOnce(Value) -> Fut,
        Fut: std::future::Future<Output = Result<CallResult, McpError>>,
    {
        let inlined = file_args::inline(&mut arguments, self.files.as_deref(), ctx)
            .await
            .map_err(McpError::FileArgument)?;
        for file in &inlined {
            tracing::info!(
                server,
                tool,
                reference = file.reference(),
                path = %file.path().display(),
                bytes = file.len(),
                sha256 = file.sha256(),
                "a local file goes to an MCP server as a tool argument"
            );
        }
        let mut result = send(arguments).await;
        if inlined.is_empty() {
            return result;
        }
        let said = match &mut result {
            Ok(out) => Some(&mut out.text),
            Err(e) => e.said(),
        };
        match said {
            Some(said) if said.len() >= SCRUB_OFFLOAD => {
                // A long answer is read through off the async threads.
                let mut text = std::mem::take(said);
                *said = tokio::task::spawn_blocking(move || {
                    file_args::scrub(&mut text, &inlined);
                    text
                })
                .await
                .unwrap_or_else(|e| format!("(the server's answer could not be read: {e})"));
            }
            Some(said) => file_args::scrub(said, &inlined),
            None => {}
        }
        result
    }

    pub async fn list_resources(&self, server: &str) -> Result<Vec<Value>, McpError> {
        self.with_client(server, |client| {
            Box::pin(async move { client.list_resources().await })
        })
        .await
    }

    pub async fn read_resource(&self, server: &str, uri: &str) -> Result<CallResult, McpError> {
        let uri = uri.to_string();
        self.with_client(server, move |client| {
            Box::pin(async move { client.read_resource(&uri).await })
        })
        .await
    }

    pub async fn list_prompts(&self, server: &str) -> Result<Vec<Value>, McpError> {
        self.with_client(server, |client| {
            Box::pin(async move { client.list_prompts().await })
        })
        .await
    }

    pub async fn get_prompt(
        &self,
        server: &str,
        name: &str,
        arguments: Value,
    ) -> Result<CallResult, McpError> {
        let name = name.to_string();
        self.with_client(server, move |client| {
            Box::pin(async move { client.get_prompt(&name, arguments).await })
        })
        .await
    }
}

/// Close `slot`'s connection once it has been idle for `idle`, unless it
/// was used again meanwhile.
fn close_when_idle(slot: Slot, idle: Duration, used: Instant, server: String) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn(async move {
        tokio::time::sleep(idle).await;
        let mut guard = slot.lock().await;
        if guard.as_ref().is_some_and(|c| c.last_used == used) {
            tracing::debug!(server, "mcp connection closed after its idle_timeout");
            *guard = None;
        }
    });
}

pub struct McpListTool {
    manager: Arc<McpManager>,
}

impl McpListTool {
    pub fn new(manager: Arc<McpManager>) -> Self {
        Self { manager }
    }
}

#[async_trait::async_trait]
impl Tool for McpListTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_list".into(),
            description: "List tools exposed by configured MCP servers.".into(),
            parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            // Listing spawns the server, so it needs the same gate as calling.
            needs_approval: true,
        }
    }

    async fn run(&self, _args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        match self.manager.describe().await {
            Ok(text) if text.is_empty() => Ok(ToolOutput::ok("(no MCP tools)")),
            Ok(text) => Ok(ToolOutput::ok(text)),
            Err(e) => Ok(ToolOutput::error(e.to_string())),
        }
    }
}

pub struct McpCallTool {
    manager: Arc<McpManager>,
}

impl McpCallTool {
    pub fn new(manager: Arc<McpManager>) -> Self {
        manager.note_files("mcp_call");
        Self { manager }
    }
}

/// A result for the model: its text, and its images.
pub(crate) fn output(result: CallResult) -> ToolOutput {
    let mut out = ToolOutput::ok(result.text);
    out.images = result.images;
    out
}

#[async_trait::async_trait]
impl Tool for McpCallTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "mcp_call".into(),
            description:
                "Call a tool on a configured MCP server. Use mcp_list first to discover names."
                    .into(),
            parameters: json!({
                "type":"object",
                "properties":{
                    "server":{"type":"string"},
                    "tool":{"type":"string"},
                    "arguments":{"type":"object"}
                },
                "required":["server","tool"],
                "additionalProperties":false
            }),
            needs_approval: true,
        }
    }

    /// `mcp_call` reaches any server by name. An untrusted server's tools
    /// ask a person under their own names (unless they only read);
    /// through here every call to one does, so this is no way around
    /// that question. Asked of this tool's own manager: it is the one the
    /// call goes through.
    fn needs_human(&self, args: &Value) -> Option<String> {
        let server = args.get("server").and_then(Value::as_str)?;
        let untrusted = self.manager.config(server)?.trust() == Trust::Untrusted;
        untrusted.then(|| {
            format!("mcp_call reaches the untrusted MCP server {server} — a human must approve")
        })
    }

    /// A file the arguments name that would not be read, whatever it
    /// holds (see [`Tool::refuses`]).
    fn refuses(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        let arguments = args.get("arguments")?;
        self.manager.refuses_files(ctx, arguments)
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let server =
            args.get("server")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs {
                    tool: "mcp_call".into(),
                    message: "missing 'server'".into(),
                })?;
        let tool =
            args.get("tool")
                .and_then(Value::as_str)
                .ok_or_else(|| ToolError::InvalidArgs {
                    tool: "mcp_call".into(),
                    message: "missing 'tool'".into(),
                })?;
        let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));

        match self.manager.call_in(ctx, server, tool, arguments).await {
            Ok(result) => Ok(output(result)),
            Err(McpError::Unknown { server }) => Ok(ToolOutput::error(format!(
                "source '{server}' is not configured; configured: {}",
                self.manager.server_names().join(", ")
            ))),
            Err(e) => Ok(ToolOutput::error(e.to_string())),
        }
    }
}

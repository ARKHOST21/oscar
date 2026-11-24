//! `oscar mcp serve`: Oscar's sessions for other MCP clients, over stdio.
//!
//! JSON-RPC 2.0, one message per line on stdin and stdout (logs go to
//! stderr). Tools:
//! - `sessions_list`: recent sessions (id, title, when, model, workspace),
//!   optionally only those whose title, id or messages match;
//! - `sessions_search`: full-text search over messages, best match per
//!   session;
//! - `session_messages`: the latest messages of one session;
//! - `session_send`: one turn on a session (or a new one) and its answer.
//!
//! Everything returned is redacted like every reply. `session_send` runs the
//! turn as Oscar runs any turn nobody watches: through the approval gate
//! with the configured approval mode, never asking anyone (stdin is the
//! protocol); dangerous commands are refused, and with approvals `ask`
//! (which needs a person at a terminal) the prompt is refused before it
//! runs. Tools that need a person (`clarify`) are not offered.

use crate::{ApproveMode, Cfg, Store};
use anyhow::Result;
use oscar_state::{Resolved, SearchScope, SessionQuery};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

/// The protocol revision answered when the client asks for an unknown one.
const PROTOCOL: &str = "2025-06-18";
/// Revisions Oscar speaks.
const KNOWN: [&str; 3] = ["2024-11-05", "2025-03-26", "2025-06-18"];
/// The most characters of one message `session_messages` returns.
const MESSAGE_CHARS: usize = 4_000;

/// The server's state: the configuration and the session store.
pub(crate) struct Server {
    cfg: Cfg,
    store: Arc<Mutex<Store>>,
}

fn tool(name: &str, description: &str, schema: Value) -> Value {
    json!({"name": name, "description": description, "inputSchema": schema})
}

fn tools() -> Value {
    json!([
        tool(
            "sessions_list",
            "List Oscar's recent sessions, newest first: id, title, last activity, model, \
             workspace, number of messages. `query` keeps only sessions whose title, id or \
             messages match.",
            json!({"type": "object", "properties": {
                "query": {"type": "string", "description": "Words to match (optional)."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100, "default": 20}
            }, "additionalProperties": false}),
        ),
        tool(
            "sessions_search",
            "Search the messages of all of Oscar's sessions (full text); the best match per \
             session, with the text around it.",
            json!({"type": "object", "properties": {
                "query": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50, "default": 10}
            }, "required": ["query"], "additionalProperties": false}),
        ),
        tool(
            "session_messages",
            "The latest messages of one session (by id, id prefix or title), oldest first.",
            json!({"type": "object", "properties": {
                "session": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 200, "default": 30}
            }, "required": ["session"], "additionalProperties": false}),
        ),
        tool(
            "session_send",
            "Send a prompt to an Oscar session (by id, id prefix or title; leave it out for a \
             new session) and get the answer. The turn runs with Oscar's tools and approval \
             rules; nobody can be asked, so calls that need a person are refused and listed.",
            json!({"type": "object", "properties": {
                "session": {"type": "string"},
                "prompt": {"type": "string"}
            }, "required": ["prompt"], "additionalProperties": false}),
        ),
    ])
}

fn text_result(text: String, error: bool) -> Value {
    json!({"content": [{"type": "text", "text": oscar_core::redact(&text)}], "isError": error})
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str(" …");
    out
}

fn limit(args: &Value, default: u64, max: u64) -> usize {
    args["limit"].as_u64().unwrap_or(default).clamp(1, max) as usize
}

impl Server {
    pub fn new(cfg: &Cfg) -> Result<Self> {
        Ok(Self {
            cfg: cfg.clone(),
            store: Arc::new(Mutex::new(Store::open(&cfg.db)?)),
        })
    }

    /// One JSON-RPC message; the answer to send, when it is a request.
    pub async fn handle(&self, message: &Value) -> Option<Value> {
        let id = message.get("id").cloned();
        let method = message["method"].as_str().unwrap_or("");
        // A notification (no id) gets no answer.
        let id = id?;
        let result = match method {
            "initialize" => {
                let asked = message["params"]["protocolVersion"].as_str().unwrap_or("");
                let version = if KNOWN.contains(&asked) {
                    asked
                } else {
                    PROTOCOL
                };
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": {"tools": {"listChanged": false}},
                    "serverInfo": {"name": "oscar", "version": env!("CARGO_PKG_VERSION")},
                    "instructions": "Oscar's sessions: list, search and read them, or send a \
                        prompt to one. Prompts run unattended under Oscar's approval rules.",
                }))
            }
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({"tools": tools()})),
            "tools/call" => {
                let name = message["params"]["name"].as_str().unwrap_or("");
                let args = message["params"]["arguments"].clone();
                Ok(self.call(name, &args).await)
            }
            "resources/list" => Ok(json!({"resources": []})),
            "prompts/list" => Ok(json!({"prompts": []})),
            other => Err(json!({"code": -32601, "message": format!("unknown method {other}")})),
        };
        Some(match result {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
        })
    }

    async fn call(&self, name: &str, args: &Value) -> Value {
        let outcome = match name {
            "sessions_list" => self.list(args),
            "sessions_search" => self.search(args),
            "session_messages" => self.messages(args),
            "session_send" => self.send(args).await,
            other => Err(format!("unknown tool {other}")),
        };
        match outcome {
            Ok(text) => text_result(text, false),
            Err(why) => text_result(why, true),
        }
    }

    fn list(&self, args: &Value) -> Result<String, String> {
        let store = self.store.lock().map_err(|_| "session store poisoned")?;
        let query = args["query"]
            .as_str()
            .map(str::trim)
            .filter(|q| !q.is_empty());
        let found = store
            .find_sessions(&SessionQuery {
                archived: Some(false),
                search: query,
                limit: limit(args, 20, 100),
                ..Default::default()
            })
            .map_err(|e| e.to_string())?;
        let rows: Vec<Value> = found
            .iter()
            .map(|s| {
                json!({
                    "id": s.id,
                    "title": s.title,
                    "updated_at": s.updated_at,
                    "model": s.model,
                    "workspace": s.workspace,
                    "messages": s.messages,
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&rows).unwrap_or_default())
    }

    fn search(&self, args: &Value) -> Result<String, String> {
        let query = args["query"]
            .as_str()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or("give a query")?;
        let store = self.store.lock().map_err(|_| "session store poisoned")?;
        let hits = store
            .search(
                query,
                &SearchScope {
                    session: None,
                    roles: Vec::new(),
                    current: None,
                    limit: limit(args, 10, 50),
                },
            )
            .map_err(|e| e.to_string())?;
        let rows: Vec<Value> = hits
            .iter()
            .map(|h| {
                json!({
                    "session": h.session_id,
                    "role": h.role,
                    "at": h.created_at,
                    "snippet": h.snippet,
                })
            })
            .collect();
        Ok(serde_json::to_string_pretty(&rows).unwrap_or_default())
    }

    /// The session `name` names, or why none.
    fn resolve(&self, name: &str) -> Result<String, String> {
        let store = self.store.lock().map_err(|_| "session store poisoned")?;
        match store
            .resolve_session(name, &SessionQuery::default())
            .map_err(|e| e.to_string())?
        {
            Resolved::One(s) => Ok(s.id),
            Resolved::Many(list) => Err(format!(
                "`{name}` matches several sessions: {}",
                list.iter()
                    .take(8)
                    .map(|s| s.id.clone())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            Resolved::None => Err(format!("no session matches `{name}`")),
        }
    }

    fn messages(&self, args: &Value) -> Result<String, String> {
        let name = args["session"].as_str().ok_or("give a session")?;
        let id = self.resolve(name)?;
        let store = self.store.lock().map_err(|_| "session store poisoned")?;
        let messages = store.messages(&id).map_err(|e| e.to_string())?;
        let keep = limit(args, 30, 200);
        let start = messages.len().saturating_sub(keep);
        let rows: Vec<Value> = messages[start..]
            .iter()
            .filter(|m| m.role != oscar_core::Role::System)
            .map(|m| {
                let mut row = json!({"role": m.role, "content": cut(&m.content, MESSAGE_CHARS)});
                if !m.tool_calls.is_empty() {
                    row["tool_calls"] = json!(
                        m.tool_calls
                            .iter()
                            .map(|c| c.name.clone())
                            .collect::<Vec<_>>()
                    );
                }
                row
            })
            .collect();
        Ok(
            serde_json::to_string_pretty(&json!({"session": id, "messages": rows}))
                .unwrap_or_default(),
        )
    }

    async fn send(&self, args: &Value) -> Result<String, String> {
        let prompt = args["prompt"]
            .as_str()
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .ok_or("give a prompt")?;
        // Nobody is there: the unattended policy decides, as for scheduled
        // jobs and batches (`unattended_approve`; unset, `auto` only when
        // `approve = "auto"` was chosen), never the interactive mode.
        let (mode, _) = crate::approvals::unattended_mode(&self.cfg);
        let chose_ask = self.cfg.approve == ApproveMode::Ask
            && !matches!(self.cfg.approve_source, crate::Source::Default);
        let unattended_set = crate::connectors::Lookup::load(&self.cfg.home)
            .get("OSCAR_UNATTENDED_APPROVE")
            .is_some();
        if chose_ask && !unattended_set {
            return Err(
                "approvals are `ask`, which needs a person at a terminal, and nobody can be \
                 asked over MCP: the prompt was not run. Use approve = \"auto\", \"smart\" or \
                 \"never\" for the server (e.g. `oscar --approve never mcp serve`)."
                    .into(),
            );
        }
        let (session, cfg) = match args["session"].as_str().map(str::trim) {
            Some(name) if !name.is_empty() => {
                let id = self.resolve(name)?;
                // The session's own workspace, when it is still there.
                let workspace = self
                    .store
                    .lock()
                    .ok()
                    .and_then(|s| s.session_info(&id).ok().flatten())
                    .map(|s| std::path::PathBuf::from(s.workspace))
                    .filter(|w| w.is_dir());
                let cfg = match workspace {
                    Some(w) if w != self.cfg.workspace => self
                        .cfg
                        .with_workspace(&w)
                        .unwrap_or_else(|_| self.cfg.clone()),
                    _ => self.cfg.clone(),
                };
                (id, cfg)
            }
            _ => (crate::fresh_session(&self.store), self.cfg.clone()),
        };
        let control = oscar_core::TurnControl::new();
        let out = crate::batch_cmd::unattended_turn(
            &cfg,
            mode,
            prompt,
            &session,
            &self.store,
            &control,
            None,
        )
        .await;
        let outcome = out["outcome"].as_str().unwrap_or("error");
        let mut text = match outcome {
            "error" => {
                return Err(format!(
                    "session {session}: {}",
                    out["error"].as_str().unwrap_or("the turn failed")
                ));
            }
            _ => out["text"].as_str().unwrap_or_default().to_string(),
        };
        text.push_str(&format!("\n\n[session {session}; outcome {outcome}"));
        if let Some(refused) = out["refused_calls"].as_array().filter(|r| !r.is_empty()) {
            text.push_str(&format!(
                "; refused without a person: {}",
                refused
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        text.push(']');
        Ok(text)
    }
}

/// `oscar mcp serve`: answer on stdin/stdout until stdin closes.
pub(crate) async fn serve(cfg: &Cfg) -> Result<()> {
    let server = Server::new(cfg)?;
    let (mode, from) = crate::approvals::unattended_mode(cfg);
    eprintln!(
        "[oscar mcp] serving sessions on stdio (approvals: unattended {}, {from})",
        crate::live::mode_name(mode)
    );
    let mut lines = tokio::io::BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let answer = match serde_json::from_str::<Value>(line) {
            Ok(Value::Array(batch)) => {
                let mut out = Vec::new();
                for message in &batch {
                    if let Some(answer) = server.handle(message).await {
                        out.push(answer);
                    }
                }
                (!out.is_empty()).then_some(Value::Array(out))
            }
            Ok(message) => server.handle(&message).await,
            Err(e) => Some(json!({"jsonrpc": "2.0", "id": null,
                "error": {"code": -32700, "message": format!("parse error: {e}")}})),
        };
        if let Some(answer) = answer {
            stdout.write_all(format!("{answer}\n").as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    crate::backends::shutdown().await;
    Ok(())
}

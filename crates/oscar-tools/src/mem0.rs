//! Mem0 memory (optional external memory provider).
//!
//! Mem0 (https://mem0.ai) extracts facts from conversation on the server and
//! searches them by meaning. Two backends, both plain HTTP:
//! - the Mem0 Platform (`https://api.mem0.ai`, `Authorization: Token <key>`);
//! - a self-hosted Mem0 REST server (`host`, optional `X-API-Key`).
//!
//! Mem0's third mode, "oss", runs its Python library inside the agent; Oscar
//! cannot, so it says so (run the self-hosted server instead).
//!
//! Active only when `memory_provider = "mem0"`. Settings: `$OSCAR_HOME/mem0/config.json`
//! (`mode`, `host`, `user_id`, `agent_id`, `rerank`, `sync_max_chars`,
//! `api_url`, `timeout`), then `MEM0_API_KEY`, `MEM0_HOST`, `MEM0_USER_ID`,
//! `MEM0_AGENT_ID`, `MEM0_MODE`, `MEM0_API_URL`.
//!
//! Before a turn: a search scoped to `user_id`. After: the exchange (each
//! side capped) goes to Mem0 for fact extraction.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, Auth, ExternalMemory, Http, Settings, arg, env_var, json_result, opt_bool, opt_u64,
    params, segment, tool,
};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Tool, ToolOutput};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const PLATFORM_URL: &str = "https://api.mem0.ai";
const DEFAULT_SYNC_MAX_CHARS: usize = 450;

#[derive(Clone)]
pub struct Mem0Config {
    pub source: String,
    /// `platform` or `oss` (the latter is reported as unusable).
    pub mode: String,
    /// Self-hosted server; when set, it is used instead of the Platform.
    pub host: Option<String>,
    pub api_url: String,
    pub api_key: Option<String>,
    pub user_id: String,
    pub agent_id: String,
    pub rerank: bool,
    pub sync_max_chars: usize,
    pub timeout: Duration,
}

impl std::fmt::Debug for Mem0Config {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Mem0Config")
            .field("source", &self.source)
            .field("mode", &self.mode)
            .field("host", &self.host)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("user_id", &self.user_id)
            .finish_non_exhaustive()
    }
}

impl Mem0Config {
    /// `Ok(None)`: nothing configured anywhere.
    pub fn load(oscar_home: &Path, get: memory_kit::Env<'_>) -> Result<Option<Self>, String> {
        let env = |name: &str| env_var(get, name);
        let file = oscar_home.join("mem0").join("config.json");
        let (s, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (Settings::new(map), path.display().to_string()),
            None => {
                if env("MEM0_API_KEY").is_none() && env("MEM0_HOST").is_none() {
                    return Ok(None);
                }
                (Settings::default(), "environment".to_string())
            }
        };
        let rerank = match s.raw("rerank") {
            Some(_) => s.flag("rerank", false),
            None => false,
        };
        Ok(Some(Self {
            source,
            mode: s
                .str(&["mode"])
                .or_else(|| env("MEM0_MODE"))
                .map(|m| m.to_ascii_lowercase())
                .unwrap_or_else(|| "platform".into()),
            host: s
                .str(&["host"])
                .or_else(|| env("MEM0_HOST"))
                .map(|h| h.trim_end_matches('/').to_string()),
            api_url: s
                .str(&["api_url"])
                .or_else(|| env("MEM0_API_URL"))
                .unwrap_or_else(|| PLATFORM_URL.into())
                .trim_end_matches('/')
                .to_string(),
            api_key: s.str(&["api_key"]).or_else(|| env("MEM0_API_KEY")),
            user_id: s
                .str(&["user_id"])
                .or_else(|| env("MEM0_USER_ID"))
                .unwrap_or_else(|| "oscar-user".into()),
            agent_id: s
                .str(&["agent_id"])
                .or_else(|| env("MEM0_AGENT_ID"))
                .unwrap_or_else(|| "oscar".into()),
            rerank,
            sync_max_chars: s
                .number(&["sync_max_chars"])
                .map(|n| n.max(50.0) as usize)
                .unwrap_or(DEFAULT_SYNC_MAX_CHARS),
            timeout: memory_kit::seconds(s.number(&["timeout"]), 30.0, 2.0),
        }))
    }

    /// Why this configuration cannot be used, if it cannot. No network I/O.
    pub fn problem(&self) -> Option<(String, String)> {
        match self.mode.as_str() {
            "oss" => Some((
                "oss mode runs Mem0's Python library inside the agent, which Oscar does not do"
                    .into(),
                "run the self-hosted Mem0 REST server (`server/` in the mem0 repository) and set \
                 host (MEM0_HOST) to its URL"
                    .into(),
            )),
            "platform" | "self-hosted" | "selfhosted" => {
                if self.host.is_none() && self.api_key.is_none() {
                    Some((
                        "the Mem0 Platform needs an API key".into(),
                        "set MEM0_API_KEY in credentials.env, or set host (MEM0_HOST) to your \
                         self-hosted Mem0 server"
                            .into(),
                    ))
                } else {
                    None
                }
            }
            other => Some((
                format!("unknown mode '{other}'"),
                "use platform (with host for a self-hosted server)".into(),
            )),
        }
    }

    pub fn self_hosted(&self) -> bool {
        self.host.is_some()
    }
}

pub struct Mem0 {
    cfg: Mem0Config,
    http: Http,
}

/// Cap a message for extraction at its last sentence end within `max`, or
/// cut hard when no sentence ends in the last two thirds.
pub fn truncate_for_sync(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let window: String = text.chars().take(max).collect();
    let cut = ["。", "！", "？", ".", "!", "?"]
        .iter()
        .filter_map(|sep| window.rfind(sep).map(|i| i + sep.len()))
        .max();
    match cut {
        Some(end) if end > window.len() / 3 => window[..end].to_string(),
        _ => window,
    }
}

fn results(answer: Value) -> Vec<Value> {
    match answer {
        Value::Array(items) => items,
        Value::Object(mut map) => match map.remove("results") {
            Some(Value::Array(items)) => items,
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

impl Mem0 {
    pub fn new(cfg: Mem0Config) -> Self {
        let http = match &cfg.host {
            Some(host) => Http::new(
                "the Mem0 server",
                host,
                cfg.api_key
                    .clone()
                    .map(|k| Auth::Header("X-API-Key", k))
                    .unwrap_or_default(),
                cfg.timeout,
            ),
            None => Http::new(
                "Mem0",
                &cfg.api_url,
                cfg.api_key
                    .clone()
                    .map(|k| Auth::Scheme("Token", k))
                    .unwrap_or_default(),
                cfg.timeout,
            ),
        };
        Self { cfg, http }
    }

    pub fn config(&self) -> &Mem0Config {
        &self.cfg
    }

    /// Memories matching `query` for this user, best first.
    pub async fn search(
        &self,
        query: &str,
        top_k: u64,
        rerank: bool,
    ) -> Result<Vec<Value>, String> {
        let filters = json!({"user_id": self.cfg.user_id});
        let answer = if self.cfg.self_hosted() {
            self.http
                .post(
                    "/search",
                    &json!({"query": query, "top_k": top_k, "filters": filters}),
                )
                .await?
        } else {
            self.http
                .post(
                    "/v3/memories/search/",
                    &json!({"query": query, "filters": filters, "top_k": top_k, "rerank": rerank}),
                )
                .await?
        };
        Ok(results(answer))
    }

    /// Store messages; `infer` asks Mem0 to extract facts from them.
    pub async fn add(&self, messages: Value, infer: bool) -> Result<Value, String> {
        let body = json!({
            "messages": messages,
            "user_id": self.cfg.user_id,
            "agent_id": self.cfg.agent_id,
            "infer": infer,
            "metadata": {"channel": "oscar"},
        });
        let path = if self.cfg.self_hosted() {
            "/memories"
        } else {
            "/v3/memories/add/"
        };
        Ok(self.http.post(path, &body).await?)
    }

    fn memory_path(&self, id: &str) -> String {
        if self.cfg.self_hosted() {
            format!("/memories/{}", segment(id))
        } else {
            format!("/v1/memories/{}/", segment(id))
        }
    }

    /// Refuse to change a memory that belongs to another user.
    async fn ensure_owned(&self, id: &str) -> Result<(), String> {
        let memory = self
            .http
            .get(&self.memory_path(id), &[])
            .await
            .map_err(|e| {
                if e.status == Some(404) {
                    format!("memory not found: {id}")
                } else {
                    e.message
                }
            })?;
        match memory.get("user_id").and_then(Value::as_str) {
            Some(owner) if owner != self.cfg.user_id => {
                Err(format!("memory {id} does not belong to this user"))
            }
            _ => Ok(()),
        }
    }

    pub async fn update(&self, id: &str, text: &str) -> Result<Value, String> {
        self.ensure_owned(id).await?;
        self.http
            .put(&self.memory_path(id), &json!({"text": text}))
            .await?;
        Ok(json!({"result": "Memory updated.", "memory_id": id}))
    }

    pub async fn delete(&self, id: &str) -> Result<Value, String> {
        self.ensure_owned(id).await?;
        self.http.delete(&self.memory_path(id), None).await?;
        Ok(json!({"result": "Memory deleted.", "memory_id": id}))
    }

    fn mode_label(&self) -> &'static str {
        if self.cfg.self_hosted() {
            "self-hosted (HTTP API)"
        } else {
            "platform (cloud API)"
        }
    }
}

#[async_trait]
impl MemoryProvider for Mem0 {
    fn name(&self) -> &str {
        "mem0"
    }

    fn system_prompt_block(&self) -> String {
        let rerank = if self.cfg.self_hosted() {
            ""
        } else {
            " mem0_search can rerank results."
        };
        format!(
            "# Mem0 Memory\nActive. Mode: {}. User: {}.\n\
             You remember this user across conversations. Before answering anything that may \
             depend on earlier context (their preferences, facts, people, projects, decisions), \
             call mem0_search; for questions with several parts, search several times with \
             different wording and follow up on what you find.\n\
             mem0_add stores a lasting fact the moment the user states it; mem0_update and \
             mem0_delete fix or remove a memory by id.{rerank}",
            self.mode_label(),
            self.cfg.user_id
        )
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        let found = self.search(query, 10, self.cfg.rerank).await?;
        let lines: Vec<String> = found
            .iter()
            .filter_map(|r| r.get("memory").and_then(Value::as_str))
            .map(str::trim)
            .filter(|m| !m.is_empty())
            .map(|m| format!("- {m}"))
            .collect();
        if lines.is_empty() {
            return Ok(Recall::default());
        }
        Ok(Recall {
            text: format!("## Mem0 Memory\n{}", lines.join("\n")),
            items: lines.len(),
        })
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        _session: Option<&str>,
    ) -> Result<(), String> {
        let max = self.cfg.sync_max_chars;
        let messages = json!([
            {"role": "user", "content": truncate_for_sync(user, max)},
            {"role": "assistant", "content": truncate_for_sync(assistant, max)},
        ]);
        self.add(messages, true).await.map(|_| ())
    }

    /// A built-in memory entry, stored word for word.
    async fn mirror(&self, action: &str, _scope: &str, text: &str) -> Result<(), String> {
        if !matches!(action, "add" | "replace") {
            return Ok(());
        }
        let messages = json!([{"role": "user", "content": text}]);
        self.add(messages, false).await.map(|_| ())
    }
}

#[async_trait]
impl ExternalMemory for Mem0 {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let search = self.clone();
        let add = self.clone();
        let update = self.clone();
        let delete = self;
        vec![
            tool(
                "mem0_search",
                "Search the user's memories by meaning; facts come back ranked by relevance. Use \
                 it before answering anything that may depend on what you know about the user. \
                 For multi-part questions, search more than once with different wording.",
                params(
                    json!({
                        "query": {"type": "string", "description": "What to search for."},
                        "top_k": {"type": "integer", "description": "Max results (default 10, max 50)."},
                        "rerank": {"type": "boolean", "description": "Rerank for relevance (Platform only; default from config)."}
                    }),
                    &["query"],
                ),
                move |args: Value| {
                    let p = search.clone();
                    async move {
                        let query = arg("mem0_search", &args, "query")?;
                        let top_k = opt_u64(&args, "top_k").unwrap_or(10).clamp(1, 50);
                        let rerank = opt_bool(&args, "rerank").unwrap_or(p.cfg.rerank);
                        Ok(match p.search(&query, top_k, rerank).await {
                            Ok(found) if found.is_empty() => {
                                ToolOutput::ok("No relevant memories found.")
                            }
                            Ok(found) => {
                                let items: Vec<Value> = found
                                    .iter()
                                    .map(|r| json!({"id": r.get("id"), "memory": r.get("memory"), "score": r.get("score")}))
                                    .collect();
                                json_result(
                                    "Search",
                                    Ok::<_, String>(
                                        json!({"results": items, "count": items.len()}),
                                    ),
                                )
                            }
                            Err(e) => ToolOutput::error(format!("Search failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "mem0_add",
                "Store a lasting fact about the user word for word (no extraction). Call it as \
                 soon as the user states a preference, correction, decision or personal detail \
                 worth remembering; skip small talk and facts already stored.",
                params(
                    json!({"content": {"type": "string", "description": "The fact to store."}}),
                    &["content"],
                ),
                move |args: Value| {
                    let p = add.clone();
                    async move {
                        let content = arg("mem0_add", &args, "content")?;
                        let messages = json!([{"role": "user", "content": content}]);
                        Ok(match p.add(messages, false).await {
                            Ok(answer) => {
                                let note = if p.cfg.self_hosted() {
                                    "Fact stored."
                                } else {
                                    "Fact queued for storage."
                                };
                                json_result(
                                    "Store",
                                    Ok::<_, String>(
                                        json!({"result": note, "event_id": answer.get("event_id")}),
                                    ),
                                )
                            }
                            Err(e) => ToolOutput::error(format!("Failed to store: {e}")),
                        })
                    }
                },
            ),
            tool(
                "mem0_update",
                "Replace the text of a memory by id (from a mem0_search result) when a stored \
                 fact changed or was wrong, instead of adding a duplicate.",
                params(
                    json!({
                        "memory_id": {"type": "string", "description": "Memory id to update."},
                        "text": {"type": "string", "description": "New text."}
                    }),
                    &["memory_id", "text"],
                ),
                move |args: Value| {
                    let p = update.clone();
                    async move {
                        let id = arg("mem0_update", &args, "memory_id")?;
                        let text = arg("mem0_update", &args, "text")?;
                        Ok(json_result("Update", p.update(&id, &text).await))
                    }
                },
            ),
            tool(
                "mem0_delete",
                "Delete a memory by id (from a mem0_search result) when it is obsolete or the \
                 user asks you to forget it; prefer mem0_update when it merely changed.",
                params(
                    json!({"memory_id": {"type": "string", "description": "Memory id to delete."}}),
                    &["memory_id"],
                ),
                move |args: Value| {
                    let p = delete.clone();
                    async move {
                        let id = arg("mem0_delete", &args, "memory_id")?;
                        Ok(json_result("Delete", p.delete(&id).await))
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        let target = match &c.host {
            Some(host) => format!("self-hosted server at {host}"),
            None => format!("platform at {}", c.api_url),
        };
        format!(
            "mem0: {target}, user {}, agent {}{} (settings from {})",
            c.user_id,
            c.agent_id,
            if c.rerank { ", rerank on" } else { "" },
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        if self.cfg.self_hosted() {
            self.http
                .probe("/memories/00000000-0000-0000-0000-000000000000")
                .await
        } else {
            self.http.probe("/v1/ping/").await
        }
    }
}

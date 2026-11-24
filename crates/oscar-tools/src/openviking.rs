//! OpenViking memory (optional external memory provider).
//!
//! OpenViking (https://github.com/volcengine/OpenViking) keeps context as a
//! file system of `viking://` URIs and extracts memories from conversation
//! sessions on the server. Plain HTTP:
//!
//! - after each exchange, both messages go to the conversation's session
//!   (`POST /api/v1/sessions/{id}/messages/batch`, one message at a time
//!   when the batch call fails);
//! - when the conversation ends, and before compression drops older
//!   messages, the session is committed (`POST
//!   /api/v1/sessions/{id}/commit`), which is when OpenViking extracts
//!   memories from it;
//! - before a turn, memories matching the message are found
//!   (`POST /api/v1/search/find`);
//! - entries the built-in memory tool writes are mirrored as memory files
//!   (`POST /api/v1/content/write`).
//!
//! Active only when `memory_provider = "openviking"`. Settings:
//! `$OSCAR_HOME/openviking/config.json` (`endpoint`, `account`, `user`,
//! `agent`, `timeout`), then `OPENVIKING_ENDPOINT` (default
//! `http://127.0.0.1:1933`), `OPENVIKING_API_KEY` (unset: a local server in
//! development mode), `OPENVIKING_ACCOUNT`, `OPENVIKING_USER`,
//! `OPENVIKING_AGENT`.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, Auth, ExternalMemory, Http, Settings, arg, env_var, json_result, opt, opt_u64, params,
    segment, tool,
};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Message, Tool, ToolOutput};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_ENDPOINT: &str = "http://127.0.0.1:1933";

#[derive(Clone)]
pub struct OpenVikingConfig {
    pub source: String,
    pub endpoint: String,
    pub api_key: Option<String>,
    pub account: String,
    pub user: String,
    /// Sent as the acting peer (`X-OpenViking-Actor-Peer`) when set.
    pub agent: Option<String>,
    pub timeout: Duration,
}

impl std::fmt::Debug for OpenVikingConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenVikingConfig")
            .field("endpoint", &self.endpoint)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("account", &self.account)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

impl OpenVikingConfig {
    /// Never `None`: without settings a local server is assumed.
    pub fn load(oscar_home: &Path, get: memory_kit::Env<'_>) -> Result<Self, String> {
        let env = |name: &str| env_var(get, name);
        let file = oscar_home.join("openviking").join("config.json");
        let (s, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (Settings::new(map), path.display().to_string()),
            None => (Settings::default(), "environment".to_string()),
        };
        Ok(Self {
            source,
            endpoint: s
                .str(&["endpoint", "api_url", "url"])
                .or_else(|| env("OPENVIKING_ENDPOINT"))
                .unwrap_or_else(|| DEFAULT_ENDPOINT.into())
                .trim_end_matches('/')
                .to_string(),
            api_key: s.str(&["api_key"]).or_else(|| env("OPENVIKING_API_KEY")),
            account: s
                .str(&["account"])
                .or_else(|| env("OPENVIKING_ACCOUNT"))
                .unwrap_or_else(|| "default".into()),
            user: s
                .str(&["user"])
                .or_else(|| env("OPENVIKING_USER"))
                .unwrap_or_else(|| "default".into()),
            agent: s.str(&["agent"]).or_else(|| env("OPENVIKING_AGENT")),
            timeout: memory_kit::seconds(s.number(&["timeout"]), 20.0, 2.0),
        })
    }

    /// Why this configuration cannot be used. No network I/O.
    pub fn problem(&self) -> Option<(String, String)> {
        if !(self.endpoint.starts_with("http://") || self.endpoint.starts_with("https://")) {
            return Some((
                format!("endpoint `{}` is not an http(s) URL", self.endpoint),
                "set OPENVIKING_ENDPOINT (e.g. http://127.0.0.1:1933)".into(),
            ));
        }
        None
    }
}

pub struct OpenViking {
    cfg: OpenVikingConfig,
    http: Http,
}

/// The `result` of an OpenViking answer (answers are wrapped in it).
fn result(answer: Value) -> Value {
    match answer {
        Value::Object(mut map) if map.contains_key("result") => {
            map.remove("result").unwrap_or(Value::Null)
        }
        other => other,
    }
}

/// A session id OpenViking takes: the conversation's, made safe.
fn session_id(session: Option<&str>) -> String {
    let raw = session.unwrap_or("oscar");
    let clean: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(120)
        .collect();
    if clean.is_empty() {
        "oscar".into()
    } else {
        clean
    }
}

impl OpenViking {
    pub fn new(cfg: OpenVikingConfig) -> Self {
        let mut headers = Vec::new();
        if let Some(agent) = &cfg.agent {
            headers.push(("X-OpenViking-Actor-Peer".to_string(), agent.clone()));
        }
        let auth = match &cfg.api_key {
            Some(key) => {
                // The server takes either; both are sent, as its own
                // clients do.
                headers.push(("X-API-Key".to_string(), key.clone()));
                Auth::Bearer(key.clone())
            }
            None => {
                headers.push(("X-OpenViking-Account".to_string(), cfg.account.clone()));
                headers.push(("X-OpenViking-User".to_string(), cfg.user.clone()));
                Auth::None
            }
        };
        let http = Http::new("OpenViking", &cfg.endpoint, auth, cfg.timeout).with_headers(headers);
        Self { cfg, http }
    }

    pub fn config(&self) -> &OpenVikingConfig {
        &self.cfg
    }

    /// Memories (and, with `resources`, resources) matching `query`.
    /// `deep` searches within the session's context.
    pub async fn find(
        &self,
        query: &str,
        limit: u64,
        deep: Option<&str>,
        scope: Option<&str>,
        resources: bool,
    ) -> Result<Value, String> {
        let mut body = json!({
            "query": query,
            "limit": limit,
            "score_threshold": 0,
            "context_type": if resources { json!(["memory", "resource"]) } else { json!("memory") },
        });
        if let Some(scope) = scope {
            body["target_uri"] = json!(scope);
        }
        let answer = match deep {
            Some(session) => {
                body["session_id"] = json!(session_id(Some(session)));
                match self.http.post("/api/v1/search/search", &body).await {
                    Ok(a) => a,
                    Err(_) => self.http.post("/api/v1/search/find", &body).await?,
                }
            }
            None => self.http.post("/api/v1/search/find", &body).await?,
        };
        Ok(result(answer))
    }

    /// Both sides of an exchange into the session.
    pub async fn add_messages(
        &self,
        session: Option<&str>,
        messages: &[(&str, &str)],
    ) -> Result<(), String> {
        let sid = session_id(session);
        let items: Vec<Value> = messages
            .iter()
            .filter(|(_, text)| !text.trim().is_empty())
            .map(|(role, text)| {
                let mut item = json!({"role": role, "parts": [{"type": "text", "text": text}]});
                if *role == "assistant"
                    && let Some(agent) = &self.cfg.agent
                {
                    item["peer_id"] = json!(agent);
                }
                item
            })
            .collect();
        if items.is_empty() {
            return Ok(());
        }
        let batch = format!("/api/v1/sessions/{}/messages/batch", segment(&sid));
        if self
            .http
            .post(&batch, &json!({"messages": items}))
            .await
            .is_ok()
        {
            return Ok(());
        }
        let one = format!("/api/v1/sessions/{}/messages", segment(&sid));
        for item in items {
            self.http.post(&one, &item).await?;
        }
        Ok(())
    }

    /// Have OpenViking extract memories from the session now.
    pub async fn commit(&self, session: Option<&str>) -> Result<(), String> {
        let sid = session_id(session);
        self.http
            .post(
                &format!("/api/v1/sessions/{}/commit", segment(&sid)),
                &json!({"keep_recent_count": 0}),
            )
            .await
            .map(|_| ())
            .map_err(String::from)
    }

    /// Write a memory file; its URI.
    pub async fn remember(&self, content: &str, category: &str) -> Result<String, String> {
        let raw = uuid_like();
        let uri = format!(
            "viking://user/{}/memories/{category}/mem_{raw}.md",
            self.cfg.user
        );
        self.http
            .post(
                "/api/v1/content/write",
                &json!({"uri": uri, "content": content, "mode": "create"}),
            )
            .await?;
        Ok(uri)
    }

    pub async fn read(&self, uri: &str, level: &str) -> Result<Value, String> {
        let path = match level {
            "abstract" => "/api/v1/content/abstract",
            "full" => "/api/v1/content/read",
            _ => "/api/v1/content/overview",
        };
        Ok(result(
            self.http.get(path, &[("uri", uri.to_string())]).await?,
        ))
    }

    pub async fn forget(&self, uri: &str) -> Result<Value, String> {
        Ok(result(
            self.http
                .call(
                    reqwest::Method::DELETE,
                    "/api/v1/fs",
                    &[("uri", uri.to_string()), ("recursive", "false".into())],
                    None,
                )
                .await?,
        ))
    }

    pub async fn browse(&self, action: &str, path: &str) -> Result<Value, String> {
        let route = match action {
            "tree" => "/api/v1/fs/tree",
            "stat" => "/api/v1/fs/stat",
            _ => "/api/v1/fs/ls",
        };
        Ok(result(
            self.http.get(route, &[("uri", path.to_string())]).await?,
        ))
    }
}

/// Twelve hex digits for a memory file's name.
fn uuid_like() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut x =
        (nanos as u64) ^ ((nanos >> 64) as u64) ^ u64::from(std::process::id()).rotate_left(32);
    // splitmix64: spread the bits.
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    format!("{:012x}", (x ^ (x >> 31)) & 0xFFFF_FFFF_FFFF)
}

/// The hits of a search answer: `memories`, `resources` and `skills`.
fn hits(found: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    for kind in ["memories", "resources", "skills"] {
        for item in found
            .get(kind)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            out.push(json!({
                "uri": item.get("uri"),
                "type": kind.trim_end_matches('s').replace("memorie", "memory"),
                "score": item.get("score"),
                "abstract": item.get("abstract").or_else(|| item.get("content")),
                "related": item.get("relations").and_then(Value::as_array).map(|r| {
                    r.iter().filter_map(|x| x.get("uri").cloned()).collect::<Vec<_>>()
                }),
            }));
        }
    }
    out
}

#[async_trait]
impl MemoryProvider for OpenViking {
    fn name(&self) -> &str {
        "openviking"
    }

    fn system_prompt_block(&self) -> String {
        "# OpenViking memory\nActive. Memories from earlier conversations come with each message. \
         viking_search finds more (mode deep for this conversation's context), viking_read \
         opens one by its viking:// URI, viking_remember keeps a fact the user states, \
         viking_forget removes one, viking_browse lists what is stored."
            .into()
    }

    async fn prefetch(&self, query: &str, session: Option<&str>) -> Result<Recall, String> {
        if let Some(session) = session {
            memory_kit::note_session("openviking", session);
        }
        if query.trim().chars().count() < 5 {
            return Ok(Recall::default());
        }
        let found = self.find(query, 6, session, None, false).await?;
        let lines: Vec<String> = hits(&found)
            .iter()
            .filter_map(|h| {
                let text = h
                    .get("abstract")
                    .and_then(Value::as_str)?
                    .trim()
                    .to_string();
                (!text.is_empty()).then(|| format!("- {text}"))
            })
            .collect();
        if lines.is_empty() {
            return Ok(Recall::default());
        }
        Ok(Recall {
            text: format!("## OpenViking Context\n{}", lines.join("\n")),
            items: lines.len(),
        })
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        self.add_messages(session, &[("user", user), ("assistant", assistant)])
            .await
    }

    async fn end_session(
        &self,
        _messages: &[Message],
        session: Option<&str>,
    ) -> Result<(), String> {
        self.commit(session).await
    }

    async fn before_compress(
        &self,
        _messages: &[Message],
        session: Option<&str>,
    ) -> Result<(), String> {
        self.commit(session).await
    }

    async fn mirror(&self, action: &str, scope: &str, text: &str) -> Result<(), String> {
        // New entries only; OpenViking keeps its own history of the rest.
        if action != "add" {
            return Ok(());
        }
        let category = if scope == "user" {
            "preferences"
        } else {
            "patterns"
        };
        self.remember(text, category).await.map(|_| ())
    }
}

#[async_trait]
impl ExternalMemory for OpenViking {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let (search, read, remember, forget, browse) =
            (self.clone(), self.clone(), self.clone(), self.clone(), self);
        vec![
            tool(
                "viking_search",
                "Search OpenViking for memories (and with scope, resources) by meaning. mode: \
                 fast (default) or deep (within this conversation's context).",
                params(
                    json!({
                        "query": {"type": "string"},
                        "mode": {"type": "string", "enum": ["auto", "fast", "deep"]},
                        "scope": {"type": "string", "description": "A viking:// URI to search under."},
                        "limit": {"type": "integer", "description": "Max results (default 10)."}
                    }),
                    &["query"],
                ),
                move |args: Value| {
                    let p = search.clone();
                    async move {
                        let query = arg("viking_search", &args, "query")?;
                        let limit = opt_u64(&args, "limit").unwrap_or(10).clamp(1, 50);
                        let deep = opt(&args, "mode").as_deref() == Some("deep");
                        let scope = opt(&args, "scope");
                        let session = memory_kit::last_session("openviking");
                        let found = p
                            .find(
                                &query,
                                limit,
                                deep.then(|| session.as_deref().unwrap_or("oscar")),
                                scope.as_deref(),
                                scope.is_some(),
                            )
                            .await;
                        Ok(match found {
                            Ok(found) => {
                                let items = hits(&found);
                                if items.is_empty() {
                                    ToolOutput::ok("No matching memories.")
                                } else {
                                    json_result(
                                        "Search",
                                        Ok::<_, String>(json!({
                                            "results": items,
                                            "total": found.get("total"),
                                        })),
                                    )
                                }
                            }
                            Err(e) => ToolOutput::error(format!("Search failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "viking_read",
                "Read an OpenViking entry by its viking:// URI. level: abstract, overview \
                 (default) or full.",
                params(
                    json!({
                        "uri": {"type": "string"},
                        "level": {"type": "string", "enum": ["abstract", "overview", "full"]}
                    }),
                    &["uri"],
                ),
                move |args: Value| {
                    let p = read.clone();
                    async move {
                        let uri = arg("viking_read", &args, "uri")?;
                        let level = opt(&args, "level").unwrap_or_else(|| "overview".into());
                        Ok(json_result("Read", p.read(&uri, &level).await))
                    }
                },
            ),
            tool(
                "viking_remember",
                "Keep a lasting fact about the user in OpenViking. category: preference, entity, \
                 event, case or pattern.",
                params(
                    json!({
                        "content": {"type": "string"},
                        "category": {"type": "string", "enum": ["preference", "entity", "event", "case", "pattern"]}
                    }),
                    &["content"],
                ),
                move |args: Value| {
                    let p = remember.clone();
                    async move {
                        let content = arg("viking_remember", &args, "content")?;
                        let category = match opt(&args, "category").as_deref() {
                            Some("entity") => "entities",
                            Some("event") => "events",
                            Some("case") => "cases",
                            Some("pattern") => "patterns",
                            _ => "preferences",
                        };
                        Ok(match p.remember(&content, category).await {
                            Ok(uri) => ToolOutput::ok(format!("Kept as {uri}.")),
                            Err(e) => ToolOutput::error(format!("Not kept: {e}")),
                        })
                    }
                },
            ),
            tool(
                "viking_forget",
                "Remove an OpenViking memory by its viking:// URI.",
                params(json!({"uri": {"type": "string"}}), &["uri"]),
                move |args: Value| {
                    let p = forget.clone();
                    async move {
                        let uri = arg("viking_forget", &args, "uri")?;
                        Ok(json_result("Forget", p.forget(&uri).await))
                    }
                },
            ),
            tool(
                "viking_browse",
                "List what OpenViking stores under a viking:// path. action: list (default), \
                 tree or stat.",
                params(
                    json!({
                        "path": {"type": "string", "description": "Default viking://"},
                        "action": {"type": "string", "enum": ["list", "tree", "stat"]}
                    }),
                    &[],
                ),
                move |args: Value| {
                    let p = browse.clone();
                    async move {
                        let path = opt(&args, "path").unwrap_or_else(|| "viking://".into());
                        let action = opt(&args, "action").unwrap_or_else(|| "list".into());
                        Ok(json_result("Browse", p.browse(&action, &path).await))
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        format!(
            "openviking: {} as {}{} ({}; settings from {})",
            c.endpoint,
            c.user,
            c.agent
                .as_deref()
                .map(|a| format!(", agent {a}"))
                .unwrap_or_default(),
            if c.api_key.is_some() {
                "API key set"
            } else {
                "no API key: local development mode"
            },
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        let answer = self.http.get("/health", &[]).await?;
        match answer.get("status").and_then(Value::as_str) {
            Some("ok") => Ok(format!(
                "{} is healthy{}",
                self.cfg.endpoint,
                answer
                    .get("version")
                    .and_then(Value::as_str)
                    .map(|v| format!(" (version {v})"))
                    .unwrap_or_default()
            )),
            _ => Err(format!("{} answered without status ok", self.cfg.endpoint)),
        }
    }
}

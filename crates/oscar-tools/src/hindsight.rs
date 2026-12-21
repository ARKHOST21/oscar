//! Hindsight long-term memory (optional external memory provider).
//!
//! Hindsight (https://hindsight.vectorize.io) keeps memories in a bank with
//! entity resolution and several retrieval strategies. Oscar talks to its HTTP
//! API; nothing is installed. It is active only when `memory_provider =
//! "hindsight"` (config) or `OSCAR_MEMORY_PROVIDER=hindsight` is set.
//!
//! Settings come from the first of:
//! 1. `$OSCAR_HOME/hindsight/config.json`
//! 2. `~/.hindsight/config.json` (shared with other Hindsight clients)
//! 3. environment / `credentials.env`: `HINDSIGHT_API_URL`, `HINDSIGHT_API_KEY`,
//!    `HINDSIGHT_BANK_ID`, `HINDSIGHT_BUDGET`, `HINDSIGHT_MODE`.
//!
//! The key may live in `credentials.env` even when the rest is in a file.
//!
//! Modes: `cloud` (the hosted API, needs a key) and `local_external` (a server
//! you run, `api_url`). `local_embedded`, where a client starts the Python
//! daemon itself, is not something Oscar does: run `hindsight-api` yourself
//! and use `local_external`.
//!
//! Memory modes: `hybrid` (default: recall before each turn plus the three
//! tools), `context` (recall only, no tools), `tools` (tools only).

#![forbid(unsafe_code)]

use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const CLOUD_URL: &str = "https://api.hindsight.vectorize.io";
pub const LOCAL_URL: &str = "http://localhost:8888";

const DEFAULT_PREAMBLE: &str = "# Hindsight Memory (persistent cross-session context)\n\
     Use this to answer questions about the user and prior sessions. \
     Do not call tools to look up information that is already present here.";
const CONTEXT_NOTE: &str = "Relevant memories are automatically injected into context.";
const TOOL_GUIDANCE: &str = "For cross-session facts, user preferences and past decisions use \
     hindsight_recall; use hindsight_reflect to reason across many memories; store durable \
     facts, preferences and decisions with hindsight_retain.";

#[derive(Clone)]
pub struct HindsightConfig {
    /// Where the settings were read from, for `doctor`.
    pub source: String,
    pub mode: String,
    pub api_url: String,
    pub api_key: Option<String>,
    pub bank_id: String,
    pub budget: String,
    pub memory_mode: String,
    pub auto_recall: bool,
    pub auto_retain: bool,
    pub retain_async: bool,
    pub recall_max_tokens: u64,
    pub recall_max_input_chars: usize,
    pub recall_types: Vec<String>,
    /// Minimum score per score field; results under a floor are dropped.
    pub recall_min_scores: Vec<(String, f64)>,
    pub recall_preamble: Option<String>,
    pub retain_context: String,
    pub retain_tags: Vec<String>,
    pub timeout: Duration,
    /// Further banks consulted for recall only; Oscar never writes to them
    /// (e.g. another agent's bank, for continuity).
    pub recall_additional_banks: Vec<String>,
    /// Applied only when Oscar creates the bank; an existing bank is left
    /// as it is.
    pub bank_mission: Option<String>,
    pub bank_retain_mission: Option<String>,
}

impl std::fmt::Debug for HindsightConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HindsightConfig")
            .field("source", &self.source)
            .field("mode", &self.mode)
            .field("api_url", &self.api_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("bank_id", &self.bank_id)
            .field("budget", &self.budget)
            .field("memory_mode", &self.memory_mode)
            .finish_non_exhaustive()
    }
}

fn list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Some(Value::String(s)) => s
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn flag(v: Option<&Value>, default: bool) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => crate::search::switch(Some(s.clone()), default),
        _ => default,
    }
}

fn number(v: Option<&Value>) -> Option<u64> {
    match v {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    }
}

impl HindsightConfig {
    /// `Ok(None)`: nothing configured anywhere. `user_home` is `$HOME`.
    pub fn load(
        oscar_home: &Path,
        user_home: Option<&Path>,
        get: &dyn Fn(&str) -> Option<String>,
    ) -> Result<Option<Self>, String> {
        let env = |name: &str| {
            get(name)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let mut files: Vec<PathBuf> = vec![oscar_home.join("hindsight").join("config.json")];
        if let Some(home) = user_home {
            files.push(home.join(".hindsight").join("config.json"));
        }
        for path in files {
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let data: Value = serde_json::from_str(&text)
                .map_err(|e| format!("{}: not valid JSON: {e}", path.display()))?;
            if data.as_object().is_some_and(|o| !o.is_empty()) {
                return Ok(Some(Self::from_json(
                    &data,
                    path.display().to_string(),
                    &env,
                )));
            }
        }
        if env("HINDSIGHT_API_URL").is_none() && env("HINDSIGHT_API_KEY").is_none() {
            return Ok(None);
        }
        let mut data = serde_json::Map::new();
        for (key, var) in [
            ("mode", "HINDSIGHT_MODE"),
            ("api_url", "HINDSIGHT_API_URL"),
            ("bank_id", "HINDSIGHT_BANK_ID"),
            ("budget", "HINDSIGHT_BUDGET"),
        ] {
            if let Some(v) = env(var) {
                data.insert(key.into(), Value::String(v));
            }
        }
        if !data.contains_key("mode") && data.contains_key("api_url") {
            data.insert("mode".into(), Value::String("local_external".into()));
        }
        Ok(Some(Self::from_json(
            &Value::Object(data),
            "environment".into(),
            &env,
        )))
    }

    fn from_json(data: &Value, source: String, env: &dyn Fn(&str) -> Option<String>) -> Self {
        let s = |key: &str| {
            data.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map(String::from)
        };
        let mode = s("mode").unwrap_or_else(|| "cloud".into());
        let api_url = s("api_url")
            .or_else(|| s("apiUrl"))
            .or_else(|| env("HINDSIGHT_API_URL"))
            .unwrap_or_else(|| {
                if mode == "cloud" {
                    CLOUD_URL
                } else {
                    LOCAL_URL
                }
                .to_string()
            })
            .trim_end_matches('/')
            .to_string();
        // Older files keep the bank under `banks.<name>.bankId`.
        let legacy_bank = data
            .get("banks")
            .and_then(Value::as_object)
            .and_then(|banks| banks.values().next())
            .and_then(|b| b.get("bankId"))
            .and_then(Value::as_str)
            .map(String::from);
        let min_scores = data
            .get("recall_min_scores")
            .and_then(Value::as_object)
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_f64().map(|f| (k.clone(), f)))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            source,
            api_key: s("apiKey")
                .or_else(|| s("api_key"))
                .or_else(|| env("HINDSIGHT_API_KEY")),
            bank_id: s("bank_id")
                .or(legacy_bank)
                .or_else(|| env("HINDSIGHT_BANK_ID"))
                .unwrap_or_else(|| "oscar".into()),
            budget: s("budget")
                .filter(|b| matches!(b.as_str(), "low" | "mid" | "high"))
                .unwrap_or_else(|| "mid".into()),
            memory_mode: s("memory_mode")
                .filter(|m| matches!(m.as_str(), "hybrid" | "context" | "tools"))
                .unwrap_or_else(|| "hybrid".into()),
            auto_recall: flag(data.get("auto_recall"), true),
            auto_retain: flag(data.get("auto_retain"), true),
            retain_async: flag(data.get("retain_async"), true),
            recall_max_tokens: number(data.get("recall_max_tokens")).unwrap_or(4096),
            recall_max_input_chars: number(data.get("recall_max_input_chars")).unwrap_or(2000)
                as usize,
            recall_types: list(data.get("recall_types")),
            recall_min_scores: min_scores,
            recall_preamble: s("recall_prompt_preamble"),
            retain_context: s("retain_context")
                .unwrap_or_else(|| "conversation between Oscar Agent and the user".into()),
            retain_tags: list(data.get("retain_tags")),
            timeout: Duration::from_secs(number(data.get("timeout")).unwrap_or(120).max(5)),
            recall_additional_banks: list(
                data.get("recall_additional_banks")
                    .or_else(|| data.get("recallAdditionalBanks")),
            ),
            bank_mission: s("bank_mission"),
            bank_retain_mission: s("bank_retain_mission"),
            mode,
            api_url,
        }
    }

    /// Why this configuration cannot be used, if it cannot. No network I/O.
    pub fn problem(&self) -> Option<(String, String)> {
        match self.mode.as_str() {
            "cloud" if self.api_key.is_none() => Some((
                "cloud mode needs an API key".into(),
                "set HINDSIGHT_API_KEY in credentials.env, or point api_url at your own server \
                 with mode local_external"
                    .into(),
            )),
            "cloud" | "local_external" => None,
            "local_embedded" => Some((
                "local_embedded mode starts a Python daemon, which Oscar does not do".into(),
                "start `hindsight-api` yourself, then use mode local_external with its api_url"
                    .into(),
            )),
            other => Some((
                format!("unknown mode '{other}'"),
                "use cloud or local_external".into(),
            )),
        }
    }

    pub fn provides_tools(&self) -> bool {
        self.memory_mode != "context"
    }
}

/// The provider and the client behind its tools.
pub struct Hindsight {
    cfg: HindsightConfig,
    client: reqwest::Client,
    /// Set once the bank is known to exist (or was created with its mission).
    bank_checked: tokio::sync::OnceCell<()>,
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn bank_path(bank: &str) -> String {
    // Bank ids are user-chosen; keep them one path segment.
    bank.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c.to_string()
            } else {
                format!("%{:02X}", c as u32 & 0xff)
            }
        })
        .collect()
}

impl Hindsight {
    pub fn new(cfg: HindsightConfig) -> Self {
        let client = oscar_net::builder()
            .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
            .timeout(cfg.timeout)
            .build()
            .unwrap_or_default();
        Self {
            cfg,
            client,
            bank_checked: tokio::sync::OnceCell::new(),
        }
    }

    pub fn config(&self) -> &HindsightConfig {
        &self.cfg
    }

    fn url(&self, tail: &str) -> String {
        self.bank_url(&self.cfg.bank_id, tail)
    }

    fn bank_url(&self, bank: &str, tail: &str) -> String {
        let base = format!("{}/v1/default/banks/{}", self.cfg.api_url, bank_path(bank));
        if tail.is_empty() {
            base
        } else {
            format!("{base}/{tail}")
        }
    }

    /// Before the first request: when a mission is configured and the bank is
    /// new (missing, or empty with no mission of its own), give it that
    /// mission. A bank that has a mission or memories is never changed;
    /// failures here are not fatal.
    async fn ensure_bank(&self) {
        if self.cfg.bank_mission.is_none() && self.cfg.bank_retain_mission.is_none() {
            return;
        }
        self.bank_checked
            .get_or_init(|| async {
                let mut get = self.client.get(self.bank_url(&self.cfg.bank_id, ""));
                if let Some(key) = &self.cfg.api_key {
                    get = get.bearer_auth(key);
                }
                let fresh = match get.send().await {
                    Ok(r) if r.status().as_u16() == 404 => true,
                    Ok(r) if r.status().is_success() => {
                        let bank: Value = r.json().await.unwrap_or(Value::Null);
                        let no_mission = bank
                            .get("mission")
                            .and_then(Value::as_str)
                            .is_none_or(|m| m.trim().is_empty());
                        let no_facts = bank.get("fact_count").and_then(Value::as_u64) == Some(0);
                        no_mission && no_facts
                    }
                    _ => false,
                };
                if !fresh {
                    return;
                }
                let mut body = json!({"name": self.cfg.bank_id});
                if let Some(m) = &self.cfg.bank_mission {
                    body["mission"] = json!(m);
                }
                if let Some(m) = &self.cfg.bank_retain_mission {
                    body["retain_mission"] = json!(m);
                }
                let mut put = self
                    .client
                    .put(self.bank_url(&self.cfg.bank_id, ""))
                    .json(&body);
                if let Some(key) = &self.cfg.api_key {
                    put = put.bearer_auth(key);
                }
                let _ = put.send().await;
            })
            .await;
    }

    async fn post(&self, url: String, body: Value) -> Result<(u16, Value), String> {
        let mut request = self.client.post(url).json(&body);
        if let Some(key) = &self.cfg.api_key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                "Hindsight did not answer in time".to_string()
            } else if e.is_connect() {
                format!("cannot reach Hindsight at {}", self.cfg.api_url)
            } else {
                format!("request failed: {}", e.without_url())
            }
        })?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let data = serde_json::from_str(&text).unwrap_or(Value::Null);
        Ok((status, data))
    }

    fn error(status: u16, data: &Value) -> String {
        let detail = data
            .get("detail")
            .map(|d| match d {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .unwrap_or_default();
        match status {
            401 | 403 => format!("HTTP {status}: the API key was refused"),
            _ => format!(
                "HTTP {status}{}",
                if detail.is_empty() {
                    String::new()
                } else {
                    format!(": {}", detail.chars().take(200).collect::<String>())
                }
            ),
        }
    }

    /// Semantic recall: the memories' text, best first. The bank Oscar writes
    /// to comes first, then any recall-only banks (queried in parallel); a
    /// memory another bank already returned is dropped. A failing extra bank
    /// is skipped; a failing primary bank is an error.
    pub async fn recall(&self, query: &str) -> Result<Vec<String>, String> {
        let query: String = query
            .chars()
            .take(self.cfg.recall_max_input_chars)
            .collect();
        let extras = self
            .cfg
            .recall_additional_banks
            .iter()
            .filter(|b| **b != self.cfg.bank_id)
            .map(|bank| self.recall_bank(bank, &query));
        self.ensure_bank().await;
        let (primary, extra) = tokio::join!(
            self.recall_bank(&self.cfg.bank_id, &query),
            futures_util::future::join_all(extras)
        );
        let mut out: Vec<String> = primary?;
        for memories in extra.into_iter().flatten() {
            for m in memories {
                if !out.contains(&m) {
                    out.push(m);
                }
            }
        }
        Ok(out)
    }

    async fn recall_bank(&self, bank: &str, query: &str) -> Result<Vec<String>, String> {
        let mut body = json!({
            "query": query,
            "budget": self.cfg.budget,
            "max_tokens": self.cfg.recall_max_tokens,
        });
        if !self.cfg.recall_types.is_empty() {
            body["types"] = json!(self.cfg.recall_types);
        }
        let (status, data) = self
            .post(self.bank_url(bank, "memories/recall"), body)
            .await?;
        if status == 404 {
            // Nothing has been retained to this bank yet.
            return Ok(Vec::new());
        }
        if !(200..300).contains(&status) {
            return Err(Self::error(status, &data));
        }
        let floors = &self.cfg.recall_min_scores;
        Ok(data
            .get("results")
            .and_then(Value::as_array)
            .map(|rows| {
                rows.iter()
                    .filter(|r| {
                        floors.iter().all(|(field, floor)| {
                            r.get("scores")
                                .and_then(|s| s.get(field))
                                .and_then(Value::as_f64)
                                .is_none_or(|score| score >= *floor)
                        })
                    })
                    .filter_map(|r| r.get("text").and_then(Value::as_str))
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect()
            })
            .unwrap_or_default())
    }

    /// A reasoned answer across the bank.
    pub async fn reflect(&self, query: &str) -> Result<String, String> {
        let body = json!({"query": query, "budget": self.cfg.budget});
        let (status, data) = self.post(self.url("reflect"), body).await?;
        if status == 404 {
            return Ok(String::new());
        }
        if !(200..300).contains(&status) {
            return Err(Self::error(status, &data));
        }
        Ok(data
            .get("text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string())
    }

    /// Store one item.
    pub async fn retain(&self, mut item: Value) -> Result<(), String> {
        if !self.cfg.retain_tags.is_empty() {
            let mut tags: Vec<String> = self.cfg.retain_tags.clone();
            if let Some(extra) = item.get("tags").and_then(Value::as_array) {
                tags.extend(extra.iter().filter_map(Value::as_str).map(String::from));
            }
            tags.dedup();
            item["tags"] = json!(tags);
        }
        item["metadata"] = json!({"retained_at": now()});
        self.ensure_bank().await;
        let body = json!({"items": [item], "async": self.cfg.retain_async});
        let (status, data) = self.post(self.url("memories"), body).await?;
        if (200..300).contains(&status) {
            Ok(())
        } else {
            Err(Self::error(status, &data))
        }
    }

    /// `GET /health` — for `doctor`, never on the reply path.
    pub async fn health(&self) -> Result<(), String> {
        let response = self
            .client
            .get(format!("{}/health", self.cfg.api_url))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| {
                if e.is_connect() {
                    format!("cannot reach {}", self.cfg.api_url)
                } else {
                    format!("health check failed: {}", e.without_url())
                }
            })?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(format!("health check answered HTTP {}", response.status()))
        }
    }
}

#[async_trait]
impl MemoryProvider for Hindsight {
    fn name(&self) -> &str {
        "hindsight"
    }

    fn system_prompt_block(&self) -> String {
        let mode = self.cfg.memory_mode.as_str();
        let label = if mode == "hybrid" {
            String::new()
        } else {
            format!(" ({mode} mode)")
        };
        let tail = match mode {
            "context" => CONTEXT_NOTE.to_string(),
            "tools" => TOOL_GUIDANCE.to_string(),
            _ if !self.cfg.auto_recall => TOOL_GUIDANCE.to_string(),
            _ => format!("{CONTEXT_NOTE} {TOOL_GUIDANCE}"),
        };
        format!(
            "# Hindsight Memory\nActive{label}. Bank: {}, budget: {}.\n{tail}",
            self.cfg.bank_id, self.cfg.budget
        )
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        if self.cfg.memory_mode == "tools" || !self.cfg.auto_recall {
            return Ok(Recall::default());
        }
        let memories = self.recall(query).await?;
        if memories.is_empty() {
            return Ok(Recall::default());
        }
        let header = self
            .cfg
            .recall_preamble
            .clone()
            .unwrap_or_else(|| DEFAULT_PREAMBLE.to_string());
        let body = memories
            .iter()
            .map(|m| format!("- {m}"))
            .collect::<Vec<_>>()
            .join("\n");
        Ok(Recall {
            text: format!("{header}\n\n{body}"),
            items: memories.len(),
        })
    }

    fn saves_exchanges(&self) -> bool {
        self.cfg.auto_retain
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        if !self.cfg.auto_retain {
            return Ok(());
        }
        let at = now();
        let turn = json!([
            {"role": "user", "content": format!("User: {user}"), "timestamp": at},
            {"role": "assistant", "content": format!("Assistant: {assistant}"), "timestamp": at},
        ]);
        let mut item = json!({
            "content": turn.to_string(),
            "context": self.cfg.retain_context,
            "timestamp": at,
        });
        // One document per session, appended turn by turn, so a resumed
        // session never overwrites what was retained before.
        if let Some(session) = session {
            item["document_id"] = json!(session);
            item["update_mode"] = json!("append");
        }
        self.retain(item).await
    }
}

fn required<'a>(tool: &str, args: &'a Value, key: &str) -> Result<&'a str, ToolError> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| ToolError::InvalidArgs {
            tool: tool.into(),
            message: format!("missing '{key}'"),
        })
}

pub struct HindsightRetain(pub Arc<Hindsight>);
pub struct HindsightRecall(pub Arc<Hindsight>);
pub struct HindsightReflect(pub Arc<Hindsight>);

/// The provider's tools, or none in `context` mode.
pub fn tools(provider: &Arc<Hindsight>) -> Vec<Box<dyn Tool>> {
    if !provider.cfg.provides_tools() {
        return Vec::new();
    }
    vec![
        Box::new(HindsightRetain(provider.clone())),
        Box::new(HindsightRecall(provider.clone())),
        Box::new(HindsightReflect(provider.clone())),
    ]
}

#[async_trait]
impl Tool for HindsightRetain {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "hindsight_retain".into(),
            description: "Store information in long-term memory. Hindsight extracts structured \
                          facts, resolves entities and indexes them for retrieval."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "content": {"type": "string", "description": "The information to store."},
                    "context": {"type": "string", "description": "Short label, e.g. 'user preference' or 'project decision'."},
                    "tags": {"type": "array", "items": {"type": "string"}, "description": "Optional tags, merged with the configured ones."},
                    "occurred_at": {"type": "string", "description": "When the event happened (ISO-8601 date or datetime). Omit for timeless facts."}
                },
                "required": ["content"],
                "additionalProperties": false
            }),
            // Every finished turn is retained automatically anyway.
            needs_approval: false,
        }
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let content = required("hindsight_retain", &args, "content")?;
        let mut item = json!({
            "content": content,
            "timestamp": args.get("occurred_at").and_then(Value::as_str).map(str::trim)
                .filter(|v| !v.is_empty()).map(String::from).unwrap_or_else(now),
        });
        if let Some(context) = args.get("context").and_then(Value::as_str) {
            item["context"] = json!(context);
        }
        if let Some(tags) = args.get("tags").filter(|t| t.is_array()) {
            item["tags"] = tags.clone();
        }
        match self.0.retain(item).await {
            Ok(()) if self.0.cfg.retain_async => Ok(ToolOutput::ok("Memory queued for storage.")),
            Ok(()) => Ok(ToolOutput::ok("Memory stored.")),
            Err(e) => Ok(ToolOutput::error(format!("Failed to store memory: {e}"))),
        }
    }
}

#[async_trait]
impl Tool for HindsightRecall {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "hindsight_recall".into(),
            description: "Search long-term memory. Returns memories ranked by relevance \
                          (semantic search, keywords, entity graph and reranking)."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "description": "What to search for."}},
                "required": ["query"],
                "additionalProperties": false
            }),
            needs_approval: false,
        }
    }

    /// Only reads: runs alongside other reads of the same reply.
    fn parallel_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let query = required("hindsight_recall", &args, "query")?;
        match self.0.recall(query).await {
            Ok(memories) if memories.is_empty() => {
                Ok(ToolOutput::ok("No relevant memories found."))
            }
            Ok(memories) => Ok(ToolOutput::ok(
                memories
                    .iter()
                    .enumerate()
                    .map(|(i, m)| format!("{}. {m}", i + 1))
                    .collect::<Vec<_>>()
                    .join("\n"),
            )),
            Err(e) => Ok(ToolOutput::error(format!("Failed to search memory: {e}"))),
        }
    }
}

#[async_trait]
impl Tool for HindsightReflect {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "hindsight_reflect".into(),
            description: "Get a reasoned answer from long-term memory. Unlike recall, this \
                          reasons across all stored memories to produce one coherent response."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {"query": {"type": "string", "description": "The question to reflect on."}},
                "required": ["query"],
                "additionalProperties": false
            }),
            needs_approval: false,
        }
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let query = required("hindsight_reflect", &args, "query")?;
        match self.0.reflect(query).await {
            Ok(text) if text.is_empty() => Ok(ToolOutput::ok("No relevant memories found.")),
            Ok(text) => Ok(ToolOutput::ok(text)),
            Err(e) => Ok(ToolOutput::error(format!("Failed to reflect: {e}"))),
        }
    }
}

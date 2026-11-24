//! Memori memory (optional external memory provider).
//!
//! Memori (https://memorilabs.ai) records conversations attributed to an
//! entity (the user) and a process (the app) and recalls what is relevant
//! from them. Its cloud service is reached over HTTP with an API key:
//!
//! - after each exchange, both messages are recorded for the entity and
//!   process (`store_path`, default `POST /v1/conversations`);
//! - before a turn, memories matching the message are recalled
//!   (`recall_path`, default `POST /v1/recall`);
//! - entries the built-in memory tool writes are recorded as facts
//!   (`facts_path`, default `POST /v1/facts`);
//! - `doctor --probe` and `memori_quota` read the quota (`quota_path`,
//!   default `GET /v1/quota`).
//!
//! The paths can be changed in the settings, for a self-hosted service or a
//! newer API version, without a new Oscar.
//!
//! Active only when `memory_provider = "memori"`. Settings:
//! `$OSCAR_HOME/memori/config.json` (`api_url`, `entity_id`, `process_id`,
//! `recall_path`, `store_path`, `facts_path`, `quota_path`, `timeout`), then
//! `MEMORI_API_KEY`, `MEMORI_API_URL`, `MEMORI_ENTITY_ID`,
//! `MEMORI_PROCESS_ID`.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, Auth, ExternalMemory, Http, Settings, arg, env_var, json_result, opt_u64, params, tool,
};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Tool, ToolOutput};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_URL: &str = "https://api.memorilabs.ai";

#[derive(Clone)]
pub struct MemoriConfig {
    pub source: String,
    pub api_url: String,
    pub api_key: Option<String>,
    pub entity_id: String,
    pub process_id: String,
    pub recall_path: String,
    pub store_path: String,
    pub facts_path: String,
    pub quota_path: String,
    pub timeout: Duration,
}

impl std::fmt::Debug for MemoriConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MemoriConfig")
            .field("api_url", &self.api_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("entity_id", &self.entity_id)
            .field("process_id", &self.process_id)
            .finish_non_exhaustive()
    }
}

/// A path setting: starts with `/`.
fn route(value: Option<String>, default: &str) -> String {
    match value {
        Some(p) if p.starts_with('/') => p,
        Some(p) => format!("/{p}"),
        None => default.to_string(),
    }
}

impl MemoriConfig {
    /// `Ok(None)`: nothing configured anywhere.
    pub fn load(oscar_home: &Path, get: memory_kit::Env<'_>) -> Result<Option<Self>, String> {
        let env = |name: &str| env_var(get, name);
        let file = oscar_home.join("memori").join("config.json");
        let (s, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (Settings::new(map), path.display().to_string()),
            None => {
                if env("MEMORI_API_KEY").is_none() && env("MEMORI_API_URL").is_none() {
                    return Ok(None);
                }
                (Settings::default(), "environment".to_string())
            }
        };
        Ok(Some(Self {
            source,
            api_url: s
                .str(&["api_url", "url"])
                .or_else(|| env("MEMORI_API_URL"))
                .unwrap_or_else(|| DEFAULT_URL.into())
                .trim_end_matches('/')
                .to_string(),
            api_key: s.str(&["api_key"]).or_else(|| env("MEMORI_API_KEY")),
            entity_id: s
                .str(&["entity_id", "user_id"])
                .or_else(|| env("MEMORI_ENTITY_ID"))
                .unwrap_or_else(|| "oscar-user".into()),
            process_id: s
                .str(&["process_id", "agent_id"])
                .or_else(|| env("MEMORI_PROCESS_ID"))
                .unwrap_or_else(|| "oscar".into()),
            recall_path: route(s.str(&["recall_path"]), "/v1/recall"),
            store_path: route(s.str(&["store_path"]), "/v1/conversations"),
            facts_path: route(s.str(&["facts_path"]), "/v1/facts"),
            quota_path: route(s.str(&["quota_path"]), "/v1/quota"),
            timeout: memory_kit::seconds(s.number(&["timeout"]), 20.0, 2.0),
        }))
    }

    /// Why this configuration cannot be used. No network I/O.
    pub fn problem(&self) -> Option<(String, String)> {
        if self.api_key.is_none() && self.api_url == DEFAULT_URL {
            return Some((
                "Memori's cloud service needs an API key".into(),
                "set MEMORI_API_KEY in credentials.env (sign up at memorilabs.ai), or set \
                 MEMORI_API_URL to your own Memori service"
                    .into(),
            ));
        }
        None
    }
}

pub struct Memori {
    cfg: MemoriConfig,
    http: Http,
}

/// The memories in a recall answer, whatever it calls them.
fn memories(answer: &Value) -> Vec<Value> {
    let answer = answer.get("result").unwrap_or(answer);
    for key in ["memories", "results", "facts", "data"] {
        if let Some(items) = answer.get(key).and_then(Value::as_array) {
            return items.clone();
        }
    }
    answer.as_array().cloned().unwrap_or_default()
}

/// A memory's text.
fn memory_text(item: &Value) -> Option<String> {
    let text = match item {
        Value::String(s) => s.clone(),
        other => ["content", "memory", "text", "fact", "summary"]
            .iter()
            .find_map(|k| other.get(*k).and_then(Value::as_str))?
            .to_string(),
    };
    let text = text.trim().to_string();
    (!text.is_empty()).then_some(text)
}

impl Memori {
    pub fn new(cfg: MemoriConfig) -> Self {
        let auth = cfg.api_key.clone().map(Auth::Bearer).unwrap_or_default();
        let http = Http::new("Memori", &cfg.api_url, auth, cfg.timeout);
        Self { cfg, http }
    }

    pub fn config(&self) -> &MemoriConfig {
        &self.cfg
    }

    fn who(&self) -> Value {
        json!({"entity_id": self.cfg.entity_id, "process_id": self.cfg.process_id})
    }

    pub async fn recall(&self, query: &str, limit: u64) -> Result<Vec<Value>, String> {
        let mut body = self.who();
        body["query"] = json!(query);
        body["limit"] = json!(limit);
        let answer = self.http.post(&self.cfg.recall_path, &body).await?;
        Ok(memories(&answer))
    }

    pub async fn record(
        &self,
        session: Option<&str>,
        user: &str,
        assistant: &str,
    ) -> Result<(), String> {
        let mut body = self.who();
        body["session_id"] = json!(session.unwrap_or("oscar"));
        body["messages"] = json!([
            {"role": "user", "content": user},
            {"role": "assistant", "content": assistant},
        ]);
        self.http
            .post(&self.cfg.store_path, &body)
            .await
            .map(|_| ())
            .map_err(String::from)
    }

    pub async fn add_fact(&self, fact: &str, kind: &str) -> Result<(), String> {
        let mut body = self.who();
        body["content"] = json!(fact);
        body["kind"] = json!(kind);
        self.http
            .post(&self.cfg.facts_path, &body)
            .await
            .map(|_| ())
            .map_err(String::from)
    }

    pub async fn quota(&self) -> Result<Value, String> {
        Ok(self.http.get(&self.cfg.quota_path, &[]).await?)
    }
}

#[async_trait]
impl MemoryProvider for Memori {
    fn name(&self) -> &str {
        "memori"
    }

    fn system_prompt_block(&self) -> String {
        "# Memori memory\nActive. What Memori remembers about this user comes with each message; \
         memori_recall looks for more, memori_quota shows how much of the plan is used."
            .into()
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        let lines: Vec<String> = self
            .recall(query, 8)
            .await?
            .iter()
            .filter_map(memory_text)
            .map(|t| format!("- {t}"))
            .collect();
        if lines.is_empty() {
            return Ok(Recall::default());
        }
        Ok(Recall {
            text: format!("## Memori Memory\n{}", lines.join("\n")),
            items: lines.len(),
        })
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        self.record(session, user, assistant).await
    }

    async fn mirror(&self, action: &str, scope: &str, text: &str) -> Result<(), String> {
        if !matches!(action, "add" | "replace") {
            return Ok(());
        }
        let kind = if scope == "user" {
            "preference"
        } else {
            "fact"
        };
        self.add_fact(text, kind).await
    }
}

#[async_trait]
impl ExternalMemory for Memori {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let recall = self.clone();
        let quota = self;
        vec![
            tool(
                "memori_recall",
                "Recall what Memori remembers about the user that matches a question; best \
                 matches first.",
                params(
                    json!({
                        "query": {"type": "string"},
                        "limit": {"type": "integer", "description": "Max results (default 10)."}
                    }),
                    &["query"],
                ),
                move |args: Value| {
                    let p = recall.clone();
                    async move {
                        let query = arg("memori_recall", &args, "query")?;
                        let limit = opt_u64(&args, "limit").unwrap_or(10).clamp(1, 50);
                        Ok(match p.recall(&query, limit).await {
                            Ok(found) if found.is_empty() => {
                                ToolOutput::ok("No matching memories.")
                            }
                            Ok(found) => {
                                let items: Vec<Value> = found
                                    .iter()
                                    .filter_map(|m| {
                                        memory_text(m)
                                            .map(|t| json!({"memory": t, "score": m.get("score")}))
                                    })
                                    .collect();
                                json_result("Recall", Ok::<_, String>(json!({"results": items})))
                            }
                            Err(e) => ToolOutput::error(format!("Recall failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "memori_quota",
                "How much of the Memori plan is used.",
                params(json!({}), &[]),
                move |_args: Value| {
                    let p = quota.clone();
                    async move { Ok(json_result("Quota", p.quota().await)) }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        format!(
            "memori: {} for entity {}, process {} (settings from {})",
            c.api_url, c.entity_id, c.process_id, c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        self.http.probe(&self.cfg.quota_path).await
    }
}

//! Cognee (optional external memory provider).
//!
//! Cognee (https://cognee.ai) turns conversations into a knowledge graph and
//! recalls from it. Oscar talks to a running Cognee HTTP server: Cognee
//! Cloud or one you host. (Starting a local Python runtime, as some
//! integrations do, is not something Oscar does.)
//!
//! Active only when `memory_provider = "cognee"`. Settings:
//! `$OSCAR_HOME/cognee/config.json` (`base_url`, `dataset`, `top_k`,
//! `session_prefix`, `recall_context_chars`, `improve_every`, `timeout`),
//! then `COGNEE_BASE_URL` (or `COGNEE_SERVICE_URL`), `COGNEE_API_KEY`,
//! `COGNEE_PLUGIN_DATASET` (or `COGNEE_DATASET`), `COGNEE_TOP_K`,
//! `COGNEE_SESSION_PREFIX`.
//!
//! Before a turn: a graph recall that returns retrieved context only (no
//! completion on the server). After: the exchange is stored as a
//! question/answer entry in the session; every `improve_every` turns the
//! session is folded into the permanent graph (`improve`), which is what
//! makes earlier turns recallable.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, Auth, ExternalMemory, Http, Settings, arg, clip, env_var, json_result, opt, opt_bool,
    opt_u64, params, segment, tool,
};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Tool, ToolError, ToolOutput};
use serde_json::{Map, Value, json};
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

const MAX_QA_CHARS: usize = 8000;
const QUESTION_PREFIX: &str = "The question is: `";
const GUIDANCE_TITLE: &str = "## Active session guidance";

#[derive(Clone)]
pub struct CogneeConfig {
    pub source: String,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    pub dataset: String,
    pub top_k: u64,
    pub session_prefix: String,
    pub recall_context_chars: usize,
    /// Fold the session into the graph every this many saved turns (0: never).
    pub improve_every: u64,
    pub timeout: Duration,
}

impl std::fmt::Debug for CogneeConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CogneeConfig")
            .field("source", &self.source)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("dataset", &self.dataset)
            .finish_non_exhaustive()
    }
}

impl CogneeConfig {
    /// `Ok(None)`: nothing configured anywhere.
    pub fn load(oscar_home: &Path, get: memory_kit::Env<'_>) -> Result<Option<Self>, String> {
        let env = |name: &str| env_var(get, name);
        let file = oscar_home.join("cognee").join("config.json");
        let (s, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (Settings::new(map), path.display().to_string()),
            None => {
                if env("COGNEE_BASE_URL").is_none()
                    && env("COGNEE_SERVICE_URL").is_none()
                    && env("COGNEE_API_KEY").is_none()
                {
                    return Ok(None);
                }
                (Settings::new(Map::new()), "environment".to_string())
            }
        };
        let number = |key: &str, var: &str| {
            s.number(&[key])
                .or_else(|| env(var).and_then(|v| v.parse().ok()))
        };
        Ok(Some(Self {
            source,
            base_url: s
                .str(&["base_url"])
                .or_else(|| env("COGNEE_BASE_URL"))
                .or_else(|| env("COGNEE_SERVICE_URL"))
                .map(|u| u.trim_end_matches('/').to_string()),
            api_key: s.str(&["api_key"]).or_else(|| env("COGNEE_API_KEY")),
            dataset: s
                .str(&["dataset"])
                .or_else(|| env("COGNEE_PLUGIN_DATASET"))
                .or_else(|| env("COGNEE_DATASET"))
                .unwrap_or_else(|| "agent_sessions".into()),
            top_k: number("top_k", "COGNEE_TOP_K")
                .unwrap_or(5.0)
                .clamp(1.0, 50.0) as u64,
            session_prefix: s
                .str(&["session_prefix"])
                .or_else(|| env("COGNEE_SESSION_PREFIX"))
                .unwrap_or_else(|| "oscar".into()),
            recall_context_chars: number("recall_context_chars", "COGNEE_RECALL_CONTEXT_CHARS")
                .unwrap_or(12000.0)
                .max(500.0) as usize,
            improve_every: s.number(&["improve_every"]).unwrap_or(10.0).max(0.0) as u64,
            timeout: memory_kit::seconds(s.number(&["timeout"]), 120.0, 2.0),
        }))
    }

    pub fn problem(&self) -> Option<(String, String)> {
        self.base_url.is_none().then(|| {
            (
                "no Cognee server configured".into(),
                "set COGNEE_BASE_URL (Cognee Cloud or your own cognee server) and \
                 COGNEE_API_KEY; Oscar does not start a local cognee runtime"
                    .into(),
            )
        })
    }
}

pub struct Cognee {
    cfg: CogneeConfig,
    http: Http,
    saved: AtomicU64,
}

/// The text of one recall item: the first readable field.
fn item_text(item: &Value) -> String {
    match item {
        Value::String(s) => s.trim().to_string(),
        Value::Object(map) => ["answer", "text", "content", "chunk_text", "summary"]
            .iter()
            .filter_map(|k| map.get(*k).and_then(Value::as_str))
            .map(str::trim)
            .find(|s| !s.is_empty())
            .or_else(|| {
                map.get("search_result")
                    .and_then(Value::as_str)
                    .map(str::trim)
            })
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

/// From an "only context" answer (the prompt the server's model would have
/// read), keep the retrieved context: the text between the backticks after
/// the question, without the session guidance. Anything else stays whole.
pub fn retrieved_context(text: &str, prompt: &str) -> String {
    let marker = format!("{QUESTION_PREFIX}{prompt}`");
    let Some(at) = text.find(&marker) else {
        return text.to_string();
    };
    let Some(open) = text[at + marker.len()..].find('`') else {
        return text.to_string();
    };
    let start = at + marker.len() + open + 1;
    let end = if text.ends_with('`') {
        text.len() - 1
    } else {
        match text.rfind(&format!("`\n\n{GUIDANCE_TITLE}")) {
            Some(e) if e >= start => e,
            _ => return text.to_string(),
        }
    };
    text[start..end].trim().to_string()
}

fn session_component(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// A stable 128-bit hex digest (two keyed SipHash passes), naming a stored
/// document after its content: the same text keeps the same name.
fn digest(text: &str) -> String {
    let mut parts = String::new();
    for salt in ["oscar-a", "oscar-b"] {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        salt.hash(&mut h);
        text.hash(&mut h);
        parts.push_str(&format!("{:016x}", h.finish()));
    }
    parts
}

impl Cognee {
    pub fn new(cfg: CogneeConfig) -> Self {
        let http = Http::new(
            "Cognee",
            cfg.base_url.as_deref().unwrap_or(""),
            cfg.api_key
                .clone()
                .map(|k| Auth::Header("X-Api-Key", k))
                .unwrap_or_default(),
            cfg.timeout,
        );
        Self {
            cfg,
            http,
            saved: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> &CogneeConfig {
        &self.cfg
    }

    fn session_id(&self, session: Option<&str>) -> String {
        format!(
            "{}_{}",
            self.cfg.session_prefix,
            session_component(session.unwrap_or("default"))
        )
    }

    /// Graph recall. `only_context` skips the server-side completion.
    pub async fn recall(
        &self,
        query: &str,
        search_type: Option<&str>,
        top_k: u64,
        only_context: bool,
    ) -> Result<Vec<String>, String> {
        let mut body = json!({
            "query": query,
            "top_k": top_k,
            "datasets": [self.cfg.dataset],
            "scope": ["graph"],
            "search_type": search_type.map(|t| t.trim().to_ascii_uppercase()),
        });
        if only_context {
            body["only_context"] = json!(true);
        }
        let answer = self.http.post("/api/v1/recall", &body).await?;
        if let Some(e) = answer.get("error") {
            return Err(clip(&e.to_string(), 200));
        }
        let items = match answer {
            Value::Array(items) => items,
            Value::Null => Vec::new(),
            other => vec![other],
        };
        Ok(items
            .iter()
            .map(item_text)
            .filter(|t| !t.is_empty())
            .collect())
    }

    async fn remember(&self, content: &str, dataset: &str) -> Result<Value, String> {
        let name = format!("memory-{}.txt", digest(content));
        let part = reqwest::multipart::Part::bytes(content.as_bytes().to_vec())
            .file_name(name)
            .mime_str("text/plain")
            .map_err(|e| e.to_string())?;
        let form = reqwest::multipart::Form::new()
            .text("datasetName", dataset.to_string())
            .text("run_in_background", "true")
            .part("data", part);
        Ok(self.http.multipart("/api/v1/remember", form).await?)
    }

    async fn dataset_id(&self, name: &str) -> Result<Option<String>, String> {
        let all = self.http.get("/api/v1/datasets", &[]).await?;
        Ok(all.as_array().and_then(|rows| {
            rows.iter()
                .find(|r| r.get("name").and_then(Value::as_str) == Some(name))
                .and_then(|r| r.get("id").and_then(Value::as_str))
                .map(String::from)
        }))
    }

    async fn find(&self, terms: &str, dataset: &str) -> Result<Value, String> {
        let Some(id) = self.dataset_id(dataset).await? else {
            return Ok(json!({"candidates": [], "note": format!("no dataset named {dataset}")}));
        };
        let items = self
            .http
            .get(&format!("/api/v1/datasets/{}/data", segment(&id)), &[])
            .await?;
        let words: Vec<String> = terms.split_whitespace().map(|w| w.to_lowercase()).collect();
        let mut found = Vec::new();
        for item in items.as_array().into_iter().flatten().take(200) {
            let Some(data_id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let raw = self
                .http
                .get_text(&format!(
                    "/api/v1/datasets/{}/data/{}/raw",
                    segment(&id),
                    segment(data_id)
                ))
                .await
                .unwrap_or_default();
            let lower = raw.to_lowercase();
            if words.is_empty() || !words.iter().all(|w| lower.contains(w.as_str())) {
                continue;
            }
            // Lower-casing can change byte offsets; then preview from the start.
            let at = lower
                .find(words[0].as_str())
                .filter(|at| raw.len() == lower.len() && raw.is_char_boundary(*at))
                .unwrap_or(0);
            let start = raw[..at]
                .char_indices()
                .rev()
                .nth(80)
                .map(|(i, _)| i)
                .unwrap_or(0);
            found.push(json!({
                "data_id": data_id,
                "name": item.get("name"),
                "preview": clip(raw[start..].trim(), 240),
            }));
            if found.len() >= 20 {
                break;
            }
        }
        Ok(json!({
            "candidates": found,
            "next": "Show these to the user; to delete, call cognee_forget with action='forget', the confirmed data_ids and confirm=true.",
        }))
    }
}

#[async_trait]
impl MemoryProvider for Cognee {
    fn name(&self) -> &str {
        "cognee"
    }

    fn system_prompt_block(&self) -> String {
        format!(
            "# Cognee Memory\nActive. Dataset: {}.\nUse cognee_recall for earlier context, \
             cognee_remember for durable facts and decisions, cognee_forget when the user asks \
             to remove something from Cognee.",
            self.cfg.dataset
        )
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        let items = self
            .recall(
                query,
                Some("HYBRID_COMPLETION"),
                self.cfg.top_k.min(5),
                true,
            )
            .await?;
        let parts: Vec<String> = items
            .iter()
            .map(|t| retrieved_context(t, query))
            .filter(|t| !t.trim().is_empty())
            .collect();
        if parts.is_empty() {
            return Ok(Recall::default());
        }
        let text = memory_kit::clip_words(&parts.join("\n\n"), self.cfg.recall_context_chars);
        Ok(Recall {
            text: format!("## Cognee Memory\n{text}"),
            items: parts.len(),
        })
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        let session_id = self.session_id(session);
        let entry = json!({
            "type": "qa",
            "question": clip(user, MAX_QA_CHARS),
            "answer": clip(assistant, MAX_QA_CHARS),
            "context": "",
        });
        self.http
            .post(
                "/api/v1/remember/entry",
                &json!({"entry": entry, "dataset_name": self.cfg.dataset, "session_id": session_id}),
            )
            .await?;
        let saved = self.saved.fetch_add(1, Ordering::Relaxed) + 1;
        if self.cfg.improve_every > 0 && saved.is_multiple_of(self.cfg.improve_every) {
            self.http
                .post(
                    "/api/v1/improve",
                    &json!({"dataset_name": self.cfg.dataset, "run_in_background": true, "session_ids": [session_id]}),
                )
                .await?;
        }
        Ok(())
    }
}

#[async_trait]
impl ExternalMemory for Cognee {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let (recall, remember, forget) = (self.clone(), self.clone(), self);
        vec![
            tool(
                "cognee_recall",
                "Search Cognee's knowledge graph for earlier conversations, stored facts and \
                 project context. search_type: GRAPH_COMPLETION (default; a model writes an \
                 answer, can be slow), RAG_COMPLETION, CHUNKS (stored text directly, fast, no \
                 model), CHUNKS_LEXICAL, TEMPORAL, FEELING_LUCKY.",
                params(
                    json!({
                        "query": {"type": "string", "description": "What to look for, in natural language."},
                        "search_type": {"type": "string", "description": "Optional search type (see above)."},
                        "top_k": {"type": "integer", "description": "Maximum results (default from config)."}
                    }),
                    &["query"],
                ),
                move |args: Value| {
                    let c = recall.clone();
                    async move {
                        let query = arg("cognee_recall", &args, "query")?;
                        let kind =
                            opt(&args, "search_type").unwrap_or_else(|| "GRAPH_COMPLETION".into());
                        let top_k = opt_u64(&args, "top_k").unwrap_or(c.cfg.top_k).clamp(1, 50);
                        Ok(match c.recall(&query, Some(&kind), top_k, false).await {
                            Ok(items) if items.is_empty() => {
                                ToolOutput::ok("Nothing relevant found in Cognee.")
                            }
                            Ok(items) => ToolOutput::ok(items.join("\n\n")),
                            Err(e) => ToolOutput::error(format!(
                                "Recall failed: {e}{}",
                                if e.contains("in time") {
                                    " (try search_type CHUNKS, which runs no model)"
                                } else {
                                    ""
                                }
                            )),
                        })
                    }
                },
            ),
            tool(
                "cognee_remember",
                "Store content permanently in Cognee's knowledge graph, when the user asks to \
                 remember or keep a durable fact or decision.",
                params(
                    json!({
                        "content": {"type": "string", "description": "The text to store."},
                        "dataset": {"type": "string", "description": "Optional dataset (default from config)."}
                    }),
                    &["content"],
                ),
                move |args: Value| {
                    let c = remember.clone();
                    async move {
                        let content = arg("cognee_remember", &args, "content")?;
                        let dataset =
                            opt(&args, "dataset").unwrap_or_else(|| c.cfg.dataset.clone());
                        Ok(json_result(
                            "Remember",
                            c.remember(&content, &dataset).await,
                        ))
                    }
                },
            ),
            tool(
                "cognee_forget",
                "Delete content from Cognee when the user asks to forget something. Two steps: \
                 action='find' with terms lists candidate documents with previews; show them to \
                 the user, then action='forget' with the confirmed data_ids and confirm=true \
                 (irreversible). Clearing the whole dataset needs an explicit request: \
                 action='forget', everything_in_dataset=true, confirm=true.",
                params(
                    json!({
                        "action": {"type": "string", "enum": ["find", "forget"], "description": "find: list matches; forget: delete listed ids."},
                        "terms": {"type": "string", "description": "For find: words describing what to forget."},
                        "data_ids": {"type": "array", "items": {"type": "string"}, "description": "For forget: ids from find."},
                        "confirm": {"type": "boolean", "description": "Must be true for forget, after the user confirmed."},
                        "dataset": {"type": "string", "description": "Optional dataset (default from config)."},
                        "everything_in_dataset": {"type": "boolean", "description": "Delete the whole dataset (explicit request only)."}
                    }),
                    &["action"],
                ),
                move |args: Value| {
                    let c = forget.clone();
                    async move {
                        let action = arg("cognee_forget", &args, "action")?;
                        let dataset =
                            opt(&args, "dataset").unwrap_or_else(|| c.cfg.dataset.clone());
                        let invalid = |m: &str| ToolError::InvalidArgs {
                            tool: "cognee_forget".into(),
                            message: m.into(),
                        };
                        match action.as_str() {
                            "find" => {
                                let terms = opt(&args, "terms")
                                    .ok_or_else(|| invalid("find needs terms"))?;
                                Ok(json_result("Find", c.find(&terms, &dataset).await))
                            }
                            "forget" => {
                                if opt_bool(&args, "confirm") != Some(true) {
                                    return Err(invalid(
                                        "forget needs confirm=true after the user confirmed",
                                    ));
                                }
                                if opt_bool(&args, "everything_in_dataset") == Some(true) {
                                    return Ok(json_result(
                                        "Forget",
                                        c.http
                                            .post("/api/v1/forget", &json!({"dataset": dataset, "everything": false, "memory_only": false}))
                                            .await,
                                    ));
                                }
                                let ids: Vec<String> = args
                                    .get("data_ids")
                                    .and_then(Value::as_array)
                                    .map(|a| {
                                        a.iter()
                                            .filter_map(Value::as_str)
                                            .map(String::from)
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if ids.is_empty() {
                                    return Err(invalid("forget needs data_ids from a find"));
                                }
                                let Some(dataset_id) =
                                    c.dataset_id(&dataset).await.map_err(ToolError::Failed)?
                                else {
                                    return Ok(ToolOutput::error(format!(
                                        "Forget failed: no dataset named {dataset}"
                                    )));
                                };
                                let mut done = Vec::new();
                                for id in ids {
                                    let result = c
                                        .http
                                        .post(
                                            "/api/v1/forget",
                                            &json!({"datasetId": dataset_id, "dataId": id}),
                                        )
                                        .await;
                                    done.push(json!({"data_id": id, "deleted": result.is_ok(), "error": result.err().map(|e| e.message)}));
                                }
                                Ok(json_result(
                                    "Forget",
                                    Ok::<_, String>(json!({"results": done})),
                                ))
                            }
                            _ => Err(invalid("action must be find or forget")),
                        }
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        format!(
            "cognee: {}, dataset {}, {}improve every {} turns (settings from {})",
            c.base_url.as_deref().unwrap_or("?"),
            c.dataset,
            if c.api_key.is_some() {
                ""
            } else {
                "no API key, "
            },
            c.improve_every,
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        self.http.probe("/health").await
    }
}

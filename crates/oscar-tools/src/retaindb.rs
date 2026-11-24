//! RetainDB (optional external memory provider).
//!
//! RetainDB (https://www.retaindb.com) is a cloud memory API with hybrid
//! search, typed memories, a user profile, a synthesized "ask" answer and an
//! agent self-model. Oscar talks to its REST API.
//!
//! Active only when `memory_provider = "retaindb"`. Settings:
//! `$OSCAR_HOME/retaindb/config.json` (`base_url`, `project`, `user_id`,
//! `agent_id`, `dialectic`, `timeout`), then `RETAINDB_API_KEY` (required),
//! `RETAINDB_BASE_URL`, `RETAINDB_PROJECT`.
//!
//! Before a turn (in parallel): the profile plus a context query, the
//! synthesized answer about the user, and the agent self-model. After: the
//! exchange is ingested into the session.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, Auth, ExternalMemory, Http, HttpError, Settings, arg, env_var, json_result, opt, opt_f64,
    opt_u64, params, segment, tool,
};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Tool, ToolOutput};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_URL: &str = "https://api.retaindb.com";

#[derive(Clone)]
pub struct RetainDbConfig {
    pub source: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub project: String,
    pub user_id: String,
    pub agent_id: String,
    /// Ask RetainDB for a synthesized answer about the user before each turn
    /// (one model call on their side).
    pub dialectic: bool,
    pub timeout: Duration,
}

impl std::fmt::Debug for RetainDbConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainDbConfig")
            .field("source", &self.source)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("project", &self.project)
            .finish_non_exhaustive()
    }
}

impl RetainDbConfig {
    /// `Ok(None)`: nothing configured anywhere.
    pub fn load(oscar_home: &Path, get: memory_kit::Env<'_>) -> Result<Option<Self>, String> {
        let env = |name: &str| env_var(get, name);
        let file = oscar_home.join("retaindb").join("config.json");
        let (s, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (Settings::new(map), path.display().to_string()),
            None => {
                if env("RETAINDB_API_KEY").is_none() {
                    return Ok(None);
                }
                (Settings::new(Map::new()), "environment".to_string())
            }
        };
        Ok(Some(Self {
            source,
            base_url: env("RETAINDB_BASE_URL")
                .or_else(|| s.str(&["base_url"]))
                .unwrap_or_else(|| DEFAULT_URL.into())
                .trim_end_matches('/')
                .to_string(),
            api_key: s
                .str(&["api_key"])
                .or_else(|| env("RETAINDB_API_KEY"))
                .map(|k| k.trim_start_matches("Bearer ").trim().to_string()),
            project: env("RETAINDB_PROJECT")
                .or_else(|| s.str(&["project"]))
                .unwrap_or_else(|| "default".into()),
            user_id: s.str(&["user_id"]).unwrap_or_else(|| "default".into()),
            agent_id: s.str(&["agent_id"]).unwrap_or_else(|| "oscar".into()),
            dialectic: s.flag("dialectic", true),
            timeout: memory_kit::seconds(s.number(&["timeout"]), 8.0, 2.0),
        }))
    }

    pub fn problem(&self) -> Option<(String, String)> {
        self.api_key.is_none().then(|| {
            (
                "no RetainDB API key".into(),
                "set RETAINDB_API_KEY in credentials.env".into(),
            )
        })
    }
}

pub struct RetainDb {
    cfg: RetainDbConfig,
    http: Http,
}

fn compact(s: &str) -> String {
    memory_kit::clip(&memory_kit::one_line(s), 320)
}

fn norm(s: &str) -> String {
    compact(s)
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == ' ')
        .collect()
}

/// Profile memories and query results, five each, without repeats.
fn overlay(profile: &Value, query: &Value) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut pick = |items: Option<&Value>| -> Vec<String> {
        items
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .take(5)
                    .filter_map(|m| m.get("content").and_then(Value::as_str))
                    .map(compact)
                    .filter(|c| !c.is_empty() && seen.insert(norm(c)))
                    .collect()
            })
            .unwrap_or_default()
    };
    let profile_items = pick(profile.get("memories"));
    let query_items = pick(query.get("results"));
    if profile_items.is_empty() && query_items.is_empty() {
        return String::new();
    }
    let list = |items: &[String]| {
        if items.is_empty() {
            "- None".to_string()
        } else {
            items
                .iter()
                .map(|i| format!("- {i}"))
                .collect::<Vec<_>>()
                .join("\n")
        }
    };
    format!(
        "[RetainDB Context]\nProfile:\n{}\nRelevant memories:\n{}",
        list(&profile_items),
        list(&query_items)
    )
}

fn reasoning_level(query: &str) -> &'static str {
    match query.chars().count() {
        n if n < 120 => "low",
        n if n < 400 => "medium",
        _ => "high",
    }
}

impl RetainDb {
    pub fn new(cfg: RetainDbConfig) -> Self {
        let http = Http::new(
            "RetainDB",
            &cfg.base_url,
            cfg.api_key.clone().map(Auth::Bearer).unwrap_or_default(),
            cfg.timeout,
        );
        Self { cfg, http }
    }

    pub fn config(&self) -> &RetainDbConfig {
        &self.cfg
    }

    fn session_key(&self) -> String {
        format!(
            "retaindb {} {} {}",
            self.cfg.base_url, self.cfg.project, self.cfg.user_id
        )
    }

    /// The session the tools write to: the last one a turn came from.
    fn session(&self) -> String {
        memory_kit::last_session(&self.session_key()).unwrap_or_default()
    }

    fn note_session(&self, session: Option<&str>) {
        if let Some(s) = session {
            memory_kit::note_session(&self.session_key(), s);
        }
    }

    fn scoped(&self, extra: Value) -> Value {
        let mut body = json!({
            "project": self.cfg.project,
            "user_id": self.cfg.user_id,
            "session_id": self.session(),
        });
        if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                b.insert(k.clone(), v.clone());
            }
        }
        body
    }

    /// The current route, then the older one on any failure.
    async fn with_fallback(
        &self,
        primary: impl std::future::Future<Output = Result<Value, HttpError>>,
        fallback: impl std::future::Future<Output = Result<Value, HttpError>>,
    ) -> Result<Value, String> {
        match primary.await {
            Ok(v) => Ok(v),
            Err(_) => Ok(fallback.await?),
        }
    }

    pub async fn profile(&self) -> Result<Value, String> {
        let user = segment(&self.cfg.user_id);
        self.with_fallback(
            self.http.get(
                &format!("/v1/memory/profile/{user}"),
                &[
                    ("project", self.cfg.project.clone()),
                    ("include_pending", "true".into()),
                ],
            ),
            self.http.get(
                "/v1/memories",
                &[
                    ("project", self.cfg.project.clone()),
                    ("user_id", self.cfg.user_id.clone()),
                    ("limit", "200".into()),
                ],
            ),
        )
        .await
    }

    pub async fn query_context(&self, query: &str) -> Result<Value, String> {
        Ok(self
            .http
            .post(
                "/v1/context/query",
                &self.scoped(json!({"query": query, "include_memories": true, "max_tokens": 1200})),
            )
            .await?)
    }

    pub async fn search(&self, query: &str, top_k: u64) -> Result<Value, String> {
        Ok(self
            .http
            .post(
                "/v1/memory/search",
                &self.scoped(json!({"query": query, "top_k": top_k, "include_pending": true})),
            )
            .await?)
    }

    pub async fn remember(
        &self,
        content: &str,
        kind: &str,
        importance: f64,
    ) -> Result<Value, String> {
        let body =
            self.scoped(json!({"content": content, "memory_type": kind, "importance": importance}));
        let mut sync_body = body.clone();
        sync_body["write_mode"] = json!("sync");
        self.with_fallback(
            self.http.post("/v1/memory", &sync_body),
            self.http.post("/v1/memories", &body),
        )
        .await
    }

    pub async fn forget(&self, id: &str) -> Result<Value, String> {
        let id = segment(id);
        self.with_fallback(
            self.http.delete(&format!("/v1/memory/{id}"), None),
            self.http.delete(&format!("/v1/memories/{id}"), None),
        )
        .await
    }

    async fn context_block(&self, query: &str) -> Result<(String, Value), String> {
        let (profile, found) = tokio::join!(self.profile(), self.query_context(query));
        let found = found?;
        Ok((overlay(&profile.unwrap_or(Value::Null), &found), found))
    }
}

#[async_trait]
impl MemoryProvider for RetainDb {
    fn name(&self) -> &str {
        "retaindb"
    }

    fn system_prompt_block(&self) -> String {
        format!(
            "# RetainDB Memory\nActive. Project: {}.\nUse retaindb_search to find memories, \
             retaindb_remember to store a fact, retaindb_profile for an overview of the user \
             and retaindb_context for what matters to the current task.",
            self.cfg.project
        )
    }

    async fn prefetch(&self, query: &str, session: Option<&str>) -> Result<Recall, String> {
        self.note_session(session);
        let user = segment(&self.cfg.user_id);
        let agent = segment(&self.cfg.agent_id);
        let ask = async {
            if !self.cfg.dialectic {
                return None;
            }
            self.http
                .post(
                    &format!("/v1/memory/profile/{user}/ask"),
                    &json!({"project": self.cfg.project, "query": query, "reasoning_level": reasoning_level(query)}),
                )
                .await
                .ok()
                .and_then(|v| v.get("answer").and_then(Value::as_str).map(String::from))
                .filter(|a| !a.trim().is_empty())
        };
        let model = async {
            self.http
                .get(
                    &format!("/v1/memory/agent/{agent}/model"),
                    &[("project", self.cfg.project.clone())],
                )
                .await
                .ok()
                .filter(|m| m.get("memory_count").and_then(Value::as_u64).unwrap_or(0) > 0)
        };
        let (context, answer, model) = tokio::join!(self.context_block(query), ask, model);
        let (context, _) = context?;
        let mut parts = Vec::new();
        let mut items = 0;
        if !context.is_empty() {
            items += context
                .lines()
                .filter(|l| l.starts_with("- ") && *l != "- None")
                .count();
            parts.push(context);
        }
        if let Some(answer) = answer {
            parts.push(format!("[RetainDB User Synthesis]\n{}", answer.trim()));
        }
        if let Some(model) = model {
            let mut lines = Vec::new();
            if let Some(p) = model.get("persona").and_then(Value::as_str) {
                lines.push(format!("Persona: {p}"));
            }
            if let Some(list) = model
                .get("persistent_instructions")
                .and_then(Value::as_array)
            {
                let list: Vec<String> = list
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|i| format!("- {i}"))
                    .collect();
                if !list.is_empty() {
                    lines.push(format!("Instructions:\n{}", list.join("\n")));
                }
            }
            if let Some(w) = model.get("working_style").and_then(Value::as_str) {
                lines.push(format!("Working style: {w}"));
            }
            if !lines.is_empty() {
                parts.push(format!("[RetainDB Agent Self-Model]\n{}", lines.join("\n")));
            }
        }
        Ok(Recall {
            text: parts.join("\n\n"),
            items,
        })
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        if user.trim().is_empty() {
            return Ok(());
        }
        self.note_session(session);
        let now = chrono::Utc::now().to_rfc3339();
        let body = self.scoped(json!({
            "messages": [
                {"role": "user", "content": user, "timestamp": now},
                {"role": "assistant", "content": assistant, "timestamp": now},
            ],
            "write_mode": "sync",
        }));
        self.http
            .call(
                reqwest::Method::POST,
                "/v1/memory/ingest/session",
                &[],
                Some(&body),
            )
            .await
            .map(|_| ())
            .map_err(String::from)
    }
}

#[async_trait]
impl ExternalMemory for RetainDb {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let p = |me: &Arc<Self>| me.clone();
        let (profile, search, context, remember, forget) =
            (p(&self), p(&self), p(&self), p(&self), p(&self));
        let (list_files, read_file, ingest_file, delete_file) =
            (p(&self), p(&self), p(&self), p(&self));
        let file_id = || json!({"file_id": {"type": "string", "description": "File id from an upload or list."}});
        vec![
            tool(
                "retaindb_profile",
                "The user's stable profile: preferences, facts and patterns from long-term memory.",
                params(json!({}), &[]),
                move |_args: Value| {
                    let p = profile.clone();
                    async move { Ok(json_result("Profile", p.profile().await)) }
                },
            ),
            tool(
                "retaindb_search",
                "Search stored memories by meaning; results are ranked with relevance scores.",
                params(
                    json!({
                        "query": {"type": "string", "description": "What to search for."},
                        "top_k": {"type": "integer", "description": "Max results (default 8, max 20)."}
                    }),
                    &["query"],
                ),
                move |args: Value| {
                    let p = search.clone();
                    async move {
                        let query = arg("retaindb_search", &args, "query")?;
                        let top_k = opt_u64(&args, "top_k").unwrap_or(8).clamp(1, 20);
                        Ok(json_result("Search", p.search(&query, top_k).await))
                    }
                },
            ),
            tool(
                "retaindb_context",
                "A context block of what matters most for the current task, drawn from long-term memory.",
                params(
                    json!({"query": {"type": "string", "description": "The current task or question."}}),
                    &["query"],
                ),
                move |args: Value| {
                    let p = context.clone();
                    async move {
                        let query = arg("retaindb_context", &args, "query")?;
                        Ok(json_result(
                            "Context",
                            p.context_block(&query)
                                .await
                                .map(|(text, raw)| json!({"context": text, "raw": raw})),
                        ))
                    }
                },
            ),
            tool(
                "retaindb_remember",
                "Save an explicit fact, preference or decision to long-term memory.",
                params(
                    json!({
                        "content": {"type": "string", "description": "The fact to remember."},
                        "memory_type": {"type": "string", "enum": ["factual", "preference", "goal", "instruction", "event", "opinion"], "description": "Kind (default factual)."},
                        "importance": {"type": "number", "description": "0 to 1 (default 0.7)."}
                    }),
                    &["content"],
                ),
                move |args: Value| {
                    let p = remember.clone();
                    async move {
                        let content = arg("retaindb_remember", &args, "content")?;
                        let kind = opt(&args, "memory_type").unwrap_or_else(|| "factual".into());
                        let importance = opt_f64(&args, "importance").unwrap_or(0.7);
                        Ok(json_result(
                            "Remember",
                            p.remember(&content, &kind, importance).await,
                        ))
                    }
                },
            ),
            tool(
                "retaindb_forget",
                "Delete a memory by id.",
                params(
                    json!({"memory_id": {"type": "string", "description": "Memory id to delete."}}),
                    &["memory_id"],
                ),
                move |args: Value| {
                    let p = forget.clone();
                    async move {
                        let id = arg("retaindb_forget", &args, "memory_id")?;
                        Ok(json_result("Forget", p.forget(&id).await))
                    }
                },
            ),
            tool(
                "retaindb_list_files",
                "List files in the shared RetainDB file store.",
                params(
                    json!({
                        "prefix": {"type": "string", "description": "Path prefix, e.g. /reports/."},
                        "limit": {"type": "integer", "description": "Max results (default 50)."}
                    }),
                    &[],
                ),
                move |args: Value| {
                    let p = list_files.clone();
                    async move {
                        let mut query =
                            vec![("limit", opt_u64(&args, "limit").unwrap_or(50).to_string())];
                        if let Some(prefix) = opt(&args, "prefix") {
                            query.push(("prefix", prefix));
                        }
                        Ok(json_result(
                            "List files",
                            p.http.get("/v1/files", &query).await,
                        ))
                    }
                },
            ),
            tool(
                "retaindb_read_file",
                "Read the text of a stored file by id (binary files: ingest them instead).",
                params(file_id(), &["file_id"]),
                move |args: Value| {
                    let p = read_file.clone();
                    async move {
                        let id = arg("retaindb_read_file", &args, "file_id")?;
                        let info = match p
                            .http
                            .get(&format!("/v1/files/{}", segment(&id)), &[])
                            .await
                        {
                            Ok(v) => v.get("file").cloned().unwrap_or(Value::Null),
                            Err(e) => {
                                return Ok(ToolOutput::error(format!("Read file failed: {e}")));
                            }
                        };
                        let name = info.get("name").and_then(Value::as_str).unwrap_or("");
                        let mime = info.get("mime_type").and_then(Value::as_str).unwrap_or("");
                        let texty = mime.to_lowercase().starts_with("text/")
                            || [
                                ".txt", ".md", ".json", ".csv", ".yaml", ".yml", ".xml", ".html",
                            ]
                            .iter()
                            .any(|e| name.ends_with(e));
                        let mut out =
                            json!({"file_id": id, "rdb_uri": info.get("rdb_uri"), "name": name});
                        if !texty {
                            out["content"] = Value::Null;
                            out["note"] = json!(
                                "Binary file: use retaindb_ingest_file to extract its text into memory."
                            );
                            return Ok(json_result("Read file", Ok::<_, String>(out)));
                        }
                        let text = p
                            .http
                            .get_text(&format!("/v1/files/{}/content", segment(&id)))
                            .await;
                        Ok(match text {
                            Ok(text) => {
                                out["truncated"] = json!(text.chars().count() > 32000);
                                out["content"] = json!(memory_kit::clip(&text, 32000));
                                json_result("Read file", Ok::<_, String>(out))
                            }
                            Err(e) => ToolOutput::error(format!("Read file failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "retaindb_ingest_file",
                "Chunk, embed and extract memories from a stored file so its contents become searchable.",
                params(file_id(), &["file_id"]),
                move |args: Value| {
                    let p = ingest_file.clone();
                    async move {
                        let id = arg("retaindb_ingest_file", &args, "file_id")?;
                        let body = json!({"user_id": p.cfg.user_id, "agent_id": p.cfg.agent_id});
                        Ok(json_result(
                            "Ingest file",
                            p.http
                                .post(&format!("/v1/files/{}/ingest", segment(&id)), &body)
                                .await,
                        ))
                    }
                },
            ),
            tool(
                "retaindb_delete_file",
                "Delete a stored file.",
                params(file_id(), &["file_id"]),
                move |args: Value| {
                    let p = delete_file.clone();
                    async move {
                        let id = arg("retaindb_delete_file", &args, "file_id")?;
                        Ok(json_result(
                            "Delete file",
                            p.http
                                .delete(&format!("/v1/files/{}", segment(&id)), None)
                                .await,
                        ))
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        format!(
            "retaindb: {}, project {}, user {}, agent {}{} (settings from {})",
            c.base_url,
            c.project,
            c.user_id,
            c.agent_id,
            if c.dialectic { "" } else { ", no synthesis" },
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        self.http
            .probe(&format!(
                "/v1/memory/profile/{}?project={}",
                segment(&self.cfg.user_id),
                segment(&self.cfg.project)
            ))
            .await
    }
}

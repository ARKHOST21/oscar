//! Supermemory (optional external memory provider).
//!
//! Supermemory (https://supermemory.ai) builds a profile and searchable
//! memories from what it is given. Oscar talks to its HTTP API (hosted, or a
//! self-hosted `supermemory local` server via `base_url`).
//!
//! Active only when `memory_provider = "supermemory"`. Settings:
//! `$OSCAR_HOME/supermemory/config.json` (`base_url`, `container_tag`,
//! `auto_recall`, `auto_capture`, `max_recall_results`, `profile_frequency`,
//! `capture_mode`, `search_mode`, `entity_context`, `api_timeout`,
//! `enable_custom_container_tags`, `custom_containers`,
//! `custom_container_instructions`), then `SUPERMEMORY_API_KEY` (required),
//! `SUPERMEMORY_BASE_URL`, `SUPERMEMORY_CONTAINER_TAG`.
//!
//! Before a turn: the profile (on the first turn and every
//! `profile_frequency` turns) plus memories matching the message. After:
//! the cleaned exchange is added to one document per session per 4-hour
//! window, so the service appends rather than duplicates.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, Auth, ExternalMemory, Http, Settings, arg, env_var, json_result, opt, opt_u64, params,
    tool,
};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall, is_trivial_prompt};
use oscar_core::{Tool, ToolError, ToolOutput};
use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const DEFAULT_URL: &str = "https://api.supermemory.ai";
const DEFAULT_TAG: &str = "oscar";
const DEFAULT_ENTITY_CONTEXT: &str = "User-assistant conversation. Format: [role: user]...[user:end] \
and [role: assistant]...[assistant:end].\n\nKeep only what will help in later conversations; most \
messages are not worth remembering.\n\nRemember lasting personal facts, preferences, routines, \
tools, ongoing projects, working context and explicit requests to remember something.\n\nDo not \
remember temporary intents, one-off tasks, what the assistant did, implementation details or \
in-progress status.\n\nWhen in doubt, store less.";

#[derive(Clone)]
pub struct SupermemoryConfig {
    pub source: String,
    pub base_url: String,
    pub api_key: Option<String>,
    pub container_tag: String,
    pub auto_recall: bool,
    pub auto_capture: bool,
    pub max_recall_results: usize,
    pub profile_frequency: u64,
    /// `all` skips trivial turns; `everything` keeps them.
    pub capture_mode: String,
    pub search_mode: String,
    pub entity_context: String,
    pub timeout: Duration,
    /// Further containers the tools may target (multi-container mode).
    pub custom_containers: Vec<String>,
    pub custom_container_instructions: String,
}

impl std::fmt::Debug for SupermemoryConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SupermemoryConfig")
            .field("source", &self.source)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("container_tag", &self.container_tag)
            .finish_non_exhaustive()
    }
}

/// Container tags are letters, digits and single underscores.
pub fn sanitize_tag(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        let c = if c.is_ascii_alphanumeric() { c } else { '_' };
        if !(c == '_' && out.ends_with('_')) {
            out.push(c);
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        DEFAULT_TAG.into()
    } else {
        out
    }
}

impl SupermemoryConfig {
    /// `Ok(None)`: nothing configured anywhere.
    pub fn load(oscar_home: &Path, get: memory_kit::Env<'_>) -> Result<Option<Self>, String> {
        let env = |name: &str| env_var(get, name);
        let file = oscar_home.join("supermemory").join("config.json");
        let (s, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (Settings::new(map), path.display().to_string()),
            None => {
                if env("SUPERMEMORY_API_KEY").is_none() {
                    return Ok(None);
                }
                (Settings::new(Map::new()), "environment".to_string())
            }
        };
        let tag = env("SUPERMEMORY_CONTAINER_TAG")
            .or_else(|| s.str(&["container_tag"]))
            .unwrap_or_else(|| DEFAULT_TAG.into())
            .replace("{identity}", "default");
        let search_mode = s
            .str(&["search_mode"])
            .map(|m| m.to_ascii_lowercase())
            .filter(|m| matches!(m.as_str(), "hybrid" | "memories" | "documents"))
            .unwrap_or_else(|| "hybrid".into());
        let custom: Vec<String> = if s.flag("enable_custom_container_tags", false) {
            s.list("custom_containers")
                .unwrap_or_default()
                .iter()
                .map(|t| sanitize_tag(t))
                .collect()
        } else {
            Vec::new()
        };
        Ok(Some(Self {
            source,
            base_url: s
                .str(&["base_url"])
                .or_else(|| env("SUPERMEMORY_BASE_URL"))
                .unwrap_or_else(|| DEFAULT_URL.into())
                .trim_end_matches('/')
                .to_string(),
            api_key: s.str(&["api_key"]).or_else(|| env("SUPERMEMORY_API_KEY")),
            container_tag: sanitize_tag(&tag),
            auto_recall: s.flag("auto_recall", true),
            auto_capture: s.flag("auto_capture", true),
            max_recall_results: s
                .number(&["max_recall_results"])
                .unwrap_or(10.0)
                .clamp(1.0, 20.0) as usize,
            profile_frequency: s
                .number(&["profile_frequency"])
                .unwrap_or(50.0)
                .clamp(1.0, 500.0) as u64,
            capture_mode: if s.str(&["capture_mode"]).as_deref() == Some("everything") {
                "everything".into()
            } else {
                "all".into()
            },
            search_mode,
            entity_context: s
                .str(&["entity_context"])
                .map(|e| memory_kit::clip(&e, 1500))
                .unwrap_or_else(|| DEFAULT_ENTITY_CONTEXT.into()),
            timeout: Duration::from_secs_f64(
                s.number(&["api_timeout"]).unwrap_or(5.0).clamp(0.5, 15.0),
            ),
            custom_containers: custom,
            custom_container_instructions: s
                .str(&["custom_container_instructions"])
                .unwrap_or_default(),
        }))
    }

    pub fn problem(&self) -> Option<(String, String)> {
        if self.api_key.is_none() {
            return Some((
                "no Supermemory API key".into(),
                "set SUPERMEMORY_API_KEY in credentials.env (a self-hosted server prints one on \
                 first boot)"
                    .into(),
            ));
        }
        None
    }

    fn allowed(&self) -> Vec<String> {
        let mut all = vec![self.container_tag.clone()];
        all.extend(self.custom_containers.iter().cloned());
        all
    }
}

pub struct Supermemory {
    cfg: SupermemoryConfig,
    http: Http,
    turns: AtomicU64,
}

/// Strip injected memory blocks and inline base64 images from captured text.
pub fn clean_for_capture(text: &str) -> String {
    let mut out = text.to_string();
    for tag in [
        "supermemory-context",
        "supermemory-containers",
        "memory-context",
    ] {
        let open = format!("<{tag}>");
        let close = format!("</{tag}>");
        while let Some(start) = out.find(&open) {
            match out[start..].find(&close) {
                Some(end) => out.replace_range(start..start + end + close.len(), ""),
                None => break,
            }
        }
    }
    // data:<mime>;base64,<payload>
    let mut result = String::new();
    let mut rest = out.as_str();
    while let Some(i) = rest.find("data:") {
        result.push_str(&rest[..i]);
        let tail = &rest[i..];
        let header_end = tail.find(";base64,");
        let header_ok = header_end.is_some_and(|h| {
            !tail[5..h].is_empty() && !tail[5..h].contains(|c: char| c.is_whitespace() || c == ',')
        });
        if let (true, Some(h)) = (header_ok, header_end) {
            let payload = &tail[h + 8..];
            let len = payload
                .find(|c: char| !(c.is_ascii_alphanumeric() || "+/=".contains(c)))
                .unwrap_or(payload.len());
            result.push_str("[image]");
            rest = &payload[len..];
        } else {
            result.push_str("data:");
            rest = &tail[5..];
        }
    }
    result.push_str(rest);
    result.trim().to_string()
}

fn format_turn(user: &str, assistant: &str) -> String {
    [("user", user), ("assistant", assistant)]
        .iter()
        .filter(|(_, t)| !t.is_empty())
        .map(|(role, text)| format!("[role: {role}]\n{text}\n[{role}:end]"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `<session>_<YYYY-MM-DD>_b<0..5>`: the same id for 4 hours, so the service
/// appends later turns to one document.
pub fn capture_id(session: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    use chrono::Timelike;
    format!(
        "{}_{}_b{}",
        sanitize_tag(session),
        now.format("%Y-%m-%d"),
        now.hour() / 4
    )
}

fn category(text: &str) -> &'static str {
    let t = text.to_lowercase();
    let words: Vec<&str> = t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    if ["prefer", "like", "love", "hate", "want"]
        .iter()
        .any(|p| t.contains(p))
    {
        "preference"
    } else if ["decided", "will use", "going with"]
        .iter()
        .any(|p| t.contains(p))
    {
        "decision"
    } else if words
        .iter()
        .any(|w| matches!(*w, "is" | "are" | "has" | "have"))
    {
        "fact"
    } else {
        "other"
    }
}

fn relative_time(iso: &str) -> String {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(iso) else {
        return String::new();
    };
    let now = chrono::Utc::now();
    let secs = (now - at.with_timezone(&chrono::Utc)).num_seconds();
    match secs {
        s if s < 1800 => "just now".into(),
        s if s < 3600 => format!("{}m ago", s / 60),
        s if s < 86400 => format!("{}h ago", s / 3600),
        s if s < 604800 => format!("{}d ago", s / 86400),
        _ => {
            use chrono::Datelike;
            if at.year() == now.year() {
                at.format("%d %b").to_string()
            } else {
                at.format("%d %b %Y").to_string()
            }
        }
    }
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

struct Profile {
    static_facts: Vec<String>,
    dynamic_facts: Vec<String>,
    results: Vec<Value>,
}

fn profile_sections(static_facts: &[String], dynamic_facts: &[String]) -> Vec<String> {
    [
        ("User Profile (Persistent)", static_facts),
        ("Recent Context", dynamic_facts),
    ]
    .iter()
    .filter(|(_, items)| !items.is_empty())
    .map(|(title, items)| {
        format!(
            "## {title}\n{}",
            items
                .iter()
                .map(|i| format!("- {i}"))
                .collect::<Vec<_>>()
                .join("\n")
        )
    })
    .collect()
}

impl Supermemory {
    pub fn new(cfg: SupermemoryConfig) -> Self {
        let http = Http::new(
            "Supermemory",
            &cfg.base_url,
            cfg.api_key.clone().map(Auth::Bearer).unwrap_or_default(),
            cfg.timeout,
        );
        Self {
            cfg,
            http,
            turns: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> &SupermemoryConfig {
        &self.cfg
    }

    fn tag_arg(&self, args: &Value) -> Result<String, String> {
        if self.cfg.custom_containers.is_empty() {
            return Ok(self.cfg.container_tag.clone());
        }
        match opt(args, "container_tag") {
            None => Ok(self.cfg.container_tag.clone()),
            Some(raw) => {
                let tag = sanitize_tag(&raw);
                if self.cfg.allowed().contains(&tag) {
                    Ok(tag)
                } else {
                    Err(format!(
                        "container tag '{tag}' is not allowed; allowed: {}",
                        self.cfg.allowed().join(", ")
                    ))
                }
            }
        }
    }

    async fn profile(&self, query: Option<&str>, tag: &str) -> Result<Profile, String> {
        let mut body = json!({"containerTag": tag});
        if let Some(q) = query {
            body["q"] = json!(q);
        }
        let answer = self.http.post("/v4/profile", &body).await?;
        let profile = answer.get("profile");
        let search = answer
            .get("searchResults")
            .or_else(|| answer.get("search_results"));
        let results = search
            .and_then(|s| s.get("results").or(Some(s)))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        Ok(Profile {
            static_facts: strings(profile.and_then(|p| p.get("static"))),
            dynamic_facts: strings(profile.and_then(|p| p.get("dynamic"))),
            results,
        })
    }

    async fn search(&self, query: &str, limit: u64, tag: &str) -> Result<Vec<Value>, String> {
        let answer = self
            .http
            .post(
                "/v4/search",
                &json!({"q": query, "containerTag": tag, "limit": limit, "searchMode": self.cfg.search_mode}),
            )
            .await?;
        Ok(answer
            .get("results")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    async fn add(
        &self,
        content: &str,
        metadata: Value,
        tag: &str,
        custom_id: Option<String>,
    ) -> Result<Value, String> {
        let mut meta = json!({"sm_source": "oscar"});
        if let (Some(m), Some(extra)) = (meta.as_object_mut(), metadata.as_object()) {
            for (k, v) in extra {
                m.insert(k.clone(), v.clone());
            }
        }
        let mut body = json!({
            "content": content.trim(),
            "containerTags": [tag],
            "metadata": meta,
            "entityContext": self.cfg.entity_context,
        });
        if let Some(id) = custom_id {
            body["customId"] = json!(id);
        }
        Ok(self.http.post("/v3/documents", &body).await?)
    }

    async fn forget(&self, id: &str, tag: &str) -> Result<(), String> {
        self.http
            .delete(
                "/v4/memories",
                Some(&json!({"containerTag": tag, "id": id})),
            )
            .await?;
        Ok(())
    }
}

#[async_trait]
impl MemoryProvider for Supermemory {
    fn name(&self) -> &str {
        "supermemory"
    }

    fn system_prompt_block(&self) -> String {
        let mut lines = vec![
            "# Supermemory".to_string(),
            format!("Active. Container: {}.", self.cfg.container_tag),
            "Use supermemory_search to look things up, supermemory_store to save a fact, \
             supermemory_forget to remove one and supermemory_profile for the user's profile."
                .to_string(),
        ];
        if !self.cfg.custom_containers.is_empty() {
            lines.push(format!(
                "\nSeveral containers: {}. Pass container_tag to a tool to use one other than {}.",
                self.cfg.allowed().join(", "),
                self.cfg.container_tag
            ));
            if !self.cfg.custom_container_instructions.is_empty() {
                lines.push(format!("\n{}", self.cfg.custom_container_instructions));
            }
        }
        lines.join("\n")
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        let turn = self.turns.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.cfg.auto_recall || query.trim().is_empty() {
            return Ok(Recall::default());
        }
        let q = memory_kit::clip(query.trim(), 200);
        let profile = self.profile(Some(&q), &self.cfg.container_tag).await?;
        let with_profile = turn <= 1 || turn.is_multiple_of(self.cfg.profile_frequency);
        let max = self.cfg.max_recall_results;
        let mut seen: HashSet<String> = HashSet::new();
        let mut unique = |items: Vec<String>| -> Vec<String> {
            items
                .into_iter()
                .filter(|i| seen.insert(i.clone()))
                .take(max)
                .collect()
        };
        let (static_facts, dynamic_facts) = if with_profile {
            (unique(profile.static_facts), unique(profile.dynamic_facts))
        } else {
            (Vec::new(), Vec::new())
        };
        let mut sections = profile_sections(&static_facts, &dynamic_facts);
        let mut lines = Vec::new();
        for item in profile.results {
            let Some(memory) = item.get("memory").and_then(Value::as_str) else {
                continue;
            };
            if unique(vec![memory.to_string()]).is_empty() || lines.len() >= max {
                continue;
            }
            let when = item
                .get("updatedAt")
                .or_else(|| item.get("updated_at"))
                .and_then(Value::as_str)
                .map(relative_time)
                .unwrap_or_default();
            let pct = item
                .get("similarity")
                .and_then(Value::as_f64)
                .map(|s| format!("[{}%]", (s * 100.0).round() as i64));
            let mut parts = vec!["-".to_string()];
            if !when.is_empty() {
                parts.push(format!("[{when}]"));
            }
            parts.extend(pct);
            parts.push(memory.trim().to_string());
            lines.push(parts.join(" "));
        }
        let count = static_facts.len() + dynamic_facts.len() + lines.len();
        if !lines.is_empty() {
            sections.push(format!("## Relevant Memories\n{}", lines.join("\n")));
        }
        if sections.is_empty() {
            return Ok(Recall::default());
        }
        Ok(Recall {
            text: format!(
                "Background from long-term memory; use it quietly where it helps and do not \
                 force it into the conversation.\n\n{}",
                sections.join("\n\n")
            ),
            items: count,
        })
    }

    fn saves_exchanges(&self) -> bool {
        self.cfg.auto_capture
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        if !self.cfg.auto_capture {
            return Ok(());
        }
        let user = clean_for_capture(user);
        let assistant = clean_for_capture(assistant);
        if self.cfg.capture_mode == "all" && is_trivial_prompt(&user) {
            return Ok(());
        }
        if user.is_empty() && assistant.is_empty() {
            return Ok(());
        }
        let now = chrono::Utc::now();
        let session = session.unwrap_or("oscar");
        let metadata = json!({
            "type": "conversation",
            "session_id": session,
            "timestamp": now.to_rfc3339(),
        });
        self.add(
            &format_turn(&user, &assistant),
            metadata,
            &self.cfg.container_tag,
            Some(capture_id(session, now)),
        )
        .await
        .map(|_| ())
    }
}

fn with_tag(mut props: Value, cfg: &SupermemoryConfig) -> Value {
    if !cfg.custom_containers.is_empty() {
        props["container_tag"] = json!({
            "type": "string",
            "description": format!("Optional container. Allowed: {}. Default: {}.", cfg.allowed().join(", "), cfg.container_tag)
        });
    }
    props
}

fn tagged(mut value: Value, tag: &str, cfg: &SupermemoryConfig) -> Value {
    if tag != cfg.container_tag {
        value["container_tag"] = json!(tag);
    }
    value
}

#[async_trait]
impl ExternalMemory for Supermemory {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let cfg = &self.cfg;
        let (store, search, forget, profile) =
            (self.clone(), self.clone(), self.clone(), self.clone());
        let bad_tag = |tool: &str, e: String| ToolError::InvalidArgs {
            tool: tool.into(),
            message: e,
        };
        vec![
            tool(
                "supermemory_store",
                "Store an explicit memory for later recall.",
                params(
                    with_tag(
                        json!({
                            "content": {"type": "string", "description": "What to remember."},
                            "metadata": {"type": "object", "description": "Optional metadata for the memory."}
                        }),
                        cfg,
                    ),
                    &["content"],
                ),
                move |args: Value| {
                    let p = store.clone();
                    async move {
                        let content = arg("supermemory_store", &args, "content")?;
                        let tag = p
                            .tag_arg(&args)
                            .map_err(|e| bad_tag("supermemory_store", e))?;
                        let mut metadata = args
                            .get("metadata")
                            .filter(|m| m.is_object())
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        if metadata.get("type").is_none() {
                            metadata["type"] = json!(category(&content));
                        }
                        if let Some(m) = metadata.as_object_mut() {
                            m.remove("source");
                        }
                        let preview = if content.chars().count() > 80 {
                            format!("{}...", memory_kit::clip(&content, 80))
                        } else {
                            content.clone()
                        };
                        Ok(match p.add(&content, metadata, &tag, None).await {
                            Ok(answer) => json_result(
                                "Store",
                                Ok::<_, String>(tagged(
                                    json!({"saved": true, "id": answer.get("id"), "preview": preview}),
                                    &tag,
                                    &p.cfg,
                                )),
                            ),
                            Err(e) => ToolOutput::error(format!("Failed to store memory: {e}")),
                        })
                    }
                },
            ),
            tool(
                "supermemory_search",
                "Search long-term memory by meaning.",
                params(
                    with_tag(
                        json!({
                            "query": {"type": "string", "description": "What to search for."},
                            "limit": {"type": "integer", "description": "Maximum results, 1 to 20 (default 5)."}
                        }),
                        cfg,
                    ),
                    &["query"],
                ),
                move |args: Value| {
                    let p = search.clone();
                    async move {
                        let query = arg("supermemory_search", &args, "query")?;
                        let tag = p
                            .tag_arg(&args)
                            .map_err(|e| bad_tag("supermemory_search", e))?;
                        let limit = opt_u64(&args, "limit").unwrap_or(5).clamp(1, 20);
                        Ok(match p.search(&query, limit, &tag).await {
                            Ok(found) => {
                                let items: Vec<Value> = found
                                    .iter()
                                    .map(|i| {
                                        let mut v = json!({"id": i.get("id"), "content": i.get("memory").or_else(|| i.get("chunk"))});
                                        if let Some(s) = i.get("similarity").and_then(Value::as_f64) {
                                            v["similarity"] = json!((s * 100.0).round() as i64);
                                        }
                                        v
                                    })
                                    .collect();
                                json_result(
                                    "Search",
                                    Ok::<_, String>(tagged(
                                        json!({"results": items, "count": items.len()}),
                                        &tag,
                                        &p.cfg,
                                    )),
                                )
                            }
                            Err(e) => ToolOutput::error(format!("Search failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "supermemory_forget",
                "Forget a memory by its exact id, or the best match for a query.",
                params(
                    with_tag(
                        json!({
                            "id": {"type": "string", "description": "Exact memory id to delete."},
                            "query": {"type": "string", "description": "Find the memory to forget by this query."}
                        }),
                        cfg,
                    ),
                    &[],
                ),
                move |args: Value| {
                    let p = forget.clone();
                    async move {
                        let tag = p
                            .tag_arg(&args)
                            .map_err(|e| bad_tag("supermemory_forget", e))?;
                        let (id, query) = (opt(&args, "id"), opt(&args, "query"));
                        let result = match (id, query) {
                            (Some(id), _) => p
                                .forget(&id, &tag)
                                .await
                                .map(|()| json!({"forgotten": true, "id": id})),
                            (None, Some(query)) => match p.search(&query, 5, &tag).await {
                                Ok(found) => match found.first() {
                                    None => Ok(json!({"success": false, "message": "No matching memory found to forget."})),
                                    Some(best) => match best.get("id").and_then(Value::as_str) {
                                        None => Ok(json!({"success": false, "message": "The best match has no id."})),
                                        Some(id) => p.forget(id, &tag).await.map(|()| {
                                            let text = best.get("memory").and_then(Value::as_str).unwrap_or("");
                                            json!({"success": true, "id": id, "message": format!("Forgot: \"{}\"", memory_kit::clip(text, 100))})
                                        }),
                                    },
                                },
                                Err(e) => Err(e),
                            },
                            (None, None) => {
                                return Err(ToolError::InvalidArgs {
                                    tool: "supermemory_forget".into(),
                                    message: "give either id or query".into(),
                                });
                            }
                        };
                        Ok(json_result("Forget", result))
                    }
                },
            ),
            tool(
                "supermemory_profile",
                "The user's persistent profile facts and recent context.",
                params(
                    with_tag(
                        json!({"query": {"type": "string", "description": "Optional focus for the profile."}}),
                        cfg,
                    ),
                    &[],
                ),
                move |args: Value| {
                    let p = profile.clone();
                    async move {
                        let tag = p
                            .tag_arg(&args)
                            .map_err(|e| bad_tag("supermemory_profile", e))?;
                        let query = opt(&args, "query");
                        Ok(match p.profile(query.as_deref(), &tag).await {
                            Ok(found) => json_result(
                                "Profile",
                                Ok::<_, String>(tagged(
                                    json!({
                                        "profile": profile_sections(&found.static_facts, &found.dynamic_facts).join("\n\n"),
                                        "static_count": found.static_facts.len(),
                                        "dynamic_count": found.dynamic_facts.len(),
                                    }),
                                    &tag,
                                    &p.cfg,
                                )),
                            ),
                            Err(e) => ToolOutput::error(format!("Profile failed: {e}")),
                        })
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        let flag = |b: bool| if b { "on" } else { "off" };
        format!(
            "supermemory: {}, container {}{}, auto_recall {}, auto_capture {} (settings from {})",
            c.base_url,
            c.container_tag,
            if c.custom_containers.is_empty() {
                String::new()
            } else {
                format!(" (+{})", c.custom_containers.join(", "))
            },
            flag(c.auto_recall),
            flag(c.auto_capture),
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        self.http.probe("/v3/settings").await
    }
}

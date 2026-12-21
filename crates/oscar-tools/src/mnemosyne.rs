//! Mnemosyne local memory (optional external memory provider).
//!
//! Mnemosyne (https://github.com/mnemosyne-oss/mnemosyne) keeps memories in a
//! local SQLite database with vector + full-text hybrid recall, episodic
//! consolidation and a temporal knowledge graph. It is Python; Oscar does not
//! embed it. Instead Oscar starts the documented `mnemosyne mcp` server (MCP
//! over stdio) once per process and talks JSON-RPC to it. That server opens
//! the database in its data directory: `data_dir` (`MNEMOSYNE_DATA_DIR`), by
//! default `$OSCAR_HOME/mnemosyne/data`, and keeps its local model in
//! `$OSCAR_HOME/mnemosyne/models` unless `MNEMOSYNE_MODEL_CACHE_DIR` says
//! otherwise. A memory another agent keeps with mnemosyne stays usable here
//! when `data_dir` names its folder. Oscar never opens the database itself.
//!
//! Active only when `memory_provider = "mnemosyne"`. Settings come from
//! `$OSCAR_HOME/mnemosyne/config.json` (optional; key names follow the
//! `memory.mnemosyne` section other agents use) and the environment:
//! `MNEMOSYNE_COMMAND`, `MNEMOSYNE_DATA_DIR`, `MNEMOSYNE_BANK`,
//! `MNEMOSYNE_DEFAULT_SCOPE`, `MNEMOSYNE_SYNC_ROLES`, `MNEMOSYNE_IGNORE_PATTERNS`,
//! `MNEMOSYNE_AUTO_SLEEP_ENABLED`. Nothing leaves the machine through Oscar.
//!
//! Before a turn: hybrid recall (plus canonical slots, and the shared surface
//! when `shared_surface_read` is on), kept only when the memory shares
//! distinctive words with the message. After a turn: the user's message
//! (`sync_roles`, default `user`) is stored as a conversation memory.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, ExternalMemory, Settings, clip, env_flag, env_var, json_result, one_line, params, tool,
};
use async_trait::async_trait;
use oscar_core::Tool;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_mcp::McpClient;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const DEFAULT_COMMAND: &str = "mnemosyne";

/// The variable mnemosyne reads for where it keeps its local model.
const MODEL_CACHE_VAR: &str = "MNEMOSYNE_MODEL_CACHE_DIR";

/// Tools reachable only inside the other agent's in-process plugin; the MCP
/// server answers "Unknown tool" for them.
const PLUGIN_ONLY: &[&str] = &[
    "mnemosyne_triple_end",
    "mnemosyne_persona_list",
    "mnemosyne_persona_promote",
    "mnemosyne_persona_demote",
    "mnemosyne_persona_reinforce",
    "mnemosyne_sync_pull",
    "mnemosyne_sync_push",
    "mnemosyne_sync_status",
    "mnemosyne_apply_pending",
    "mnemosyne_model_card",
    "mnemosyne_model_refresh",
    "mnemosyne_recall_diagnostics",
    "mnemosyne_resolve_conflicts",
    "mnemosyne_task_progress",
];

/// Reachable over MCP but not offered: they read or write arbitrary files,
/// fetch media, take other services' keys or bulk-delete.
const NOT_OFFERED: &[&str] = &[
    "mnemosyne_export",
    "mnemosyne_import",
    "mnemosyne_remember_media",
    "mnemosyne_hygiene_audit",
    "mnemosyne_hygiene_clean",
];

/// Environment names passed to the server when set (besides every
/// `MNEMOSYNE_*` variable of Oscar's own environment). PATH, HOME, LANG,
/// LC_ALL and TMPDIR always pass. Provider keys of the agent never do.
const PASS_ENV: &[&str] = &[
    "XDG_CACHE_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "HF_HOME",
    "HF_HUB_OFFLINE",
    "HF_ENDPOINT",
    "FASTEMBED_CACHE_PATH",
    "SSL_CERT_FILE",
    "VIRTUAL_ENV",
];

/// `MNEMOSYNE_*` names also looked up in `credentials.env`.
const CREDENTIAL_ENV: &[&str] = &[
    "MNEMOSYNE_HOME",
    "MNEMOSYNE_DEFAULT_OWNER",
    "MNEMOSYNE_AUTHOR_ID",
    "MNEMOSYNE_SHARED_DB_PATH",
    "MNEMOSYNE_EMBEDDING_API_KEY",
    "MNEMOSYNE_EMBEDDING_API_URL",
    "MNEMOSYNE_LLM_API_KEY",
    "MNEMOSYNE_LLM_BASE_URL",
];

#[derive(Clone)]
pub struct MnemosyneConfig {
    /// Where the settings were read from, for `doctor`.
    pub source: String,
    pub command: String,
    pub args: Vec<String>,
    /// The server's environment (on top of PATH/HOME/LANG/LC_ALL/TMPDIR).
    /// May hold keys for mnemosyne's own embedding endpoint; never shown.
    pub env: BTreeMap<String, String>,
    /// The data directory the server will use, resolved like mnemosyne does.
    pub data_dir: PathBuf,
    pub data_dir_explicit: bool,
    pub bank: Option<String>,
    pub default_scope: String,
    pub sync_roles: Vec<String>,
    /// Tools Oscar registers.
    pub tools: Vec<String>,
    /// Tools named in `tools` that cannot be offered (and why).
    pub skipped_tools: Vec<String>,
    pub auto_recall: bool,
    pub auto_sleep: bool,
    pub sleep_threshold: u64,
    pub shared_surface_read: bool,
    pub user_limit: usize,
    pub assistant_limit: usize,
    pub min_distinctive_tokens: usize,
    pub min_query_coverage: f64,
    pub content_chars: usize,
    pub startup_timeout: Duration,
    pub call_timeout: Duration,
    /// stderr of the server goes here (it can be chatty).
    pub log_path: PathBuf,
    /// `PATH` used to find the command.
    pub path_var: Option<String>,
}

impl std::fmt::Debug for MnemosyneConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MnemosyneConfig")
            .field("source", &self.source)
            .field("command", &self.command)
            .field("data_dir", &self.data_dir)
            .field("bank", &self.bank)
            .field("env", &self.env.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl MnemosyneConfig {
    /// Mnemosyne needs no settings, so this always yields a configuration;
    /// only a broken config file is an error. `user_home` is `$HOME`.
    pub fn load(
        oscar_home: &Path,
        user_home: Option<&Path>,
        get: memory_kit::Env<'_>,
    ) -> Result<Self, String> {
        let file = oscar_home.join("mnemosyne").join("config.json");
        let (data, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (map, path.display().to_string()),
            None => (Map::new(), "defaults".to_string()),
        };
        let s = Settings::new(data);
        let env = |name: &str| env_var(get, name);

        let command = s
            .str(&["command"])
            .or_else(|| env("MNEMOSYNE_COMMAND"))
            .unwrap_or_else(|| DEFAULT_COMMAND.into());
        let args = s.list("args").unwrap_or_else(|| vec!["mcp".into()]);

        // Named in the settings, the environment, or the server's own
        // environment in the settings (`env`).
        let explicit_dir = s
            .str(&["data_dir"])
            .or_else(|| env("MNEMOSYNE_DATA_DIR"))
            .or_else(|| {
                s.object("env")
                    .and_then(|extra| extra.get("MNEMOSYNE_DATA_DIR"))
                    .and_then(|dir| dir.as_str())
                    .filter(|dir| !dir.trim().is_empty())
                    .map(String::from)
            })
            .map(|d| expand_home(&d, user_home));
        // Oscar's own folder for it, unless one is named.
        let data_dir = explicit_dir
            .clone()
            .unwrap_or_else(|| oscar_home.join("mnemosyne").join("data"));
        let bank = s
            .str(&["bank"])
            .or_else(|| env("MNEMOSYNE_BANK"))
            .filter(|b| b != "default");
        let default_scope = s
            .str(&["default_scope"])
            .or_else(|| env("MNEMOSYNE_DEFAULT_SCOPE"))
            .map(|v| v.to_ascii_lowercase())
            .unwrap_or_else(|| "global".into());
        let sync_roles: Vec<String> = s
            .list("sync_roles")
            .or_else(|| env("MNEMOSYNE_SYNC_ROLES").map(|v| memory_kit::split_list(&v)))
            .unwrap_or_else(|| vec!["user".into()])
            .into_iter()
            .map(|r| r.to_ascii_lowercase())
            .filter(|r| r == "user" || r == "assistant")
            .collect();
        let ignore_patterns = s
            .list("ignore_patterns")
            .or_else(|| {
                env("MNEMOSYNE_IGNORE_PATTERNS").map(|v| {
                    v.lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .map(String::from)
                        .collect()
                })
            })
            .unwrap_or_default();

        // `tools`: absent = every tool Oscar offers; [] = none.
        let (tools, skipped_tools) = match s.list("tools") {
            None => (OFFERED.iter().map(|t| t.to_string()).collect(), Vec::new()),
            Some(named) => {
                let mut tools = Vec::new();
                let mut skipped = Vec::new();
                for name in named {
                    if OFFERED.contains(&name.as_str()) {
                        if !tools.contains(&name) {
                            tools.push(name);
                        }
                    } else if PLUGIN_ONLY.contains(&name.as_str()) {
                        skipped.push(format!("{name} (not available over MCP)"));
                    } else if NOT_OFFERED.contains(&name.as_str()) {
                        skipped.push(format!("{name} (not offered by Oscar)"));
                    } else {
                        skipped.push(format!("{name} (unknown)"));
                    }
                }
                (tools, skipped)
            }
        };

        // The server's environment: what mnemosyne itself reads.
        let mut child_env: BTreeMap<String, String> = BTreeMap::new();
        for (k, v) in std::env::vars() {
            if k.starts_with("MNEMOSYNE_") && !v.trim().is_empty() {
                child_env.insert(k, v);
            }
        }
        for name in PASS_ENV.iter().chain(CREDENTIAL_ENV) {
            if let Some(v) = env(name) {
                child_env.insert(name.to_string(), v);
            }
        }
        if let Some(extra) = s.object("env") {
            for (k, v) in extra {
                if let Some(v) = v.as_str() {
                    child_env.insert(k.clone(), v.to_string());
                }
            }
        }
        // Always named: mnemosyne's own defaults are another agent's
        // folders. Its settings file (`config.yaml`) lives in the data
        // directory too.
        child_env.insert("MNEMOSYNE_DATA_DIR".into(), data_dir.display().to_string());
        if child_env
            .get(MODEL_CACHE_VAR)
            .is_none_or(|dir| dir.trim().is_empty())
        {
            let models = oscar_home.join("mnemosyne").join("models");
            child_env.insert(MODEL_CACHE_VAR.into(), models.display().to_string());
        }
        match &bank {
            Some(b) => {
                child_env.insert("MNEMOSYNE_MCP_BANK".into(), b.clone());
            }
            None => {
                child_env.remove("MNEMOSYNE_MCP_BANK");
            }
        }
        child_env.insert("MNEMOSYNE_DEFAULT_SCOPE".into(), default_scope.clone());
        if !ignore_patterns.is_empty() {
            child_env.insert(
                "MNEMOSYNE_IGNORE_PATTERNS".into(),
                ignore_patterns.join("\n"),
            );
        }

        let number = |keys: &[&str], var: &str| {
            s.number(keys)
                .or_else(|| env(var).and_then(|v| v.parse::<f64>().ok()))
        };
        Ok(Self {
            source,
            command,
            args,
            env: child_env,
            data_dir_explicit: explicit_dir.is_some(),
            data_dir,
            bank,
            default_scope,
            sync_roles,
            tools,
            skipped_tools,
            auto_recall: s.flag("auto_recall", true),
            auto_sleep: if s.has("auto_sleep") {
                s.flag("auto_sleep", false)
            } else {
                env_flag(get, "MNEMOSYNE_AUTO_SLEEP_ENABLED", false)
            },
            sleep_threshold: number(&["sleep_threshold"], "MNEMOSYNE_AUTO_SLEEP_THRESHOLD")
                .unwrap_or(50.0)
                .max(1.0) as u64,
            shared_surface_read: s.flag("shared_surface_read", false),
            user_limit: number(&["sync_turn_user_limit"], "MNEMOSYNE_SYNC_TURN_USER_LIMIT")
                .unwrap_or(500.0)
                .max(0.0) as usize,
            assistant_limit: number(
                &["sync_turn_assistant_limit"],
                "MNEMOSYNE_SYNC_TURN_ASSISTANT_LIMIT",
            )
            .unwrap_or(800.0)
            .max(0.0) as usize,
            min_distinctive_tokens: number(
                &["prefetch_min_distinctive_tokens"],
                "MNEMOSYNE_PREFETCH_MIN_DISTINCTIVE_TOKENS",
            )
            .unwrap_or(2.0)
            .max(1.0) as usize,
            min_query_coverage: number(
                &["prefetch_min_query_coverage"],
                "MNEMOSYNE_PREFETCH_MIN_QUERY_COVERAGE",
            )
            .unwrap_or(0.30)
            .clamp(0.0, 1.0),
            content_chars: number(
                &["prefetch_content_chars"],
                "MNEMOSYNE_PREFETCH_CONTENT_CHARS",
            )
            .unwrap_or(0.0)
            .max(0.0) as usize,
            startup_timeout: memory_kit::seconds(s.number(&["startup_timeout"]), 120.0, 5.0),
            call_timeout: memory_kit::seconds(s.number(&["timeout"]), 60.0, 2.0),
            log_path: oscar_home.join("mnemosyne").join("server.log"),
            path_var: env("PATH").or_else(|| std::env::var("PATH").ok()),
        })
    }

    /// Why this configuration cannot be used, if it cannot. No process is
    /// started.
    pub fn problem(&self) -> Option<(String, String)> {
        if memory_kit::which(&self.command, self.path_var.as_deref()).is_none() {
            return Some((
                format!("the `{}` command was not found", self.command),
                "install mnemosyne with its MCP server (`pipx install 'mnemosyne-memory[mcp,embeddings]'`), \
                 or set `command` in mnemosyne/config.json (or MNEMOSYNE_COMMAND) to its path"
                    .into(),
            ));
        }
        if !matches!(self.default_scope.as_str(), "session" | "global") {
            return Some((
                format!("default_scope '{}' is not a scope", self.default_scope),
                "use global or session".into(),
            ));
        }
        if self.data_dir.exists() && !self.data_dir.is_dir() {
            return Some((
                format!("{} is not a directory", self.data_dir.display()),
                "point data_dir (MNEMOSYNE_DATA_DIR) at mnemosyne's data directory".into(),
            ));
        }
        None
    }

    /// The database file the server will open.
    pub fn database(&self) -> PathBuf {
        match &self.bank {
            Some(bank) => self.data_dir.join("banks").join(bank).join("mnemosyne.db"),
            None => self.data_dir.join("mnemosyne.db"),
        }
    }

    fn key(&self) -> String {
        json!([self.command, self.args, self.env]).to_string()
    }
}

fn expand_home(path: &str, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => home.join(rest),
        _ => PathBuf::from(path),
    }
}

// --- The server connection --------------------------------------------------

struct Live {
    client: McpClient,
    _child: tokio::process::Child,
}

/// One `mnemosyne mcp` process, shared by every provider instance with the
/// same settings in this process. Started on first use.
struct Server {
    cfg: MnemosyneConfig,
    live: tokio::sync::Mutex<Option<Live>>,
}

fn servers() -> &'static std::sync::Mutex<HashMap<String, Arc<Server>>> {
    static SERVERS: OnceLock<std::sync::Mutex<HashMap<String, Arc<Server>>>> = OnceLock::new();
    SERVERS.get_or_init(Default::default)
}

impl Server {
    fn shared(cfg: &MnemosyneConfig) -> Arc<Self> {
        let mut map = servers().lock().unwrap_or_else(|e| e.into_inner());
        map.entry(cfg.key())
            .or_insert_with(|| {
                Arc::new(Server {
                    cfg: cfg.clone(),
                    live: tokio::sync::Mutex::new(None),
                })
            })
            .clone()
    }

    async fn start(&self) -> Result<Live, String> {
        let program = memory_kit::which(&self.cfg.command, self.cfg.path_var.as_deref())
            .ok_or_else(|| format!("the `{}` command was not found", self.cfg.command))?;
        let mut command = tokio::process::Command::new(program);
        command.args(&self.cfg.args).env_clear();
        for key in ["PATH", "HOME", "LANG", "LC_ALL", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if let Some(path) = &self.cfg.path_var {
            command.env("PATH", path);
        }
        command.envs(&self.cfg.env);
        let stderr = self
            .cfg
            .log_path
            .parent()
            .and_then(|dir| std::fs::create_dir_all(dir).ok())
            .and_then(|()| {
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&self.cfg.log_path)
                    .ok()
            })
            .map(std::process::Stdio::from)
            .unwrap_or_else(std::process::Stdio::null);
        command
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(stderr)
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|e| format!("cannot start `{}`: {e}", self.cfg.command))?;
        let stdin = child.stdin.take().ok_or("the server has no stdin")?;
        let stdout = child.stdout.take().ok_or("the server has no stdout")?;
        let client = tokio::time::timeout(
            self.cfg.startup_timeout,
            McpClient::connect("mnemosyne", stdout, stdin),
        )
        .await
        .map_err(|_| {
            format!(
                "the mnemosyne server did not start within {}s (see {})",
                self.cfg.startup_timeout.as_secs(),
                self.cfg.log_path.display()
            )
        })?
        .map_err(|e| {
            format!(
                "the mnemosyne server failed to start: {e} (see {})",
                self.cfg.log_path.display()
            )
        })?;
        Ok(Live {
            client,
            _child: child,
        })
    }

    /// Call one tool and parse its JSON answer. A broken connection is
    /// restarted once.
    async fn call_now(&self, tool: &str, args: &Value) -> Result<Value, String> {
        let mut live = self.live.lock().await;
        for attempt in 0..2 {
            if live.is_none() {
                *live = Some(self.start().await?);
            }
            let Some(link) = live.as_mut() else {
                continue;
            };
            let outcome = tokio::time::timeout(
                self.cfg.call_timeout,
                link.client.call_tool(tool, args.clone()),
            )
            .await;
            match outcome {
                Ok(Ok(text)) => {
                    return Ok(serde_json::from_str(&text).unwrap_or(Value::String(text)));
                }
                Ok(Err(oscar_mcp::McpError::Rpc { message, .. })) => return Err(message),
                // The connection broke (server exited, pipe closed): start
                // a fresh server once.
                Ok(Err(_)) if attempt == 0 => {
                    *live = None;
                }
                Ok(Err(e)) => {
                    *live = None;
                    return Err(e.to_string());
                }
                Err(_) => {
                    *live = None;
                    return Err(format!(
                        "{tool} took longer than {}s",
                        self.cfg.call_timeout.as_secs()
                    ));
                }
            }
        }
        Err("the mnemosyne server keeps failing".into())
    }

    /// [`Server::call_now`] in its own task, waited for at most `wait`: a
    /// caller that gives up never kills a server that is still starting.
    async fn call(
        self: &Arc<Self>,
        tool: &str,
        args: Value,
        wait: Duration,
    ) -> Result<Value, String> {
        let this = self.clone();
        let name = tool.to_string();
        let task = tokio::spawn(async move { this.call_now(&name, &args).await });
        match tokio::time::timeout(wait, task).await {
            Ok(Ok(result)) => result,
            Ok(Err(e)) => Err(format!("mnemosyne call failed: {e}")),
            Err(_) => Err(format!(
                "mnemosyne did not answer within {}s (it may still be starting)",
                wait.as_secs()
            )),
        }
    }
}

// --- The provider -----------------------------------------------------------

pub struct Mnemosyne {
    cfg: MnemosyneConfig,
    server: Arc<Server>,
    turns: AtomicU64,
}

/// How long a recall may wait for the server (the agent allows 10s).
const RECALL_WAIT: Duration = Duration::from_secs(8);
const PREFETCH_TOP_K: usize = 5;

impl Mnemosyne {
    pub fn new(cfg: MnemosyneConfig) -> Self {
        let server = Server::shared(&cfg);
        Self {
            cfg,
            server,
            turns: AtomicU64::new(0),
        }
    }

    pub fn config(&self) -> &MnemosyneConfig {
        &self.cfg
    }

    /// Call a tool on the server (waiting as long as a background save may).
    pub async fn call(&self, tool: &str, args: Value) -> Result<Value, String> {
        let wait = self.cfg.startup_timeout + self.cfg.call_timeout;
        self.server.call(tool, args, wait).await
    }

    async fn remember(
        &self,
        content: String,
        importance: f64,
        session: Option<&str>,
    ) -> Result<(), String> {
        let mut body = json!({
            "content": content,
            "source": "conversation",
            "importance": importance,
            "scope": self.cfg.default_scope,
            "extract_entities": true,
        });
        if let Some(session) = session {
            body["metadata"] = json!({"session_id": session, "client": "oscar"});
        }
        let answer = self.call("mnemosyne_remember", body).await?;
        match answer.get("error").and_then(Value::as_str) {
            Some(e) => Err(e.to_string()),
            None => Ok(()),
        }
    }
}

fn rows(answer: &Value) -> Vec<Value> {
    answer
        .get("results")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

#[async_trait]
impl MemoryProvider for Mnemosyne {
    fn name(&self) -> &str {
        "mnemosyne"
    }

    fn system_prompt_block(&self) -> String {
        let has = |t: &str| self.cfg.tools.iter().any(|x| x == t);
        let mut lines = vec![
            "# Mnemosyne Memory".to_string(),
            "Active: local long-term memory (SQLite, hybrid vector + keyword recall), shared with \
             other agents that use the same Mnemosyne database."
                .to_string(),
        ];
        if self.cfg.auto_recall {
            lines.push(
                "When a `## Mnemosyne Context` block comes with a message, read it first; if it \
                 answers the question, answer directly."
                    .into(),
            );
        }
        let mut guide = Vec::new();
        if has("mnemosyne_recall") {
            guide.push("mnemosyne_recall to look up facts and preferences before asking the user to repeat them");
        }
        if has("mnemosyne_remember") {
            guide.push("mnemosyne_remember for ordinary durable facts, preferences and decisions (short, declarative)");
        }
        if has("mnemosyne_remember_canonical") {
            guide.push("mnemosyne_remember_canonical for single-source-of-truth profile slots");
        }
        if has("mnemosyne_triple_add") {
            guide.push(
                "mnemosyne_triple_add for subject-predicate-object facts that change over time",
            );
        }
        if has("mnemosyne_update") || has("mnemosyne_invalidate") || has("mnemosyne_forget") {
            guide.push("mnemosyne_update / mnemosyne_invalidate / mnemosyne_forget to correct or retire stale memories");
        }
        if has("mnemosyne_scratchpad_write") {
            guide.push("mnemosyne_scratchpad_* for temporary working notes");
        }
        if !guide.is_empty() {
            lines.push(format!("Use {}.", guide.join("; ")));
            lines.push("Do not store one-off task progress.".into());
        }
        lines.join("\n")
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        if !self.cfg.auto_recall {
            return Ok(Recall::default());
        }
        let query = clip(query.trim(), 2000);
        if query.is_empty() {
            return Ok(Recall::default());
        }
        let answer = self
            .server
            .call(
                "mnemosyne_recall",
                json!({
                    "query": query,
                    "limit": (PREFETCH_TOP_K * 2).max(16),
                    "temporal_weight": 0.2,
                    "temporal_halflife": 48,
                }),
                RECALL_WAIT,
            )
            .await?;
        let gate = Gate {
            min_tokens: self.cfg.min_distinctive_tokens,
            coverage: self.cfg.min_query_coverage,
        };
        let mut picked: Vec<Pick> = rows(&answer)
            .iter()
            .filter_map(|r| gate.admit(&query, r, ""))
            .collect();
        // Canonical slots and the shared surface are extras: their failure
        // does not cost the turn its recall.
        if let Ok(canon) = self
            .server
            .call(
                "mnemosyne_recall_canonical",
                json!({"query": query, "limit": 3}),
                Duration::from_secs(3),
            )
            .await
        {
            picked.extend(
                rows(&canon)
                    .iter()
                    .filter_map(|r| gate.admit_canonical(&query, r)),
            );
        }
        if self.cfg.shared_surface_read
            && let Ok(shared) = self
                .server
                .call(
                    "mnemosyne_shared_recall",
                    json!({"query": query, "limit": 5}),
                    Duration::from_secs(3),
                )
                .await
        {
            picked.extend(
                rows(&shared)
                    .iter()
                    .filter_map(|r| gate.admit(&query, r, " [shared]")),
            );
        }
        picked.sort_by(|a, b| b.rank.total_cmp(&a.rank));
        let picked = dedup(picked);
        let picked: Vec<Pick> = picked.into_iter().take(PREFETCH_TOP_K).collect();
        if picked.is_empty() {
            return Ok(Recall::default());
        }
        let mut lines = vec!["## Mnemosyne Context".to_string()];
        for p in &picked {
            let content = if self.cfg.content_chars > 0 {
                memory_kit::clip_words(&p.content, self.cfg.content_chars)
            } else {
                p.content.clone()
            };
            lines.push(format!("  {} {}", p.label, one_line(&content)));
        }
        Ok(Recall {
            text: lines.join("\n"),
            items: picked.len(),
        })
    }

    fn saves_exchanges(&self) -> bool {
        !self.cfg.sync_roles.is_empty()
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        let roles = &self.cfg.sync_roles;
        let user = user.trim();
        let assistant = assistant.trim();
        let mut result = Ok(());
        if roles.iter().any(|r| r == "user") && user.chars().count() > 5 {
            let text = format!("[USER] {}", clip(user, self.cfg.user_limit));
            result = self.remember(text, 0.5, session).await;
        }
        if roles.iter().any(|r| r == "assistant") && assistant.chars().count() > 10 {
            let text = format!("[ASSISTANT] {}", clip(assistant, self.cfg.assistant_limit));
            let saved = self.remember(text, 0.15, session).await;
            if result.is_ok() {
                result = saved;
            }
        }
        let turn = self.turns.fetch_add(1, Ordering::Relaxed) + 1;
        if self.cfg.auto_sleep && turn.is_multiple_of(self.cfg.sleep_threshold) {
            let _ = self.call("mnemosyne_sleep", json!({})).await;
        }
        result
    }
}

#[async_trait]
impl ExternalMemory for Mnemosyne {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        self.cfg
            .tools
            .iter()
            .filter_map(|name| spec_for(name))
            .map(|(name, description, parameters, required)| {
                let me = self.clone();
                let required: Vec<&'static str> = required.to_vec();
                tool(name, description, parameters, move |args: Value| {
                    let me = me.clone();
                    let required = required.clone();
                    async move {
                        for key in &required {
                            if args.get(*key).is_none_or(Value::is_null) {
                                return Err(oscar_core::ToolError::InvalidArgs {
                                    tool: name.into(),
                                    message: format!("missing '{key}'"),
                                });
                            }
                        }
                        let args = if args.is_object() { args } else { json!({}) };
                        Ok(json_result(name, me.call(name, args).await))
                    }
                })
            })
            .collect()
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        let db = c.database();
        let db_state = if db.is_file() {
            "existing database"
        } else {
            "no database yet (created on first write)"
        };
        let roles = if c.sync_roles.is_empty() {
            "saves no turns".to_string()
        } else {
            format!("saves {} messages", c.sync_roles.join(" and "))
        };
        let skipped = if c.skipped_tools.is_empty() {
            String::new()
        } else {
            format!("; skipped tools: {}", c.skipped_tools.join(", "))
        };
        format!(
            "mnemosyne: `{} {}` (MCP over stdio), {} {} ({db_state}), scope {}, {roles}, {} tools{skipped} (settings from {})",
            c.command,
            c.args.join(" "),
            if c.bank.is_some() { "bank" } else { "database" },
            match &c.bank {
                Some(b) => format!("{b} at {}", db.display()),
                None => db.display().to_string(),
            },
            c.default_scope,
            c.tools.len(),
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        let answer = self.call("mnemosyne_stats", json!({})).await?;
        let stats = answer.get("stats").unwrap_or(&answer);
        let total = stats
            .get("total_memories")
            .and_then(Value::as_u64)
            .map(|n| format!(", {n} memories"))
            .unwrap_or_default();
        Ok(format!("`{}` answered{total}", self.cfg.command))
    }
}

// --- Prefetch filtering -----------------------------------------------------
//
// Silent injection is stricter than an explicit search: a memory must share
// several distinctive words with the message and cover a fair part of it,
// raw transcript rows need a stronger match than distilled facts, and the
// assistant's own earlier words are never injected.

const STOPWORDS: &[&str] = &[
    "a", "an", "and", "are", "as", "be", "but", "by", "do", "for", "go", "hi", "how", "i", "if",
    "in", "is", "it", "me", "my", "no", "of", "ok", "on", "or", "so", "the", "to", "u", "we",
    "what", "why", "yes", "you", "about", "after", "before", "because", "could", "from", "have",
    "into", "like", "more", "need", "needs", "than", "them", "they", "want", "wants", "when",
    "where", "which", "while", "would", "yourself",
];

/// Words that say nothing about the topic on their own.
const GENERIC: &[&str] = &[
    "user",
    "owner",
    "assistant",
    "agent",
    "system",
    "profile",
    "identity",
    "default",
    "preference",
    "preferences",
    "recommendation",
    "recommendations",
];

const DISTILLED: &[&str] = &[
    "preference",
    "correction",
    "fact",
    "identity",
    "insight",
    "sleep_consolidation",
];

fn is_cjk(c: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&c)
        || ('\u{3040}'..='\u{30ff}').contains(&c)
        || ('\u{ac00}'..='\u{d7af}').contains(&c)
}

fn strip_role(content: &str) -> &str {
    let c = content.trim();
    for prefix in ["[USER]", "[ASSISTANT]", "[IDENTITY]"] {
        // `get`: a memory that starts with a multi-byte character (`Oscar’s`)
        // has no character boundary at the prefix's length.
        if let Some(head) = c.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
        {
            return c[prefix.len()..].trim();
        }
    }
    c
}

/// Distinctive words of a text (lower-cased; CJK characters count singly).
pub fn tokens(content: &str) -> HashSet<String> {
    let text = strip_role(content).to_lowercase();
    let mut out: HashSet<String> = text
        .chars()
        .filter(|c| is_cjk(*c))
        .map(String::from)
        .collect();
    let mut current = String::new();
    let flush = |word: &mut String, out: &mut HashSet<String>| {
        let w = word.trim_matches(|c: char| ".,;!?()[]{}\"'“”’‘:/-".contains(c));
        if w.chars().count() > 2 && !STOPWORDS.contains(&w) {
            out.insert(w.to_string());
        }
        word.clear();
    };
    for c in text.chars() {
        let starts = c.is_alphanumeric();
        let continues = c.is_alphanumeric() || "_./:-".contains(c);
        if current.is_empty() {
            if starts {
                current.push(c);
            }
        } else if continues {
            current.push(c);
        } else {
            flush(&mut current, &mut out);
        }
    }
    flush(&mut current, &mut out);
    out
}

struct Gate {
    min_tokens: usize,
    coverage: f64,
}

struct Pick {
    label: String,
    content: String,
    rank: f64,
}

fn num(row: &Value, key: &str) -> f64 {
    row.get(key).and_then(Value::as_f64).unwrap_or(0.0)
}

impl Gate {
    fn lexical(&self, query: &str, content: &str) -> bool {
        let q: HashSet<String> = tokens(query)
            .into_iter()
            .filter(|t| !GENERIC.contains(&t.as_str()))
            .collect();
        let overlap = q.intersection(&tokens(content)).count();
        overlap >= self.min_tokens && overlap as f64 / q.len().max(1) as f64 >= self.coverage
    }

    /// A working/episodic memory row, if it is worth injecting.
    fn admit(&self, query: &str, row: &Value, tag: &str) -> Option<Pick> {
        let content = row.get("content").and_then(Value::as_str)?.trim();
        let upper = content.to_uppercase();
        let words = content.split_whitespace().count();
        if content.is_empty()
            || (words <= 1
                && (content.chars().count() <= 8
                    || STOPWORDS.contains(&content.to_lowercase().as_str())))
            || upper.starts_with("[ASSISTANT]")
        {
            return None;
        }
        let source = row
            .get("source")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let raw = source == "conversation"
            || upper.starts_with("[USER]")
            || upper.starts_with("[IDENTITY]");
        let mut quality = 1.0;
        if DISTILLED.contains(&source.as_str()) {
            quality *= 1.12;
        }
        if source == "conversation" {
            quality *= 0.72;
        }
        if upper.starts_with("[USER]") {
            quality *= 0.68;
        } else if upper.starts_with("[IDENTITY]") {
            quality *= 0.80;
        }
        if !self.lexical(query, content) {
            return None;
        }
        let voices = row.get("voice_scores").and_then(Value::as_object);
        let polyphonic = voices.is_some_and(|v| {
            ["vector", "graph", "fact", "temporal"]
                .iter()
                .any(|k| v.contains_key(*k))
        });
        let mut signal = num(row, "keyword_score")
            .max(num(row, "fts_score"))
            .max(num(row, "dense_score"));
        if polyphonic {
            signal = voices
                .map(|v| v.values().filter_map(Value::as_f64).fold(0.0, f64::max))
                .unwrap_or(signal);
        }
        if row.get("fact_match").and_then(Value::as_bool) == Some(true)
            || row.get("entity_match").and_then(Value::as_bool) == Some(true)
        {
            signal = signal.max(0.20);
        }
        let score = num(row, "score");
        let importance = num(row, "importance").clamp(0.0, 1.0);
        if !polyphonic {
            if signal < if raw { 0.18 } else { 0.08 } {
                return None;
            }
            if score < 0.20 && importance < 0.65 {
                return None;
            }
        }
        let when = row
            .get("timestamp")
            .and_then(Value::as_str)
            .map(|t| t.chars().take(16).collect::<String>())
            .unwrap_or_default();
        let trust = row
            .get("trust_tier")
            .and_then(Value::as_str)
            .unwrap_or("STATED");
        let source_note = if source.is_empty() || source == "conversation" {
            String::new()
        } else {
            format!(", source {source}")
        };
        let trust_note = if trust == "STATED" {
            String::new()
        } else {
            format!(" [{trust}]")
        };
        Some(Pick {
            label: format!("[{when}] (importance {importance:.2}{source_note}){trust_note}{tag}"),
            content: content.to_string(),
            rank: (score * 0.65 + signal * 0.35 + importance * 0.05) * quality,
        })
    }

    /// A canonical profile slot, if it matches the message.
    fn admit_canonical(&self, query: &str, row: &Value) -> Option<Pick> {
        let body = row.get("body").and_then(Value::as_str)?.trim();
        let category = row.get("category").and_then(Value::as_str).unwrap_or("");
        let name = row.get("name").and_then(Value::as_str).unwrap_or("");
        if body.is_empty() || !self.lexical(query, &format!("{category} {name} {body}")) {
            return None;
        }
        Some(Pick {
            label: format!("[canonical {category}/{name}]"),
            content: body.to_string(),
            rank: 1.0 + num(row, "confidence").min(1.0) * 0.1,
        })
    }
}

/// Drop near-duplicates (by shared words), keeping the better-ranked one.
fn dedup(picks: Vec<Pick>) -> Vec<Pick> {
    let mut kept: Vec<(Pick, HashSet<String>)> = Vec::new();
    for p in picks {
        let t = tokens(&p.content);
        if t.is_empty() {
            continue;
        }
        let duplicate = kept.iter().any(|(_, other)| {
            let overlap = t.intersection(other).count();
            if overlap == 0 {
                return false;
            }
            let union = t.union(other).count().max(1);
            let smaller = t.len().min(other.len()).max(1);
            overlap as f64 / union as f64 >= 0.72 || overlap as f64 / smaller as f64 >= 0.86
        });
        if !duplicate {
            kept.push((p, t));
        }
    }
    kept.into_iter().map(|(p, _)| p).collect()
}

// --- Tool specs ---------------------------------------------------------------
//
// Parameter names follow mnemosyne's published MCP tool schema; the server
// validates and applies them.

type Spec = (&'static str, &'static str, Value, &'static [&'static str]);

/// Every tool Oscar can offer, in registration order.
const OFFERED: &[&str] = &[
    "mnemosyne_remember",
    "mnemosyne_recall",
    "mnemosyne_get",
    "mnemosyne_update",
    "mnemosyne_forget",
    "mnemosyne_invalidate",
    "mnemosyne_validate",
    "mnemosyne_stats",
    "mnemosyne_sleep",
    "mnemosyne_batch",
    "mnemosyne_remember_canonical",
    "mnemosyne_recall_canonical",
    "mnemosyne_forget_canonical",
    "mnemosyne_triple_add",
    "mnemosyne_triple_query",
    "mnemosyne_graph_query",
    "mnemosyne_graph_link",
    "mnemosyne_scratchpad_write",
    "mnemosyne_scratchpad_read",
    "mnemosyne_scratchpad_clear",
    "mnemosyne_shared_remember",
    "mnemosyne_shared_recall",
    "mnemosyne_shared_forget",
    "mnemosyne_shared_stats",
    "mnemosyne_diagnose",
];

fn s(description: &str) -> Value {
    json!({"type": "string", "description": description})
}
fn n(description: &str) -> Value {
    json!({"type": "number", "description": description})
}
fn i(description: &str) -> Value {
    json!({"type": "integer", "description": description})
}
fn b(description: &str) -> Value {
    json!({"type": "boolean", "description": description})
}

fn spec_for(name: &str) -> Option<Spec> {
    let id = || s("Memory id (from a recall or get result).");
    Some(match name {
        "mnemosyne_remember" => (
            "mnemosyne_remember",
            "Store a durable memory: a fact, preference, decision or insight. Keep it short and declarative.",
            params(
                json!({
                    "content": s("The memory text."),
                    "importance": n("0 to 1 (default 0.5); higher survives consolidation longer."),
                    "source": s("Where it came from, e.g. 'preference', 'fact', 'correction', 'insight'."),
                    "scope": {"type": "string", "enum": ["session", "global"], "description": "'global' is visible to every session; defaults to the configured scope."},
                    "valid_until": s("Optional expiry (ISO-8601)."),
                    "extract_entities": b("Extract named entities for fuzzy recall."),
                    "extract": b("Extract structured facts with mnemosyne's model, if one is configured."),
                    "metadata": {"type": "object", "description": "Optional extra fields."},
                    "veracity": s("How sure: stated, inferred, tool, imported or unknown."),
                }),
                &["content"],
            ),
            &["content"],
        ),
        "mnemosyne_recall" => (
            "mnemosyne_recall",
            "Search long-term memory (vector similarity + full text + importance). Returns ranked memories with ids and scores.",
            params(
                json!({
                    "query": s("What to look for."),
                    "limit": i("How many results (default 5)."),
                    "temporal_weight": n("0 to 1: how much to favour recent memories (default 0)."),
                    "query_time": s("Rank as of this time (ISO-8601)."),
                    "temporal_halflife": n("Hours for the recency boost to halve (default 24)."),
                    "vec_weight": n("Override the vector weight."),
                    "fts_weight": n("Override the full-text weight."),
                    "importance_weight": n("Override the importance weight."),
                    "explain": b("Include how each score was made."),
                }),
                &["query"],
            ),
            &["query"],
        ),
        "mnemosyne_get" => (
            "mnemosyne_get",
            "Fetch one memory by id.",
            params(json!({"memory_id": id()}), &["memory_id"]),
            &["memory_id"],
        ),
        "mnemosyne_update" => (
            "mnemosyne_update",
            "Change the text or importance of a memory by id (use it to correct a fact in place).",
            params(
                json!({"memory_id": id(), "content": s("New text."), "importance": n("New importance, 0 to 1.")}),
                &["memory_id"],
            ),
            &["memory_id"],
        ),
        "mnemosyne_forget" => (
            "mnemosyne_forget",
            "Delete a memory by id.",
            params(json!({"memory_id": id()}), &["memory_id"]),
            &["memory_id"],
        ),
        "mnemosyne_invalidate" => (
            "mnemosyne_invalidate",
            "Mark a memory as superseded (kept for history, no longer recalled as current), optionally naming its replacement.",
            params(
                json!({"memory_id": id(), "replacement_id": s("Id of the memory that replaces it.")}),
                &["memory_id"],
            ),
            &["memory_id"],
        ),
        "mnemosyne_validate" => (
            "mnemosyne_validate",
            "Attest, rewrite, invalidate or delete a memory, recording who validated it.",
            params(
                json!({
                    "memory_id": id(),
                    "action": {"type": "string", "enum": ["attest", "update", "invalidate", "delete"], "description": "What to do."},
                    "validator": s("Who validates (default: this agent)."),
                    "new_content": s("Replacement text for action 'update'."),
                    "note": s("Why."),
                    "store": {"type": "string", "enum": ["private", "surface"], "description": "Private memory (default) or the shared surface."},
                }),
                &["memory_id", "action"],
            ),
            &["memory_id", "action"],
        ),
        "mnemosyne_stats" => (
            "mnemosyne_stats",
            "Memory statistics: working and episodic counts, tiers, database path.",
            params(json!({}), &[]),
            &[],
        ),
        "mnemosyne_sleep" => (
            "mnemosyne_sleep",
            "Run consolidation: compress old working memories into episodic summaries.",
            params(
                json!({
                    "all_sessions": b("Consolidate across inactive sessions too."),
                    "dry_run": b("Report what would happen without writing."),
                    "force": b("Ignore the age threshold."),
                }),
                &[],
            ),
            &[],
        ),
        "mnemosyne_batch" => (
            "mnemosyne_batch",
            "Apply up to 50 remember/update/forget/invalidate operations atomically (all or nothing).",
            params(
                json!({
                    "operations": {
                        "type": "array",
                        "maxItems": 50,
                        "description": "Ordered operations. Each has 'action' (remember, update, forget, invalidate) and the fields that action uses: content, memory_id, importance, source, scope, valid_until, metadata, veracity, replacement_id.",
                        "items": {"type": "object", "properties": {"action": {"type": "string", "enum": ["remember", "update", "forget", "invalidate"]}}, "required": ["action"]}
                    },
                    "dry_run": b("Validate only."),
                }),
                &["operations"],
            ),
            &["operations"],
        ),
        "mnemosyne_remember_canonical" => (
            "mnemosyne_remember_canonical",
            "Set a canonical slot: one current value per category/name (e.g. identity/name, profile/timezone). A new value replaces the old one, which stays in history.",
            params(
                json!({
                    "category": s("Slot category, e.g. 'identity' or 'profile'."),
                    "name": s("Slot name within the category."),
                    "body": s("The value."),
                    "source": s("Where it came from."),
                    "confidence": n("0 to 1 (default 1)."),
                }),
                &["category", "name", "body"],
            ),
            &["category", "name", "body"],
        ),
        "mnemosyne_recall_canonical" => (
            "mnemosyne_recall_canonical",
            "Read canonical slots: one slot (category + name, optionally with history), a category, or a search by query.",
            params(
                json!({
                    "category": s("Slot category."),
                    "name": s("Slot name."),
                    "query": s("Search the slots instead."),
                    "include_history": b("Include earlier values of the slot."),
                    "limit": i("How many results (default 10)."),
                }),
                &[],
            ),
            &[],
        ),
        "mnemosyne_forget_canonical" => (
            "mnemosyne_forget_canonical",
            "Retire a canonical slot (its history is kept).",
            params(
                json!({"category": s("Slot category."), "name": s("Slot name.")}),
                &["category", "name"],
            ),
            &["category", "name"],
        ),
        "mnemosyne_triple_add" => (
            "mnemosyne_triple_add",
            "Add a fact to the temporal knowledge graph as (subject, predicate, object), e.g. ('user', 'prefers', 'neovim'). By default it replaces an earlier fact with the same subject and predicate; set supersede=false for facts that coexist.",
            params(
                json!({
                    "subject": s("Subject."),
                    "predicate": s("Relation."),
                    "object": s("Object."),
                    "valid_from": s("When it became true (ISO-8601)."),
                    "valid_until": s("When it stops being true (ISO-8601)."),
                    "source": s("Where it came from."),
                    "confidence": n("0 to 1 (default 1)."),
                    "supersede": b("Replace earlier facts with this subject and predicate (default true)."),
                }),
                &["subject", "predicate", "object"],
            ),
            &["subject", "predicate", "object"],
        ),
        "mnemosyne_triple_query" => (
            "mnemosyne_triple_query",
            "Query the knowledge graph by subject, predicate and/or object; as_of reads the facts valid at a past date.",
            params(
                json!({
                    "subject": s("Subject (case-insensitive)."),
                    "predicate": s("Relation."),
                    "object": s("Object."),
                    "as_of": s("Date (ISO-8601)."),
                }),
                &[],
            ),
            &[],
        ),
        "mnemosyne_graph_query" => (
            "mnemosyne_graph_query",
            "Walk the links between memories, starting from one memory.",
            params(
                json!({
                    "seed_memory_id": s("Memory to start from."),
                    "max_hops": i("How far to walk (default 2)."),
                    "edge_type": s("Only follow this relationship."),
                    "min_weight": n("Ignore weaker links."),
                }),
                &["seed_memory_id"],
            ),
            &["seed_memory_id"],
        ),
        "mnemosyne_graph_link" => (
            "mnemosyne_graph_link",
            "Link two memories with a named relationship.",
            params(
                json!({
                    "source_id": s("From memory id."),
                    "target_id": s("To memory id."),
                    "relationship": s("Relationship name, e.g. 'causes', 'supports', 'part_of'."),
                    "weight": n("Strength, 0 to 1 (default 0.5)."),
                }),
                &["source_id", "target_id", "relationship"],
            ),
            &["source_id", "target_id", "relationship"],
        ),
        "mnemosyne_scratchpad_write" => (
            "mnemosyne_scratchpad_write",
            "Write a temporary working note to the scratchpad.",
            params(json!({"content": s("The note.")}), &["content"]),
            &["content"],
        ),
        "mnemosyne_scratchpad_read" => (
            "mnemosyne_scratchpad_read",
            "Read the scratchpad notes.",
            params(json!({}), &[]),
            &[],
        ),
        "mnemosyne_scratchpad_clear" => (
            "mnemosyne_scratchpad_clear",
            "Clear the scratchpad.",
            params(json!({}), &[]),
            &[],
        ),
        "mnemosyne_shared_remember" => (
            "mnemosyne_shared_remember",
            "Store compact metadata on the surface shared with other agents (stable user, system or workflow facts only, never conversation).",
            params(
                json!({
                    "content": s("The fact."),
                    "kind": s("Kind of fact (default 'meta')."),
                    "importance": n("0 to 1 (default 0.8)."),
                    "veracity": s("stated, inferred, tool, imported or unknown."),
                    "metadata": {"type": "object", "description": "Optional extra fields."},
                }),
                &["content"],
            ),
            &["content"],
        ),
        "mnemosyne_shared_recall" => (
            "mnemosyne_shared_recall",
            "Search only the surface shared with other agents.",
            params(
                json!({"query": s("What to look for."), "limit": i("How many results (default 5).")}),
                &["query"],
            ),
            &["query"],
        ),
        "mnemosyne_shared_forget" => (
            "mnemosyne_shared_forget",
            "Delete one shared-surface memory by id.",
            params(json!({"memory_id": id()}), &["memory_id"]),
            &["memory_id"],
        ),
        "mnemosyne_shared_stats" => (
            "mnemosyne_shared_stats",
            "Shared surface location and counts.",
            params(json!({}), &[]),
            &[],
        ),
        "mnemosyne_diagnose" => (
            "mnemosyne_diagnose",
            "Health report for the memory database (no personal content).",
            params(
                json!({
                    "repair_vec_working": b("Rebuild missing vector index rows."),
                    "dry_run": b("Report what a repair would do."),
                }),
                &[],
            ),
            &[],
        ),
        _ => return None,
    })
}

#[cfg(test)]
mod utf8_tests {
    use super::*;

    #[test]
    fn a_memory_starting_with_a_multi_byte_character_is_read() {
        // `Oscar’s`: the apostrophe spans bytes 5 to 7, inside `[USER]`'s
        // length; this used to abort the process.
        for text in [
            "Oscar’s test note about the brief.",
            "é",
            "日本語のメモ",
            "[USER] Oscar’s",
        ] {
            let _ = tokens(text);
        }
        assert_eq!(strip_role("Oscar’s note"), "Oscar’s note");
        assert_eq!(strip_role("[user] Oscar’s note"), "Oscar’s note");
        assert!(tokens("Oscar’s test note about the brief.").contains("brief"));
    }
}

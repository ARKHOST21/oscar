//! ByteRover (optional external memory provider).
//!
//! ByteRover keeps a hierarchical knowledge tree, local first with optional
//! cloud sync. Oscar drives its `brv` command line tool (installed with
//! `npm install -g byterover-cli`); nothing else is needed.
//!
//! Active only when `memory_provider = "byterover"` and `brv` is found (on
//! `PATH`, in `~/.brv-cli/bin`, `/usr/local/bin` or `~/.npm-global/bin`, or
//! at `command`). Settings: `$OSCAR_HOME/byterover/config.json`
//! (`auto_extract`, `command`, `cwd`), and `BRV_API_KEY` (optional, cloud
//! sync) from the environment or `credentials.env`. The knowledge tree lives
//! in `$OSCAR_HOME/byterover/` unless `cwd` says otherwise.
//!
//! Before a turn: `brv query` with the message. After: `brv curate` with the
//! exchange (when `auto_extract` is on and the message is not trivial).

#![forbid(unsafe_code)]

use crate::memory_kit::{self, ExternalMemory, Settings, arg, clip, env_var, params, tool};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Tool, ToolOutput};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

const QUERY_TIMEOUT: Duration = Duration::from_secs(10);
const CURATE_TIMEOUT: Duration = Duration::from_secs(120);
const STATUS_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_QUERY_CHARS: usize = 10;
const MIN_OUTPUT_CHARS: usize = 20;

/// Passed to `brv` when set, with every `BRV_*` variable.
const PASS_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
    "HTTPS_PROXY",
    "HTTP_PROXY",
    "NO_PROXY",
];

#[derive(Clone)]
pub struct ByteRoverConfig {
    pub source: String,
    /// The `brv` executable, when found.
    pub command: Option<PathBuf>,
    /// What was asked for (`brv` or the configured path), for messages.
    pub wanted: String,
    pub cwd: PathBuf,
    pub auto_extract: bool,
    pub cloud_key: bool,
    pub env: BTreeMap<String, String>,
}

impl std::fmt::Debug for ByteRoverConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ByteRoverConfig")
            .field("source", &self.source)
            .field("command", &self.command)
            .field("cwd", &self.cwd)
            .field("auto_extract", &self.auto_extract)
            .field("cloud_key", &self.cloud_key)
            .finish_non_exhaustive()
    }
}

impl ByteRoverConfig {
    /// ByteRover needs no settings: this always yields a configuration
    /// unless the config file is broken. `user_home` is `$HOME`.
    pub fn load(
        oscar_home: &Path,
        user_home: Option<&Path>,
        get: memory_kit::Env<'_>,
    ) -> Result<Self, String> {
        let file = oscar_home.join("byterover").join("config.json");
        let (s, source) = match memory_kit::first_config(std::slice::from_ref(&file))? {
            Some((map, path)) => (Settings::new(map), path.display().to_string()),
            None => (Settings::new(Map::new()), "defaults".to_string()),
        };
        let env = |name: &str| env_var(get, name);
        let path_var = env("PATH").or_else(|| std::env::var("PATH").ok());
        let wanted = s.str(&["command"]).unwrap_or_else(|| "brv".into());
        let command = memory_kit::which(&wanted, path_var.as_deref()).or_else(|| {
            if wanted != "brv" {
                return None;
            }
            let mut candidates = vec![PathBuf::from("/usr/local/bin/brv")];
            if let Some(home) = user_home {
                candidates.insert(0, home.join(".brv-cli/bin/brv"));
                candidates.push(home.join(".npm-global/bin/brv"));
            }
            candidates
                .into_iter()
                .find(|c| memory_kit::which(&c.display().to_string(), None).is_some())
        });
        let mut child_env = BTreeMap::new();
        for name in PASS_ENV {
            if let Some(v) = env(name).or_else(|| std::env::var(name).ok()) {
                child_env.insert(name.to_string(), v);
            }
        }
        for (k, v) in std::env::vars() {
            if k.starts_with("BRV_") && !v.trim().is_empty() {
                child_env.insert(k, v);
            }
        }
        if let Some(key) = env("BRV_API_KEY") {
            child_env.insert("BRV_API_KEY".into(), key);
        }
        if let Some(extra) = s.object("env") {
            for (k, v) in extra {
                if let Some(v) = v.as_str() {
                    child_env.insert(k.clone(), v.to_string());
                }
            }
        }
        if let Some(dir) = command.as_ref().and_then(|c| c.parent()) {
            let path = child_env.get("PATH").cloned().unwrap_or_default();
            child_env.insert(
                "PATH".into(),
                if path.is_empty() {
                    dir.display().to_string()
                } else {
                    format!("{}:{path}", dir.display())
                },
            );
        }
        Ok(Self {
            source,
            cloud_key: child_env.contains_key("BRV_API_KEY"),
            command,
            wanted,
            cwd: s
                .str(&["cwd"])
                .map(PathBuf::from)
                .unwrap_or_else(|| oscar_home.join("byterover")),
            auto_extract: s.flag("auto_extract", true),
            env: child_env,
        })
    }

    /// Why ByteRover cannot be used, if it cannot. Nothing is started.
    pub fn problem(&self) -> Option<(String, String)> {
        self.command.is_none().then(|| {
            (
                format!("the `{}` command was not found", self.wanted),
                "install ByteRover (`npm install -g byterover-cli`), or set `command` in \
                 byterover/config.json to its path"
                    .into(),
            )
        })
    }
}

pub struct ByteRover {
    cfg: ByteRoverConfig,
}

impl ByteRover {
    pub fn new(cfg: ByteRoverConfig) -> Self {
        Self { cfg }
    }

    pub fn config(&self) -> &ByteRoverConfig {
        &self.cfg
    }

    /// Run `brv <args>` in the knowledge tree's directory; its stdout on
    /// success, its stderr (or stdout) as the error otherwise.
    pub async fn run(&self, args: &[&str], limit: Duration) -> Result<String, String> {
        let program = self
            .cfg
            .command
            .clone()
            .ok_or_else(|| format!("the `{}` command was not found", self.cfg.wanted))?;
        std::fs::create_dir_all(&self.cfg.cwd)
            .map_err(|e| format!("cannot create {}: {e}", self.cfg.cwd.display()))?;
        let mut command = tokio::process::Command::new(program);
        command
            .args(args)
            .current_dir(&self.cfg.cwd)
            .env_clear()
            .envs(&self.cfg.env)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let output = tokio::time::timeout(limit, command.output())
            .await
            .map_err(|_| format!("brv timed out after {}s", limit.as_secs()))?
            .map_err(|e| format!("cannot run brv: {e}"))?;
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if output.status.success() {
            Ok(stdout)
        } else if !stderr.is_empty() {
            Err(clip(&stderr, 500))
        } else if !stdout.is_empty() {
            Err(clip(&stdout, 500))
        } else {
            Err(format!("brv exited with {}", output.status))
        }
    }

    async fn query(&self, query: &str) -> Result<String, String> {
        let q = clip(query.trim(), 5000);
        self.run(&["query", "--", &q], QUERY_TIMEOUT).await
    }

    async fn curate(&self, content: &str) -> Result<String, String> {
        self.run(&["curate", "--", content], CURATE_TIMEOUT).await
    }
}

#[async_trait]
impl MemoryProvider for ByteRover {
    fn name(&self) -> &str {
        "byterover"
    }

    fn system_prompt_block(&self) -> String {
        "# ByteRover Memory\nActive: a persistent, hierarchical knowledge tree.\nUse brv_query \
         to search what was learned before, brv_curate to keep important facts and decisions, \
         brv_status to check its state."
            .into()
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        if query.trim().chars().count() < MIN_QUERY_CHARS {
            return Ok(Recall::default());
        }
        let output = self.query(query).await?;
        if output.chars().count() <= MIN_OUTPUT_CHARS {
            return Ok(Recall::default());
        }
        Ok(Recall {
            text: format!("## ByteRover Context\n{output}"),
            items: 0,
        })
    }

    fn saves_exchanges(&self) -> bool {
        self.cfg.auto_extract
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        _session: Option<&str>,
    ) -> Result<(), String> {
        if !self.cfg.auto_extract || user.trim().chars().count() < MIN_QUERY_CHARS {
            return Ok(());
        }
        let content = format!(
            "User: {}\nAssistant: {}",
            clip(user, 2000),
            clip(assistant, 2000)
        );
        self.curate(&content).await.map(|_| ())
    }
}

#[async_trait]
impl ExternalMemory for ByteRover {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let (query, curate, status) = (self.clone(), self.clone(), self);
        vec![
            tool(
                "brv_query",
                "Search ByteRover's knowledge tree for context from earlier sessions: memories, \
                 project knowledge, decisions and patterns.",
                params(
                    json!({"query": {"type": "string", "description": "What to search for."}}),
                    &["query"],
                ),
                move |args: Value| {
                    let b = query.clone();
                    async move {
                        let q = arg("brv_query", &args, "query")?;
                        Ok(match b.query(&q).await {
                            Ok(out) if out.chars().count() <= MIN_OUTPUT_CHARS => {
                                ToolOutput::ok("No relevant memories found.")
                            }
                            Ok(out) if out.chars().count() > 8000 => {
                                ToolOutput::ok(format!("{}\n\n[... truncated]", clip(&out, 8000)))
                            }
                            Ok(out) => ToolOutput::ok(out),
                            Err(e) => ToolOutput::error(format!("Query failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "brv_curate",
                "Keep important information in ByteRover's knowledge tree (decisions, fixes, \
                 preferences, project patterns); ByteRover files it in the right place.",
                params(
                    json!({"content": {"type": "string", "description": "The information to remember."}}),
                    &["content"],
                ),
                move |args: Value| {
                    let b = curate.clone();
                    async move {
                        let content = arg("brv_curate", &args, "content")?;
                        Ok(match b.curate(&content).await {
                            Ok(_) => ToolOutput::ok("Memory curated."),
                            Err(e) => ToolOutput::error(format!("Curate failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "brv_status",
                "ByteRover's status: CLI version, knowledge tree statistics, cloud sync state.",
                params(json!({}), &[]),
                move |_args: Value| {
                    let b = status.clone();
                    async move {
                        Ok(match b.run(&["status"], STATUS_TIMEOUT).await {
                            Ok(out) => ToolOutput::ok(out),
                            Err(e) => ToolOutput::error(format!("Status check failed: {e}")),
                        })
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.cfg;
        format!(
            "byterover: {} in {}, auto_extract {}, cloud sync key {} (settings from {})",
            c.command
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| c.wanted.clone()),
            c.cwd.display(),
            if c.auto_extract { "on" } else { "off" },
            if c.cloud_key { "set" } else { "not set" },
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        self.run(&["status"], STATUS_TIMEOUT).await?;
        Ok("`brv status` answered".into())
    }
}

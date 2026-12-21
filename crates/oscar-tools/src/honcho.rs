//! Honcho (optional external memory provider).
//!
//! Honcho (https://honcho.dev, Plastic Labs) models the people and agents in
//! a conversation. A workspace holds peers (the user, the agent) and
//! sessions of messages; Honcho reasons over them in the background and
//! answers with a peer's representation, a short peer card, session
//! summaries, search over messages, stored conclusions and a "dialectic"
//! chat that synthesizes an answer about a peer. Oscar talks to its v3 HTTP
//! API: Honcho's cloud (`https://api.honcho.dev`) or a self-hosted server.
//!
//! Active only when `memory_provider = "honcho"`. Settings come from the
//! first of `$OSCAR_HOME/honcho/config.json` and `~/.honcho/config.json`
//! (shared with other Honcho clients); within a file the `hosts.oscar` block
//! wins over top-level keys. Then `HONCHO_API_KEY`, `HONCHO_BASE_URL` (or
//! `HONCHO_URL`), `HONCHO_ENVIRONMENT`, `HONCHO_TIMEOUT`.
//!
//! Before a turn (unless `recallMode` is `tools`): the session summary, the
//! user's representation and card (searched with the message) and the
//! agent's own representation and card, plus a dialectic answer. The
//! dialectic runs in the background and lands on the next turn, as in the
//! reference integration; `recallSync: true` waits for it (up to `timeout`).
//! After a turn (unless `saveMessages` is false): both messages are added to
//! the session, the user's under the user peer, the reply under the agent's.

#![forbid(unsafe_code)]

use crate::memory_kit::{
    self, Auth, ExternalMemory, Http, HttpError, Settings, arg, clip, clip_words, env_var,
    json_result, opt, opt_bool, opt_u64, params, segment, tool,
};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{Tool, ToolError, ToolOutput};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub const CLOUD_URL: &str = "https://api.honcho.dev";
pub const LOCAL_URL: &str = "http://localhost:8000";
/// Oscar's block under `hosts` in a shared config file.
pub const HOST: &str = "oscar";

const LEVELS: [&str; 5] = ["minimal", "low", "medium", "high", "max"];

/// (config name, header) of the base context sections, in order.
const SECTIONS: [(&str, &str); 5] = [
    ("summary", "Session Summary"),
    ("peerRepresentation", "User Representation"),
    ("peerCard", "User Peer Card"),
    ("aiRepresentation", "AI Self-Representation"),
    ("aiCard", "AI Identity Card"),
];

#[derive(Clone)]
pub struct HonchoConfig {
    pub source: String,
    pub enabled: bool,
    pub base_url: String,
    pub api_key: Option<String>,
    pub workspace: String,
    pub peer_name: String,
    pub ai_peer: String,
    /// `hybrid` (recall + tools), `context` (recall only), `tools` (tools only).
    pub recall_mode: String,
    pub recall_sync: bool,
    pub context_tokens: Option<u64>,
    pub context_cadence: u64,
    pub dialectic_cadence: u64,
    pub dialectic_reasoning_level: String,
    pub dialectic_dynamic: bool,
    pub dialectic_max_chars: usize,
    pub dialectic_max_input_chars: usize,
    pub reasoning_heuristic: bool,
    pub reasoning_level_cap: String,
    pub first_turn_dialectic_wait: Duration,
    pub injection_first_turn_only: bool,
    /// Which base sections to inject (`injection.sessionStart`); `None` = all.
    pub injection_sections: Option<Vec<String>>,
    pub save_messages: bool,
    pub message_max_chars: usize,
    pub session_strategy: String,
    pub session_peer_prefix: bool,
    /// Directory → session name.
    pub sessions: BTreeMap<String, String>,
    pub user_observe_me: bool,
    pub user_observe_others: bool,
    pub ai_observe_me: bool,
    pub ai_observe_others: bool,
    pub timeout: Duration,
}

impl std::fmt::Debug for HonchoConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HonchoConfig")
            .field("source", &self.source)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "set"))
            .field("workspace", &self.workspace)
            .field("peer_name", &self.peer_name)
            .field("ai_peer", &self.ai_peer)
            .finish_non_exhaustive()
    }
}

/// Peer and session ids are letters, digits, `_` and `-`.
pub fn sanitize_id(raw: &str) -> String {
    let id: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let id = id.trim_matches('-').to_string();
    clip(if id.is_empty() { "oscar" } else { &id }, 100)
}

fn is_local(url: &str) -> bool {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest.split(['/', ':']).next().unwrap_or("");
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

impl HonchoConfig {
    /// `Ok(None)`: nothing configured anywhere. `user_home` is `$HOME`.
    pub fn load(
        oscar_home: &Path,
        user_home: Option<&Path>,
        get: memory_kit::Env<'_>,
    ) -> Result<Option<Self>, String> {
        let env = |name: &str| env_var(get, name);
        let mut files = vec![oscar_home.join("honcho").join("config.json")];
        if let Some(home) = user_home {
            files.push(home.join(".honcho").join("config.json"));
        }
        let (root, source) = match memory_kit::first_config(&files)? {
            Some((map, path)) => (map, path.display().to_string()),
            None => {
                if env("HONCHO_API_KEY").is_none()
                    && env("HONCHO_BASE_URL").is_none()
                    && env("HONCHO_URL").is_none()
                {
                    return Ok(None);
                }
                (Map::new(), "environment".to_string())
            }
        };
        let host_block = root
            .get("hosts")
            .and_then(|h| h.get(HOST))
            .and_then(Value::as_object)
            .cloned();
        let endpoint = root
            .get("endpoint")
            .and_then(|e| e.get("baseUrl"))
            .and_then(Value::as_str)
            .map(String::from);
        let s = Settings::new(root).overlay(host_block.as_ref());

        let api_key = s.str(&["apiKey"]).or_else(|| env("HONCHO_API_KEY"));
        let explicit_url = s
            .str(&["baseUrl", "base_url"])
            .or(endpoint)
            .or_else(|| env("HONCHO_BASE_URL"))
            .or_else(|| env("HONCHO_URL"));
        let environment = s
            .str(&["environment"])
            .or_else(|| env("HONCHO_ENVIRONMENT"))
            .unwrap_or_else(|| "production".into());
        let base_url = explicit_url
            .clone()
            .unwrap_or_else(|| {
                if environment == "local" {
                    LOCAL_URL.into()
                } else {
                    CLOUD_URL.into()
                }
            })
            .trim_end_matches('/')
            .to_string();
        let level = |key: &str, default: &str| {
            s.str(&[key])
                .map(|l| l.to_ascii_lowercase())
                .filter(|l| LEVELS.contains(&l.as_str()))
                .unwrap_or_else(|| default.into())
        };
        let mode = s
            .str(&["recallMode"])
            .map(|m| m.to_ascii_lowercase())
            .map(|m| if m == "auto" { "hybrid".into() } else { m })
            .filter(|m| matches!(m.as_str(), "hybrid" | "context" | "tools"))
            .unwrap_or_else(|| "hybrid".into());
        let observation_mode = s
            .str(&["observationMode"])
            .unwrap_or_else(|| "directional".into());
        let unified = observation_mode == "unified";
        let observe = |peer: &str, key: &str, preset: bool| {
            s.object("observation")
                .and_then(|o| o.get(peer))
                .and_then(|p| p.get(key))
                .and_then(Value::as_bool)
                .unwrap_or(preset)
        };
        let sessions = s
            .object("sessions")
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let strategy = s
            .str(&["sessionStrategy"])
            .map(|m| m.to_ascii_lowercase())
            .filter(|m| {
                matches!(
                    m.as_str(),
                    "per-session" | "per-directory" | "per-repo" | "global"
                )
            })
            .unwrap_or_else(|| "per-session".into());
        let injection_sections = s
            .object("injection")
            .and_then(|i| i.get("sessionStart"))
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(String::from)
                    .collect()
            });
        let timeout = s
            .number(&["timeout", "requestTimeout"])
            .or_else(|| env("HONCHO_TIMEOUT").and_then(|v| v.parse().ok()))
            .filter(|t: &f64| t.is_finite() && *t > 0.0);
        Ok(Some(Self {
            source,
            enabled: s.flag("enabled", true),
            base_url,
            api_key,
            workspace: s.str(&["workspace"]).unwrap_or_else(|| HOST.into()),
            peer_name: s.str(&["peerName"]).unwrap_or_else(|| "user".into()),
            ai_peer: s.str(&["aiPeer"]).unwrap_or_else(|| HOST.into()),
            recall_mode: mode,
            recall_sync: s.flag("recallSync", false),
            context_tokens: s.number(&["contextTokens"]).map(|n| n.max(1.0) as u64),
            context_cadence: s.number(&["contextCadence"]).unwrap_or(1.0).max(1.0) as u64,
            dialectic_cadence: s.number(&["dialecticCadence"]).unwrap_or(1.0).max(1.0) as u64,
            dialectic_reasoning_level: level("dialecticReasoningLevel", "low"),
            dialectic_dynamic: s.flag("dialecticDynamic", true),
            dialectic_max_chars: s.number(&["dialecticMaxChars"]).unwrap_or(600.0).max(0.0)
                as usize,
            dialectic_max_input_chars: s
                .number(&["dialecticMaxInputChars"])
                .unwrap_or(10000.0)
                .max(100.0) as usize,
            reasoning_heuristic: s.flag("reasoningHeuristic", true),
            reasoning_level_cap: level("reasoningLevelCap", "high"),
            first_turn_dialectic_wait: memory_kit::seconds(
                s.number(&["firstTurnDialecticWait"]),
                2.0,
                0.0,
            ),
            injection_first_turn_only: s.str(&["injectionFrequency"]).as_deref()
                == Some("first-turn"),
            injection_sections,
            save_messages: s.flag("saveMessages", true),
            message_max_chars: s.number(&["messageMaxChars"]).unwrap_or(25000.0).max(100.0)
                as usize,
            session_strategy: strategy,
            session_peer_prefix: s.flag("sessionPeerPrefix", false),
            sessions,
            user_observe_me: observe("user", "observeMe", true),
            user_observe_others: observe("user", "observeOthers", !unified),
            ai_observe_me: observe("ai", "observeMe", !unified),
            ai_observe_others: observe("ai", "observeOthers", true),
            timeout: Duration::from_secs_f64(timeout.unwrap_or(30.0).max(1.0)),
        }))
    }

    /// Why this configuration cannot be used, if it cannot. No network I/O.
    pub fn problem(&self) -> Option<(String, String)> {
        if !self.enabled {
            return Some((
                format!("Honcho is turned off in {} (enabled: false)", self.source),
                "set enabled to true, or choose another memory_provider".into(),
            ));
        }
        if self.api_key.is_none() && !is_local(&self.base_url) {
            return Some((
                format!("{} needs an API key", self.base_url),
                "set HONCHO_API_KEY in credentials.env, or point baseUrl (HONCHO_BASE_URL) at \
                 your self-hosted Honcho"
                    .into(),
            ));
        }
        None
    }
}

/// A dialectic answer being computed in the background.
struct Pending {
    turn: u64,
    task: tokio::task::JoinHandle<Option<String>>,
}

pub struct Honcho {
    cfg: HonchoConfig,
    http: Http,
    turns: AtomicU64,
    last_context: AtomicU64,
    last_dialectic: AtomicU64,
    ready: tokio::sync::Mutex<HashSet<String>>,
    pending: Mutex<Option<Pending>>,
}

fn context_strings(v: &Value) -> (String, String) {
    let representation = v
        .get("representation")
        .or_else(|| v.get("peer_representation"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let card = v
        .get("peer_card")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_default();
    (representation, card)
}

fn chunks(text: &str, limit: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= limit {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let room = if start == 0 {
            limit
        } else {
            limit.saturating_sub(12).max(1)
        };
        let mut end = (start + room).min(chars.len());
        if end < chars.len()
            && let Some(space) = chars[start..end].iter().rposition(|c| c.is_whitespace())
            && space > room / 2
        {
            end = start + space + 1;
        }
        let piece: String = chars[start..end].iter().collect();
        out.push(if start == 0 {
            piece
        } else {
            format!("[continued] {piece}")
        });
        start = end;
    }
    out
}

fn git_root(dir: &Path) -> Option<PathBuf> {
    let mut cur = Some(dir);
    while let Some(d) = cur {
        if d.join(".git").exists() {
            return Some(d.to_path_buf());
        }
        cur = d.parent();
    }
    None
}

fn basename(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "root".into())
}

impl Honcho {
    pub fn new(cfg: HonchoConfig) -> Self {
        let http = Http::new(
            "Honcho",
            &cfg.base_url,
            cfg.api_key.clone().map(Auth::Bearer).unwrap_or_default(),
            cfg.timeout,
        );
        Self {
            cfg,
            http,
            turns: AtomicU64::new(0),
            last_context: AtomicU64::new(0),
            last_dialectic: AtomicU64::new(0),
            ready: tokio::sync::Mutex::new(HashSet::new()),
            pending: Mutex::new(None),
        }
    }

    /// Identifies this backend for [`memory_kit::note_session`].
    fn session_key(&self) -> String {
        format!("honcho {} {}", self.cfg.base_url, self.cfg.workspace)
    }

    pub fn config(&self) -> &HonchoConfig {
        &self.cfg
    }

    fn ws(&self, tail: &str) -> String {
        format!("/v3/workspaces/{}{tail}", segment(&self.cfg.workspace))
    }

    fn peer_path(&self, peer: &str, tail: &str) -> String {
        self.ws(&format!("/peers/{}{tail}", segment(peer)))
    }

    /// The Honcho session for an Oscar conversation.
    pub fn session_name(&self, session: Option<&str>) -> String {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        let mapped = self.cfg.sessions.get(&cwd.display().to_string()).cloned();
        let name = mapped.unwrap_or_else(|| match self.cfg.session_strategy.as_str() {
            "global" => self.cfg.workspace.clone(),
            "per-repo" => basename(&git_root(&cwd).unwrap_or(cwd.clone())),
            "per-session" => session.map(String::from).unwrap_or_else(|| basename(&cwd)),
            _ => basename(&cwd),
        });
        let name = if self.cfg.session_peer_prefix {
            format!("{}-{name}", self.cfg.peer_name)
        } else {
            name
        };
        sanitize_id(&name)
    }

    /// The session the tools use: the one the last turn came from.
    fn current_session(&self) -> String {
        memory_kit::last_session(&self.session_key()).unwrap_or_else(|| self.session_name(None))
    }

    /// The peer `alias` names: `user`, `ai`, or a peer id.
    fn peer(&self, alias: Option<&str>) -> String {
        match alias.map(str::trim) {
            None | Some("") | Some("user") => self.cfg.peer_name.clone(),
            Some("ai") | Some("assistant") => self.cfg.ai_peer.clone(),
            Some(id) => id.to_string(),
        }
    }

    /// Who observes `target`: the agent, when it forms views of others;
    /// otherwise the peer itself (no target).
    fn observer(&self, target: &str) -> (String, Option<String>) {
        if target == self.cfg.ai_peer {
            (self.cfg.ai_peer.clone(), None)
        } else if self.cfg.ai_observe_others {
            (self.cfg.ai_peer.clone(), Some(target.to_string()))
        } else {
            (target.to_string(), None)
        }
    }

    /// Create the workspace, both peers and the session (once each).
    async fn ensure(&self, session: &str) -> Result<(), String> {
        let mut ready = self.ready.lock().await;
        if !ready.contains("") {
            self.http
                .post("/v3/workspaces", &json!({"id": self.cfg.workspace}))
                .await?;
            for peer in [&self.cfg.peer_name, &self.cfg.ai_peer] {
                self.http
                    .post(&self.ws("/peers"), &json!({"id": peer}))
                    .await?;
            }
            ready.insert(String::new());
        }
        if !ready.contains(session) {
            let c = &self.cfg;
            let mut peers = Map::new();
            peers.insert(
                c.peer_name.clone(),
                json!({"observe_me": c.user_observe_me, "observe_others": c.user_observe_others}),
            );
            peers.insert(
                c.ai_peer.clone(),
                json!({"observe_me": c.ai_observe_me, "observe_others": c.ai_observe_others}),
            );
            self.http
                .post(
                    &self.ws("/sessions"),
                    &json!({"id": session, "peers": peers}),
                )
                .await?;
            ready.insert(session.to_string());
        }
        Ok(())
    }

    async fn peer_context(
        &self,
        observer: &str,
        target: Option<&str>,
        search: Option<&str>,
    ) -> Result<Value, HttpError> {
        let mut query = Vec::new();
        if let Some(t) = target {
            query.push(("target", t.to_string()));
        }
        if let Some(q) = search {
            query.push(("search_query", clip(q, 4000)));
        }
        self.http
            .get(&self.peer_path(observer, "/context"), &query)
            .await
    }

    async fn summary(&self, session: &str) -> Option<String> {
        let mut query = vec![("summary", "true".to_string())];
        if let Some(t) = self.cfg.context_tokens {
            query.push(("tokens", t.to_string()));
        }
        let v = self
            .http
            .get(
                &self.ws(&format!("/sessions/{}/context", segment(session))),
                &query,
            )
            .await
            .ok()?;
        v.get("summary")
            .and_then(|s| s.get("content").or(Some(s)))
            .and_then(Value::as_str)
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn level_for(&self, query: &str) -> String {
        let base = LEVELS
            .iter()
            .position(|l| *l == self.cfg.dialectic_reasoning_level)
            .unwrap_or(1);
        if !self.cfg.reasoning_heuristic {
            return LEVELS[base].into();
        }
        let cap = LEVELS
            .iter()
            .position(|l| *l == self.cfg.reasoning_level_cap)
            .unwrap_or(3);
        let len = query.chars().count();
        let bump = if len >= 400 {
            2
        } else if len >= 120 {
            1
        } else {
            0
        };
        LEVELS[(base + bump).min(cap.max(base))].into()
    }

    /// Ask the dialectic endpoint about `target`.
    pub async fn dialectic(
        &self,
        target: &str,
        query: &str,
        level: &str,
    ) -> Result<String, String> {
        let (observer, target) = self.observer(target);
        let mut body = json!({
            "query": clip_at_word(query, self.cfg.dialectic_max_input_chars),
            "reasoning_level": level,
            "stream": false,
        });
        if let Some(t) = target {
            body["target"] = json!(t);
        }
        let answer = self
            .http
            .post(&self.peer_path(&observer, "/chat"), &body)
            .await?;
        Ok(answer
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string())
    }

    fn start_dialectic(self: &Arc<Self>, turn: u64, query: &str, cold: bool) {
        let me = self.clone();
        let level = self.level_for(query);
        let ask = if cold {
            "Describe this user: their preferences, goals and way of working, keeping to facts \
             that would help an assistant right now."
        } else {
            "Given the conversation so far, what about this user matters most for the current \
             request? Put active context before biography."
        };
        let prompt = format!("Current user request:\n{query}\n\n{ask}");
        let user = self.cfg.peer_name.clone();
        let task = tokio::spawn(async move {
            me.dialectic(&user, &prompt, &level)
                .await
                .ok()
                .filter(|a| !a.is_empty())
        });
        if let Ok(mut slot) = self.pending.lock() {
            *slot = Some(Pending { turn, task });
        }
    }

    /// Whether an earlier dialectic is still running.
    fn dialectic_busy(&self) -> bool {
        self.pending.lock().map(|p| p.is_some()).unwrap_or(false)
    }

    /// The pending dialectic answer, waiting at most `wait` for it.
    async fn take_dialectic(&self, wait: Duration) -> Option<String> {
        let pending = self.pending.lock().ok()?.take()?;
        if !pending.task.is_finished() && wait.is_zero() {
            if let Ok(mut slot) = self.pending.lock() {
                *slot = Some(pending);
            }
            return None;
        }
        let Pending { turn, mut task } = pending;
        match tokio::time::timeout(wait.max(Duration::from_millis(1)), &mut task).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => None,
            Err(_) => {
                if let Ok(mut slot) = self.pending.lock()
                    && slot.is_none()
                {
                    *slot = Some(Pending { turn, task });
                }
                None
            }
        }
    }

    fn cap_dialectic(&self, text: &str) -> String {
        if self.cfg.dialectic_max_chars == 0 {
            return text.to_string();
        }
        clip_words(text, self.cfg.dialectic_max_chars)
    }

    async fn base_context(&self, session: &str, query: &str) -> Vec<(String, String)> {
        let user = self.cfg.peer_name.clone();
        let (observer, target) = self.observer(&user);
        let ai = self.cfg.ai_peer.clone();
        let (summary, user_ctx, ai_ctx) = tokio::join!(
            self.summary(session),
            self.peer_context(&observer, target.as_deref(), Some(query)),
            self.peer_context(&ai, Some(&ai), None),
        );
        let (rep, card) = user_ctx.map(|v| context_strings(&v)).unwrap_or_default();
        let (ai_rep, ai_card) = ai_ctx.map(|v| context_strings(&v)).unwrap_or_default();
        let values = [summary.unwrap_or_default(), rep, card, ai_rep, ai_card];
        SECTIONS
            .iter()
            .zip(values)
            .filter(|((name, _), value)| {
                !value.is_empty()
                    && self
                        .cfg
                        .injection_sections
                        .as_ref()
                        .is_none_or(|allowed| allowed.iter().any(|a| a == name))
            })
            .map(|((_, header), value)| (header.to_string(), value))
            .collect()
    }

    async fn recall(
        self: &Arc<Self>,
        query: &str,
        session: Option<&str>,
    ) -> Result<Recall, String> {
        if self.cfg.recall_mode == "tools" {
            return Ok(Recall::default());
        }
        let sid = self.session_name(session);
        memory_kit::note_session(&self.session_key(), &sid);
        if self.cfg.save_messages {
            self.ensure(&sid).await?;
        }
        let turn = self.turns.fetch_add(1, Ordering::Relaxed) + 1;
        let context_due = !(self.cfg.injection_first_turn_only && turn > 1)
            && (turn == 1
                || turn - self.last_context.load(Ordering::Relaxed) >= self.cfg.context_cadence);
        let mut sections = if context_due {
            self.last_context.store(turn, Ordering::Relaxed);
            self.base_context(&sid, query).await
        } else {
            Vec::new()
        };

        // An earlier turn's answer, if it is ready; then start this turn's,
        // unless one is still running (its answer lands on a later turn).
        let mut dialectic = self.take_dialectic(Duration::ZERO).await;
        let dialectic_due = turn == 1
            || turn - self.last_dialectic.load(Ordering::Relaxed) >= self.cfg.dialectic_cadence;
        if dialectic_due && !self.dialectic_busy() {
            self.last_dialectic.store(turn, Ordering::Relaxed);
            self.start_dialectic(turn, query, sections.is_empty());
            let wait = if self.cfg.recall_sync {
                self.cfg.timeout.min(Duration::from_secs(8))
            } else if turn == 1 {
                self.cfg.first_turn_dialectic_wait
            } else {
                Duration::ZERO
            };
            if !wait.is_zero()
                && let Some(now) = self.take_dialectic(wait).await
            {
                dialectic = Some(now);
            }
        }
        let items = sections.len() + usize::from(dialectic.is_some());
        if let Some(d) = dialectic {
            sections.push(("Dialectic Insight".into(), self.cap_dialectic(&d)));
        }
        if sections.is_empty() {
            return Ok(Recall::default());
        }
        let text = sections
            .iter()
            .map(|(h, v)| format!("## {h}\n{v}"))
            .collect::<Vec<_>>()
            .join("\n\n");
        let text = match self.cfg.context_tokens {
            Some(t) => clip_words(&text, (t as usize).saturating_mul(4)),
            None => text,
        };
        Ok(Recall { text, items })
    }
}

fn clip_at_word(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let cut = clip(text, max);
    match cut.rfind(' ') {
        Some(i) if i > 0 => cut[..i].to_string(),
        _ => cut,
    }
}

/// `Honcho` behind an `Arc`, so the background dialectic can outlive a call.
pub struct HonchoProvider(pub Arc<Honcho>);

impl HonchoProvider {
    pub fn new(cfg: HonchoConfig) -> Self {
        Self(Arc::new(Honcho::new(cfg)))
    }

    pub fn config(&self) -> &HonchoConfig {
        &self.0.cfg
    }
}

#[async_trait]
impl MemoryProvider for HonchoProvider {
    fn name(&self) -> &str {
        "honcho"
    }

    fn system_prompt_block(&self) -> String {
        let guide = "honcho_profile reads or sets a peer's card (cheap, no model); \
                     honcho_search finds what was actually said in past sessions; \
                     honcho_context gives the standing snapshot of this session; \
                     honcho_reasoning asks Honcho to synthesize an answer (slow, uses a model); \
                     honcho_conclude records a durable fact about a peer.";
        match self.0.cfg.recall_mode.as_str() {
            "context" => "# Honcho Memory\nActive (context mode). Relevant context about the user \
                          is added before each turn; there are no memory tools."
                .into(),
            "tools" => format!(
                "# Honcho Memory\nActive (tools mode). Nothing is added automatically; use the \
                 tools: {guide}"
            ),
            _ => format!(
                "# Honcho Memory\nActive (hybrid mode). Relevant context is added before each \
                 turn and the memory tools are available: {guide}"
            ),
        }
    }

    async fn prefetch(&self, query: &str, session: Option<&str>) -> Result<Recall, String> {
        self.0.recall(query, session).await
    }

    fn saves_exchanges(&self) -> bool {
        self.0.cfg.save_messages
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        let h = &self.0;
        if !h.cfg.save_messages {
            return Ok(());
        }
        let sid = h.session_name(session);
        h.ensure(&sid).await?;
        let mut messages = Vec::new();
        for (peer, text) in [(&h.cfg.peer_name, user), (&h.cfg.ai_peer, assistant)] {
            if text.trim().is_empty() {
                continue;
            }
            for piece in chunks(text, h.cfg.message_max_chars) {
                messages.push(json!({"content": piece, "peer_id": peer}));
            }
        }
        for batch in messages.chunks(100) {
            h.http
                .post(
                    &h.ws(&format!("/sessions/{}/messages", segment(&sid))),
                    &json!({"messages": batch}),
                )
                .await?;
        }
        Ok(())
    }
}

fn peer_param(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

const PEER_DOC: &str = "Which peer: 'user' (default), 'ai', or any peer id in this workspace.";

#[async_trait]
impl ExternalMemory for HonchoProvider {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        if self.0.cfg.recall_mode == "context" {
            return Vec::new();
        }
        let h = self.0.clone();
        let (profile, search, reasoning, context, conclude) =
            (h.clone(), h.clone(), h.clone(), h.clone(), h);
        vec![
            tool(
                "honcho_profile",
                "Read or replace a peer's card: a short list of standing facts about them (name, \
                 role, preferences, style). The cheapest Honcho call (no query, no model). Pass \
                 `card` to overwrite it; omit it to read. An empty card is normal for a new peer.",
                params(
                    json!({
                        "peer": peer_param(PEER_DOC),
                        "card": {"type": "array", "items": {"type": "string"}, "description": "New card as a list of facts. Omit to read."}
                    }),
                    &[],
                ),
                move |args: Value| {
                    let h = profile.clone();
                    async move {
                        let target = h.peer(opt(&args, "peer").as_deref());
                        let (observer, scoped) = h.observer(&target);
                        let query: Vec<(&str, String)> =
                            scoped.iter().map(|t| ("target", t.clone())).collect();
                        let path = h.peer_path(&observer, "/card");
                        if let Some(card) = args.get("card").and_then(Value::as_array) {
                            let card: Vec<&str> = card.iter().filter_map(Value::as_str).collect();
                            let result = h
                                .http
                                .call(
                                    reqwest::Method::PUT,
                                    &path,
                                    &query,
                                    Some(&json!({"peer_card": card})),
                                )
                                .await
                                .map(|v| json!({"updated": true, "card": v.get("peer_card")}));
                            return Ok(json_result("Card update", result));
                        }
                        let mut found = h.http.get(&path, &query).await;
                        if scoped.is_some()
                            && matches!(&found, Ok(v) if v.get("peer_card").and_then(Value::as_array).is_none_or(|a| a.is_empty()))
                        {
                            found = h.http.get(&h.peer_path(&target, "/card"), &[]).await;
                        }
                        Ok(match found {
                            Ok(v) => {
                                let card = v.get("peer_card").cloned().unwrap_or(json!([]));
                                if card.as_array().is_none_or(|a| a.is_empty()) {
                                    json_result(
                                        "Card",
                                        Ok::<_, String>(json!({
                                            "card": [],
                                            "hint": "No card yet. Honcho builds it from observed conversation over time (or observation is off for this peer)."
                                        })),
                                    )
                                } else {
                                    json_result(
                                        "Card",
                                        Ok::<_, String>(json!({"peer": target, "card": card})),
                                    )
                                }
                            }
                            Err(e) => ToolOutput::error(format!("Card failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "honcho_search",
                "Search a peer's actual messages across all past sessions (semantic + keyword). \
                 Returns ranked raw excerpts, no synthesis; cheaper than honcho_reasoning. Use it \
                 for 'what did I say about X'.",
                params(
                    json!({
                        "query": {"type": "string", "description": "Topic, name, keyword or a description of the fact."},
                        "max_tokens": {"type": "integer", "description": "Approximate size of the excerpts (default 800, max 2000)."},
                        "peer": peer_param(PEER_DOC)
                    }),
                    &["query"],
                ),
                move |args: Value| {
                    let h = search.clone();
                    async move {
                        let query = clip(&arg("honcho_search", &args, "query")?, 4000);
                        let peer = h.peer(opt(&args, "peer").as_deref());
                        let budget =
                            (opt_u64(&args, "max_tokens").unwrap_or(800).min(2000) as usize * 4)
                                .max(200);
                        let limit = (budget / 300).clamp(3, 20);
                        let mut found = h
                            .http
                            .post(&h.ws("/search"), &json!({"query": query, "filters": {"peer_perspective": peer}, "limit": limit}))
                            .await;
                        if !matches!(&found, Ok(Value::Array(a)) if !a.is_empty()) {
                            found = h
                                .http
                                .post(
                                    &h.peer_path(&peer, "/search"),
                                    &json!({"query": query, "limit": limit}),
                                )
                                .await;
                        }
                        let messages = match found {
                            Ok(Value::Array(a)) => a,
                            Ok(_) => Vec::new(),
                            Err(e) => return Ok(ToolOutput::error(format!("Search failed: {e}"))),
                        };
                        let mut lines: Vec<String> = Vec::new();
                        for m in messages {
                            let content = m
                                .get("content")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim();
                            if content.is_empty() {
                                continue;
                            }
                            let author = m
                                .get("peer_id")
                                .and_then(Value::as_str)
                                .unwrap_or("unknown");
                            let who = if author == h.cfg.ai_peer {
                                "assistant"
                            } else {
                                author
                            };
                            let sess = m.get("session_id").and_then(Value::as_str).unwrap_or("");
                            let tag = if sess.is_empty() {
                                who.to_string()
                            } else {
                                format!("{who} · {sess}")
                            };
                            let entry = format!("[{tag}] {}", clip(content, 1200));
                            let used: usize = lines.iter().map(|l| l.chars().count() + 2).sum();
                            let room = budget.saturating_sub(used);
                            if room == 0 {
                                break;
                            }
                            let cut = clip(&entry, room);
                            let truncated = cut.chars().count() < entry.chars().count();
                            lines.push(cut);
                            if truncated {
                                break;
                            }
                        }
                        Ok(if lines.is_empty() {
                            ToolOutput::ok("No matching messages found.")
                        } else {
                            ToolOutput::ok(lines.join("\n\n"))
                        })
                    }
                },
            ),
            tool(
                "honcho_reasoning",
                "Ask Honcho's dialectic agent a question about a peer and get a synthesized \
                 answer. The only Honcho tool that runs a model: slow and costly. Use it for \
                 nuanced questions; for a stated fact prefer honcho_search, for standing facts \
                 honcho_profile or honcho_context. reasoning_level: minimal (single quick fact; \
                 output is capped), low (default), medium, high, max.",
                params(
                    json!({
                        "query": {"type": "string", "description": "A question in natural language."},
                        "reasoning_level": {"type": "string", "enum": LEVELS, "description": "Depth; omit for the configured default."},
                        "peer": peer_param(PEER_DOC)
                    }),
                    &["query"],
                ),
                move |args: Value| {
                    let h = reasoning.clone();
                    async move {
                        let query = arg("honcho_reasoning", &args, "query")?;
                        let target = h.peer(opt(&args, "peer").as_deref());
                        let level = opt(&args, "reasoning_level")
                            .filter(|l| h.cfg.dialectic_dynamic && LEVELS.contains(&l.as_str()))
                            .unwrap_or_else(|| h.cfg.dialectic_reasoning_level.clone());
                        Ok(match h.dialectic(&target, &query, &level).await {
                            Ok(a) if a.is_empty() => ToolOutput::ok("Honcho had no answer."),
                            Ok(a) => ToolOutput::ok(a),
                            Err(e) => ToolOutput::error(format!("Reasoning failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "honcho_context",
                "The standing snapshot of this session in one call: summary, the peer's \
                 representation and card, and recent messages. No query and no model.",
                params(json!({"peer": peer_param(PEER_DOC)}), &[]),
                move |args: Value| {
                    let h = context.clone();
                    async move {
                        let target = h.peer(opt(&args, "peer").as_deref());
                        let (observer, scoped) = h.observer(&target);
                        let sid = h.current_session();
                        let mut query = vec![
                            ("summary", "true".to_string()),
                            (
                                "peer_target",
                                scoped.clone().unwrap_or_else(|| observer.clone()),
                            ),
                            ("peer_perspective", observer.clone()),
                        ];
                        if let Some(t) = h.cfg.context_tokens {
                            query.push(("tokens", t.to_string()));
                        }
                        let found = h
                            .http
                            .get(
                                &h.ws(&format!("/sessions/{}/context", segment(&sid))),
                                &query,
                            )
                            .await;
                        let v = match found {
                            Ok(v) => v,
                            Err(e) if e.status == Some(404) => {
                                // No such session yet: the peer-level view.
                                match h.peer_context(&observer, scoped.as_deref(), None).await {
                                    Ok(v) => v,
                                    Err(e) => {
                                        return Ok(ToolOutput::error(format!(
                                            "Context failed: {e}"
                                        )));
                                    }
                                }
                            }
                            Err(e) => return Ok(ToolOutput::error(format!("Context failed: {e}"))),
                        };
                        let (representation, card) = context_strings(&v);
                        let mut out = json!({});
                        if let Some(summary) = v
                            .get("summary")
                            .and_then(|s| s.get("content").or(Some(s)))
                            .and_then(Value::as_str)
                            .filter(|s| !s.trim().is_empty())
                        {
                            out["summary"] = json!(summary);
                        }
                        if !representation.is_empty() {
                            out["representation"] = json!(representation);
                        }
                        if !card.is_empty() {
                            out["card"] = json!(card);
                        }
                        if let Some(messages) = v.get("messages").and_then(Value::as_array) {
                            let recent: Vec<Value> = messages
                                .iter()
                                .rev()
                                .take(10)
                                .rev()
                                .map(|m| json!({
                                    "role": m.get("peer_id").and_then(Value::as_str).unwrap_or("unknown"),
                                    "content": clip(m.get("content").and_then(Value::as_str).unwrap_or(""), 500),
                                }))
                                .collect();
                            if !recent.is_empty() {
                                out["recent_messages"] = json!(recent);
                            }
                        }
                        Ok(json_result("Context", Ok::<_, String>(out)))
                    }
                },
            ),
            tool(
                "honcho_conclude",
                "Write, list or delete conclusions: durable facts about a peer that feed their \
                 long-term profile. Pass exactly one of `conclusion` (create), `delete_id` \
                 (delete; ids come from a `list` call) or `list` (list, or search with `query`). \
                 Delete only to remove personal data; for a wrong fact write a corrected one.",
                params(
                    json!({
                        "conclusion": {"type": "string", "description": "A factual statement to keep."},
                        "delete_id": {"type": "string", "description": "Conclusion id to delete (from a list call)."},
                        "list": {"type": "boolean", "description": "List or search stored conclusions with their ids."},
                        "query": {"type": "string", "description": "Search text for list (optional)."},
                        "peer": peer_param("The peer the conclusion is about: 'user' (default), 'ai', or a peer id.")
                    }),
                    &[],
                ),
                move |args: Value| {
                    let h = conclude.clone();
                    async move {
                        let conclusion = opt(&args, "conclusion");
                        let delete_id = opt(&args, "delete_id");
                        let list = opt_bool(&args, "list").unwrap_or(false);
                        let chosen = usize::from(conclusion.is_some())
                            + usize::from(delete_id.is_some())
                            + usize::from(list);
                        if chosen != 1 {
                            return Err(ToolError::InvalidArgs {
                                tool: "honcho_conclude".into(),
                                message: "pass exactly one of conclusion, delete_id or list".into(),
                            });
                        }
                        let target = h.peer(opt(&args, "peer").as_deref());
                        let observer = if target == h.cfg.ai_peer || h.cfg.ai_observe_others {
                            h.cfg.ai_peer.clone()
                        } else {
                            target.clone()
                        };
                        let filters = json!({"observer_id": observer, "observed_id": target});
                        if let Some(content) = conclusion {
                            let body = json!({"conclusions": [{
                                "content": content,
                                "observer_id": observer,
                                "observed_id": target,
                                "session_id": h.current_session(),
                            }]});
                            return Ok(json_result(
                                "Conclusion",
                                h.http
                                    .post(&h.ws("/conclusions"), &body)
                                    .await
                                    .map(|_| json!({"created": true, "about": target})),
                            ));
                        }
                        if let Some(id) = delete_id {
                            return Ok(json_result(
                                "Delete",
                                h.http
                                    .delete(&h.ws(&format!("/conclusions/{}", segment(&id))), None)
                                    .await
                                    .map(|_| json!({"deleted": id})),
                            ));
                        }
                        let found = match opt(&args, "query") {
                            Some(q) => {
                                h.http
                                    .post(
                                        &h.ws("/conclusions/query"),
                                        &json!({"query": q, "top_k": 20, "filters": filters}),
                                    )
                                    .await
                            }
                            None => {
                                h.http
                                    .call(
                                        reqwest::Method::POST,
                                        &h.ws("/conclusions/list"),
                                        &[("size", "20".to_string())],
                                        Some(&json!({"filters": filters})),
                                    )
                                    .await
                            }
                        };
                        Ok(json_result(
                            "List",
                            found.map(|v| {
                                let items = v.get("items").cloned().unwrap_or(v);
                                let items: Vec<Value> = items
                                    .as_array()
                                    .map(|a| a.iter().map(|c| json!({"id": c.get("id"), "content": c.get("content")})).collect())
                                    .unwrap_or_default();
                                json!({"conclusions": items})
                            }),
                        ))
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let c = &self.0.cfg;
        format!(
            "honcho: {}, workspace {}, peers {} / {}, {} mode, sessions {}{} (settings from {})",
            c.base_url,
            c.workspace,
            c.peer_name,
            c.ai_peer,
            c.recall_mode,
            c.session_strategy,
            if c.save_messages {
                ""
            } else {
                ", messages not saved"
            },
            c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        let h = &self.0;
        h.http.probe(&h.peer_path(&h.cfg.peer_name, "/card")).await
    }
}

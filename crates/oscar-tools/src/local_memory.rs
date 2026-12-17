//! `local`: long-term memory that stays on this machine, free.
//!
//! Facts live in SQLite at `$OSCAR_HOME/memory/local.db`, with a full-text
//! index (FTS5). Recall ranks the matches for the user's message by
//! relevance (BM25) weighted by how recent each fact is (a half-life of
//! `local_memory_half_life_days`, default 30 days), and the best few
//! (`local_memory_recall`, default 8) go with the message.
//!
//! After each exchange a model reads it and writes down the short, lasting
//! facts in it (`local_memory_model`, else `compression_model`, else the
//! main model — point it at a local model and nothing at all leaves the
//! machine). The same happens for a conversation's tail when it ends and
//! for the messages compression is about to summarise. With
//! `local_memory_extract = off` no model is called: a short note of what
//! the user said is kept instead. Entries the built-in `memory` tool
//! writes are mirrored here too.
//!
//! Tools: `local_memory_search`, `local_memory_add`, `local_memory_forget`.

#![forbid(unsafe_code)]

use crate::memory_kit::{self, ExternalMemory, arg, json_result, opt_u64, params, tool};
use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall, transcript};
use oscar_core::{CompletionRequest, Delta, Message, Provider, Tool, ToolOutput};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

/// Builds the extraction model when it is first needed.
pub type Extractor = Arc<dyn Fn() -> Option<(Arc<dyn Provider>, String)> + Send + Sync>;

/// The longest fact kept.
const MAX_FACT_CHARS: usize = 300;
/// What one extraction reads at most (the newest part).
const EXTRACT_READS: usize = 12_000;
/// Tokens an extraction's answer takes at most; the model may think first
/// (see [`oscar_core::with_thinking_room`]).
const EXTRACT_ANSWER_TOKENS: u32 = 600;

#[derive(Debug, Clone)]
pub struct LocalConfig {
    pub db: PathBuf,
    /// Extract facts with a model (`false`: keep notes, no model call).
    pub extract: bool,
    /// Facts recalled per message.
    pub recall_limit: usize,
    /// How fast old facts weigh less in recall.
    pub half_life_days: f64,
    /// Facts one extraction writes at most.
    pub max_facts: usize,
    /// The extraction model as configured (for `doctor`), if named.
    pub model: Option<String>,
}

impl LocalConfig {
    pub fn load(oscar_home: &Path, get: memory_kit::Env<'_>) -> Self {
        let env = |name: &str| memory_kit::env_var(get, name);
        Self {
            db: oscar_home.join("memory").join("local.db"),
            extract: !env("OSCAR_LOCAL_MEMORY_EXTRACT").is_some_and(|v| {
                matches!(
                    v.to_ascii_lowercase().as_str(),
                    "off" | "false" | "0" | "no"
                )
            }),
            recall_limit: env("OSCAR_LOCAL_MEMORY_RECALL")
                .and_then(|v| v.parse::<usize>().ok())
                .filter(|n| (1..=50).contains(n))
                .unwrap_or(8),
            half_life_days: env("OSCAR_LOCAL_MEMORY_HALF_LIFE_DAYS")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|d| d.is_finite() && *d > 0.0)
                .unwrap_or(30.0),
            max_facts: 5,
            model: env("OSCAR_LOCAL_MEMORY_MODEL").or_else(|| env("OSCAR_COMPRESSION_MODEL")),
        }
    }
}

/// One remembered fact.
#[derive(Debug, Clone, PartialEq)]
pub struct Fact {
    pub id: i64,
    pub text: String,
    /// `fact` (extracted), `note` (kept without a model), `memory` or
    /// `user` (from the memory tool), `added` (the model's own).
    pub kind: String,
    pub created_at: i64,
    /// The recall score (higher is better).
    pub score: f64,
}

const SCHEMA: &str = r#"
PRAGMA journal_mode = WAL;
CREATE TABLE IF NOT EXISTS facts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    text TEXT NOT NULL,
    norm TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL DEFAULT 'fact',
    session TEXT,
    created_at INTEGER NOT NULL,
    used_at INTEGER,
    hits INTEGER NOT NULL DEFAULT 0
);
CREATE VIRTUAL TABLE IF NOT EXISTS facts_fts USING fts5(
    text,
    content = 'facts',
    content_rowid = 'id',
    tokenize = 'porter unicode61 remove_diacritics 2'
);
CREATE TRIGGER IF NOT EXISTS facts_ai AFTER INSERT ON facts BEGIN
    INSERT INTO facts_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS facts_ad AFTER DELETE ON facts BEGIN
    INSERT INTO facts_fts(facts_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TRIGGER IF NOT EXISTS facts_au AFTER UPDATE OF text ON facts BEGIN
    INSERT INTO facts_fts(facts_fts, rowid, text) VALUES ('delete', old.id, old.text);
    INSERT INTO facts_fts(rowid, text) VALUES (new.id, new.text);
END;
"#;

/// Words not worth searching for.
const STOPWORDS: [&str; 40] = [
    "a", "an", "and", "are", "as", "at", "be", "but", "by", "can", "do", "does", "for", "from",
    "has", "have", "how", "i", "in", "is", "it", "me", "my", "of", "on", "or", "our", "so", "that",
    "the", "this", "to", "was", "we", "what", "when", "where", "which", "with", "you",
];

/// The FTS query for a message: its words (quoted), any of them.
fn fts_query(text: &str) -> Option<String> {
    let mut words: Vec<String> = Vec::new();
    for word in text
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 2 && !STOPWORDS.contains(&w.as_str()))
    {
        if !words.contains(&word) {
            words.push(word);
        }
        if words.len() >= 16 {
            break;
        }
    }
    (!words.is_empty()).then(|| {
        words
            .iter()
            .map(|w| format!("\"{w}\""))
            .collect::<Vec<_>>()
            .join(" OR ")
    })
}

/// A fact's comparable form (case, spacing and end punctuation ignored).
fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_end_matches(['.', '!', ';'])
        .to_lowercase()
}

/// The facts in a model's answer: one per line, bullets and numbers
/// dropped, `NONE` meaning none.
pub fn parse_facts(answer: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in answer.lines() {
        let line = line
            .trim()
            .trim_start_matches(['-', '*', '•'])
            .trim_start_matches(|c: char| c.is_ascii_digit())
            .trim_start_matches(['.', ')'])
            .trim();
        if line.is_empty() || line.eq_ignore_ascii_case("none") || line.starts_with("```") {
            continue;
        }
        let fact = memory_kit::clip(line, MAX_FACT_CHARS);
        if !out.iter().any(|f| normalize(f) == normalize(&fact)) {
            out.push(fact);
        }
        if out.len() >= max {
            break;
        }
    }
    out
}

const EXTRACT_SYSTEM: &str = "You keep a user's long-term memory. Read the conversation and \
     write the facts worth remembering in later conversations: the user's preferences, \
     decisions, the people and projects they mention, and lasting facts about their setup and \
     work. One short, self-contained sentence per line, at most {max} lines, nothing else. Leave \
     out small talk, details of a one-off task, what anyone would assume, and anything secret \
     (passwords, keys, tokens). If nothing is worth remembering, answer NONE.";

pub struct LocalMemory {
    cfg: LocalConfig,
    conn: Mutex<Connection>,
    extractor: Option<Extractor>,
    model: OnceLock<Option<(Arc<dyn Provider>, String)>>,
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

impl LocalMemory {
    /// Open (or create) the database. `extractor` builds the extraction
    /// model on first use (`None`: notes only).
    pub fn open(cfg: LocalConfig, extractor: Option<Extractor>) -> Result<Self, String> {
        if let Some(dir) = cfg.db.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let conn = Connection::open(&cfg.db).map_err(|e| format!("{}: {e}", cfg.db.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&cfg.db, std::fs::Permissions::from_mode(0o600));
        }
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
        conn.execute_batch(SCHEMA).map_err(|e| e.to_string())?;
        Ok(Self {
            cfg,
            conn: Mutex::new(conn),
            extractor,
            model: OnceLock::new(),
        })
    }

    pub fn config(&self) -> &LocalConfig {
        &self.cfg
    }

    fn with<T>(&self, f: impl FnOnce(&Connection) -> rusqlite::Result<T>) -> Result<T, String> {
        let conn = self.conn.lock().map_err(|_| "memory database poisoned")?;
        f(&conn).map_err(|e| e.to_string())
    }

    /// Keep `text` (unless the same fact is there already). Its id, or
    /// `None` for a duplicate.
    pub fn add(
        &self,
        text: &str,
        kind: &str,
        session: Option<&str>,
    ) -> Result<Option<i64>, String> {
        let text = memory_kit::clip(text.trim(), MAX_FACT_CHARS);
        if text.is_empty() {
            return Ok(None);
        }
        let norm = normalize(&text);
        self.with(|c| {
            let added = c.execute(
                "INSERT OR IGNORE INTO facts (text, norm, kind, session, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![text, norm, kind, session, now()],
            )?;
            Ok((added == 1).then(|| c.last_insert_rowid()))
        })
    }

    /// Forget a fact by id. `false` when there was none.
    pub fn forget(&self, id: i64) -> Result<bool, String> {
        self.with(|c| Ok(c.execute("DELETE FROM facts WHERE id = ?1", params![id])? == 1))
    }

    /// Forget a fact by its text.
    pub fn forget_text(&self, text: &str) -> Result<bool, String> {
        let norm = normalize(text);
        self.with(|c| Ok(c.execute("DELETE FROM facts WHERE norm = ?1", params![norm])? > 0))
    }

    pub fn count(&self) -> usize {
        self.with(|c| c.query_row("SELECT COUNT(*) FROM facts", [], |r| r.get::<_, i64>(0)))
            .map(|n| n as usize)
            .unwrap_or(0)
    }

    /// The facts matching `query`, best first: relevance weighted by age.
    pub fn search(&self, query: &str, limit: usize, at: i64) -> Result<Vec<Fact>, String> {
        let Some(expr) = fts_query(query) else {
            return Ok(Vec::new());
        };
        let half_life = self.cfg.half_life_days * 86_400.0;
        let mut found = self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT f.id, f.text, f.kind, f.created_at, bm25(facts_fts) AS rank
                 FROM facts_fts JOIN facts f ON f.id = facts_fts.rowid
                 WHERE facts_fts MATCH ?1 ORDER BY rank LIMIT 50",
            )?;
            let rows = stmt.query_map(params![expr], |r| {
                Ok(Fact {
                    id: r.get(0)?,
                    text: r.get(1)?,
                    kind: r.get(2)?,
                    created_at: r.get(3)?,
                    score: -r.get::<_, f64>(4)?,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        for fact in &mut found {
            let age = (at - fact.created_at).max(0) as f64;
            let recency = 0.5_f64.powf(age / half_life);
            fact.score *= 0.3 + 0.7 * recency;
        }
        found.sort_by(|a, b| {
            b.score
                .partial_cmp(&a.score)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        found.truncate(limit.max(1));
        let ids: Vec<i64> = found.iter().map(|f| f.id).collect();
        let _ = self.with(|c| {
            for id in &ids {
                c.execute(
                    "UPDATE facts SET used_at = ?2, hits = hits + 1 WHERE id = ?1",
                    params![id, at],
                )?;
            }
            Ok(())
        });
        Ok(found)
    }

    /// The newest facts.
    pub fn recent(&self, limit: usize) -> Result<Vec<Fact>, String> {
        self.with(|c| {
            let mut stmt = c.prepare(
                "SELECT id, text, kind, created_at FROM facts ORDER BY id DESC LIMIT ?1",
            )?;
            let rows = stmt.query_map(params![limit as i64], |r| {
                Ok(Fact {
                    id: r.get(0)?,
                    text: r.get(1)?,
                    kind: r.get(2)?,
                    created_at: r.get(3)?,
                    score: 0.0,
                })
            })?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })
    }

    fn model(&self) -> Option<&(Arc<dyn Provider>, String)> {
        self.model
            .get_or_init(|| self.extractor.as_ref().and_then(|build| build()))
            .as_ref()
    }

    /// Have the model write down what lasts in `conversation`; the facts
    /// kept (new ones only).
    pub async fn extract(
        &self,
        conversation: &str,
        max: usize,
        session: Option<&str>,
    ) -> Result<usize, String> {
        if conversation.trim().is_empty() {
            return Ok(0);
        }
        let Some((provider, model)) = self.model() else {
            return Err("no model to extract facts with".into());
        };
        let mut request = CompletionRequest::new(
            model.clone(),
            vec![
                Message::system(EXTRACT_SYSTEM.replace("{max}", &max.to_string())),
                Message::user(conversation.to_string()),
            ],
        );
        request.max_tokens = oscar_core::with_thinking_room(EXTRACT_ANSWER_TOKENS);
        request.no_tools = true;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<Delta>();
        let completion = provider
            .complete(request, tx)
            .await
            .map_err(|e| oscar_core::redact(&e.to_string()))?;
        let mut kept = 0;
        for fact in parse_facts(&completion.message.content, max) {
            // The built-in memory's screen: a fact the conversation planted
            // (steering, exfiltration, a key, hidden text) is dropped.
            if crate::memory::screen(&fact).is_err() {
                continue;
            }
            if self.add(&fact, "fact", session)?.is_some() {
                kept += 1;
            }
        }
        Ok(kept)
    }

    /// After an exchange: extract, or keep a note of what the user said.
    async fn remember_exchange(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        if self.cfg.extract && self.extractor.is_some() {
            let text = format!(
                "User: {}\nAssistant: {}",
                memory_kit::clip(user.trim(), 4_000),
                memory_kit::clip(assistant.trim(), 4_000)
            );
            return self
                .extract(&text, self.cfg.max_facts, session)
                .await
                .map(|_| ());
        }
        let said = memory_kit::one_line(user);
        if said.chars().count() >= 20
            && !oscar_core::memory_provider::is_trivial_prompt(&said)
            && crate::memory::screen(&said).is_ok()
        {
            self.add(&format!("The user said: {said}"), "note", session)?;
        }
        Ok(())
    }

    /// A conversation (or the part compression drops): extract when a
    /// model may be used.
    async fn remember_conversation(
        &self,
        messages: &[Message],
        session: Option<&str>,
    ) -> Result<(), String> {
        if !self.cfg.extract || self.extractor.is_none() {
            return Ok(());
        }
        let text = transcript(messages, EXTRACT_READS);
        self.extract(&text, self.cfg.max_facts + 3, session)
            .await
            .map(|_| ())
    }
}

#[async_trait]
impl MemoryProvider for LocalMemory {
    fn name(&self) -> &str {
        "local"
    }

    fn system_prompt_block(&self) -> String {
        "# Local memory\nActive: facts from earlier conversations are kept on this machine and \
         recalled with each message. local_memory_search looks for more, local_memory_add keeps \
         a fact the user states, local_memory_forget removes one by id."
            .into()
    }

    async fn prefetch(&self, query: &str, _session: Option<&str>) -> Result<Recall, String> {
        let found = self.search(query, self.cfg.recall_limit, now())?;
        if found.is_empty() {
            return Ok(Recall::default());
        }
        let lines: Vec<String> = found
            .iter()
            .map(|f| {
                let date = chrono::DateTime::from_timestamp(f.created_at, 0)
                    .map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_default();
                format!("- {} ({date})", f.text)
            })
            .collect();
        Ok(Recall {
            text: format!("## Local memory\n{}", lines.join("\n")),
            items: lines.len(),
        })
    }

    async fn sync_turn(
        &self,
        user: &str,
        assistant: &str,
        session: Option<&str>,
    ) -> Result<(), String> {
        self.remember_exchange(user, assistant, session).await
    }

    async fn end_session(&self, messages: &[Message], session: Option<&str>) -> Result<(), String> {
        self.remember_conversation(messages, session).await
    }

    async fn before_compress(
        &self,
        messages: &[Message],
        session: Option<&str>,
    ) -> Result<(), String> {
        self.remember_conversation(messages, session).await
    }

    async fn mirror(&self, action: &str, scope: &str, text: &str) -> Result<(), String> {
        let kind = if scope == "user" { "user" } else { "memory" };
        match action {
            "add" | "replace" => self.add(text, kind, None).map(|_| ()),
            "remove" => self.forget_text(text).map(|_| ()),
            _ => Ok(()),
        }
    }
}

fn fact_json(f: &Fact) -> Value {
    json!({
        "id": f.id,
        "fact": f.text,
        "kind": f.kind,
        "saved": chrono::DateTime::from_timestamp(f.created_at, 0).map(|d| d.format("%Y-%m-%d").to_string()),
    })
}

#[async_trait]
impl ExternalMemory for LocalMemory {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        let search = self.clone();
        let add = self.clone();
        let forget = self;
        vec![
            tool(
                "local_memory_search",
                "Search the facts remembered from earlier conversations (kept on this machine); \
                 best matches first, newer ones weigh more. Without a query, the newest facts.",
                params(
                    json!({
                        "query": {"type": "string", "description": "What to look for."},
                        "limit": {"type": "integer", "description": "Max results (default 10, max 50)."}
                    }),
                    &[],
                ),
                move |args: Value| {
                    let m = search.clone();
                    async move {
                        let limit = opt_u64(&args, "limit").unwrap_or(10).clamp(1, 50) as usize;
                        let found = match memory_kit::opt(&args, "query") {
                            Some(q) => m.search(&q, limit, now()),
                            None => m.recent(limit),
                        };
                        Ok(match found {
                            Ok(f) if f.is_empty() => ToolOutput::ok("No matching facts."),
                            Ok(f) => json_result(
                                "Search",
                                Ok::<_, String>(json!({
                                    "facts": f.iter().map(fact_json).collect::<Vec<_>>()
                                })),
                            ),
                            Err(e) => ToolOutput::error(format!("Search failed: {e}")),
                        })
                    }
                },
            ),
            tool(
                "local_memory_add",
                "Keep a lasting fact about the user or their work, word for word. Call it when \
                 the user states a preference, a decision or a detail worth remembering; never \
                 for secrets.",
                params(
                    json!({"fact": {"type": "string", "description": "One short sentence."}}),
                    &["fact"],
                ),
                move |args: Value| {
                    let m = add.clone();
                    async move {
                        let fact = arg("local_memory_add", &args, "fact")?;
                        Ok(match m.add(&fact, "added", None) {
                            Ok(Some(id)) => ToolOutput::ok(format!("Kept as fact {id}.")),
                            Ok(None) => ToolOutput::ok("Already remembered."),
                            Err(e) => ToolOutput::error(format!("Not kept: {e}")),
                        })
                    }
                },
            ),
            tool(
                "local_memory_forget",
                "Forget a remembered fact by its id (from local_memory_search), when it is wrong \
                 or the user asks.",
                params(json!({"id": {"type": "integer"}}), &["id"]),
                move |args: Value| {
                    let m = forget.clone();
                    async move {
                        let Some(id) = args.get("id").and_then(Value::as_i64) else {
                            return Ok(ToolOutput::error("local_memory_forget needs id"));
                        };
                        Ok(match m.forget(id) {
                            Ok(true) => ToolOutput::ok(format!("Forgot fact {id}.")),
                            Ok(false) => ToolOutput::error(format!("No fact {id}.")),
                            Err(e) => ToolOutput::error(e),
                        })
                    }
                },
            ),
        ]
    }

    fn describe(&self) -> String {
        let extraction = match (&self.cfg.model, self.cfg.extract) {
            (_, false) => "no model (local_memory_extract = off: notes only)".to_string(),
            (Some(model), true) => format!("facts extracted by {model}"),
            (None, true) => "facts extracted by the main model".to_string(),
        };
        format!(
            "local: {} ({} facts), {extraction}; stored on this machine only",
            self.cfg.db.display(),
            self.count()
        )
    }

    async fn probe(&self) -> Result<String, String> {
        let n = self.count();
        self.with(|c| {
            c.query_row("SELECT 1 FROM facts_fts LIMIT 1", [], |_| Ok(()))
                .optional()
        })?;
        Ok(format!("{} holds {n} facts", self.cfg.db.display()))
    }
}

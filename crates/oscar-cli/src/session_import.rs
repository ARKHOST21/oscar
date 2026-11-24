//! `oscar sessions import claude-code|codex`: a conversation from another
//! coding agent's transcripts, as an Oscar session to continue.
//!
//! - Claude Code keeps one JSONL file per session under
//!   `~/.claude/projects/<project>/<session id>.jsonl` (or
//!   `$CLAUDE_CONFIG_DIR/projects`); Codex CLI keeps rollouts under
//!   `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` (or
//!   `$CODEX_HOME/sessions`). `--from DIR` points elsewhere (the agent's
//!   folder or its sessions folder).
//! - What comes over: the user's and the assistant's messages, in order,
//!   with tool calls kept as text (`[tool Bash: ls -la]`, and a short
//!   `[result: …]`); reasoning, injected context and system prompts are
//!   left behind. Consecutive messages of one side are joined, and the
//!   conversation starts with the user, so any provider takes it. Every
//!   text is redacted (known secrets and token shapes) before it is stored.
//! - Only transcript files are opened: sign-in and credential files
//!   (`.credentials.json`, `auth.json`, anything named like a token or a
//!   key) never are, symbolic links are not followed out of the folder, and
//!   files are capped in size. The source files are never changed.
//! - The Oscar session is `imp-claude-<id>` / `imp-codex-<id>`, titled
//!   "Imported from Claude Code: …"; importing the same conversation again
//!   says where it already is (`--force` imports it afresh).
//! - `-r @claude:<id>` (or `@codex:<id>`, `@claude` for the newest)
//!   imports and resumes in one step.

use crate::Cfg;
use anyhow::{Result, anyhow, bail};
use oscar_core::Message;
use oscar_state::Store;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// The largest transcript read.
const MAX_FILE: u64 = 64 * 1024 * 1024;
/// Messages kept from one conversation (the most recent).
const MAX_MESSAGES: usize = 2_000;
/// Characters of a tool call's input, and of its result, kept as text.
const CALL_CHARS: usize = 300;
const RESULT_CHARS: usize = 300;
/// Characters of the title's first-message part.
const TITLE_CHARS: usize = 60;
/// How deep the rollout folders go (YYYY/MM/DD).
const MAX_DEPTH: usize = 5;

/// The agents whose transcripts Oscar reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
}

impl Agent {
    pub fn parse(name: &str) -> Option<Self> {
        match name
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase()
            .as_str()
        {
            "claude-code" | "claude" | "claudecode" => Some(Self::ClaudeCode),
            "codex" | "codex-cli" => Some(Self::Codex),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex CLI",
        }
    }

    fn short(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude",
            Self::Codex => "codex",
        }
    }

    /// The default transcripts folder.
    fn default_root(self) -> Option<PathBuf> {
        let from_env = |var: &str| {
            std::env::var_os(var)
                .filter(|v| !v.to_string_lossy().trim().is_empty())
                .map(PathBuf::from)
        };
        match self {
            Self::ClaudeCode => from_env("CLAUDE_CONFIG_DIR")
                .or_else(|| crate::profile_cmd::user_home().map(|h| h.join(".claude")))
                .map(|d| d.join("projects")),
            Self::Codex => from_env("CODEX_HOME")
                .or_else(|| crate::profile_cmd::user_home().map(|h| h.join(".codex")))
                .map(|d| d.join("sessions")),
        }
    }

    /// The transcripts folder for `--from DIR`: the folder itself, or its
    /// `projects` / `sessions` when it has one.
    fn root_in(self, dir: &Path) -> PathBuf {
        let inner = dir.join(match self {
            Self::ClaudeCode => "projects",
            Self::Codex => "sessions",
        });
        if inner.is_dir() {
            inner
        } else {
            dir.to_path_buf()
        }
    }
}

/// `oscar sessions import` arguments.
#[derive(clap::Args, Debug, Clone)]
pub struct ImportArgs {
    /// claude-code or codex.
    pub agent: String,
    /// Where its transcripts are (default ~/.claude/projects or
    /// ~/.codex/sessions; CLAUDE_CONFIG_DIR and CODEX_HOME are honoured).
    #[arg(long, value_name = "DIR")]
    pub from: Option<PathBuf>,
    /// The conversation to import: its id or a unique start of it.
    #[arg(long, value_name = "ID")]
    pub session: Option<String>,
    /// Import every conversation listed (newest first, up to --limit).
    #[arg(long, conflicts_with = "session")]
    pub all: bool,
    /// How many conversations to list or import.
    #[arg(long, default_value_t = 20)]
    pub limit: usize,
    /// Import again a conversation imported before (replacing that copy).
    #[arg(long)]
    pub force: bool,
    /// Show what would be imported; store nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// One transcript found.
#[derive(Debug, Clone)]
struct Found {
    path: PathBuf,
    id: String,
    modified: SystemTime,
}

/// A transcript read.
#[derive(Debug, Clone, Default, PartialEq)]
struct Parsed {
    id: Option<String>,
    cwd: Option<String>,
    /// The agent's own summary of it, when it wrote one.
    summary: Option<String>,
    /// `(user?, text)`, merged and starting with the user.
    turns: Vec<(bool, String)>,
}

impl Parsed {
    fn first_user_line(&self) -> Option<String> {
        self.turns
            .iter()
            .find(|(user, _)| *user)
            .and_then(|(_, text)| text.lines().map(str::trim).find(|l| !l.is_empty()))
            .map(str::to_string)
    }

    fn title(&self, agent: Agent) -> String {
        let what = self
            .summary
            .clone()
            .or_else(|| self.first_user_line())
            .unwrap_or_else(|| "a conversation".into());
        let what = oscar_state::sessions::clip(
            &oscar_core::redact(&what)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
            TITLE_CHARS,
        );
        format!("Imported from {}: {what}", agent.label())
    }
}

/// Whether a file may be opened: never a sign-in or credential file.
fn readable(path: &Path) -> bool {
    !crate::import_agents::refused(path)
        && path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().ends_with(".jsonl"))
}

/// A path inside `root` that is a regular file (symbolic links are not
/// followed), within the size cap.
fn regular_in(root: &Path, path: &Path) -> Option<SystemTime> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.file_type().is_file() || meta.len() > MAX_FILE {
        return None;
    }
    path.starts_with(root)
        .then(|| meta.modified().ok())
        .flatten()
}

/// The id a Codex rollout's file name carries (its last 36 characters,
/// when they look like a UUID).
fn rollout_id(stem: &str) -> Option<String> {
    let tail = stem.get(stem.len().checked_sub(36)?..)?;
    (tail.chars().filter(|c| *c == '-').count() == 4
        && tail.chars().all(|c| c.is_ascii_hexdigit() || c == '-'))
    .then(|| tail.to_string())
}

/// Transcripts under `root`, newest first.
fn list(agent: Agent, root: &Path) -> Vec<Found> {
    let mut found = Vec::new();
    match agent {
        Agent::ClaudeCode => {
            for project in read_dir(root) {
                if !std::fs::symlink_metadata(&project).is_ok_and(|m| m.is_dir()) {
                    continue;
                }
                for path in read_dir(&project) {
                    if !readable(&path) {
                        continue;
                    }
                    let Some(modified) = regular_in(root, &path) else {
                        continue;
                    };
                    let id = path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    found.push(Found { path, id, modified });
                }
            }
        }
        Agent::Codex => {
            let mut stack = vec![(root.to_path_buf(), 0usize)];
            while let Some((dir, depth)) = stack.pop() {
                for path in read_dir(&dir) {
                    let Ok(meta) = std::fs::symlink_metadata(&path) else {
                        continue;
                    };
                    if meta.is_dir() {
                        if depth < MAX_DEPTH {
                            stack.push((path, depth + 1));
                        }
                        continue;
                    }
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if !name.starts_with("rollout-") || !readable(&path) {
                        continue;
                    }
                    let Some(modified) = regular_in(root, &path) else {
                        continue;
                    };
                    let stem = name.trim_end_matches(".jsonl");
                    let id = rollout_id(stem).unwrap_or_else(|| stem.to_string());
                    found.push(Found { path, id, modified });
                }
            }
        }
    }
    found.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.id.cmp(&b.id)));
    found
}

fn read_dir(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|entries| entries.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    out.sort();
    out
}

/// The JSON objects of a JSONL file; unreadable lines are skipped.
fn lines(path: &Path) -> Result<Vec<Value>> {
    let text = std::fs::read(path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&text);
    Ok(text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(Value::is_object)
        .collect())
}

/// User text that is context the other agent injected, not typed.
fn injected(text: &str) -> bool {
    const TAGS: [&str; 12] = [
        "<system-reminder",
        "<command-name",
        "<command-message",
        "<command-args",
        "<local-command-stdout",
        "<local-command-stderr",
        "<environment_context",
        "<user_instructions",
        "<permissions",
        "<turn_context",
        "<skills_instructions",
        "<user-prompt-submit-hook",
    ];
    let start = text.trim_start().to_ascii_lowercase();
    TAGS.iter().any(|t| start.starts_with(t)) || start.starts_with("caveat: the messages below")
}

/// `text` redacted and cut to `max` characters, on one line.
fn short(text: &str, max: usize) -> String {
    let one = oscar_core::redact(text)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    oscar_state::sessions::clip(&one, max)
}

/// A tool call as text.
fn call_text(name: &str, input: &Value) -> String {
    let name: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
        .take(64)
        .collect();
    let input = match input {
        Value::String(s) => s.clone(),
        Value::Object(map) => {
            // The usual one-field inputs read best as their value.
            let wanted = [
                "command",
                "cmd",
                "file_path",
                "path",
                "pattern",
                "url",
                "query",
            ];
            match wanted.iter().find_map(|k| map.get(*k)) {
                Some(Value::String(s)) => s.clone(),
                Some(Value::Array(parts)) => parts
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" "),
                _ => input.to_string(),
            }
        }
        Value::Null => String::new(),
        other => other.to_string(),
    };
    if input.trim().is_empty() {
        format!("[tool {name}]")
    } else {
        format!("[tool {name}: {}]", short(&input, CALL_CHARS))
    }
}

fn result_text(content: &str, error: bool) -> String {
    let what = if error { "error" } else { "result" };
    if content.trim().is_empty() {
        format!("[{what}]")
    } else {
        format!("[{what}: {}]", short(content, RESULT_CHARS))
    }
}

/// The text of a content block list (or a string).
fn block_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter_map(|b| match b["type"].as_str() {
                Some("text" | "input_text" | "output_text") => {
                    b["text"].as_str().map(str::to_string)
                }
                None => b.as_str().map(str::to_string),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Join consecutive messages of one side; start with the user; keep the
/// most recent [`MAX_MESSAGES`].
fn merge(raw: Vec<(bool, String)>) -> Vec<(bool, String)> {
    let mut out: Vec<(bool, String)> = Vec::new();
    for (user, text) in raw {
        let text = text.trim();
        if text.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some((last, joined)) if *last == user => {
                joined.push_str("\n\n");
                joined.push_str(text);
            }
            _ => out.push((user, text.to_string())),
        }
    }
    if out.len() > MAX_MESSAGES {
        out.drain(..out.len() - MAX_MESSAGES);
    }
    if out.first().is_some_and(|(user, _)| !*user) {
        out.insert(
            0,
            (
                true,
                "(The imported conversation starts with the assistant's reply.)".to_string(),
            ),
        );
    }
    out
}

/// A Claude Code session file.
fn parse_claude(path: &Path) -> Result<Parsed> {
    let mut parsed = Parsed::default();
    let mut raw: Vec<(bool, String)> = Vec::new();
    for line in lines(path)? {
        match line["type"].as_str().unwrap_or("") {
            "summary" => {
                if let Some(s) = line["summary"].as_str().filter(|s| !s.trim().is_empty()) {
                    parsed.summary = Some(s.trim().to_string());
                }
            }
            kind @ ("user" | "assistant") => {
                if line["isSidechain"].as_bool() == Some(true)
                    || line["isMeta"].as_bool() == Some(true)
                {
                    continue;
                }
                if parsed.cwd.is_none() {
                    parsed.cwd = line["cwd"].as_str().map(str::to_string);
                }
                if parsed.id.is_none() {
                    parsed.id = line["sessionId"].as_str().map(str::to_string);
                }
                let content = &line["message"]["content"];
                if kind == "user" {
                    match content {
                        Value::String(text) if !injected(text) => {
                            raw.push((true, oscar_core::redact(text)));
                        }
                        Value::Array(blocks) => {
                            for block in blocks {
                                match block["type"].as_str() {
                                    Some("text") => {
                                        let text = block["text"].as_str().unwrap_or("");
                                        if !injected(text) {
                                            raw.push((true, oscar_core::redact(text)));
                                        }
                                    }
                                    // A tool's result belongs with the call.
                                    Some("tool_result") => raw.push((
                                        false,
                                        result_text(
                                            &block_text(&block["content"]),
                                            block["is_error"].as_bool() == Some(true),
                                        ),
                                    )),
                                    Some("image") => raw.push((true, "[image]".into())),
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                } else {
                    let blocks = match content {
                        Value::Array(blocks) => blocks.clone(),
                        Value::String(text) => {
                            vec![serde_json::json!({"type": "text", "text": text})]
                        }
                        _ => Vec::new(),
                    };
                    for block in blocks {
                        match block["type"].as_str() {
                            Some("text") => raw.push((
                                false,
                                oscar_core::redact(block["text"].as_str().unwrap_or("")),
                            )),
                            Some("tool_use") => raw.push((
                                false,
                                call_text(
                                    block["name"].as_str().unwrap_or("tool"),
                                    &block["input"],
                                ),
                            )),
                            // Thinking stays private.
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
    }
    parsed.turns = merge(raw);
    Ok(parsed)
}

/// A Codex CLI rollout (the current `type` + `payload` lines, and the
/// older bare items).
fn parse_codex(path: &Path) -> Result<Parsed> {
    let mut parsed = Parsed::default();
    let mut raw: Vec<(bool, String)> = Vec::new();
    for line in lines(path)? {
        let (kind, item) = match (line["type"].as_str(), line.get("payload")) {
            (Some(kind), Some(payload)) if payload.is_object() => {
                (kind.to_string(), payload.clone())
            }
            // Older rollouts: the first line is the session, then items.
            (None, _) if line.get("id").is_some() => ("session_meta".to_string(), line.clone()),
            (Some(_), None) => ("response_item".to_string(), line.clone()),
            _ => continue,
        };
        match kind.as_str() {
            "session_meta" => {
                if parsed.cwd.is_none() {
                    parsed.cwd = item["cwd"].as_str().map(str::to_string);
                }
                if parsed.id.is_none() {
                    parsed.id = item["id"]
                        .as_str()
                        .or_else(|| item["session_id"].as_str())
                        .map(str::to_string);
                }
            }
            "response_item" => match item["type"].as_str().unwrap_or("") {
                "message" => {
                    let text = block_text(&item["content"]);
                    match item["role"].as_str() {
                        Some("user") if !injected(&text) => {
                            raw.push((true, oscar_core::redact(&text)))
                        }
                        Some("assistant") => raw.push((false, oscar_core::redact(&text))),
                        // System and developer text, injected context.
                        _ => {}
                    }
                }
                "function_call" => {
                    let args = item["arguments"]
                        .as_str()
                        .and_then(|a| serde_json::from_str::<Value>(a).ok())
                        .unwrap_or_else(|| item["arguments"].clone());
                    raw.push((
                        false,
                        call_text(item["name"].as_str().unwrap_or("tool"), &args),
                    ));
                }
                "custom_tool_call" => raw.push((
                    false,
                    call_text(item["name"].as_str().unwrap_or("tool"), &item["input"]),
                )),
                "local_shell_call" => {
                    raw.push((false, call_text("shell", &item["action"]["command"])))
                }
                "function_call_output" | "custom_tool_call_output" => {
                    let output = match &item["output"] {
                        Value::String(s) => serde_json::from_str::<Value>(s)
                            .ok()
                            .and_then(|v| v["output"].as_str().map(str::to_string))
                            .unwrap_or_else(|| s.clone()),
                        other => block_text(other),
                    };
                    raw.push((false, result_text(&output, false)));
                }
                // Reasoning stays private.
                _ => {}
            },
            _ => {}
        }
    }
    parsed.turns = merge(raw);
    Ok(parsed)
}

fn parse(agent: Agent, path: &Path) -> Result<Parsed> {
    match agent {
        Agent::ClaudeCode => parse_claude(path),
        Agent::Codex => parse_codex(path),
    }
}

/// The Oscar session id for conversation `id`.
fn session_id(agent: Agent, id: &str) -> String {
    let clean: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect();
    format!("imp-{}-{}", agent.short(), clean)
}

/// What importing one conversation came to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Outcome {
    Imported { session: String, messages: usize },
    Already { session: String },
    Empty,
}

fn import_one(
    cfg: &Cfg,
    store: &Store,
    agent: Agent,
    found: &Found,
    force: bool,
    dry_run: bool,
) -> Result<Outcome> {
    let parsed = parse(agent, &found.path)?;
    if parsed.turns.is_empty() {
        return Ok(Outcome::Empty);
    }
    let id = parsed.id.clone().unwrap_or_else(|| found.id.clone());
    let session = session_id(agent, &id);
    if store.session_exists(&session)? {
        if !force {
            return Ok(Outcome::Already { session });
        }
        if !dry_run {
            store.delete_session(&session)?;
        }
    }
    if dry_run {
        return Ok(Outcome::Imported {
            session,
            messages: parsed.turns.len(),
        });
    }
    // The conversation's folder when it is on this machine, else ours.
    let workspace = parsed
        .cwd
        .as_deref()
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(|| cfg.workspace.clone());
    let model = cfg.settings.model_id().unwrap_or("imported").to_string();
    store.create_session_with_id(&session, &model, &workspace.display().to_string())?;
    for (user, text) in &parsed.turns {
        let message = if *user {
            Message::user(text.clone())
        } else {
            Message::assistant(text.clone(), Vec::new())
        };
        store.append(&session, &message)?;
    }
    store.set_session_title(&session, Some(&parsed.title(agent)))?;
    Ok(Outcome::Imported {
        session,
        messages: parsed.turns.len(),
    })
}

fn root_for(agent: Agent, from: Option<&Path>) -> Result<PathBuf> {
    let root = match from {
        Some(dir) => agent.root_in(dir),
        None => agent
            .default_root()
            .ok_or_else(|| anyhow!("HOME is not set; point to the transcripts with --from DIR"))?,
    };
    if !root.is_dir() {
        bail!(
            "{} not found: {} keeps its transcripts there (or point to them with --from DIR)",
            root.display(),
            agent.label()
        );
    }
    Ok(root.canonicalize().unwrap_or(root))
}

/// The transcript `wanted` names: an id or a unique start of one (at least
/// four characters).
fn pick<'a>(found: &'a [Found], wanted: &str) -> Result<&'a Found> {
    let wanted = wanted.trim();
    if let Some(one) = found.iter().find(|f| f.id == wanted) {
        return Ok(one);
    }
    let matching: Vec<&Found> = if wanted.len() >= 4 {
        found.iter().filter(|f| f.id.starts_with(wanted)).collect()
    } else {
        Vec::new()
    };
    match matching.as_slice() {
        [one] => Ok(one),
        [] => bail!(
            "no conversation {} (`oscar sessions import <agent>` lists them)",
            crate::visible_inline(wanted)
        ),
        _ => bail!(
            "{} starts {} conversations; give more of the id",
            crate::visible_inline(wanted),
            matching.len()
        ),
    }
}

fn say(outcome: &Outcome, agent: Agent, found: &Found, dry_run: bool) {
    match outcome {
        Outcome::Imported { session, messages } if dry_run => println!(
            "would import {} {} as {session} ({messages} messages)",
            agent.label(),
            found.id
        ),
        Outcome::Imported { session, messages } => println!(
            "imported {} {} as {session} ({messages} messages); continue it with `oscar -r {session}`",
            agent.label(),
            found.id
        ),
        Outcome::Already { session } => println!(
            "{} {} was imported before as {session} (`--force` imports it afresh)",
            agent.label(),
            found.id
        ),
        Outcome::Empty => println!(
            "{} {}: no conversation in it, nothing imported",
            agent.label(),
            found.id
        ),
    }
}

/// `oscar sessions import`.
pub fn command(cfg: &Cfg, args: ImportArgs) -> Result<()> {
    let agent = Agent::parse(&args.agent).ok_or_else(|| {
        anyhow!(
            "`{}` is not an agent Oscar imports sessions from (use claude-code or codex)",
            crate::visible_inline(&args.agent)
        )
    })?;
    let root = root_for(agent, args.from.as_deref())?;
    let found = list(agent, &root);
    if found.is_empty() {
        println!("No {} conversations in {}.", agent.label(), root.display());
        return Ok(());
    }
    let store = Store::open(&cfg.db)?;
    let chosen: Vec<&Found> = if let Some(wanted) = &args.session {
        vec![pick(&found, wanted)?]
    } else if args.all {
        found.iter().take(args.limit.max(1)).collect()
    } else {
        let shown: Vec<&Found> = found.iter().take(args.limit.max(1)).collect();
        println!(
            "{} conversations in {} (newest first):",
            agent.label(),
            root.display()
        );
        for (i, f) in shown.iter().enumerate() {
            let parsed = parse(agent, &f.path).unwrap_or_default();
            let when: chrono::DateTime<chrono::Local> = f.modified.into();
            let imported = store
                .session_exists(&session_id(agent, parsed.id.as_deref().unwrap_or(&f.id)))
                .unwrap_or(false);
            println!(
                "{:>3}. {}  {}  {} messages{}  {}",
                i + 1,
                when.format("%Y-%m-%d %H:%M"),
                f.id,
                parsed.turns.len(),
                if imported { ", imported" } else { "" },
                crate::visible_inline(&parsed.title(agent))
            );
        }
        if !crate::setup::terminal() {
            println!("\nImport one with --session <id>, or all of these with --all.");
            return Ok(());
        }
        let answer = crate::setup::ask(&format!(
            "Import which? [1-{}, empty to cancel] ",
            shown.len()
        ))?;
        if answer.is_empty() {
            return Ok(());
        }
        let n: usize = answer
            .parse()
            .ok()
            .filter(|n| (1..=shown.len()).contains(n))
            .ok_or_else(|| anyhow!("pick a number from 1 to {}", shown.len()))?;
        vec![shown[n - 1]]
    };
    for f in chosen {
        match import_one(cfg, &store, agent, f, args.force, args.dry_run) {
            Ok(outcome) => say(&outcome, agent, f, args.dry_run),
            Err(e) => eprintln!("{} {}: not imported: {e:#}", agent.label(), f.id),
        }
    }
    Ok(())
}

/// `-r @claude:<id>`, `@codex:<id>`, `@claude` (the newest): the Oscar
/// session to resume, imported first when it is not yet. `None` when `name`
/// is not such a shortcut.
pub fn shortcut(cfg: &Cfg, name: &str) -> Result<Option<String>> {
    let Some(rest) = name.trim().strip_prefix('@') else {
        return Ok(None);
    };
    let (agent, wanted) = rest.split_once(':').unwrap_or((rest, ""));
    let Some(agent) = Agent::parse(agent) else {
        return Ok(None);
    };
    let root = root_for(agent, None)?;
    let found = list(agent, &root);
    let chosen = if wanted.trim().is_empty() || wanted.trim() == "latest" {
        found
            .first()
            .ok_or_else(|| anyhow!("no {} conversations in {}", agent.label(), root.display()))?
    } else {
        pick(&found, wanted)?
    };
    let store = Store::open(&cfg.db)?;
    match import_one(cfg, &store, agent, chosen, false, false)? {
        Outcome::Imported { session, messages } => {
            eprintln!(
                "imported {} {} as {session} ({messages} messages)",
                agent.label(),
                chosen.id
            );
            Ok(Some(session))
        }
        Outcome::Already { session } => Ok(Some(session)),
        Outcome::Empty => bail!("{} {} has no conversation in it", agent.label(), chosen.id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_and_ids() {
        assert_eq!(Agent::parse("@claude"), Some(Agent::ClaudeCode));
        assert_eq!(Agent::parse("Codex"), Some(Agent::Codex));
        assert_eq!(Agent::parse("cursor"), None);
        assert_eq!(session_id(Agent::Codex, "abc/../x y"), "imp-codex-abcxy");
        assert_eq!(
            rollout_id("rollout-2026-08-15T10-11-12-0199a1b2-c3d4-4e5f-8a9b-0c1d2e3f4a5b"),
            Some("0199a1b2-c3d4-4e5f-8a9b-0c1d2e3f4a5b".into())
        );
        assert_eq!(rollout_id("rollout-short"), None);
    }

    #[test]
    fn turns_merge_and_start_with_the_user() {
        let merged = merge(vec![
            (false, "hello from before".into()),
            (false, "[tool Bash: ls]".into()),
            (true, "next".into()),
            (true, "  ".into()),
            (true, "more".into()),
        ]);
        assert_eq!(merged.len(), 3);
        assert!(merged[0].0);
        assert_eq!(merged[1].1, "hello from before\n\n[tool Bash: ls]");
        assert_eq!(merged[2].1, "next\n\nmore");
    }

    #[test]
    fn tool_calls_read_as_text() {
        assert_eq!(
            call_text(
                "Bash",
                &serde_json::json!({"command": "ls -la", "description": "x"})
            ),
            "[tool Bash: ls -la]"
        );
        assert_eq!(
            call_text(
                "shell",
                &serde_json::json!({"command": ["bash", "-lc", "cargo test"]})
            ),
            "[tool shell: bash -lc cargo test]"
        );
        assert_eq!(call_text("evil\nname", &Value::Null), "[tool evilname]");
        assert!(injected("<system-reminder>x</system-reminder>"));
        assert!(injected("  <environment_context>"));
        assert!(!injected("fix the <b> tag"));
    }
}

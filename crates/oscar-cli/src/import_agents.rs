//! `oscar import claude-code|codex|grok-build`: what maps cleanly from another
//! coding agent's setup.
//!
//! - Instruction files (`~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`,
//!   Cursor's user rules): Oscar has no global instruction file, so they are
//!   saved to `$OSCAR_HOME/import-leftovers/<agent>-instructions.md` with a
//!   note on where they belong (memory, SOUL.md, or a project's AGENTS.md,
//!   which Oscar reads from the workspace along with CLAUDE.md and
//!   `.cursorrules`).
//! - MCP server definitions (`~/.claude.json`, the workspace's `.mcp.json`,
//!   `~/.codex/config.toml`, `~/.cursor/mcp.json`): into `mcp.json`, marked
//!   `untrusted` and switched off until you look at them (`oscar mcp
//!   enable <name>`). A value that looks like a secret is never copied: an
//!   environment entry is left out and named, a header becomes a
//!   `${MCP_<SERVER>_<HEADER>}` reference to fill in credentials.env.
//! - Skills (`skills/<name>/SKILL.md`) and custom commands or prompts
//!   (`commands/*.md`, `prompts/*.md`): skill proposals, never enabled
//!   silently; `oscar proposals` lists them to accept or reject.
//!
//! Never read: sign-in and credential files (`.credentials.json`,
//! `auth.json`, `cli-config.json`, any `.env`), and nothing is ever copied
//! from them. Approval rules, hooks and model settings are not carried over
//! (they are listed as skipped). `--dry-run` shows the plan only; without
//! `--apply` a terminal is asked, anything else only shows it.

use crate::import_cmd::{LEFTOVERS, env_name, secret_name};
use anyhow::{Result, anyhow, bail};
use oscar_learn::{Kind, Proposal, ProposalFile, ProposalStore};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// The largest file read from the other agent's folder.
const MAX_FILE: u64 = 1024 * 1024;

/// An agent Oscar imports from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    ClaudeCode,
    Codex,
    /// Grok Build, which was Cursor and keeps its settings in `.cursor`.
    Cursor,
}

impl Agent {
    pub const NAMES: [&'static str; 3] = ["claude-code", "codex", "grok-build"];

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "claude-code" | "claude" | "claudecode" => Some(Self::ClaudeCode),
            "codex" | "codex-cli" => Some(Self::Codex),
            "grok-build" | "cursor" => Some(Self::Cursor),
            _ => None,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex CLI",
            Self::Cursor => "Grok Build",
        }
    }

    fn folder(self) -> &'static str {
        match self {
            Self::ClaudeCode => ".claude",
            Self::Codex => ".codex",
            Self::Cursor => ".cursor",
        }
    }
}

/// Whether a file of the other agent's folder may be opened: never a sign-in
/// or credential file, never an env file.
pub fn refused(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.contains("credential")
        || name == "auth.json"
        || name == "cli-config.json"
        || name.ends_with(".env")
        || name == ".env"
        || name.contains("oauth")
        || name.contains("token")
        || name.ends_with(".pem")
        || name.ends_with(".key")
}

/// Reads the other agent's files, refusing the ones it must never open.
struct Source {
    agent: Agent,
    /// `~/.claude`, `~/.codex`, `~/.cursor` (or `--from`).
    root: PathBuf,
    /// The workspace, for project-level definitions.
    workspace: PathBuf,
}

impl Source {
    fn read(&self, path: &Path) -> Option<String> {
        if refused(path) || !path.is_file() {
            return None;
        }
        let meta = std::fs::symlink_metadata(path).ok()?;
        if meta.file_type().is_symlink() || meta.len() > MAX_FILE {
            return None;
        }
        std::fs::read_to_string(path).ok()
    }

    /// `~/.claude.json`: beside the folder.
    fn claude_json(&self) -> PathBuf {
        self.root
            .parent()
            .map(|p| p.join(".claude.json"))
            .unwrap_or_else(|| PathBuf::from(".claude.json"))
    }

    /// A path for messages: `~/.claude/commands/x.md`.
    fn shown(&self, path: &Path) -> String {
        if let Ok(rest) = path.strip_prefix(&self.root) {
            return format!("~/{}/{}", self.agent.folder(), rest.display());
        }
        if let Ok(rest) = path.strip_prefix(&self.workspace) {
            return format!("./{}", rest.display());
        }
        path.display().to_string()
    }
}

/// One instruction file found.
#[derive(Debug)]
struct Instruction {
    from: String,
    text: String,
    redacted: bool,
}

#[derive(Debug)]
struct ServerPlan {
    name: String,
    from: String,
    outcome: Result<Value, String>,
    notes: Vec<String>,
}

#[derive(Debug)]
struct SkillPlan {
    name: String,
    from: String,
    outcome: Result<Proposal, String>,
    notes: Vec<String>,
}

#[derive(Debug, Default)]
struct Plan {
    instructions: Vec<Instruction>,
    servers: Vec<ServerPlan>,
    skills: Vec<SkillPlan>,
    notes: Vec<String>,
    skipped: Vec<String>,
}

impl Plan {
    fn is_empty(&self) -> bool {
        self.instructions.is_empty() && self.servers.is_empty() && self.skills.is_empty()
    }
}

// ---- Instructions ---------------------------------------------------------------

/// Cursor rules carry routing metadata in frontmatter; only the body counts.
fn rule_body(text: &str) -> String {
    match oscar_skills::split_frontmatter(text) {
        Ok((_, body)) => body.trim().to_string(),
        Err(_) => text.trim().to_string(),
    }
}

fn instruction(source: &Source, path: &Path, body: String) -> Option<Instruction> {
    let body = body.trim().to_string();
    if body.is_empty() {
        return None;
    }
    let clean = oscar_core::redact(&body);
    Some(Instruction {
        from: source.shown(path),
        redacted: clean != body,
        text: clean,
    })
}

fn plan_instructions(source: &Source, plan: &mut Plan) {
    let mut files: Vec<(PathBuf, bool)> = Vec::new();
    match source.agent {
        Agent::ClaudeCode => files.push((source.root.join("CLAUDE.md"), false)),
        Agent::Codex => {
            files.push((source.root.join("AGENTS.override.md"), false));
            files.push((source.root.join("AGENTS.md"), false));
        }
        Agent::Cursor => {
            files.push((source.root.join("AGENTS.md"), false));
            if let Ok(entries) = std::fs::read_dir(source.root.join("rules")) {
                let mut rules: Vec<PathBuf> = entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|x| x == "md" || x == "mdc"))
                    .collect();
                rules.sort();
                files.extend(rules.into_iter().map(|p| (p, true)));
            }
        }
    }
    for (path, rule) in files {
        if let Some(text) = source.read(&path) {
            let body = if rule { rule_body(&text) } else { text };
            if let Some(found) = instruction(source, &path, body) {
                plan.instructions.push(found);
            }
        }
    }
    // What the workspace already gives Oscar.
    let ws = &source.workspace;
    let has = |name: &str| ws.join(name).is_file();
    if has("AGENTS.md") && (has("CLAUDE.md") || has(".cursorrules")) {
        plan.notes.push(
            "this workspace has AGENTS.md and CLAUDE.md or .cursorrules: Oscar reads AGENTS.md \
             only, so move what matters from the others into it"
                .into(),
        );
    } else if has("CLAUDE.md") || has(".cursorrules") {
        plan.notes.push(
            "this workspace's CLAUDE.md / .cursorrules are read by Oscar already; nothing to do"
                .into(),
        );
    }
}

// ---- MCP servers ----------------------------------------------------------------

fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// One server definition, in Claude Code's / Cursor's shape (Codex's is
/// turned into it first), as an Oscar `mcp.json` entry: untrusted, off,
/// and without any value that looks like a secret.
fn server_entry(name: &str, entry: &Value) -> (Result<Value, String>, Vec<String>) {
    let mut notes = Vec::new();
    let outcome = (|| -> Result<Value, String> {
        oscar_mcp::config::check_name(name)?;
        let mut server = Map::new();
        if let Some(command) = as_text(&entry["command"]).filter(|c| !c.trim().is_empty()) {
            server.insert("command".into(), json!(command));
            let args: Vec<String> = entry["args"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(as_text)
                .collect();
            if !args.is_empty() {
                server.insert("args".into(), json!(args));
            }
            let mut env = Map::new();
            for (key, value) in entry["env"].as_object().into_iter().flatten() {
                let Some(value) = as_text(value) else {
                    continue;
                };
                if value.contains("${") {
                    notes.push(format!(
                        "{key} referred to a variable of the other agent; set its value in \
                         the server's env in mcp.json"
                    ));
                } else if secret_name(key)
                    || oscar_core::secret::looks_like_secret(&value).is_some()
                {
                    notes.push(format!(
                        "{key} not copied (it looks like a secret); add it to the server's env \
                         in mcp.json yourself"
                    ));
                } else {
                    env.insert(key.clone(), json!(value));
                }
            }
            if !env.is_empty() {
                server.insert("env".into(), Value::Object(env));
            }
            if let Some(cwd) = as_text(&entry["cwd"]).filter(|c| !c.trim().is_empty()) {
                server.insert("cwd".into(), json!(cwd));
            }
        } else if let Some(url) = as_text(&entry["url"]).filter(|u| !u.trim().is_empty()) {
            if oscar_core::secret::looks_like_secret(&url).is_some() {
                return Err("its URL carries what looks like a key".into());
            }
            server.insert("url".into(), json!(url));
            let mut headers = Map::new();
            for (key, value) in entry["headers"].as_object().into_iter().flatten() {
                let Some(value) = as_text(value) else {
                    continue;
                };
                let literal_secret = !value.contains("${")
                    && (secret_name(key)
                        || oscar_core::secret::looks_like_secret(&value).is_some());
                if literal_secret {
                    let var = env_name(name, key);
                    headers.insert(key.clone(), json!(format!("${{{var}}}")));
                    notes.push(format!(
                        "header {key} now reads ${{{var}}}: set {var} in credentials.env (the \
                         value was not copied)"
                    ));
                } else {
                    headers.insert(key.clone(), json!(value));
                }
            }
            if !headers.is_empty() {
                server.insert("headers".into(), Value::Object(headers));
            }
            if as_text(&entry["type"]).is_some_and(|t| t.eq_ignore_ascii_case("sse")) {
                notes.push("it used the older SSE transport; Oscar speaks Streamable HTTP".into());
            }
        } else {
            return Err("neither a command nor a url".into());
        }
        if let Some(timeout) = entry["timeout"].as_u64() {
            server.insert("timeout".into(), json!(timeout));
        }
        server.insert("trust".into(), json!("untrusted"));
        server.insert("enabled".into(), json!(false));
        Ok(Value::Object(server))
    })();
    (outcome, notes)
}

/// `mcpServers` of a JSON file (Claude Code, Cursor), with where each
/// came from.
fn json_servers(value: &Value, key: &str) -> Vec<(String, Value)> {
    value[key]
        .as_object()
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

/// The `[mcp_servers.<name>]` tables of Codex's config.toml, as JSON in
/// Claude Code's shape. A small reader for what those tables hold: strings,
/// numbers, booleans, string arrays and inline tables.
pub(crate) fn codex_servers(text: &str) -> Result<Vec<(String, Value)>, String> {
    let mut servers: Vec<(String, Map<String, Value>)> = Vec::new();
    // The server and, for `[mcp_servers.<name>.env]`, the sub-table.
    let mut current: Option<(String, Option<String>)> = None;
    let mut lines = text.lines().enumerate().peekable();
    while let Some((number, raw)) = lines.next() {
        let line = strip_comment(raw).trim().to_string();
        if line.is_empty() {
            continue;
        }
        let at = |msg: &str| format!("config.toml line {}: {msg}", number + 1);
        if line.starts_with('[') {
            current = None;
            let inner = line.trim_start_matches('[').trim_end_matches(']').trim();
            let parts = split_key_path(inner);
            if parts.first().map(String::as_str) == Some("mcp_servers") && parts.len() >= 2 {
                let name = parts[1].clone();
                if !servers.iter().any(|(n, _)| *n == name) {
                    servers.push((name.clone(), Map::new()));
                }
                current = Some((name, parts.get(2).cloned()));
            }
            continue;
        }
        let Some((server, sub)) = &current else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            return Err(at("expected key = value"));
        };
        let mut value = value.trim().to_string();
        // An array over several lines.
        while value.starts_with('[') && !balanced(&value) {
            let Some((_, next)) = lines.next() else {
                return Err(at("unterminated array"));
            };
            value.push(' ');
            value.push_str(strip_comment(next).trim());
        }
        let key = key.trim().trim_matches('"').to_string();
        let parsed = toml_value(&value).map_err(|e| at(&e))?;
        let Some((_, table)) = servers.iter_mut().find(|(n, _)| n == server) else {
            continue;
        };
        match sub {
            Some(sub) => {
                let entry = table
                    .entry(sub.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                if let Value::Object(map) = entry {
                    map.insert(key, parsed);
                }
            }
            None => {
                table.insert(key, parsed);
            }
        }
    }
    Ok(servers
        .into_iter()
        .map(|(name, mut table)| {
            // Codex's names for the same things.
            if let Some(headers) = table.remove("http_headers") {
                table.insert("headers".into(), headers);
            }
            let mut headers = table
                .remove("headers")
                .and_then(|h| h.as_object().cloned())
                .unwrap_or_default();
            if let Some(var) = table
                .remove("bearer_token_env_var")
                .and_then(|v| as_text(&v))
            {
                headers.insert("Authorization".into(), json!(format!("Bearer ${{{var}}}")));
            }
            if let Some(env_headers) = table.remove("env_http_headers")
                && let Some(map) = env_headers.as_object()
            {
                for (header, var) in map {
                    if let Some(var) = as_text(var) {
                        headers.insert(header.clone(), json!(format!("${{{var}}}")));
                    }
                }
            }
            if !headers.is_empty() {
                table.insert("headers".into(), Value::Object(headers));
            }
            if let Some(secs) = table.remove("tool_timeout_sec") {
                table.insert("timeout".into(), secs);
            }
            (name, Value::Object(table))
        })
        .collect())
}

fn strip_comment(line: &str) -> &str {
    let mut quoted = false;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match c {
            '\\' if quoted => escaped = !escaped,
            '"' if !escaped => quoted = !quoted,
            '#' if !quoted => return &line[..i],
            _ => escaped = false,
        }
        if c != '\\' {
            escaped = false;
        }
    }
    line
}

fn balanced(text: &str) -> bool {
    let mut depth = 0i32;
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '[' if !quoted => depth += 1,
            ']' if !quoted => depth -= 1,
            _ => {}
        }
    }
    depth <= 0
}

/// `a.b."c.d"` → [a, b, c.d].
fn split_key_path(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in text.chars() {
        match c {
            '"' | '\'' => quoted = !quoted,
            '.' if !quoted => {
                parts.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(c),
        }
    }
    parts.push(current.trim().to_string());
    parts
}

fn toml_value(text: &str) -> Result<Value, String> {
    let text = text.trim();
    if text.starts_with('{') {
        let inner = text
            .strip_prefix('{')
            .and_then(|t| t.strip_suffix('}'))
            .ok_or("unterminated inline table")?;
        let mut map = Map::new();
        for pair in split_top(inner, ',') {
            let pair = pair.trim();
            if pair.is_empty() {
                continue;
            }
            let (key, value) = pair.split_once('=').ok_or("expected key = value")?;
            map.insert(
                key.trim().trim_matches('"').trim_matches('\'').to_string(),
                toml_value(value)?,
            );
        }
        return Ok(Value::Object(map));
    }
    if text.starts_with('[') {
        let inner = text
            .strip_prefix('[')
            .and_then(|t| t.strip_suffix(']'))
            .ok_or("unterminated array")?;
        let items: Result<Vec<Value>, String> = split_top(inner, ',')
            .into_iter()
            .filter(|i| !i.trim().is_empty())
            .map(|i| toml_value(&i))
            .collect();
        return Ok(Value::Array(items?));
    }
    if text.starts_with('"') || text.starts_with('\'') {
        return crate::config::parse_string(text).map(Value::String);
    }
    match text {
        "true" => return Ok(Value::Bool(true)),
        "false" => return Ok(Value::Bool(false)),
        _ => {}
    }
    if let Ok(n) = text.replace('_', "").parse::<i64>() {
        return Ok(json!(n));
    }
    if let Ok(n) = text.parse::<f64>() {
        return Ok(json!(n));
    }
    Err(format!("cannot read the value `{text}`"))
}

/// `text` split at `sep` outside quotes, brackets and braces.
fn split_top(text: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth = 0i32;
    let mut quoted: Option<char> = None;
    for c in text.chars() {
        match (quoted, c) {
            (Some(q), c) if c == q => quoted = None,
            (None, '"' | '\'') => quoted = Some(c),
            (None, '[' | '{') => depth += 1,
            (None, ']' | '}') => depth -= 1,
            (None, c) if c == sep && depth == 0 => {
                out.push(std::mem::take(&mut current));
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    out.push(current);
    out
}

fn plan_servers(source: &Source, existing: &Map<String, Value>, plan: &mut Plan) {
    let mut found: Vec<(String, String, Value)> = Vec::new();
    let mut add = |from: String, servers: Vec<(String, Value)>| {
        for (name, entry) in servers {
            found.push((name, from.clone(), entry));
        }
    };
    let workspace_json = |rel: &str| -> Option<(String, Value)> {
        let path = source.workspace.join(rel);
        let text = source.read(&path)?;
        serde_json::from_str(&text)
            .ok()
            .map(|v| (source.shown(&path), v))
    };
    match source.agent {
        Agent::ClaudeCode => {
            let path = source.claude_json();
            if let Some(text) = source.read(&path)
                && let Ok(value) = serde_json::from_str::<Value>(&text)
            {
                add("~/.claude.json".into(), json_servers(&value, "mcpServers"));
                // The servers Claude Code keeps for this project.
                let ws = source.workspace.display().to_string();
                add(
                    format!("~/.claude.json (project {ws})"),
                    json_servers(&value["projects"][&ws], "mcpServers"),
                );
            }
            let settings = source.root.join("settings.json");
            if let Some(text) = source.read(&settings)
                && let Ok(value) = serde_json::from_str::<Value>(&text)
            {
                add(source.shown(&settings), json_servers(&value, "mcpServers"));
                if value.get("permissions").is_some() {
                    plan.skipped.push(format!(
                        "{}: permissions (approval rules are set with `oscar approvals`)",
                        source.shown(&settings)
                    ));
                }
                if value.get("hooks").is_some() {
                    plan.skipped.push(format!(
                        "{}: hooks (Oscar's are [[hooks]] in config.toml)",
                        source.shown(&settings)
                    ));
                }
            }
            if let Some((from, value)) = workspace_json(".mcp.json") {
                add(from, json_servers(&value, "mcpServers"));
            }
        }
        Agent::Codex => {
            let path = source.root.join("config.toml");
            if let Some(text) = source.read(&path) {
                match codex_servers(&text) {
                    Ok(servers) => add(source.shown(&path), servers),
                    Err(e) => plan.skipped.push(format!("{}: {e}", source.shown(&path))),
                }
                plan.skipped.push(format!(
                    "{}: model and provider settings (`oscar setup` chooses Oscar's)",
                    source.shown(&path)
                ));
            }
        }
        Agent::Cursor => {
            let path = source.root.join("mcp.json");
            if let Some(text) = source.read(&path)
                && let Ok(value) = serde_json::from_str::<Value>(&text)
            {
                add(source.shown(&path), json_servers(&value, "mcpServers"));
            }
            if let Some((from, value)) = workspace_json(".cursor/mcp.json") {
                add(from, json_servers(&value, "mcpServers"));
            }
        }
    }
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for (name, from, entry) in found {
        let (mut outcome, notes) = server_entry(&name, &entry);
        if existing.contains_key(&name) {
            outcome = Err("Oscar already has a server with this name".into());
        } else if !taken.insert(name.clone()) {
            outcome = Err("defined twice; the first one is imported".into());
        } else if entry["disabled"] == Value::Bool(true) || entry["enabled"] == Value::Bool(false) {
            // Imported anyway (off, like every imported server).
        }
        plan.servers.push(ServerPlan {
            name,
            from,
            outcome,
            notes,
        });
    }
}

// ---- Skills, commands, prompts -------------------------------------------------

/// One skill or command found: (name, where from, the proposal or why not, notes).
type Found = (String, String, Result<Proposal, String>, Vec<String>);

/// A skill name Oscar accepts: lowercase letters, digits and hyphens.
fn skill_name(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.trim().chars() {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out: String = out.trim_matches('-').chars().take(60).collect();
    out.trim_end_matches('-').to_string()
}

/// A description the skill index takes: one sentence of at most 60
/// characters, ending with a full stop.
fn short_description(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| l.trim().trim_start_matches('#').trim())
        .find(|l| !l.is_empty())
        .unwrap_or("Imported skill");
    let line = line.trim_end_matches(['.', ':', ';']);
    let mut out = String::new();
    for word in line.split_whitespace() {
        if out.chars().count() + word.chars().count() + 1 > 58 {
            break;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.is_empty() {
        out = line.chars().take(58).collect();
    }
    format!("{}.", out.trim_end_matches(['.', ',']))
}

fn frontmatter_value(front: &str, key: &str) -> Option<String> {
    front.lines().find_map(|line| {
        let (k, v) = line.split_once(':')?;
        (k.trim() == key)
            .then(|| v.trim().trim_matches('"').trim_matches('\'').to_string())
            .filter(|v| !v.is_empty())
    })
}

/// How deep an import looks into a folder.
const MAX_DEPTH: usize = 8;

/// Whether `entry` is a folder of its own. A link to a folder is never
/// followed: it could lead anywhere on the machine, or round in a circle.
/// (`DirEntry::file_type` does not follow links.)
fn real_dir(entry: &std::fs::DirEntry) -> bool {
    entry.file_type().is_ok_and(|t| t.is_dir())
}

/// Files of a skill folder: (relative path, text), and what is left out.
fn skill_files(source: &Source, dir: &Path) -> (Vec<(String, String)>, Vec<String>) {
    let mut files = Vec::new();
    let mut left = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0usize)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let rel = path
                .strip_prefix(dir)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            if rel.starts_with('.') || rel.contains("/.") {
                continue;
            }
            if real_dir(&entry) {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_symlink()) {
                left.push(rel);
                continue;
            }
            if rel == "SKILL.md" {
                continue;
            }
            match source.read(&path) {
                Some(text) if oscar_learn::proposal::valid_file_path(&rel) => {
                    files.push((rel, text))
                }
                _ => left.push(rel),
            }
        }
    }
    files.sort();
    left.sort();
    (files, left)
}

fn proposal(
    agent: Agent,
    from: &str,
    name: &str,
    description: String,
    body: String,
    files: Vec<ProposalFile>,
    n: usize,
) -> Proposal {
    let id = format!("{}-{n}", oscar_learn::proposal::new_id());
    Proposal {
        id,
        kind: Kind::Create,
        name: name.to_string(),
        description,
        body,
        diff: String::new(),
        scores: Default::default(),
        rationale: format!(
            "Imported from {} ({from}). Read it before you accept it: it runs as your own skill.",
            agent.label()
        ),
        created_at: chrono::Utc::now(),
        files,
        source: Some(format!("import:{}", agent.id())),
        overlaps: None,
        joined: Vec::new(),
    }
}

/// Checks every proposal passes: the skill scan and the privacy check.
fn checked(proposal: &Proposal) -> Result<(), String> {
    // What accepting checks: the description and every file too.
    if let Some(issue) = proposal.privacy_issue() {
        return Err(format!("it holds private data ({issue})"));
    }
    let mut all = vec![("SKILL.md".to_string(), proposal.body.clone())];
    all.extend(
        proposal
            .files
            .iter()
            .map(|f| (f.path.clone(), f.content.clone())),
    );
    let report =
        oscar_skills::hub::guard::scan(all.iter().map(|(p, t)| (p.as_str(), t.as_bytes(), false)));
    if report.dangerous() {
        return Err(format!(
            "refused by the skill scan ({})",
            report
                .findings
                .iter()
                .map(|f| f.message.clone())
                .collect::<Vec<_>>()
                .join("; ")
        ));
    }
    Ok(())
}

fn plan_skills(
    source: &Source,
    library: &oscar_skills::Library,
    waiting: &BTreeSet<String>,
    plan: &mut Plan,
) {
    let agent = source.agent;
    let mut found: Vec<Found> = Vec::new();
    let mut n = 0usize;
    // Skill folders (SKILL.md), category folders allowed.
    let mut dirs: Vec<PathBuf> = Vec::new();
    let mut stack = vec![source.root.join("skills")];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !real_dir(&entry) || entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if path.join("SKILL.md").is_file() {
                dirs.push(path);
            } else if path
                .strip_prefix(source.root.join("skills"))
                .map(|p| p.components().count())
                .unwrap_or(9)
                < 3
            {
                stack.push(path);
            }
        }
    }
    dirs.sort();
    for dir in dirs {
        let file = dir.join("SKILL.md");
        let from = source.shown(&file);
        let folder = dir
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let Some(text) = source.read(&file) else {
            continue;
        };
        n += 1;
        let (front, body) = match oscar_skills::split_frontmatter(&text) {
            Ok((front, body)) => (front.to_string(), body.to_string()),
            Err(_) => (String::new(), text.clone()),
        };
        let name = skill_name(&frontmatter_value(&front, "name").unwrap_or(folder));
        let description = short_description(
            &frontmatter_value(&front, "description").unwrap_or_else(|| body.clone()),
        );
        let (files, left) = skill_files(source, &dir);
        let mut notes = Vec::new();
        if !left.is_empty() {
            notes.push(format!(
                "not carried (review and copy by hand if you need them): {}",
                left.join(", ")
            ));
        }
        let files = files
            .into_iter()
            .map(|(path, content)| ProposalFile::new(path, content))
            .collect();
        found.push((
            name.clone(),
            from.clone(),
            Ok(proposal(
                agent,
                &from,
                &name,
                description,
                body.trim().to_string(),
                files,
                n,
            )),
            notes,
        ));
    }
    // Commands and prompts: one Markdown file each.
    let mut command_dirs: Vec<(PathBuf, &str)> = Vec::new();
    match agent {
        Agent::ClaudeCode => {
            command_dirs.push((source.root.join("commands"), "command"));
            command_dirs.push((source.workspace.join(".claude").join("commands"), "command"));
        }
        Agent::Codex => command_dirs.push((source.root.join("prompts"), "prompt")),
        Agent::Cursor => {
            command_dirs.push((source.root.join("commands"), "command"));
            command_dirs.push((source.workspace.join(".cursor").join("commands"), "command"));
        }
    }
    for (root, kind) in command_dirs {
        let mut files: Vec<PathBuf> = Vec::new();
        let mut stack = vec![(root.clone(), 0usize)];
        while let Some((dir, depth)) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if real_dir(&entry) {
                    if depth < MAX_DEPTH {
                        stack.push((path, depth + 1));
                    }
                } else if path.extension().is_some_and(|x| x == "md") {
                    files.push(path);
                }
            }
        }
        files.sort();
        for path in files {
            let Some(text) = source.read(&path) else {
                continue;
            };
            n += 1;
            let from = source.shown(&path);
            let rel = path
                .strip_prefix(&root)
                .unwrap_or(&path)
                .with_extension("")
                .to_string_lossy()
                .replace(['/', '\\'], "-");
            let name = skill_name(&rel);
            let (front, body) = match oscar_skills::split_frontmatter(&text) {
                Ok((front, body)) => (front.to_string(), body.trim().to_string()),
                Err(_) => (String::new(), text.trim().to_string()),
            };
            let description = short_description(
                &frontmatter_value(&front, "description").unwrap_or_else(|| body.clone()),
            );
            let body = format!(
                "Imported from {}'s `/{rel}` {kind}. Where it says $ARGUMENTS (or $1, $2, …), use \
                 what the user asked for.\n\n{body}",
                agent.label()
            );
            found.push((
                name.clone(),
                from.clone(),
                Ok(proposal(
                    agent,
                    &from,
                    &name,
                    description,
                    body,
                    Vec::new(),
                    n,
                )),
                Vec::new(),
            ));
        }
    }
    if agent == Agent::ClaudeCode && source.root.join("agents").is_dir() {
        plan.skipped.push(
            "~/.claude/agents: subagents (Oscar's helpers take a task with `task` instead)".into(),
        );
    }
    let mut taken: BTreeSet<String> = BTreeSet::new();
    for (name, from, mut outcome, notes) in found {
        if name.is_empty() {
            outcome = Err("no usable name".into());
        } else if library.get(&name).is_ok() {
            outcome = Err("Oscar already has a skill with this name".into());
        } else if waiting.contains(&name) {
            outcome = Err("a proposal with this name is waiting already".into());
        } else if !taken.insert(name.clone()) {
            outcome = Err("found twice; the first one is proposed".into());
        } else if let Ok(p) = &outcome
            && let Err(why) = checked(p)
        {
            outcome = Err(why);
        }
        plan.skills.push(SkillPlan {
            name,
            from,
            outcome,
            notes,
        });
    }
}

// ---- Showing and applying ------------------------------------------------------

fn show(plan: &Plan, agent: Agent, home: &Path, applied: bool) {
    let verb = if applied { "" } else { "would be " };
    println!("Import from {}:", agent.label());
    if plan.is_empty() {
        println!("  nothing to import found");
    }
    if !plan.instructions.is_empty() {
        println!(
            "\nInstructions ({verb}saved to {} for you to place):",
            home.join(LEFTOVERS)
                .join(format!("{}-instructions.md", agent.id()))
                .display()
        );
        for i in &plan.instructions {
            println!(
                "  {}: {} lines{}",
                i.from,
                i.text.lines().count(),
                if i.redacted {
                    " (secret-looking text masked)"
                } else {
                    ""
                }
            );
        }
        println!(
            "  Oscar has no global instructions file: put what should always hold in memory \
             (`oscar memory`), SOUL.md, or a project's AGENTS.md."
        );
    }
    if !plan.servers.is_empty() {
        println!("\nMCP servers ({verb}added to mcp.json, untrusted and off):");
        for s in &plan.servers {
            match &s.outcome {
                Ok(_) => println!("  + {} (from {})", s.name, s.from),
                Err(why) => println!("  - {} (from {}): skipped, {why}", s.name, s.from),
            }
            for note in &s.notes {
                println!("      {note}");
            }
        }
        if plan.servers.iter().any(|s| s.outcome.is_ok()) {
            println!(
                "  Review each, then `oscar mcp enable <name>` (it stays untrusted: writes ask)."
            );
        }
    }
    if !plan.skills.is_empty() {
        println!("\nSkills and commands ({verb}proposed; nothing is enabled until you accept):");
        for s in &plan.skills {
            match &s.outcome {
                Ok(p) => println!("  + {} (from {}) — {}", s.name, s.from, p.description),
                Err(why) => println!("  - {} (from {}): skipped, {why}", s.name, s.from),
            }
            for note in &s.notes {
                println!("      {note}");
            }
        }
        if plan.skills.iter().any(|s| s.outcome.is_ok()) {
            println!(
                "  `oscar proposals list` shows them; `oscar proposals accept <id>` takes one."
            );
        }
    }
    for note in &plan.notes {
        println!("\nnote: {note}");
    }
    if !plan.skipped.is_empty() {
        println!("\nNot imported:");
        for s in &plan.skipped {
            println!("  {s}");
        }
    }
    println!(
        "\nNever read or copied: sign-ins, API keys and credential files (set keys with \
         `oscar setup` or credentials.env)."
    );
}

fn apply(plan: &Plan, agent: Agent, home: &Path, store: &ProposalStore) -> Result<Vec<String>> {
    let mut done = Vec::new();
    if !plan.instructions.is_empty() {
        let mut text = format!(
            "# Instructions imported from {}\n\nOscar has no global instructions file. Move what \
             should always hold into memory (`oscar memory`), SOUL.md, or a project's AGENTS.md.\n",
            agent.label()
        );
        for i in &plan.instructions {
            text.push_str(&format!("\n## From {}\n\n{}\n", i.from, i.text));
        }
        let path = crate::import_cmd::write_leftovers(
            home,
            &format!("{}-instructions.md", agent.id()),
            &text,
        )?;
        done.push(format!("instructions saved to {}", path.display()));
    }
    let servers: Vec<&ServerPlan> = plan.servers.iter().filter(|s| s.outcome.is_ok()).collect();
    if !servers.is_empty() {
        let mut raw = crate::mcp_cmd::read_raw(home)?;
        for server in &servers {
            if let Ok(config) = &server.outcome {
                raw["servers"][&server.name] = config.clone();
            }
        }
        crate::mcp_cmd::write_raw(home, &raw)?;
        done.push(format!(
            "{} MCP server(s) added to mcp.json, untrusted and off",
            servers.len()
        ));
    }
    let mut proposed = 0;
    for skill in &plan.skills {
        if let Ok(p) = &skill.outcome {
            // An import run again adds nothing that already waits.
            let offered = store.offer(p).map_err(|e| anyhow!(e))?;
            if !matches!(offered, oscar_learn::Offered::Already { .. }) {
                proposed += 1;
            }
        }
    }
    if proposed > 0 {
        done.push(format!("{proposed} skill proposal(s) written"));
    }
    Ok(done)
}

/// `oscar import <agent>`.
pub fn run(
    home: &Path,
    workspace: &Path,
    agent: &str,
    from: Option<PathBuf>,
    apply_now: bool,
    dry_run: bool,
) -> Result<()> {
    let agent = Agent::parse(agent).ok_or_else(|| {
        anyhow!(
            "`{agent}` is not an agent Oscar imports from (use {})",
            Agent::NAMES.join(", ")
        )
    })?;
    let root = match from {
        Some(dir) => dir,
        None => crate::profile_cmd::user_home()
            .ok_or_else(|| anyhow!("HOME is not set; point to the folder with --from DIR"))?
            .join(agent.folder()),
    };
    if !root.is_dir() {
        bail!(
            "{} not found: {} keeps its setup there (or point to it with --from DIR)",
            root.display(),
            agent.label()
        );
    }
    if home.canonicalize().ok() == root.canonicalize().ok() {
        bail!("{} is Oscar's own home", root.display());
    }
    let source = Source {
        agent,
        root,
        workspace: workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_path_buf()),
    };
    let library = crate::skills_hub::library_at(home);
    // Where the learning loop's proposals wait (`oscar proposals`).
    let store = ProposalStore::new(home.join("skills").join(".proposals"));
    let waiting: BTreeSet<String> = store
        .list()
        .unwrap_or_default()
        .into_iter()
        .map(|p| p.name)
        .collect();
    let existing = crate::mcp_cmd::read_raw(home)?;
    let existing = existing["servers"].as_object().cloned().unwrap_or_default();
    let mut plan = Plan::default();
    plan_instructions(&source, &mut plan);
    plan_servers(&source, &existing, &mut plan);
    plan_skills(&source, &library, &waiting, &mut plan);
    show(&plan, agent, home, false);
    if dry_run || plan.is_empty() {
        return Ok(());
    }
    let go = if apply_now {
        true
    } else if crate::setup::terminal() {
        println!();
        crate::setup::confirm("Import this now?", false)?
    } else {
        println!("\nNothing written: run again with --apply to import it.");
        false
    };
    if !go {
        return Ok(());
    }
    println!();
    for line in apply(&plan, agent, home, &store)? {
        println!("done: {line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_files_are_never_opened() {
        for name in [
            ".credentials.json",
            "auth.json",
            "cli-config.json",
            ".env",
            "work.env",
            "oauth_tokens.json",
            "id.pem",
        ] {
            assert!(refused(Path::new(name)), "{name}");
        }
        for name in ["CLAUDE.md", "settings.json", "config.toml", "mcp.json"] {
            assert!(!refused(Path::new(name)), "{name}");
        }
    }

    #[test]
    fn names_and_descriptions_fit_the_skill_rules() {
        assert_eq!(skill_name("Review PR!"), "review-pr");
        assert_eq!(skill_name("git/commit"), "git-commit");
        assert_eq!(skill_name("__"), "");
        let d = short_description(
            "# Review a pull request carefully, file by file, and summarise the risks found",
        );
        assert!(d.ends_with('.') && d.chars().count() <= 60, "{d}");
        assert_eq!(short_description("Deploy."), "Deploy.");
    }

    #[test]
    fn codex_mcp_tables_are_read() {
        let text = r#"
model = "gpt-5"
# a comment
[mcp_servers.docs]
command = "npx"
args = [
  "-y",
  "docs-mcp", # inline comment
]
env = { "API_KEY" = "sk-live-abcdefghijklmnopqrstuvwxyz123456", MODE = "fast" }

[mcp_servers.docs.env]
REGION = "eu"

[mcp_servers.figma]
url = "https://mcp.figma.com/mcp"
bearer_token_env_var = "FIGMA_TOKEN"
http_headers = { "X-Region" = "us" }
tool_timeout_sec = 30

[profiles.x]
model = "o3"
"#;
        let servers = codex_servers(text).unwrap();
        assert_eq!(servers.len(), 2);
        let (name, docs) = &servers[0];
        assert_eq!(name, "docs");
        assert_eq!(docs["args"], json!(["-y", "docs-mcp"]));
        assert_eq!(docs["env"]["MODE"], "fast");
        assert_eq!(docs["env"]["REGION"], "eu");
        let figma = &servers[1].1;
        assert_eq!(figma["headers"]["Authorization"], "Bearer ${FIGMA_TOKEN}");
        assert_eq!(figma["headers"]["X-Region"], "us");
        assert_eq!(figma["timeout"], 30);
        // As Oscar entries: the secret stays behind, the rest comes, off and
        // untrusted.
        let (entry, notes) = server_entry("docs", docs);
        let entry = entry.unwrap();
        assert!(entry["env"].get("API_KEY").is_none());
        assert_eq!(entry["env"]["MODE"], "fast");
        assert_eq!(entry["trust"], "untrusted");
        assert_eq!(entry["enabled"], false);
        assert!(
            notes.iter().any(|n| n.contains("API_KEY not copied")),
            "{notes:?}"
        );
        let (entry, _) = server_entry("figma", figma);
        assert_eq!(
            entry.unwrap()["headers"]["Authorization"],
            "Bearer ${FIGMA_TOKEN}"
        );
    }

    #[test]
    fn a_literal_header_secret_becomes_a_reference() {
        let (entry, notes) = server_entry(
            "linear",
            &json!({"type": "http", "url": "https://mcp.linear.app/mcp",
                    "headers": {"Authorization": "Bearer lin_api_abcdefghijklmnopqrstuvwxyz0123"}}),
        );
        let entry = entry.unwrap();
        let header = entry["headers"]["Authorization"].as_str().unwrap();
        assert_eq!(header, "${MCP_LINEAR_AUTHORIZATION}");
        assert!(!entry.to_string().contains("lin_api_"));
        assert!(notes[0].contains("credentials.env"));
        let (bad, _) = server_entry("bad name!", &json!({"command": "x"}));
        assert!(bad.is_err());
    }
}

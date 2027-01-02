//! `oscar import`: bring a user's data over from their previous agent's
//! home folder: the hidden folder in their home folder laid out as one
//! (see [`default_source`]), or the one `--from` names.
//!
//! A dry run by default: the plan says exactly what would change. `--apply`
//! does it. What is covered:
//! - `memories/MEMORY.md` and `USER.md`, merged into Oscar's within its
//!   budgets; entries that do not fit are listed and saved to
//!   `$OSCAR_HOME/import-leftovers/` (never silently dropped);
//! - `SOUL.md`, when Oscar has none (otherwise, or when it names the
//!   previous agent, it is set aside for review);
//! - the user's own skills (not the previous agent's bundled ones), each
//!   linted and scanned; skills that name the previous agent (by the name
//!   of its home folder, `~/.<name>`) are flagged for review, never
//!   edited;
//! - provider, model, fallback and approval settings, mapped to
//!   `config.toml` where Oscar has none yet (approvals are never loosened);
//! - the models of its side tasks (its `auxiliary:` section): the one most
//!   of them share becomes `aux_model`, and `vision_model`,
//!   `compression_model`, `title_model`, `approval_model` and
//!   `review_model` are set where they differ, again only where Oscar has
//!   none (see [`plan_side_models`]);
//! - MCP server definitions, into `mcp.json`, untrusted (their writes ask a
//!   person; their `${NAME}` references renamed to `MCP_<SERVER>_*`, the
//!   only variables an untrusted server reads), each shown in the plan;
//! - API keys from its `.env`, only with `--keys` (and a confirmation on a
//!   terminal), into `credentials.env` (0600). Values are never printed.
//!
//! Sign-ins are not carried over: the OAuth token file (`auth.json`) is
//! never opened — the user signs in again with `oscar auth login`.
//!
//! In anything the user reads, the source is "your previous agent's home
//! folder".

use crate::config::{Credentials, FileConfig};
use crate::{setup, visible_inline};
use anyhow::{Result, anyhow, bail};
use oscar_skills::hub::{self, Fetched, File};
use oscar_tools::memory::{MAX_ENTRY_CHARS, MemoryStore, Scope, used_chars};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// Where set-aside material goes.
pub const LEFTOVERS: &str = "import-leftovers";

/// Files of the previous home that are never opened.
const NEVER_READ: &[&str] = &["auth.json", "auth.lock", ".anthropic_oauth.json"];

/// Key variables Oscar never takes over: subscription sign-in tokens
/// (Oscar uses Anthropic API keys only) and providers Oscar does not offer.
const NEVER_KEYS: &[&str] = &["CLAUDE_CODE_OAUTH_TOKEN", "ANTHROPIC_TOKEN", "NOUS_API_KEY"];

/// Secrets Oscar's tools and gateways read, besides the providers' keys.
const TOOL_KEYS: &[&str] = &[
    "AWS_ACCESS_KEY_ID",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "BRAVE_SEARCH_API_KEY",
    "BROWSERBASE_API_KEY",
    "BROWSERBASE_PROJECT_ID",
    "BRV_API_KEY",
    "COGNEE_API_KEY",
    "CONTEXT7_API_KEY",
    "DISCORD_BOT_TOKEN",
    "ELEVENLABS_API_KEY",
    "EXA_API_KEY",
    "FIRECRAWL_API_KEY",
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GROQ_API_KEY",
    "HINDSIGHT_API_KEY",
    "HONCHO_API_KEY",
    "MATRIX_ACCESS_TOKEN",
    "MEM0_API_KEY",
    "PARALLEL_API_KEY",
    "RETAINDB_API_KEY",
    "SLACK_APP_TOKEN",
    "SLACK_BOT_TOKEN",
    "SUPERMEMORY_API_KEY",
    "TAVILY_API_KEY",
    "TELEGRAM_BOT_TOKEN",
];

/// Reads the previous home, refusing the files it must never open.
struct Previous {
    root: PathBuf,
    /// Its name, to flag text that speaks as it (see [`previous_name`]).
    name: Option<String>,
}

impl Previous {
    fn refused(rel: &str) -> bool {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        NEVER_READ.contains(&name)
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    fn exists(&self, rel: &str) -> bool {
        self.path(rel).exists()
    }

    fn read(&self, rel: &str) -> Result<Option<String>, String> {
        if Self::refused(rel) {
            return Err(format!("{rel} is never read"));
        }
        let path = self.path(rel);
        // A link under another name still leads nowhere it must not.
        if let Ok(real) = std::fs::canonicalize(&path) {
            let name = real
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            if Self::refused(&name) {
                return Err(format!("{rel} leads to a file that is never read"));
            }
        }
        match std::fs::read(&path) {
            Ok(bytes) => String::from_utf8(bytes)
                .map(Some)
                .map_err(|_| format!("{} is not UTF-8 text", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }
}

/// Whether text names the previous agent (it would speak as that agent).
/// Whether `text` refers to a file of the previous agent: inside its home
/// folder (`root`, written in full, as `~/<name>` or `$HOME/<name>`) or
/// inside an install folder named after it (`…/<agent>-agent/…`, where a
/// system-wide install puts its programs). Such a reference stops working
/// once that agent is removed.
pub(crate) fn uses_previous_files(text: &str, root: &Path) -> Option<String> {
    let full = root.display().to_string();
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut needles = vec![full];
    if !name.is_empty() {
        needles.push(format!("~/{name}"));
        needles.push(format!("$HOME/{name}"));
        needles.push(format!("${{HOME}}/{name}"));
    }
    let stop = |c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | ')' | ',');
    for needle in &needles {
        for (at, _) in text.match_indices(needle.as_str()) {
            // The folder itself, not one whose name merely starts the same.
            let next = text[at + needle.len()..].chars().next();
            if next.is_some_and(|c| c != '/' && !stop(c)) {
                continue;
            }
            let end = text[at..].find(stop).map_or(text.len(), |n| at + n);
            return Some(text[at..end].trim_end_matches(['.', ':', ';']).to_string());
        }
    }
    // An install folder named after the agent (`/usr/local/lib/<agent>-agent`).
    let agent = name.trim_start_matches('.');
    if !agent.is_empty() {
        let folder = format!("/{agent}-agent/");
        if let Some(at) = text.find(&folder) {
            let start = text[..at]
                .rfind(|c: char| c.is_whitespace() || matches!(c, '`' | '"' | '\'' | '(' | '='))
                .map_or(0, |n| n + 1);
            let end = text[at..].find(stop).map_or(text.len(), |n| at + n);
            return Some(
                text[start..end]
                    .trim_end_matches(['.', ':', ';'])
                    .to_string(),
            );
        }
    }
    None
}

/// The previous agent's name, from the name of its home folder
/// (`~/.<name>`, as agents keep theirs, and as Oscar finds it): its first
/// word. `None` for a folder that is not hidden (a copy, a backup), whose
/// name says nothing sure of the agent, and for a word of digits.
pub fn previous_name(folder: &Path) -> Option<String> {
    let name = folder.file_name()?.to_str()?.strip_prefix('.')?;
    let word: String = name
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    (word.len() >= 3 && !word.chars().all(|c| c.is_ascii_digit())).then_some(word)
}

/// Whether `text` names the previous agent (`name`, as a whole word).
pub fn names_previous_agent(text: &str, name: Option<&str>) -> bool {
    let Some(name) = name else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    lower.match_indices(name).any(|(at, _)| {
        let before = lower[..at].chars().next_back();
        let after = lower[at + name.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphanumeric())
            && !after.is_some_and(|c| c.is_ascii_alphanumeric())
    })
}

/// The default source: the one hidden folder in the home folder laid out
/// as a previous agent's home this import reads (`config.yaml` beside a
/// `memories` folder). `Err` with what was found when that is not one
/// folder (none, or more than one to choose from).
pub fn default_source() -> Result<PathBuf, Vec<PathBuf>> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Err(Vec::new());
    };
    let mut found: Vec<PathBuf> = std::fs::read_dir(&home)
        .map(|list| {
            list.filter_map(Result::ok)
                .filter(|e| {
                    let name = e.file_name();
                    let name = name.to_string_lossy();
                    name.len() > 1 && name.starts_with('.')
                })
                .map(|e| e.path())
                .filter(|dir| dir.join("config.yaml").is_file() && dir.join("memories").is_dir())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    match found.len() {
        1 => Ok(found.remove(0)),
        _ => Err(found),
    }
}

fn preview(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let short: String = flat.chars().take(70).collect();
    if short.chars().count() < flat.chars().count() {
        format!("{short}…")
    } else {
        short
    }
}

// ---- Memory -------------------------------------------------------------------

#[derive(Debug, Default)]
struct MemoryPlan {
    add: Vec<String>,
    duplicates: usize,
    /// Entries that do not fit the budget (or are too long for one entry):
    /// listed, and saved to the leftovers file on apply.
    overflow: Vec<String>,
    /// Entries that look like credentials: counted, never shown or copied.
    secrets: usize,
    present: bool,
}

/// Split the previous agent's memory file into entries: they are
/// separated by lines holding only `§`.
fn split_entries(text: &str) -> Vec<String> {
    let mut entries = Vec::new();
    let mut current = Vec::new();
    for line in text.lines() {
        if line.trim() == "§" {
            entries.push(current.join("\n"));
            current.clear();
        } else {
            current.push(line);
        }
    }
    entries.push(current.join("\n"));
    entries
        .into_iter()
        .map(|e| e.trim().to_string())
        .filter(|e| !e.is_empty())
        .collect()
}

fn plan_memory(previous: &Previous, home: &Path, scope: Scope) -> Result<MemoryPlan, String> {
    let rel = format!("memories/{}", scope.file_name());
    let Some(text) = previous.read(&rel)? else {
        return Ok(MemoryPlan::default());
    };
    let existing = MemoryStore::new(home)
        .load(scope)
        .map_err(|e| e.to_string())?;
    let mut plan = MemoryPlan {
        present: true,
        ..MemoryPlan::default()
    };
    let mut kept = existing.clone();
    for entry in split_entries(&text) {
        if kept.iter().any(|e| e.trim().eq_ignore_ascii_case(&entry)) {
            plan.duplicates += 1;
            continue;
        }
        if oscar_core::secret::looks_like_secret(&entry).is_some() {
            plan.secrets += 1;
            continue;
        }
        if entry.chars().count() > MAX_ENTRY_CHARS {
            plan.overflow.push(entry);
            continue;
        }
        let mut trial = kept.clone();
        trial.push(entry.clone());
        if used_chars(&trial) > scope.limit() {
            plan.overflow.push(entry);
        } else {
            kept = trial;
            plan.add.push(entry);
        }
    }
    Ok(plan)
}

// ---- Skills -------------------------------------------------------------------

#[derive(Debug)]
struct SkillPlan {
    rel: String,
    outcome: Result<hub::Prepared, String>,
    /// The name of one left out for what the scan found: `--skill` brings
    /// it.
    found_dangerous: Option<String>,
    /// Names the previous agent: imported as is, flagged for review.
    review: bool,
    /// A file of the previous agent it refers to (the first one found):
    /// it stops working once that agent is removed.
    old_files: Option<String>,
}

/// Directories holding a `SKILL.md` under `skills/`, relative to the
/// previous home. Hidden folders (`.hub`, `.archive`) are skipped, and a
/// skill's own folders are not searched for more skills.
fn skill_dirs(previous: &Previous) -> Vec<String> {
    fn walk(root: &Path, rel: &str, depth: usize, out: &mut Vec<String>) {
        let dir = root.join(rel);
        if dir.join("SKILL.md").is_file() {
            out.push(rel.to_string());
            return;
        }
        if depth == 0 {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            return;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| !n.starts_with('.'))
            .collect();
        names.sort();
        for name in names {
            walk(root, &format!("{rel}/{name}"), depth - 1, out);
        }
    }
    let mut out = Vec::new();
    walk(&previous.root, "skills", 4, &mut out);
    out
}

/// Names in the previous agent's bundled-skill manifest (`name:hash` lines).
fn bundled_names(previous: &Previous) -> BTreeSet<String> {
    previous
        .read("skills/.bundled_manifest")
        .ok()
        .flatten()
        .map(|text| {
            text.lines()
                .filter_map(|l| l.split(':').next())
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// Skills the previous agent installed from a hub: name → how to install
/// the same skill in Oscar, when there is a way.
fn hub_installed(previous: &Previous) -> BTreeMap<String, Option<String>> {
    let Some(text) = previous.read("skills/.hub/lock.json").ok().flatten() else {
        return BTreeMap::new();
    };
    let Ok(value) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    value["installed"]
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(name, entry)| {
                    let source = entry["source"].as_str().unwrap_or_default();
                    let id = entry["identifier"].as_str().unwrap_or_default();
                    let ours = match source {
                        "skills-sh" | "skills.sh" => {
                            let rest = id
                                .trim_start_matches("skills-sh/")
                                .trim_start_matches("skills.sh/");
                            Some(format!("skills-sh:{rest}"))
                        }
                        "clawhub" => Some(format!("clawhub:{}", id.trim_start_matches("clawhub/"))),
                        "github" => Some(id.trim_end_matches('/').to_string()),
                        "well-known" | "url" => {
                            Some(id.trim_start_matches("well-known:").to_string())
                        }
                        _ => None,
                    };
                    let ours = ours.filter(|s| hub::Source::parse(s).is_ok());
                    (name.clone(), ours)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn read_skill(previous: &Previous, rel: &str) -> Result<Vec<File>, String> {
    let root = previous.path(rel);
    let mut files = Vec::new();
    let mut stack = vec![(root.clone(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') || name == "__pycache__" {
                continue;
            }
            let path = entry.path();
            let rel_path = if prefix.is_empty() {
                name.clone()
            } else {
                format!("{prefix}/{name}")
            };
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            if kind.is_symlink() {
                return Err(format!(
                    "{rel_path} is a symlink; skills are copied without links"
                ));
            }
            if kind.is_dir() {
                stack.push((path, rel_path));
                continue;
            }
            if Previous::refused(&rel_path) {
                continue;
            }
            let meta = entry.metadata().map_err(|e| e.to_string())?;
            if meta.len() > hub::MAX_FILE_BYTES {
                return Err(format!(
                    "{rel_path} is larger than {} KiB",
                    hub::MAX_FILE_BYTES / 1024
                ));
            }
            if files.len() >= hub::MAX_FILES {
                return Err(format!("more than {} files", hub::MAX_FILES));
            }
            use std::os::unix::fs::PermissionsExt;
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            files.push(File {
                path: rel_path,
                bytes,
                executable: meta.permissions().mode() & 0o111 != 0,
            });
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// How `oscar` is called for the home the import goes into.
fn oscar_at(home: &Path) -> String {
    match crate::profile_cmd::profile_of(home) {
        Some(name) if name == "default" => "oscar".to_string(),
        Some(name) => format!("oscar -p {name}"),
        None => format!(
            "oscar --home {}",
            crate::plugins::shell_quote(&home.to_string_lossy())
        ),
    }
}

/// `text` as one word of a shell command, quoted where it has to be.
fn as_a_word(text: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    match !text.starts_with('-') && text.chars().all(plain) {
        true => text.to_string(),
        false => crate::plugins::shell_quote(text),
    }
}

/// What to do with one skill. `asked`: the user named it with `--skill`, so
/// what the scan finds is shown, not refused.
fn plan_skill(
    previous: &Previous,
    lib: &oscar_skills::Library,
    home: &Path,
    rel: &str,
    asked: bool,
) -> SkillPlan {
    let mut found_dangerous = None;
    let dir_name = rel.rsplit('/').next().unwrap_or(rel).to_string();
    let outcome = read_skill(previous, rel).and_then(|files| {
        let fetched = Fetched {
            files,
            source: format!("import:{rel}"),
            kind: "import".into(),
            revision: None,
            url: None,
            suggested_name: dir_name.clone(),
        };
        let prepared = hub::prepare(fetched, None)?;
        if !prepared.failures().is_empty() {
            return Err(format!(
                "fails the lint: {}",
                prepared
                    .failures()
                    .iter()
                    .map(|l| format!("{}: {}", l.field, l.message))
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
        if lib.is_bundled(&prepared.name) || oscar_skills::bundled::ships(&prepared.name) {
            return Err(format!("Oscar ships a skill named `{}`", prepared.name));
        }
        if lib.skill_dir(&prepared.name).exists() {
            return Err(format!(
                "a skill named `{}` already exists in Oscar",
                prepared.name
            ));
        }
        if prepared.report.dangerous() && !asked {
            found_dangerous = Some(prepared.name.clone());
            let what: Vec<String> = prepared
                .report
                .findings
                .iter()
                .filter(|f| f.level == hub::guard::Level::Danger)
                .take(3)
                .map(|f| format!("{} in {}", f.message, f.file))
                .collect();
            return Err(format!(
                "the scan found dangerous content ({}); read {}, and if you trust it, \
                 `{} import --from {} --skill {} --apply` brings it",
                what.join("; "),
                previous.path(rel).display(),
                oscar_at(home),
                crate::plugins::shell_quote(&previous.root.to_string_lossy()),
                as_a_word(&dir_name)
            ));
        }
        Ok(prepared)
    });
    let review = match &outcome {
        Ok(prepared) => prepared.files.iter().any(|f| {
            names_previous_agent(&String::from_utf8_lossy(&f.bytes), previous.name.as_deref())
        }),
        Err(_) => false,
    };
    let old_files = match &outcome {
        Ok(prepared) => prepared
            .files
            .iter()
            .find_map(|f| uses_previous_files(&String::from_utf8_lossy(&f.bytes), &previous.root)),
        Err(_) => None,
    };
    SkillPlan {
        rel: rel.to_string(),
        outcome,
        found_dangerous,
        review,
        old_files,
    }
}

// ---- Settings -----------------------------------------------------------------

#[derive(Debug, Default)]
struct SettingsPlan {
    /// (key, value) to write into config.toml.
    set: Vec<(&'static str, String)>,
    notes: Vec<String>,
    /// Codex models the previous agent named with the suffix that asked for
    /// the larger window (see [`codex_model`]).
    codex_extended: Vec<String>,
}

/// A model on the ChatGPT plan's Codex backend that the previous agent
/// named with the suffix asking for the larger window (`gpt-6.2-sol-900k`):
/// the model the backend knows, without it. Remembered in `plan`, so
/// `codex_context = "extended"` asks Oscar for that window.
fn codex_model(id: oscar_providers::ProviderId, model: String, plan: &mut SettingsPlan) -> String {
    if !id.spec().codex_backend {
        return model;
    }
    match oscar_providers::codex_windows::without_variant_suffix(&model) {
        Some(base) => {
            let base = base.to_string();
            plan.codex_extended.push(model);
            base
        }
        None => model,
    }
}

fn as_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().to_string()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// A provider id of the previous agent, as Oscar knows it.
fn map_provider(raw: &str, base_url: Option<&str>) -> Result<oscar_providers::ProviderId, String> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "nous" || lower == "nous-portal" {
        return Err("that provider is not offered by Oscar".into());
    }
    if lower == "auto" || lower.is_empty() {
        if base_url.is_some_and(|b| b.contains("openrouter.ai")) {
            return Ok(oscar_providers::ProviderId::OpenRouter);
        }
        return Err("it picked the provider automatically; choose one with `oscar setup`".into());
    }
    oscar_providers::ProviderId::parse(&lower)
        .ok_or_else(|| format!("Oscar has no provider `{raw}` (`oscar setup` lists them)"))
}

fn plan_settings(config: &Value, file: Option<&FileConfig>) -> SettingsPlan {
    let mut plan = SettingsPlan::default();
    let current = file.cloned().unwrap_or_default();

    // model: a bare string, or {default|model|name, provider, base_url|api_base}.
    let model_section = &config["model"];
    let (model, provider, base) = match model_section {
        Value::String(m) => (Some(m.clone()), None, None),
        Value::Object(_) => (
            ["default", "model", "name"]
                .iter()
                .find_map(|k| as_text(&model_section[*k])),
            as_text(&model_section["provider"]),
            ["base_url", "api_base"]
                .iter()
                .find_map(|k| as_text(&model_section[*k])),
        ),
        _ => (None, None, None),
    };
    let mapped = provider
        .as_deref()
        .map(|p| (p.to_string(), map_provider(p, base.as_deref())));
    match (&current.provider, mapped) {
        (Some(ours), Some((theirs, _))) => plan.notes.push(format!(
            "provider: Oscar keeps `{ours}` (your previous agent used `{theirs}`)"
        )),
        (None, Some((_, Ok(id)))) => {
            plan.set.push(("provider", id.id().to_string()));
            if let Some(model) = &model {
                let model = codex_model(id, oscar_providers::normalize_model(id, model), &mut plan);
                plan.set.push(("model", model));
            }
            if let Some(base) = &base
                && base.trim_end_matches('/') != id.spec().default_base
            {
                plan.set.push(("base_url", base.clone()));
            }
            if id.spec().is_oauth() {
                plan.notes.push(format!(
                    "{id} signs in with an account: run `oscar auth login {id}`"
                ));
            }
            if id == oscar_providers::ProviderId::Anthropic {
                plan.notes.push(
                    "Anthropic: Oscar uses an Anthropic API key (ANTHROPIC_API_KEY); \
                     subscription sign-ins are not supported"
                        .into(),
                );
            }
        }
        (None, Some((theirs, Err(why)))) => plan
            .notes
            .push(format!("provider `{theirs}` not set: {why}")),
        (_, None) if model.is_some() => plan.notes.push(
            "model: your previous agent named no provider for it; choose one with `oscar setup`"
                .into(),
        ),
        _ => {}
    }

    // Fallback chain: fallback_providers, then the older fallback_model.
    let mut chain = Vec::new();
    let mut entries: Vec<Value> = config["fallback_providers"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    match &config["fallback_model"] {
        Value::Array(list) => entries.extend(list.iter().cloned()),
        Value::Object(_) => entries.push(config["fallback_model"].clone()),
        _ => {}
    }
    for entry in entries {
        let (Some(p), Some(m)) = (as_text(&entry["provider"]), as_text(&entry["model"])) else {
            continue;
        };
        match map_provider(&p, as_text(&entry["base_url"]).as_deref()) {
            Ok(id) => {
                let m = codex_model(id, m, &mut plan);
                let item = format!("{}:{m}", id.id());
                if !chain.contains(&item) {
                    chain.push(item);
                }
                if entry.get("base_url").is_some() || entry.get("api_key").is_some() {
                    plan.notes.push(format!(
                        "fallback {}:{m}: its own base URL or key is not carried over; Oscar \
                         uses {}'s usual variables",
                        id.id(),
                        id.id()
                    ));
                }
            }
            Err(why) => plan.notes.push(format!("fallback {p}:{m} left out: {why}")),
        }
    }
    if !chain.is_empty() {
        match current.connectors.get("fallback") {
            Some(ours) => plan.notes.push(format!("fallback: Oscar keeps `{ours}`")),
            None => plan.set.push(("fallback", chain.join(", "))),
        }
    }

    plan_side_models(
        config,
        &current,
        provider.as_deref().map(|p| (p, base.as_deref())),
        &mut plan,
    );

    // Approvals: never loosened.
    let mode = match &config["approvals"]["mode"] {
        Value::Bool(false) => Some("off".to_string()),
        other => as_text(other).map(|m| m.to_ascii_lowercase()),
    };
    match mode.as_deref() {
        Some("manual") | Some("smart") if current.approve.is_none() => {
            plan.set.push(("approve", "ask".into()));
            if mode.as_deref() == Some("smart") {
                plan.notes.push(
                    "approvals: your previous agent let a helper model approve some commands; \
                     Oscar asks you (approve = \"ask\")"
                        .into(),
                );
            }
        }
        Some("off") => plan.notes.push(
            "approvals: your previous agent ran commands without asking; Oscar keeps asking. \
             Set approve = \"auto\" (dangerous commands still ask) or \"yolo\" (they run too) \
             in config.toml yourself if you want that"
                .into(),
        ),
        _ => {}
    }

    for (key, limit, ours) in [
        (
            "memory_char_limit",
            "MEMORY.md",
            oscar_tools::memory::MEMORY_CHAR_LIMIT,
        ),
        (
            "user_char_limit",
            "USER.md",
            oscar_tools::memory::USER_CHAR_LIMIT,
        ),
    ] {
        if let Some(n) = config["memory"][key].as_u64()
            && n as usize > ours
        {
            plan.notes.push(format!(
                "{limit}: your previous agent allowed {n} characters; Oscar's budget is {ours}"
            ));
        }
    }

    if !plan.codex_extended.is_empty() {
        let names = and_list(&plan.codex_extended);
        match current.connectors.get("codex_context") {
            Some(ours) => plan.notes.push(format!(
                "{names}: taken without `-900k`; Oscar keeps codex_context = \"{ours}\""
            )),
            None => {
                plan.set.push(("codex_context", "extended".into()));
                plan.notes.push(format!(
                    "{names}: taken without `-900k`; codex_context = \"extended\" gives \
                     Oscar's ChatGPT plan models the larger window"
                ));
            }
        }
    }
    plan
}

/// The previous agent's side tasks (its `auxiliary:` section) that Oscar
/// has a model setting for, with the config.toml key. `background_review`
/// comes before `curator`: both name the model of Oscar's reviews.
const SIDE_TASKS: &[(&str, &str)] = &[
    ("vision", "vision_model"),
    ("compression", "compression_model"),
    ("title_generation", "title_model"),
    ("approval", "approval_model"),
    ("background_review", "review_model"),
    ("curator", "review_model"),
];

/// "a", "a and b", "a, b and c".
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// The side-task models: the `provider:model` most tasks share (at least
/// two, more than half of those Oscar can use) becomes `aux_model`; each
/// task Oscar has a key for gets its own model where it differs (vision
/// always: `aux_model` does not stand in for it). Only keys Oscar has no
/// value for are set, each checked like `oscar config set`. A task with no
/// model of its own (the default) carries nothing over. `main` is the
/// previous agent's main provider and base URL, for a task on `main`.
fn plan_side_models(
    config: &Value,
    current: &FileConfig,
    main: Option<(&str, Option<&str>)>,
    plan: &mut SettingsPlan,
) {
    let Some(tasks) = config["auxiliary"].as_object() else {
        return;
    };
    // (task, provider:model) Oscar can use.
    let mut usable: Vec<(String, String)> = Vec::new();
    let mut unused = Vec::new();
    let mut reasoning = Vec::new();
    let mut timeouts = Vec::new();
    for (task, entry) in tasks {
        let ours = SIDE_TASKS
            .iter()
            .find(|(t, _)| t == task)
            .map(|(_, key)| *key);
        if ours.is_some() {
            if let Some(effort) = as_text(&entry["reasoning_effort"]) {
                reasoning.push(format!("{task}: {effort}"));
            }
            if entry["timeout"].is_number() {
                timeouts.push(task.clone());
            }
        }
        let Some(model) = as_text(&entry["model"]) else {
            continue;
        };
        if ours.is_none() {
            unused.push(task.clone());
        }
        let raw = as_text(&entry["provider"]).unwrap_or_else(|| "auto".into());
        let lower = raw.to_ascii_lowercase();
        let base = as_text(&entry["base_url"]);
        let mapped = match lower.as_str() {
            "main" => main
                .ok_or_else(|| "it used the main provider, which was not named".to_string())
                .and_then(|(p, b)| map_provider(p, b)),
            "auto" | "" if !base.as_deref().is_some_and(|b| b.contains("openrouter.ai")) => {
                Err(format!(
                    "the provider was picked automatically; set {} = \"<provider>:{model}\" \
                     yourself if you want it",
                    ours.unwrap_or("aux_model")
                ))
            }
            _ => map_provider(&raw, base.as_deref()),
        };
        let id = match mapped {
            Ok(id) => id,
            Err(why) => {
                if ours.is_some() {
                    plan.notes
                        .push(format!("side task {task} ({raw}:{model}) left out: {why}"));
                }
                continue;
            }
        };
        let spec = format!(
            "{}:{}",
            id.id(),
            codex_model(id, oscar_providers::normalize_model(id, &model), plan)
        );
        if ours.is_some() && (entry.get("base_url").is_some() || entry.get("api_key").is_some()) {
            plan.notes.push(format!(
                "side task {task}: its own base URL or key is not carried over; Oscar uses {}'s \
                 usual variables",
                id.id()
            ));
        }
        usable.push((task.clone(), spec));
    }

    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for (_, spec) in &usable {
        *counts.entry(spec).or_default() += 1;
    }
    let shared = counts
        .into_iter()
        .max_by_key(|(_, n)| *n)
        .filter(|(_, n)| *n >= 2 && n * 2 > usable.len())
        .map(|(spec, _)| spec.to_string());
    let set = |plan: &mut SettingsPlan, key: &'static str, spec: &str| {
        match crate::config_cmd::validate_in(key, spec, Some(current)) {
            Ok(()) => plan.set.push((key, spec.to_string())),
            Err(why) => plan.notes.push(format!("{key} not set (`{spec}`): {why}")),
        }
    };
    if let Some(spec) = &shared {
        match current.connectors.get("aux_model") {
            Some(ours) if ours != spec => plan.notes.push(format!(
                "aux_model: Oscar keeps `{ours}` (most of your previous agent's side tasks \
                 used `{spec}`)"
            )),
            Some(_) => {}
            None => set(plan, "aux_model", spec),
        }
    }

    let mut following = Vec::new();
    let mut taken = BTreeSet::new();
    for (task, key) in SIDE_TASKS {
        let Some((_, spec)) = usable.iter().find(|(t, _)| t == task) else {
            continue;
        };
        if !taken.insert(*key) {
            // `curator` after `background_review`: one review model.
            let first = SIDE_TASKS
                .iter()
                .filter(|(t, k)| k == key && t != task)
                .find_map(|(t, _)| usable.iter().find(|(u, _)| u == t));
            if let Some((first, theirs)) = first.filter(|(_, s)| s != spec) {
                plan.notes.push(format!(
                    "side task {task} (`{spec}`) left out: {key} comes from {first} (`{theirs}`)"
                ));
            }
            continue;
        }
        if let Some(ours) = current.connectors.get(*key) {
            if ours != spec {
                plan.notes.push(format!(
                    "{key}: Oscar keeps `{ours}` (your previous agent used `{spec}` for {task})"
                ));
            }
            continue;
        }
        if *key != "vision_model" && shared.as_deref() == Some(spec.as_str()) {
            following.push(key.to_string());
            continue;
        }
        // A vision_provider of Oscar's takes a bare model of that provider.
        if *key == "vision_model"
            && let Some(provider) = current.connectors.get("vision_provider")
        {
            plan.notes.push(format!(
                "vision_model not set: Oscar's vision_provider is `{provider}`; set a model of \
                 it yourself (your previous agent used `{spec}`)"
            ));
            continue;
        }
        set(plan, key, spec);
    }
    if !following.is_empty() {
        plan.notes.push(format!(
            "left unset to follow aux_model (your previous agent used the same model): {}",
            and_list(&following)
        ));
    }
    if !unused.is_empty() {
        plan.notes.push(format!(
            "side tasks not used by Oscar, left out: {}",
            and_list(&unused)
        ));
    }
    if !reasoning.is_empty() {
        plan.notes.push(format!(
            "side-task reasoning_effort not carried over ({}): Oscar has no setting per side task",
            reasoning.join(", ")
        ));
    }
    if !timeouts.is_empty() {
        plan.notes.push(format!(
            "side-task timeouts not carried over ({}): Oscar has no setting per side task",
            and_list(&timeouts)
        ));
    }
}

// ---- MCP servers ----------------------------------------------------------------

#[derive(Debug)]
struct McpPlan {
    name: String,
    outcome: Result<Value, String>,
    notes: Vec<String>,
    /// credentials.env entries this server needs (written with --keys).
    secrets: Vec<(String, String)>,
}

/// Whether a variable or header name says it holds a secret.
pub(crate) fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    [
        "KEY",
        "TOKEN",
        "SECRET",
        "PASSWORD",
        "PASSWD",
        "CREDENTIAL",
        "AUTH",
        "COOKIE",
    ]
    .iter()
    .any(|w| upper.contains(w))
        || upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| part == "PAT")
}

pub(crate) fn env_name(server: &str, field: &str) -> String {
    let clean = |s: &str| {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() {
                    c.to_ascii_uppercase()
                } else {
                    '_'
                }
            })
            .collect::<String>()
    };
    format!("MCP_{}_{}", clean(server), clean(field))
}

/// `text` (a header value, a URL) with every `${NAME}` that an untrusted
/// server may not read (anything but `MCP_<SERVER>_*`) renamed to
/// `MCP_<SERVER>_<NAME>`; the old value goes along under the new name with
/// `--keys`, otherwise a note says what to set.
fn scoped_refs(
    server: &str,
    what: &str,
    text: &str,
    keys: Option<&BTreeMap<String, String>>,
    secrets: &mut Vec<(String, String)>,
    notes: &mut Vec<String>,
) -> String {
    let prefix = oscar_mcp::config::var_prefix(server);
    let mut out = text.to_string();
    for name in oscar_mcp::config::references(text) {
        if name.starts_with(&prefix) {
            continue;
        }
        let var = env_name(server, &name);
        out = out.replace(&format!("${{{name}}}"), &format!("${{{var}}}"));
        match keys.and_then(|k| k.get(&name)) {
            Some(value) => {
                if !secrets.iter().any(|(n, _)| *n == var) {
                    secrets.push((var, value.clone()));
                }
            }
            None => notes.push(format!(
                "{what} now reads ${{{var}}} (an untrusted server reads only {prefix}* \
                 variables); set {var} in credentials.env{}",
                if keys.is_some() {
                    ""
                } else {
                    " (or rerun with --keys)"
                }
            )),
        }
    }
    out
}

fn plan_mcp(
    config: &Value,
    existing: &Map<String, Value>,
    keys: Option<&BTreeMap<String, String>>,
    previous_root: &Path,
) -> Vec<McpPlan> {
    let Some(servers) = config["mcp_servers"].as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, entry) in servers {
        let mut notes = Vec::new();
        let mut secrets = Vec::new();
        let outcome = (|| -> Result<Value, String> {
            oscar_mcp::config::check_name(name)?;
            if existing.contains_key(name) {
                return Err("Oscar already has a server with this name".into());
            }
            if entry["enabled"] == Value::Bool(false) {
                return Err("disabled in your previous agent".into());
            }
            let mut server = Map::new();
            if let Some(command) = as_text(&entry["command"]) {
                // A program, script or file of the previous agent's install:
                // it stops working once that agent is removed.
                let mut parts = vec![command.clone()];
                parts.extend(
                    entry["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(as_text),
                );
                parts.extend(
                    entry["env"]
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter_map(|(_, v)| as_text(v)),
                );
                if let Some(path) = parts
                    .iter()
                    .find_map(|p| uses_previous_files(p, previous_root))
                {
                    notes.push(format!(
                        "it runs from your previous agent's folder ({path}): it stops working \
                         once that agent is removed; move the program and its files first"
                    ));
                }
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
                // A secret moves to credentials.env (with --keys) and the
                // server's env reads it as `${MCP_<SERVER>_<NAME>}`, the only
                // names an untrusted server may read; mcp.json never holds it.
                let mut env = Map::new();
                for (key, value) in entry["env"].as_object().into_iter().flatten() {
                    let Some(value) = as_text(value) else {
                        continue;
                    };
                    if value.contains("${") {
                        let what = format!("env {key}");
                        let value =
                            scoped_refs(name, &what, &value, keys, &mut secrets, &mut notes);
                        env.insert(key.clone(), json!(value));
                        continue;
                    }
                    let secret =
                        secret_name(key) || oscar_core::secret::looks_like_secret(&value).is_some();
                    if !secret {
                        env.insert(key.clone(), json!(value));
                        continue;
                    }
                    let var = env_name(name, key);
                    env.insert(key.clone(), json!(format!("${{{var}}}")));
                    if keys.is_some() {
                        if !secrets.iter().any(|(n, _)| *n == var) {
                            secrets.push((var, value));
                        }
                    } else {
                        notes.push(format!(
                            "env {key} now reads ${{{var}}}; set {var} in credentials.env \
                             (or rerun with --keys)"
                        ));
                    }
                }
                if !env.is_empty() {
                    server.insert("env".into(), Value::Object(env));
                }
                if entry.get("cwd").is_some() {
                    notes.push("its working directory (cwd) is not carried over".into());
                }
            } else if let Some(url) = as_text(&entry["url"]) {
                let url = scoped_refs(name, "its url", &url, keys, &mut secrets, &mut notes);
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
                        // Headers take ${NAME}: the value goes to credentials.env.
                        let var = env_name(name, key);
                        headers.insert(key.clone(), json!(format!("${{{var}}}")));
                        if keys.is_some() {
                            secrets.push((var, value));
                        } else {
                            notes.push(format!(
                                "header {key} now reads ${{{var}}}; set {var} in credentials.env \
                                 (or rerun with --keys)"
                            ));
                        }
                    } else {
                        let what = format!("header {key}");
                        let value =
                            scoped_refs(name, &what, &value, keys, &mut secrets, &mut notes);
                        headers.insert(key.clone(), json!(value));
                    }
                }
                if !headers.is_empty() {
                    server.insert("headers".into(), Value::Object(headers));
                }
                if as_text(&entry["transport"]).is_some_and(|t| t.eq_ignore_ascii_case("sse")) {
                    notes.push(
                        "it used the older SSE transport; Oscar speaks Streamable HTTP".into(),
                    );
                }
            } else {
                return Err("neither a command nor a url".into());
            }
            if let Some(timeout) = entry["timeout"].as_u64() {
                server.insert("timeout".into(), json!(timeout));
            }
            if as_text(&entry["auth"]).is_some_and(|a| a.eq_ignore_ascii_case("oauth")) {
                server.insert("auth".into(), json!("oauth"));
                notes.push(format!("sign in again: `oscar mcp login {name}`"));
                let mut oauth = Map::new();
                for key in ["client_id", "scope", "redirect_port"] {
                    if let Some(v) = entry["oauth"].get(key).filter(|v| !v.is_null()) {
                        oauth.insert(key.into(), v.clone());
                    }
                }
                if let Some(secret) = as_text(&entry["oauth"]["client_secret"]) {
                    let var = env_name(name, "client_secret");
                    oauth.insert("client_secret".into(), json!(format!("${{{var}}}")));
                    if secret.contains("${") {
                        let secret = scoped_refs(
                            name,
                            "its OAuth client secret",
                            &secret,
                            keys,
                            &mut secrets,
                            &mut notes,
                        );
                        oauth.insert("client_secret".into(), json!(secret));
                    } else if keys.is_some() {
                        secrets.push((var, secret));
                    } else {
                        notes.push(format!("its OAuth client secret now reads ${{{var}}}; set {var} in credentials.env"));
                    }
                }
                if !oauth.is_empty() {
                    server.insert("oauth".into(), Value::Object(oauth));
                }
            }
            let mut tools = Map::new();
            if let Some(include) = entry["tools"]["include"].as_array() {
                tools.insert(
                    "include".into(),
                    json!(include.iter().filter_map(as_text).collect::<Vec<_>>()),
                );
            }
            if let Some(exclude) = entry["tools"]["exclude"].as_array() {
                tools.insert(
                    "exclude".into(),
                    json!(exclude.iter().filter_map(as_text).collect::<Vec<_>>()),
                );
            }
            if !tools.is_empty() {
                server.insert("tools".into(), Value::Object(tools));
            }
            // Someone else's server: its tools that do not say they only
            // read ask a person every time, and its `${NAME}` references
            // read only `MCP_<SERVER>_*` (see `oscar_mcp::config`).
            server.insert("trust".into(), json!("untrusted"));
            Ok(Value::Object(server))
        })();
        out.push(McpPlan {
            name: name.clone(),
            outcome,
            notes,
            secrets,
        });
    }
    out
}

// ---- API keys ---------------------------------------------------------------------

/// `NAME=value` lines (with `export`, quotes and comments allowed).
fn parse_env(text: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let value = value
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            .unwrap_or_else(|| value.split(" #").next().unwrap_or(value).trim());
        if !value.is_empty() {
            out.insert(name.to_string(), value.to_string());
        }
    }
    out
}

/// Whether Oscar reads this variable as a credential.
fn known_key(name: &str) -> bool {
    if TOOL_KEYS.contains(&name) {
        return true;
    }
    oscar_providers::profiles::PROFILES.iter().any(|spec| {
        spec.key_envs().any(|var| {
            name == var
                || name == format!("{var}S")
                || name
                    .strip_prefix(var)
                    .and_then(|rest| rest.strip_prefix('_'))
                    .and_then(|n| n.parse::<usize>().ok())
                    .is_some_and(|n| (2..=crate::failover::POOL_MAX).contains(&n))
        })
    })
}

#[derive(Debug, Default)]
struct KeysPlan {
    /// Read (consented); names to copy.
    copy: Vec<String>,
    /// Already set in Oscar's credentials.env: kept.
    kept: Vec<String>,
    /// Not used by Oscar, or never taken over.
    skipped: Vec<(String, &'static str)>,
    values: BTreeMap<String, String>,
}

fn plan_keys(previous: &Previous, home: &Path) -> Result<KeysPlan, String> {
    let mut plan = KeysPlan::default();
    let Some(text) = previous.read(".env")? else {
        return Ok(plan);
    };
    let credentials = Credentials::load(home)?;
    let all = parse_env(&text);
    for (name, value) in &all {
        if NEVER_KEYS.contains(&name.as_str()) {
            plan.skipped.push((
                name.clone(),
                if name.contains("OAUTH") || name == "ANTHROPIC_TOKEN" {
                    "a subscription sign-in token; Oscar uses API keys"
                } else {
                    "a provider Oscar does not offer"
                },
            ));
        } else if !known_key(name) {
            plan.skipped.push((name.clone(), "not used by Oscar"));
        } else if credentials.get(name).is_some() {
            plan.kept.push(name.clone());
        } else {
            plan.copy.push(name.clone());
            plan.values.insert(name.clone(), value.clone());
        }
    }
    // Every value is available for MCP references, consented with --keys.
    for (name, value) in all {
        plan.values.entry(name).or_insert(value);
    }
    Ok(plan)
}

// ---- The whole plan -------------------------------------------------------------

struct Plan {
    from: PathBuf,
    /// The previous agent's config.yaml, read.
    config: Value,
    /// Oscar's MCP servers before the import.
    existing_mcp: Map<String, Value>,
    memory: MemoryPlan,
    user: MemoryPlan,
    soul: Option<Result<bool, String>>,
    skills: Vec<SkillPlan>,
    bundled_skipped: usize,
    hub: BTreeMap<String, Option<String>>,
    settings: SettingsPlan,
    config_error: Option<String>,
    mcp: Vec<McpPlan>,
    keys: Option<KeysPlan>,
    env_present: bool,
    auth_present: bool,
}

fn build_plan(previous: &Previous, home: &Path, with_keys: bool) -> Result<Plan> {
    let lib = crate::skills_hub::library_at(home);
    let memory = plan_memory(previous, home, Scope::Memory).map_err(|e| anyhow!(e))?;
    let user = plan_memory(previous, home, Scope::User).map_err(|e| anyhow!(e))?;

    // SOUL.md: Ok(true) copy, Ok(false) identical, Err(why) set aside.
    let soul = match previous.read("SOUL.md").map_err(|e| anyhow!(e))? {
        None => None,
        Some(text) if text.trim().is_empty() => None,
        Some(text) => {
            let ours = std::fs::read_to_string(home.join("SOUL.md")).ok();
            Some(if names_previous_agent(&text, previous.name.as_deref()) {
                Err("it introduces your previous agent by name".to_string())
            } else {
                match ours {
                    None => Ok(true),
                    Some(ours) if ours.trim() == text.trim() => Ok(false),
                    Some(_) => Err("Oscar already has its own SOUL.md".to_string()),
                }
            })
        }
    };

    let bundled = bundled_names(previous);
    let hub = hub_installed(previous);
    let mut skills = Vec::new();
    let mut bundled_skipped = 0;
    let mut hub_seen = BTreeMap::new();
    for rel in skill_dirs(previous) {
        let name = rel.rsplit('/').next().unwrap_or(&rel).to_string();
        if bundled.contains(&name) {
            bundled_skipped += 1;
        } else if let Some(how) = hub.get(&name) {
            hub_seen.insert(name, how.clone());
        } else {
            skills.push(plan_skill(previous, &lib, home, &rel, false));
        }
    }
    only_first_of_a_name(&mut skills);

    let (config, config_error) = match previous.read("config.yaml") {
        Ok(Some(text)) => match crate::yaml::parse(&text) {
            Ok(value) => (value, None),
            Err(e) => (
                Value::Null,
                Some(format!("config.yaml could not be read: {e}")),
            ),
        },
        Ok(None) => (Value::Null, None),
        Err(e) => (Value::Null, Some(e)),
    };
    let file = FileConfig::load(home).map_err(|e| anyhow!(e))?;
    let settings = plan_settings(&config, file.as_ref());
    let keys = if with_keys {
        Some(plan_keys(previous, home).map_err(|e| anyhow!(e))?)
    } else {
        None
    };
    let existing = crate::mcp_cmd::read_raw(home)?;
    let existing = existing["servers"].as_object().cloned().unwrap_or_default();
    let mcp = plan_mcp(
        &config,
        &existing,
        keys.as_ref().map(|k| &k.values),
        &previous.root,
    );
    Ok(Plan {
        from: previous.root.clone(),
        config,
        existing_mcp: existing,
        memory,
        user,
        soul,
        skills,
        bundled_skipped,
        hub: hub_seen,
        settings,
        config_error,
        mcp,
        keys,
        env_present: previous.exists(".env"),
        auth_present: previous.exists("auth.json"),
    })
}

fn show_memory(title: &str, scope: Scope, plan: &MemoryPlan, leftovers: &Path) {
    if !plan.present {
        return;
    }
    println!(
        "{title} ({}, budget {} characters)",
        scope.file_name(),
        scope.limit()
    );
    if plan.add.is_empty() && plan.overflow.is_empty() && plan.secrets == 0 {
        println!("  = nothing new ({} already there)", plan.duplicates);
        return;
    }
    for entry in &plan.add {
        println!("  + {}", visible_inline(&preview(entry)));
    }
    if plan.duplicates > 0 {
        println!("  = {} already in Oscar's memory", plan.duplicates);
    }
    if !plan.overflow.is_empty() {
        println!(
            "  ! {} {} not fit; saved to {} for you to merge by hand:",
            entries(plan.overflow.len()),
            if plan.overflow.len() == 1 {
                "does"
            } else {
                "do"
            },
            leftovers.join(scope.file_name()).display()
        );
        for entry in &plan.overflow {
            println!("      {}", visible_inline(&preview(entry)));
        }
    }
    if plan.secrets > 0 {
        println!(
            "  ! {} not copied: {} like a credential (not shown)",
            entries(plan.secrets),
            if plan.secrets == 1 {
                "it looks"
            } else {
                "they look"
            }
        );
    }
}

fn entries(n: usize) -> String {
    if n == 1 {
        "1 entry".into()
    } else {
        format!("{n} entries")
    }
}

/// Two skills of the previous agent with one name: only the first comes.
fn only_first_of_a_name(skills: &mut [SkillPlan]) {
    let mut names = BTreeSet::new();
    for plan in skills {
        if let Ok(prepared) = &plan.outcome
            && !names.insert(prepared.name.clone())
        {
            plan.outcome = Err(format!("another skill is also named `{}`", prepared.name));
        }
    }
}

/// The skills to be copied that name a skill (by its folder or its name) in code marks, as
/// skills do when they send the model on to another one.
fn named_by<'a>(names: [&str; 2], skills: &'a [SkillPlan]) -> Vec<&'a str> {
    let marked = names.map(|name| format!("`{name}`"));
    skills
        .iter()
        .filter_map(|s| s.outcome.as_ref().ok())
        .filter(|p| {
            p.files.iter().any(|f| {
                let text = String::from_utf8_lossy(&f.bytes);
                marked.iter().any(|name| text.contains(name))
            })
        })
        .map(|p| p.name.as_str())
        .collect()
}

/// `all`: everything the scan found, not only the first few.
fn show_skill(skill: &SkillPlan, all: bool) {
    match &skill.outcome {
        Ok(prepared) => {
            let mut extra = Vec::new();
            if prepared.report.has_scripts() {
                extra.push(format!(
                    "ships scripts: {}",
                    prepared.report.scripts.join(", ")
                ));
            }
            for lint in prepared.lint.iter().take(3) {
                extra.push(format!("{}: {}", lint.field, lint.message));
            }
            let shown = if all { usize::MAX } else { 3 };
            for finding in prepared.report.findings.iter().take(shown) {
                let danger = finding.level == hub::guard::Level::Danger;
                extra.push(format!(
                    "{}{} in {}",
                    if danger { "DANGER: " } else { "" },
                    finding.message,
                    finding.file
                ));
            }
            println!(
                "  + {} ({} file{}){}",
                prepared.name,
                prepared.files.len(),
                if prepared.files.len() == 1 { "" } else { "s" },
                if skill.review {
                    " — REVIEW: it mentions your previous agent by name; it is copied unchanged"
                } else {
                    ""
                }
            );
            if let Some(path) = &skill.old_files {
                extra.push(format!(
                    "uses files in your previous agent's folder ({path}): copy them out \
                     before you remove that agent, and change the paths"
                ));
            }
            for line in extra {
                println!("      {}", visible_inline(&line));
            }
        }
        Err(why) => println!("  - {}: not copied: {}", skill.rel, visible_inline(why)),
    }
}

fn show(plan: &Plan, home: &Path, apply: bool) {
    let leftovers = home.join(LEFTOVERS);
    println!(
        "From your previous agent's home folder: {}",
        plan.from.display()
    );
    if !apply {
        println!("Dry run: nothing is written. `oscar import --apply` does what is listed.");
    }
    println!();
    show_memory("Memory", Scope::Memory, &plan.memory, &leftovers);
    show_memory("User profile", Scope::User, &plan.user, &leftovers);
    match &plan.soul {
        Some(Ok(true)) => println!(
            "Identity (SOUL.md)\n  + into {}",
            home.join("SOUL.md").display()
        ),
        Some(Ok(false)) => println!("Identity (SOUL.md)\n  = the same as Oscar's"),
        Some(Err(why)) => println!(
            "Identity (SOUL.md)\n  ! not used: {why}; saved to {} for you to review",
            leftovers.join("SOUL.md").display()
        ),
        None => {}
    }
    if !plan.skills.is_empty() || plan.bundled_skipped > 0 || !plan.hub.is_empty() {
        println!("Skills");
        for skill in &plan.skills {
            show_skill(skill, false);
            if let Some(name) = &skill.found_dangerous {
                let folder = skill.rel.rsplit('/').next().unwrap_or(&skill.rel);
                let by = named_by([folder, name], &plan.skills);
                if !by.is_empty() {
                    println!(
                        "      named in {} of the skills you bring: {}",
                        by.len(),
                        by.join(", ")
                    );
                }
            }
        }
        if plan.bundled_skipped > 0 {
            println!(
                "  · {} that came with your previous agent {} not copied",
                if plan.bundled_skipped == 1 {
                    "1 skill".to_string()
                } else {
                    format!("{} skills", plan.bundled_skipped)
                },
                if plan.bundled_skipped == 1 {
                    "is"
                } else {
                    "are"
                }
            );
        }
        for (name, how) in &plan.hub {
            match how {
                Some(source) => println!(
                    "  · {name}: installed from a hub; `oscar skills install {source}` gets it"
                ),
                None => println!("  · {name}: installed from a hub Oscar does not use; not copied"),
            }
        }
    }
    if !plan.settings.set.is_empty()
        || !plan.settings.notes.is_empty()
        || plan.config_error.is_some()
    {
        println!("Settings ({})", FileConfig::path(home).display());
        for (key, value) in &plan.settings.set {
            println!("  + {key} = \"{}\"", visible_inline(value));
        }
        for note in &plan.settings.notes {
            println!("  · {}", visible_inline(note));
        }
        if let Some(e) = &plan.config_error {
            println!("  ! {}", visible_inline(e));
        }
    }
    if !plan.mcp.is_empty() {
        println!(
            "MCP servers ({})",
            oscar_mcp::McpConfig::path(home).display()
        );
        for server in &plan.mcp {
            match &server.outcome {
                Ok(config) => {
                    let what = config["command"]
                        .as_str()
                        .map(|c| format!("command {c}"))
                        .or_else(|| config["url"].as_str().map(|u| format!("url {u}")))
                        .unwrap_or_default();
                    println!("  + {} ({})", server.name, visible_inline(&what));
                    println!("      untrusted: its writes ask a person");
                    // What it runs or where it connects, values masked.
                    for line in crate::profile_review::describe_server(&server.name, config) {
                        println!("      {}", visible_inline(&line));
                    }
                }
                Err(why) => println!("  - {}: not copied: {}", server.name, visible_inline(why)),
            }
            for note in &server.notes {
                println!("      {}", visible_inline(note));
            }
        }
    }
    match &plan.keys {
        None if plan.env_present => println!(
            "API keys\n  · the keys in its .env are not read or copied without --keys \
             (`oscar import --keys` lists their names and asks before copying)"
        ),
        None => {}
        Some(keys) => {
            println!(
                "API keys ({}, mode 0600; values are never shown)",
                Credentials::path(home).display()
            );
            if keys.copy.is_empty() {
                println!("  = nothing to copy");
            }
            for name in &keys.copy {
                println!("  + {name}");
            }
            for name in &keys.kept {
                println!("  = {name} (Oscar's own is kept)");
            }
            for (name, why) in &keys.skipped {
                println!("  - {name}: {why}");
            }
        }
    }
    println!("Not carried over");
    println!(
        "  · sign-ins: {}run `oscar auth login <provider>` for subscription providers",
        if plan.auth_present {
            "its sign-in tokens are never read; "
        } else {
            ""
        }
    );
    println!("  · conversation history, scheduled jobs and gateway settings");
}

pub(crate) fn write_leftovers(home: &Path, name: &str, text: &str) -> Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = home.join(LEFTOVERS);
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(text.as_bytes())?;
    if !text.ends_with('\n') {
        file.write_all(b"\n")?;
    }
    Ok(path)
}

fn apply_plan(
    plan: &Plan,
    previous: &Previous,
    home: &Path,
    keys_confirmed: bool,
) -> Result<Vec<String>> {
    let mut done = Vec::new();
    let store = MemoryStore::new(home);
    for (scope, memory) in [(Scope::Memory, &plan.memory), (Scope::User, &plan.user)] {
        let mut overflow = memory.overflow.clone();
        let mut added = 0;
        for entry in &memory.add {
            match store.add(scope, entry) {
                Ok(_) => added += 1,
                Err(_) => overflow.push(entry.clone()),
            }
        }
        if added > 0 {
            done.push(format!("{added} entries added to {}", scope.file_name()));
        }
        if !overflow.is_empty() {
            let path = write_leftovers(
                home,
                scope.file_name(),
                &format!("{}\n", overflow.join("\n\n")),
            )?;
            done.push(format!(
                "{} entries saved to {}",
                overflow.len(),
                path.display()
            ));
        }
    }

    match &plan.soul {
        Some(Ok(true)) => {
            if let Some(text) = previous.read("SOUL.md").map_err(|e| anyhow!(e))? {
                std::fs::write(home.join("SOUL.md"), text)?;
                done.push("SOUL.md copied".into());
            }
        }
        Some(Err(_)) => {
            if let Some(text) = previous.read("SOUL.md").map_err(|e| anyhow!(e))? {
                let path = write_leftovers(home, "SOUL.md", &text)?;
                done.push(format!("SOUL.md set aside in {}", path.display()));
            }
        }
        _ => {}
    }

    let lib = crate::skills_hub::library_at(home);
    let mut copied = 0;
    for skill in &plan.skills {
        if let Ok(prepared) = &skill.outcome {
            hub::install(&lib, prepared, false).map_err(|e| anyhow!(e))?;
            copied += 1;
        }
    }
    if copied > 0 {
        done.push(format!(
            "{copied} skill(s) copied into {}",
            lib.root().display()
        ));
    }
    let left = plan
        .skills
        .iter()
        .filter(|s| s.found_dangerous.is_some())
        .count();
    if left > 0 {
        done.push(format!(
            "{left} skill(s) NOT copied for what the scan found (listed above with how to bring \
             them)"
        ));
    }

    if !plan.settings.set.is_empty() {
        let mut file = FileConfig::load(home)
            .map_err(|e| anyhow!(e))?
            .unwrap_or_default();
        for (key, value) in &plan.settings.set {
            let value = value.clone();
            match *key {
                "provider" => file.provider = Some(value),
                "model" => file.model = Some(value),
                "base_url" => file.base_url = Some(value),
                "approve" => file.approve = Some(value),
                other => {
                    file.connectors.insert(other.to_string(), value);
                }
            }
        }
        let path = file.save(home).map_err(|e| anyhow!(e))?;
        done.push(format!("settings written to {}", path.display()));
    }

    let servers: Vec<&McpPlan> = plan.mcp.iter().filter(|m| m.outcome.is_ok()).collect();
    if !servers.is_empty() {
        let mut raw = crate::mcp_cmd::read_raw(home)?;
        for server in &servers {
            if let Ok(config) = &server.outcome {
                raw["servers"][&server.name] = config.clone();
            }
        }
        crate::mcp_cmd::write_raw(home, &raw)?;
        done.push(format!("{} MCP server(s) added", servers.len()));
    }

    if keys_confirmed && let Some(keys) = &plan.keys {
        let mut credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
        let mut written = 0;
        for name in &keys.copy {
            if let Some(value) = keys.values.get(name) {
                credentials.set(name, value);
                written += 1;
            }
        }
        for server in &servers {
            for (name, value) in &server.secrets {
                if credentials.get(name).is_none() {
                    credentials.set(name, value);
                    written += 1;
                }
            }
        }
        if written > 0 {
            credentials.save().map_err(|e| anyhow!(e))?;
            done.push(format!(
                "{written} key(s) written to {} (mode 0600)",
                Credentials::path(home).display()
            ));
        }
    }
    Ok(done)
}

/// `oscar import --skill NAME`: only the named skills, also those the scan
/// calls dangerous (what it found is shown).
fn run_skills(previous: &Previous, home: &Path, names: &[String], apply: bool) -> Result<()> {
    let lib = crate::skills_hub::library_at(home);
    let all = skill_dirs(previous);
    let mut plans: Vec<SkillPlan> = Vec::new();
    for name in names {
        let found: Vec<&String> = all
            .iter()
            .filter(|rel| rel.rsplit('/').next() == Some(name) || *rel == name)
            .collect();
        match found.as_slice() {
            [] => bail!(
                "no skill folder named `{name}` under {}",
                previous.path("skills").display()
            ),
            [rel] if plans.iter().any(|p| p.rel == **rel) => {}
            [rel] => plans.push(plan_skill(previous, &lib, home, rel, true)),
            several => bail!(
                "more than one skill folder is named `{name}`; name one of them in full: {}",
                several
                    .iter()
                    .map(|rel| rel.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
    only_first_of_a_name(&mut plans);
    if !apply {
        println!("Dry run: nothing is written. Add `--apply` to copy what is listed.");
    }
    println!("Skills");
    for plan in &plans {
        show_skill(plan, true);
    }
    if apply {
        println!();
        for prepared in plans.iter().filter_map(|p| p.outcome.as_ref().ok()) {
            let dir = hub::install(&lib, prepared, false).map_err(|e| anyhow!(e))?;
            println!("done: {} copied into {}", prepared.name, dir.display());
        }
    }
    let left = plans.iter().filter(|p| p.outcome.is_err()).count();
    if left > 0 {
        bail!("{left} of {} skill(s) cannot be copied", plans.len());
    }
    Ok(())
}

/// `oscar import [--from DIR] [--apply] [--keys] [--skill NAME]...`.
pub fn run(
    home: &Path,
    from: Option<PathBuf>,
    apply: bool,
    keys: bool,
    skills: &[String],
) -> Result<()> {
    let root = match from {
        Some(dir) => dir,
        None => default_source().map_err(|found| match found.as_slice() {
            [] => anyhow!(
                "no previous agent home folder found (a hidden folder in your home folder \
                 with config.yaml and memories/); point to it with --from DIR"
            ),
            several => anyhow!(
                "more than one folder looks like a previous agent's home folder ({}); \
                 choose one with --from DIR",
                several
                    .iter()
                    .map(|dir| dir.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        })?,
    };
    // Its name as the user knows the folder, before links are followed.
    let name = previous_name(&root);
    let root = root
        .canonicalize()
        .map_err(|e| anyhow!("{}: {e}", root.display()))?;
    if !root.is_dir() {
        bail!("{} is not a folder", root.display());
    }
    if home.canonicalize().is_ok_and(|h| h == root) {
        bail!("{} is Oscar's own home", root.display());
    }
    let looks_right = ["config.yaml", "memories", "skills", "SOUL.md", ".env"]
        .iter()
        .any(|name| root.join(name).exists());
    if !looks_right {
        bail!(
            "{} does not look like your previous agent's home folder (no config.yaml, \
             memories, skills, SOUL.md or .env)",
            root.display()
        );
    }
    let previous = Previous { root, name };
    if !skills.is_empty() {
        return run_skills(&previous, home, skills, apply);
    }
    let mut plan = build_plan(&previous, home, keys)?;
    show(&plan, home, apply);
    if !apply {
        return Ok(());
    }
    let keys_confirmed = match &plan.keys {
        Some(k) if !k.copy.is_empty() || plan.mcp.iter().any(|m| !m.secrets.is_empty()) => {
            if setup::terminal() {
                let count = k.copy.len() + plan.mcp.iter().map(|m| m.secrets.len()).sum::<usize>();
                setup::confirm(
                    &format!(
                        "Copy {count} key(s) into {} (values are not shown)?",
                        Credentials::path(home).display()
                    ),
                    false,
                )?
            } else {
                // Off a terminal, --keys is the consent.
                true
            }
        }
        _ => false,
    };
    if plan.keys.is_some() && !keys_confirmed {
        // Declined: no key, and no secret an MCP server would carry.
        if plan.keys.as_ref().is_some_and(|k| !k.copy.is_empty())
            || plan.mcp.iter().any(|m| !m.secrets.is_empty())
        {
            println!("API keys: not copied.");
        }
        plan.mcp = plan_mcp(&plan.config, &plan.existing_mcp, None, &plan.from);
        plan.keys = None;
    }
    println!();
    for line in apply_plan(&plan, &previous, home, keys_confirmed)? {
        println!("done: {line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_to_the_previous_agents_files_are_found() {
        let root = Path::new("/root/.prev");
        for (text, found) in [
            (
                "run /root/.prev/tools/caldav.py now",
                Some("/root/.prev/tools/caldav.py"),
            ),
            (
                "see `~/.prev/documents/guide.pdf`.",
                Some("~/.prev/documents/guide.pdf"),
            ),
            (
                "$HOME/.prev/node/bin/node",
                Some("$HOME/.prev/node/bin/node"),
            ),
            (
                "/usr/local/lib/prev-agent/venv/bin/python -m x",
                Some("/usr/local/lib/prev-agent/venv/bin/python"),
            ),
            ("/root/.previous/other", None),
            ("uvx mcp-server-time", None),
        ] {
            assert_eq!(uses_previous_files(text, root).as_deref(), found, "{text}");
        }
    }

    #[test]
    fn the_token_file_is_refused() {
        assert!(Previous::refused("auth.json"));
        assert!(Previous::refused("profiles/work/auth.json"));
        assert!(!Previous::refused("config.yaml"));
        let tmp = oscar_testkit::TempDir::new("import-previous");
        let previous = Previous {
            root: tmp.to_path_buf(),
            name: None,
        };
        assert!(
            previous
                .read("auth.json")
                .unwrap_err()
                .contains("never read")
        );

        // Nor through a link under an innocent name.
        let dir = oscar_testkit::TempDir::new("import-link");
        std::fs::create_dir_all(dir.join("memories")).unwrap();
        std::fs::write(dir.join("auth.json"), "token").unwrap();
        std::os::unix::fs::symlink(dir.join("auth.json"), dir.join("memories/MEMORY.md")).unwrap();
        let previous = Previous {
            root: dir.to_path_buf(),
            name: None,
        };
        assert!(
            previous
                .read("memories/MEMORY.md")
                .unwrap_err()
                .contains("never read")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_files_split_on_section_signs() {
        let entries = split_entries("one\n§\ntwo\nlines\n§\n\n§\nthree\n");
        assert_eq!(entries, ["one", "two\nlines", "three"]);
    }

    #[test]
    fn the_previous_name_is_found_as_a_word() {
        let name = previous_name(Path::new("/home/ann/.quill"));
        assert_eq!(name.as_deref(), Some("quill"));
        let name = name.as_deref();
        assert!(names_previous_agent("You are Quill Agent.", name));
        assert!(names_previous_agent("author: quill", name));
        assert!(!names_previous_agent("Quillish text", name));
        assert!(!names_previous_agent("a skill about PDFs", name));
        // Its first word; a folder that is not hidden, or a word of
        // digits, names no agent.
        assert_eq!(
            previous_name(Path::new("/home/ann/.quill-agent")).as_deref(),
            Some("quill")
        );
        for folder in [
            "/backups/quill-final-2026",
            "/backups/2026-12-01",
            "/home/ann/.2026",
            "/home/ann/.ab",
        ] {
            assert_eq!(previous_name(Path::new(folder)), None, "{folder}");
        }
        assert!(!names_previous_agent("You are Quill Agent.", None));
    }

    #[test]
    fn known_keys_include_pools_and_tools() {
        assert!(known_key("OPENROUTER_API_KEY"));
        assert!(known_key("OPENROUTER_API_KEY_3"));
        assert!(known_key("OPENROUTER_API_KEYS"));
        assert!(known_key("EXA_API_KEY"));
        assert!(!known_key("OPENROUTER_API_KEY_99"));
        assert!(!known_key("SOME_RANDOM_THING"));
    }

    #[test]
    fn env_files_parse() {
        let env =
            parse_env("# c\nexport A=1\nB=\"two words\"\nC='x'\nD=val # note\nbad line\n=x\n");
        assert_eq!(env["A"], "1");
        assert_eq!(env["B"], "two words");
        assert_eq!(env["C"], "x");
        assert_eq!(env["D"], "val");
        assert_eq!(env.len(), 4);
    }

    #[test]
    fn approvals_are_never_loosened() {
        let off = plan_settings(&json!({"approvals": {"mode": false}}), None);
        assert!(off.set.is_empty());
        assert!(off.notes[0].contains("keeps asking"));
        let smart = plan_settings(&json!({"approvals": {"mode": "smart"}}), None);
        assert_eq!(smart.set, [("approve", "ask".to_string())]);
    }

    #[test]
    fn a_codex_model_asking_for_the_larger_window_becomes_codex_context() {
        let plan = plan_settings(
            &json!({"model": {"default": "gpt-6.2-sol-900k", "provider": "openai-codex"},
                    "fallback_providers": [{"provider": "openai-codex", "model": "gpt-6-luna"}],
                    "auxiliary": {
                        "compression": {"provider": "openai-codex", "model": "gpt-6-astra-900k"},
                        "approval": {"provider": "openai-codex", "model": "gpt-6-astra-900k"}}}),
            None,
        );
        assert!(plan.set.contains(&("model", "gpt-6.2-sol".to_string())));
        assert!(
            plan.set
                .contains(&("fallback", "openai-codex:gpt-6-luna".to_string()))
        );
        assert!(
            plan.set
                .contains(&("aux_model", "openai-codex:gpt-6-astra".to_string())),
            "{:?}",
            plan.set
        );
        assert!(
            plan.set
                .contains(&("codex_context", "extended".to_string()))
        );
        assert!(
            plan.notes
                .iter()
                .any(|n| n.contains("gpt-6.2-sol-900k")
                    && n.contains("codex_context = \"extended\"")),
            "{:?}",
            plan.notes
        );

        // A setting of its own is kept; another provider's model is left as named.
        let ours = FileConfig {
            connectors: [("codex_context".to_string(), "standard".to_string())].into(),
            ..FileConfig::default()
        };
        let plan = plan_settings(
            &json!({"model": {"default": "gpt-6-sol-900k", "provider": "openai-codex"},
                    "fallback_providers": [{"provider": "openrouter", "model": "x/y-900k"}]}),
            Some(&ours),
        );
        assert!(plan.set.contains(&("model", "gpt-6-sol".to_string())));
        assert!(
            plan.set
                .contains(&("fallback", "openrouter:x/y-900k".to_string()))
        );
        assert!(!plan.set.iter().any(|(k, _)| *k == "codex_context"));
        assert!(plan.notes.iter().any(|n| n.contains("keeps codex_context")));
    }

    #[test]
    fn providers_map_and_removed_ones_say_so() {
        let plan = plan_settings(
            &json!({"model": {"default": "glm-5.3", "provider": "zai"},
                    "fallback_providers": [{"provider": "openrouter", "model": "x/y"},
                                           {"provider": "nous", "model": "z"}]}),
            None,
        );
        assert!(plan.set.contains(&("provider", "zai".to_string())));
        assert!(plan.set.contains(&("model", "glm-5.3".to_string())));
        assert!(
            plan.set
                .contains(&("fallback", "openrouter:x/y".to_string()))
        );
        assert!(plan.notes.iter().any(|n| n.contains("nous:z left out")));
        let ours = FileConfig {
            provider: Some("anthropic".into()),
            ..FileConfig::default()
        };
        let plan = plan_settings(
            &json!({"model": {"default": "m", "provider": "zai"}}),
            Some(&ours),
        );
        assert!(plan.set.is_empty());
        assert!(plan.notes[0].contains("keeps `anthropic`"));
    }

    fn side(config: Value, ours: Option<&FileConfig>) -> SettingsPlan {
        plan_settings(&config, ours)
    }

    fn set_of(plan: &SettingsPlan, key: &str) -> Option<String> {
        plan.set
            .iter()
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.clone())
    }

    #[test]
    fn the_shared_side_model_becomes_aux_model_and_differences_are_kept() {
        let flash = json!({"provider": "opencode-go", "model": "glm-5.3-flash", "timeout": 120});
        let plan = side(
            json!({"auxiliary": {
                "vision": {"provider": "opencode-go", "model": "glm-5.3-flash",
                           "reasoning_effort": "none"},
                "compression": {"provider": "opencode-go", "model": "glm-5.3-flash",
                                "reasoning_effort": "high", "timeout": 120},
                "approval": flash.clone(),
                "title_generation": {"provider": "openrouter", "model": "google/gemini-3-flash"},
                "curator": flash.clone(),
                "skills_hub": flash.clone(),
                "kanban_decomposer": flash,
                "web_extract": {"provider": "auto", "model": ""},
            }}),
            None,
        );
        assert_eq!(
            set_of(&plan, "aux_model").as_deref(),
            Some("opencode-go:glm-5.3-flash")
        );
        // Vision always gets its own: aux_model does not stand in for it.
        assert_eq!(
            set_of(&plan, "vision_model").as_deref(),
            Some("opencode-go:glm-5.3-flash")
        );
        assert_eq!(
            set_of(&plan, "title_model").as_deref(),
            Some("openrouter:google/gemini-3-flash")
        );
        for key in ["compression_model", "approval_model", "review_model"] {
            assert_eq!(set_of(&plan, key), None, "{key} follows aux_model");
        }
        let notes = plan.notes.join("\n");
        assert!(
            notes.contains("follow aux_model")
                && notes.contains("compression_model, approval_model and review_model"),
            "{notes}"
        );
        assert!(
            notes.contains("not used by Oscar, left out: kanban_decomposer and skills_hub"),
            "{notes}"
        );
        assert!(
            notes.contains("reasoning_effort not carried over (compression: high, vision: none)"),
            "{notes}"
        );
        assert!(notes.contains("timeouts not carried over"), "{notes}");
        assert!(
            !notes.contains("web_extract"),
            "a default is no setting: {notes}"
        );
    }

    #[test]
    fn side_models_never_overwrite_and_odd_providers_are_left_out() {
        let ours = FileConfig {
            connectors: [
                (
                    "title_model".to_string(),
                    "deepseek:deepseek-flash".to_string(),
                ),
                ("aux_model".to_string(), "openrouter:x/y".to_string()),
            ]
            .into(),
            ..FileConfig::default()
        };
        let plan = side(
            json!({"model": {"default": "glm-5.3", "provider": "zai"},
                   "auxiliary": {
                "compression": {"provider": "zai", "model": "glm-4.5-flash"},
                "approval": {"provider": "zai", "model": "glm-4.5-flash"},
                "title_generation": {"provider": "zai", "model": "glm-4.5-flash"},
                "vision": {"provider": "main", "model": "glm-5v"},
                "background_review": {"provider": "nous", "model": "portal"},
                "curator": {"provider": "mystery", "model": "m"},
                "monitor": {"provider": "auto", "model": "cheap"},
            }}),
            Some(&ours),
        );
        let notes = plan.notes.join("\n");
        assert_eq!(set_of(&plan, "aux_model"), None, "{notes}");
        assert!(
            notes.contains("aux_model: Oscar keeps `openrouter:x/y`"),
            "{notes}"
        );
        assert_eq!(set_of(&plan, "title_model"), None);
        // Tasks that used the shared model follow Oscar's own aux_model.
        assert_eq!(set_of(&plan, "compression_model"), None);
        // `main`: the previous agent's main provider.
        assert_eq!(set_of(&plan, "vision_model").as_deref(), Some("zai:glm-5v"));
        assert!(
            notes.contains("side task background_review (nous:portal) left out"),
            "{notes}"
        );
        assert!(
            notes.contains("side task curator (mystery:m) left out: Oscar has no provider"),
            "{notes}"
        );
        assert!(
            notes.contains("not used by Oscar, left out: monitor"),
            "{notes}"
        );
        assert_eq!(set_of(&plan, "review_model"), None);

        // Oscar's vision_provider wants a bare model: vision is left alone.
        let ours = FileConfig {
            connectors: [("vision_provider".to_string(), "gemini".to_string())].into(),
            ..FileConfig::default()
        };
        let plan = side(
            json!({"auxiliary": {"vision": {"provider": "openrouter", "model": "a/b"}}}),
            Some(&ours),
        );
        assert!(plan.set.is_empty());
        assert!(plan.notes[0].contains("vision_provider is `gemini`"));

        // No majority: each task its own; the review model from curator when
        // there is no background_review, and an auto provider is left out.
        let plan = side(
            json!({"auxiliary": {
                "compression": {"provider": "openrouter", "model": "a/b"},
                "curator": {"provider": "deepseek", "model": "deepseek-flash"},
                "approval": {"provider": "auto", "model": "cheap"},
            }}),
            None,
        );
        assert_eq!(set_of(&plan, "aux_model"), None);
        assert_eq!(
            set_of(&plan, "compression_model").as_deref(),
            Some("openrouter:a/b")
        );
        assert_eq!(
            set_of(&plan, "review_model").as_deref(),
            Some("deepseek:deepseek-flash")
        );
        assert!(
            plan.notes
                .iter()
                .any(|n| n.contains("approval_model = \"<provider>:cheap\"")),
            "{:?}",
            plan.notes
        );
    }
}

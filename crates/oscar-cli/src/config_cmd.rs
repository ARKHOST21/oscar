//! `oscar config show | get | set | unset | edit | check | path`.
//!
//! `config.toml` is a flat list of `key = "value"` lines (see
//! [`crate::config`]); edits change only the line of the key they touch
//! (see [`crate::config_edit`]), so comments, blank lines, alignment and a
//! trailing `# comment` survive.
//! Keys and values are checked before anything is written. Secrets never go
//! into config.toml: an `UPPER_SNAKE` name that is not a config.toml
//! setting (`OPENAI_API_KEY`, `TELEGRAM_BOT_TOKEN`, …) is written to
//! credentials.env (mode 0600) instead, its value never echoed, and `show`
//! masks anything secret. Values may refer to variables as `${NAME}`
//! (expanded when the file is read; `check` warns about unresolved ones).

use crate::config::{CONNECTOR_KEYS, Credentials, FileConfig, KEYS, parse_string, quote};
use crate::config_edit::{set_in, unset_in};
use crate::ops::{is_secret_name, mask_text};
use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use std::path::Path;

#[derive(Subcommand, Debug)]
pub(crate) enum ConfigCmd {
    /// Every setting in config.toml, what the environment overrides, and
    /// which keys are saved (values of secrets are never shown).
    #[command(visible_alias = "list")]
    Show,
    /// One setting's value in config.toml (the key or its variable name).
    Get { key: String },
    /// Check and write one setting. A lower-case key goes to config.toml;
    /// an UPPER_SNAKE name that is not a config.toml setting (an API key,
    /// a bot token) goes to credentials.env, mode 0600, never echoed. A
    /// value of `-` is read from stdin (hidden on a terminal), which keeps
    /// a secret out of the shell history.
    Set { key: String, value: String },
    /// Remove one setting from config.toml (an UPPER_SNAKE name: from
    /// credentials.env).
    Unset { key: String },
    /// Open config.toml in $VISUAL / $EDITOR, then check it.
    Edit,
    /// Report unknown keys and bad values, with line numbers.
    Check,
    /// Print the path of config.toml.
    Path,
}

/// Variables of the core settings (the connector keys carry their own).
const CORE_VARS: [(&str, &str); 5] = [
    ("provider", "OSCAR_PROVIDER"),
    ("model", "OSCAR_MODEL"),
    ("workspace", "OSCAR_WORKSPACE"),
    ("approve", "OSCAR_APPROVE"),
    ("sandbox", "OSCAR_SANDBOX"),
];

/// Every key config.toml takes, in file order.
pub(crate) fn known_keys() -> impl Iterator<Item = &'static str> {
    KEYS.iter()
        .copied()
        .chain(crate::config::LIST_KEYS)
        .chain(CONNECTOR_KEYS.iter().map(|(k, _)| *k))
}

/// The config key for `name`: the key itself (any case) or the variable it
/// stands for (`OSCAR_THEME` → `theme`).
pub(crate) fn canonical(name: &str) -> Option<&'static str> {
    let lower = name.trim().to_ascii_lowercase();
    if let Some(key) = known_keys().find(|k| *k == lower) {
        return Some(key);
    }
    let upper = name.trim().to_ascii_uppercase();
    CORE_VARS
        .iter()
        .chain(CONNECTOR_KEYS.iter())
        .find(|(_, var)| *var == upper)
        .map(|(key, _)| *key)
}

/// The variable that overrides `key`, if any.
pub(crate) fn variable(key: &str) -> Option<&'static str> {
    CORE_VARS
        .iter()
        .chain(CONNECTOR_KEYS.iter())
        .find(|(k, _)| *k == key)
        .map(|(_, var)| *var)
}

pub(crate) fn parse_bool(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Some(true),
        "0" | "false" | "no" | "off" => Some(false),
        _ => None,
    }
}

fn one_of(value: &str, allowed: &[&str]) -> Result<(), String> {
    let v = value.trim().to_ascii_lowercase();
    if allowed.contains(&v.as_str()) {
        Ok(())
    } else {
        Err(format!("must be one of {}", allowed.join(", ")))
    }
}

fn number(value: &str, low: u64, high: u64) -> Result<(), String> {
    match value.trim().parse::<u64>() {
        Ok(n) if (low..=high).contains(&n) => Ok(()),
        _ => Err(format!("must be a whole number from {low} to {high}")),
    }
}

fn url(value: &str, schemes: &[&str]) -> Result<(), String> {
    let v = value.trim();
    match v.split_once("://") {
        Some((scheme, rest)) if schemes.contains(&scheme) && !rest.is_empty() => Ok(()),
        _ => Err(format!(
            "must be a URL starting with {}",
            schemes
                .iter()
                .map(|s| format!("{s}://"))
                .collect::<Vec<_>>()
                .join(" or ")
        )),
    }
}

/// Whether `value` is acceptable for `key` (an empty value means unset and
/// is always fine).
/// [`validate`] knowing config.toml's aliases and custom providers (a
/// fallback list may name them).
pub(crate) fn validate_in(
    key: &str,
    value: &str,
    file: Option<&crate::config::FileConfig>,
) -> Result<(), String> {
    if key != "fallback" || file.is_none() {
        return validate(key, value);
    }
    let bad: Vec<String> = crate::failover::parse_chain_in(value, file)
        .into_iter()
        .filter_map(|(entry, parsed)| parsed.err().map(|e| format!("{entry}: {e}")))
        .collect();
    if bad.is_empty() {
        Ok(())
    } else {
        Err(bad.join("; "))
    }
}

pub(crate) fn validate(key: &str, value: &str) -> Result<(), String> {
    if value.trim().is_empty() {
        return Ok(());
    }
    if let Some(kind) = oscar_core::secret::looks_like_secret(value) {
        return Err(format!(
            "looks like a secret ({kind}); secrets go in credentials.env, never config.toml"
        ));
    }
    // A `${VAR}` reference is checked once expanded (`oscar config check`).
    if value.contains("${") {
        return Ok(());
    }
    let boolean = || {
        parse_bool(value)
            .map(|_| ())
            .ok_or_else(|| "must be on or off (true/false, yes/no, 1/0)".to_string())
    };
    match key {
        "provider" | "vision_provider" => oscar_providers::ProviderId::parse(value)
            .map(|_| ())
            .ok_or_else(|| {
                format!(
                    "unknown provider; known: {}",
                    oscar_providers::ProviderId::ids()
                )
            }),
        "model" | "vision_model" => {
            if value.chars().any(char::is_whitespace) {
                Err("a model id has no spaces".into())
            } else {
                Ok(())
            }
        }
        "base_url" | "tts_base_url" | "stt_base_url" => url(value, &["https", "http"]),
        "update_url" | "update_manifest" | "update_releases" => url(value, &["https", "http"]),
        "browser_cdp_url" => url(value, &["ws", "wss", "http", "https"]),
        "workspace" | "browser_executable" | "browser_user_data_dir" => {
            if Path::new(value.trim()).is_absolute() {
                Ok(())
            } else {
                Err("must be an absolute path".into())
            }
        }
        // `manual` is ask, `off` is auto (dangerous commands still ask);
        // only `yolo` runs those without asking.
        "approve" => one_of(
            value,
            &["ask", "auto", "never", "smart", "yolo", "manual", "off"],
        ),
        "unattended_approve" => one_of(value, &["auto", "smart", "never", "yolo"]),
        "approval_timeout" => number(value, 5, 86_400),
        "dangerous_session_minutes" => crate::approvals::grant_minutes(value)
            .map(|_| ())
            .ok_or_else(|| {
                "must be a number of minutes from 0 (until the session ends) to 10080".into()
            }),
        "helper_provider" => oscar_providers::ProviderId::parse(value)
            .map(|_| ())
            .ok_or_else(|| {
                format!(
                    "unknown provider; known: {}",
                    oscar_providers::ProviderId::ids()
                )
            }),
        "approval_model" | "helper_model" => {
            if value.chars().any(char::is_whitespace) {
                Err("a model id has no spaces".into())
            } else {
                Ok(())
            }
        }
        "helper_model_map" => crate::helpers::parse_map(value).map(|_| ()),
        "helper_worktree" => one_of(value, &["off", "auto"]),
        "sandbox" => one_of(value, &["host", "workspace", "docker", "ssh"]),
        "web_backend" => oscar_tools::search::Backend::parse(value)
            .map(|_| ())
            .ok_or_else(|| format!("must be one of {}", oscar_tools::search::Backend::ids())),
        "web_fetch_backend" => one_of(value, &oscar_tools::firecrawl::CHOICES),
        "browser" => oscar_browser::Mode::parse(value)
            .map(|_| ())
            .ok_or_else(|| "must be one of auto, local, cdp, browserbase, off".to_string()),
        "browser_dialogs" => one_of(value, &["ask", "accept", "dismiss"]),
        "browser_dialog_timeout" => number(value, 1, 3600),
        "checkpoint_keep" => number(value, 1, 10_000),
        "max_spawn_depth" => number(value, 1, 3),
        "max_background_helpers" => number(value, 1, 16),
        "provider_retries" => number(value, 0, 5),
        "auto_recovery_cycles" => number(value, 0, 10),
        "request_timeout" | "stream_idle_timeout" => number(value, 5, 86_400),
        "turn_watchdog" => number(value, 0, 86_400),
        "idle_compact_after_seconds" => number(value, 0, 30 * 86_400),
        "helper_stall_seconds" => number(value, 0, 86_400),
        "coding_instructions" => one_of(value, &["auto", "on", "off"]),
        "verify_on_stop" => boolean(),
        "personality" => crate::personality::check_name(value),
        "clarify_timeout" => number(value, 0, 86_400),
        "parallel_tools" => number(value, 1, 32),
        "prompt_cache_ttl" => one_of(value, &["5m", "1h", "auto"]),
        "codex_context" => one_of(value, &["standard", "extended"]),
        "cache_keep_warm" => crate::keep_warm::parse(value).map(|_| ()),
        "automation_suggestions" | "acp_mcp" => boolean(),
        "skills_auto_load" => {
            if value
                .split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .all(|n| {
                    n.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                })
            {
                Ok(())
            } else {
                Err("must be skill names separated by commas".into())
            }
        }
        "discord_upload_limit_mb" => number(value, 1, 500),
        "slack_upload_limit_mb" => number(value, 1, 1000),
        "session_archive_after_days" | "session_retention_days" => number(value, 1, 36_500),
        "web_keyless"
        | "browser_headed"
        | "auto_checkpoints"
        | "telegram_require_mention"
        | "discord_require_mention"
        | "slack_require_mention"
        | "matrix_require_mention"
        | "discord_message_content"
        | "session_titles"
        | "suggest_next_message"
        | "cleanup_progress"
        | "busy_ack"
        | "matrix_reactions"
        | "telegram_reactions"
        | "discord_reactions"
        | "slack_reactions"
        | "matrix_typing"
        | "telegram_typing"
        | "discord_typing"
        | "discord_auto_thread"
        | "slack_auto_thread"
        | "matrix_auto_thread"
        | "sudo_unattended"
        | "discord_history_backfill"
        | "web_search_native"
        | "web_fetch_allow_private"
        | "web_fetch_render"
        | "video_analyze" => boolean(),
        "video_max_mb" => number(value, 1, 4096),
        "video_max_seconds" => number(value, 1, 86_400),
        "video_frames" => number(value, 1, oscar_tools::video::MAX_FRAMES as u64),
        "progress" | "matrix_progress" | "telegram_progress" | "discord_progress"
        | "slack_progress" => one_of(value, &["off", "new", "all", "verbose", "detailed"]),
        "allow_silence" => one_of(value, &["off", "groups", "on"]),
        "telegram_allow_bots" | "discord_allow_bots" => {
            one_of(value, &["off", "none", "mentions", "all"])
        }
        "discord_reply_to_mode" => one_of(value, &["off", "first", "all"]),
        // The background reviews, the curator and helpers (learning.rs,
        // curator_cmd.rs, helpers.rs).
        "review_notice" => one_of(value, &["off", "brief", "verbose"]),
        "review_memory_every" | "review_skill_after" | "creation_nudge_interval" => {
            number(value, 0, 10_000)
        }
        "skill_review_apply" | "review_untrusted" => one_of(value, &["direct", "propose"]),
        "review_max_tokens" => number(value, 250, 1_000_000),
        "review_model" => crate::helpers::Pick::parse(value).map(|_| ()),
        "curator" | "project_skills_override" => boolean(),
        "curator_interval_hours" => number(value, 1, 24 * 365),
        "curator_min_idle_hours" => number(value, 0, 24 * 30),
        "curator_stale_after_days" | "curator_archive_after_days" => number(value, 1, 3650),
        "curator_purge_after_days" => number(value, 0, 36_500),
        "helper_timeout" => number(value, 0, 86_400),
        "max_concurrent_turns" => number(value, 1, 64),
        "still_working_minutes" => number(value, 0, 120),
        "long_reply_messages" | "tool_preview_length" => number(value, 0, 1000),
        "bot_loop_max" => number(value, 0, 100),
        "drain_timeout" => number(value, 0, 3600),
        "matrix_max_media_mb" => number(value, 1, 2048),
        "matrix_request_timeout" => number(
            value,
            *oscar_matrix::REQUEST_TIMEOUT_RANGE.start(),
            *oscar_matrix::REQUEST_TIMEOUT_RANGE.end(),
        ),
        "discord_history_backfill_limit" => number(value, 1, 100),
        "telegram_mention_patterns" => oscar_telegram::Patterns::parse(value).map(|_| ()),
        "memory_provider" => {
            let v = value.trim().to_ascii_lowercase();
            if crate::connectors::MEMORY_PROVIDERS.contains(&v.as_str())
                || matches!(v.as_str(), "builtin" | "none" | "off")
            {
                Ok(())
            } else {
                Err(format!(
                    "must be one of {}, or off",
                    crate::connectors::MEMORY_PROVIDERS.join(", ")
                ))
            }
        }
        "mouse" | "copy_on_select" => one_of(value, &["on", "off"]),
        "footer" => one_of(value, &["on", "off"]),
        "notify" => one_of(value, &["off", "bell", "osc", "both"]),
        "notify_after" => number(value, 0, 86_400),
        "exit_transcript" => number(value, 0, 1_000),
        "terminal_status" => one_of(value, &["auto", "on", "off"]),
        "timestamps" => one_of(value, &["off", "time", "full"]),
        "pet" => one_of(value, &["off", "on", "still"]),
        "pet_kind" => {
            if oscar_tui::pet_def::valid_name(&value.trim().to_ascii_lowercase()) {
                Ok(())
            } else {
                Err("a pet's name: letters, digits, - and _".into())
            }
        }
        "hyperlinks" => one_of(value, &["auto", "on", "off"]),
        "text_verbosity" => one_of(value, &["low", "medium", "high"]),
        "inline_images" => one_of(value, &["auto", "on", "off"]),
        "status_fields" => crate::chat_prefs::parse_fields(value)
            .map(|_| ())
            .map_err(|bad| {
                format!(
                    "`{bad}` is not a field; the fields are {}",
                    oscar_tui::STATUS_FIELDS.join(", ")
                )
            }),
        // `auto`: light or dark from the terminal's background.
        "theme" if value.trim().eq_ignore_ascii_case("auto") => Ok(()),
        "theme" => {
            // Skins of your own count too (registered at start).
            oscar_tui::ThemeName::parse(value)
                .map(|_| ())
                .ok_or_else(|| {
                    format!(
                        "must be auto or one of {}",
                        oscar_tui::ThemeName::ids().join(", ")
                    )
                })
        }
        // A bundle named by its full path must hold certificates (a
        // relative one is read from Oscar's home; `oscar doctor` checks it).
        "ca_bundle" => {
            let path = std::path::Path::new(value.trim());
            if path.is_absolute() {
                oscar_net::check_bundle(path).map(|_| ())
            } else {
                Ok(())
            }
        }
        "sudo_password_cache" => one_of(value, &["session", "never"]),
        "update_channel" => one_of(value, &["stable", "beta"]),
        "update_source" => one_of(value, &["manifest", "forge"]),
        "update_repo" => {
            let parts: Vec<&str> = value.trim().split('/').collect();
            let ok_part = |p: &str| {
                !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
                    && p != "."
                    && p != ".."
            };
            if parts.len() == 2 && parts.iter().all(|p| ok_part(p)) {
                Ok(())
            } else {
                Err("must be owner/repo".into())
            }
        }
        "model_vision" => one_of(value, &["auto", "yes", "no", "on", "off", "true", "false"]),
        "tts_backend" => one_of(
            value,
            &[
                "off",
                "none",
                "openai",
                "openai-compatible",
                "elevenlabs",
                "command",
                "piper",
                "espeak",
                "espeak-ng",
            ],
        ),
        "tts_format" => one_of(value, &["mp3", "opus", "wav"]),
        "stt_backend" => one_of(
            value,
            &[
                "off",
                "none",
                "openai",
                "openai-compatible",
                "groq",
                "command",
                "whisper-cpp",
                "whisper.cpp",
                "whispercpp",
            ],
        ),
        "fallback" => {
            let bad: Vec<String> = crate::failover::parse_chain(value)
                .into_iter()
                .filter_map(|(entry, parsed)| parsed.err().map(|e| format!("{entry}: {e}")))
                .collect();
            if bad.is_empty() {
                Ok(())
            } else {
                Err(bad.join("; "))
            }
        }
        _ => Ok(()),
    }
}

/// The closest known key, for "did you mean".
fn suggestion(key: &str) -> Option<&'static str> {
    fn distance(a: &str, b: &str) -> usize {
        let b: Vec<char> = b.chars().collect();
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, ca) in a.chars().enumerate() {
            let mut prev = row[0];
            row[0] = i + 1;
            for (j, cb) in b.iter().enumerate() {
                let old = row[j + 1];
                row[j + 1] = (prev + usize::from(ca != *cb))
                    .min(row[j] + 1)
                    .min(row[j + 1] + 1);
                prev = old;
            }
        }
        row[b.len()]
    }
    known_keys()
        .map(|k| (distance(key, k), k))
        .filter(|(d, k)| *d <= 2.max(k.len() / 4))
        .min()
        .map(|(_, k)| k)
}

/// The key on a `key = value` line, if the line is one.
pub(crate) fn line_key(line: &str) -> Option<&str> {
    let t = line.trim_start();
    if t.is_empty() || t.starts_with('#') || t.starts_with('[') {
        return None;
    }
    t.split_once('=').map(|(k, _)| k.trim())
}

/// One problem `check` found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    pub line: Option<usize>,
    pub message: String,
    /// A warning does not make `check` fail.
    pub warning: bool,
}

/// Every problem in a config.toml text, `${VAR}` references looked up in
/// nothing (every one is reported as unresolved).
#[cfg(test)]
pub(crate) fn check_text(text: &str) -> Vec<Problem> {
    check_text_in(text, &|_| None)
}

/// Every problem in a config.toml text; `${VAR}` references are expanded
/// through `lookup`, and those it cannot resolve are warned about.
pub(crate) fn check_text_in(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<Problem> {
    let mut problems = Vec::new();
    // Aliases and custom providers count in a fallback list.
    let parsed = crate::config::FileConfig::parse(text).ok();
    let mut seen: std::collections::BTreeMap<String, usize> = Default::default();
    // Inside a table config.toml has ([[hooks]], [[webhooks]], [skills.*],
    // [rooms.*]): its lines are checked by the parser below.
    let mut in_table = false;
    for (i, raw) in text.lines().enumerate() {
        let number = i + 1;
        let line = raw.trim();
        let mut bad = |message: String, warning: bool| {
            problems.push(Problem {
                line: Some(number),
                message,
                warning,
            })
        };
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.starts_with('[') {
            let header = line.split('#').next().unwrap_or("").trim();
            in_table = crate::config::known_table(header);
            if !in_table {
                bad(
                    "tables are not supported here; use top-level `key = \"value\"` lines (the \
                     tables are [[hooks]], [[webhooks]], [skills.<name>] and \
                     [rooms.\"<platform>:<room>\"])"
                        .into(),
                    false,
                );
            }
            continue;
        }
        if in_table {
            continue;
        }
        let Some((key, rest)) = line.split_once('=') else {
            bad(format!("expected `key = \"value\"`, got `{line}`"), false);
            continue;
        };
        let key = key.trim();
        if crate::config::LIST_KEYS.contains(&key) {
            if let Some(first) = seen.insert(key.to_string(), number) {
                bad(
                    format!("`{key}` is set again (first on line {first}); both lists apply"),
                    true,
                );
            }
            match crate::config::parse_list(rest.trim()) {
                Ok(items) => {
                    let (allow, deny) = if key == "allow" {
                        (items, Vec::new())
                    } else {
                        (Vec::new(), items)
                    };
                    for problem in oscar_approval::Rules::from_patterns(&allow, &deny).1 {
                        bad(problem, false);
                    }
                }
                Err(e) => bad(format!("{key}: {e}"), false),
            }
            continue;
        }
        let value = match parse_string(rest.trim()) {
            Ok(v) => v,
            Err(e) => {
                bad(format!("{key}: {e}"), false);
                continue;
            }
        };
        if !known_keys().any(|k| k == key) {
            let hint = if is_secret_name(key) {
                " — secrets go in credentials.env".to_string()
            } else if let Some(k) = canonical(key) {
                format!(" — did you mean `{k}`?")
            } else if let Some(k) = suggestion(key) {
                format!(" — did you mean `{k}`?")
            } else {
                String::new()
            };
            bad(format!("unknown key `{key}`{hint}"), false);
            continue;
        }
        if let Some(first) = seen.insert(key.to_string(), number) {
            bad(
                format!("`{key}` is set again (first on line {first}); the last one wins"),
                true,
            );
        }
        // `${VAR}`: the value as it will be used; an unresolved reference
        // stays as written, which is warned about and not checked further.
        let value = if value.contains("${") {
            let (expanded, missing) = crate::config::expand_vars(&value, lookup);
            if !missing.is_empty() {
                bad(
                    format!(
                        "{key}: unresolved {} (not set in the environment or credentials.env); \
                         the value stays as written",
                        missing
                            .iter()
                            .map(|m| format!("${{{m}}}"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                    true,
                );
                continue;
            }
            if let Some(kind) = oscar_core::secret::looks_like_secret(&expanded) {
                bad(
                    format!(
                        "{key}: its reference expands to something shaped like a secret ({kind})"
                    ),
                    true,
                );
                continue;
            }
            expanded
        } else {
            value
        };
        if let Err(why) = validate_in(key, &value, parsed.as_ref()) {
            bad(
                format!("{key} = {}: {why}", quote(&mask_text(&value))),
                false,
            );
        } else if key == "workspace" && !value.is_empty() && !Path::new(&value).is_dir() {
            bad(format!("workspace {value} does not exist"), true);
        }
    }
    // What is wrong inside the tables, as the parser sees it.
    if problems.iter().all(|p| p.warning)
        && let Err(e) = FileConfig::parse(text)
    {
        let line = e
            .strip_prefix("line ")
            .and_then(|rest| rest.split(':').next())
            .and_then(|n| n.parse().ok());
        problems.push(Problem {
            line,
            message: e,
            warning: false,
        });
    }
    problems
}

/// Problems in credentials.env: lines that are not `NAME=value`, and a mode
/// others can read. Never a value.
fn check_credentials(home: &Path) -> Vec<(String, Problem)> {
    let path = Credentials::path(home);
    let mut out = Vec::new();
    let Ok(text) = std::fs::read_to_string(&path) else {
        return out;
    };
    let shown = path.display().to_string();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let ok = line.split_once('=').is_some_and(|(name, _)| {
            let name = name.trim();
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        });
        if !ok {
            out.push((
                shown.clone(),
                Problem {
                    line: Some(i + 1),
                    message: "expected NAME=value (the value is not shown)".into(),
                    warning: false,
                },
            ));
        }
    }
    if let Some(mode) = Credentials::mode(home)
        && mode & 0o077 != 0
    {
        out.push((
            shown,
            Problem {
                line: None,
                message: format!("mode {mode:o}: others can read your keys; run chmod 600"),
                warning: false,
            },
        ));
    }
    out
}

fn read_config(home: &Path) -> Result<String> {
    let path = FileConfig::path(home);
    match std::fs::read_to_string(&path) {
        Ok(t) => Ok(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(anyhow!("{}: {e}", path.display())),
    }
}

/// Write config.toml (mode 0644: it holds no secrets) after checking that it
/// still parses.
fn write_config(home: &Path, text: &str) -> Result<()> {
    crate::config_edit::write_text(home, text)
        .map(|_| ())
        .map_err(|e| anyhow!(e))
}

/// A value as stored: paths made absolute and real for `workspace`.
fn normalise(key: &str, value: &str) -> Result<String> {
    let value = value.trim();
    if key == "workspace" && !value.is_empty() && !value.contains("${") {
        let real = Path::new(value)
            .canonicalize()
            .with_context(|| format!("workspace {value}"))?;
        if !real.is_dir() {
            bail!("workspace {value} is not a directory");
        }
        return Ok(real.display().to_string());
    }
    Ok(value.to_string())
}

fn refuse_secret(key: &str, home: &Path) -> Result<()> {
    bail!(
        "`{key}` is a secret: it goes in {} (mode 0600), never in config.toml. Run `oscar setup`, \
         or add `{}=...` to that file yourself.",
        Credentials::path(home).display(),
        key.to_ascii_uppercase()
    )
}

/// The value of variable `name` from the environment, if set.
fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// Whether `name` goes to credentials.env: written in UPPER_SNAKE case
/// (`OPENAI_API_KEY`) and not the variable of a config.toml setting.
pub(crate) fn credential_name(name: &str) -> bool {
    let name = name.trim();
    !name.is_empty()
        && name.len() <= 128
        && name.starts_with(|c: char| c.is_ascii_uppercase() || c == '_')
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && canonical(name).is_none()
}

/// `oscar config set NAME value` for a credentials.env name: written there
/// (mode 0600 from the first byte); an empty value removes it. The value
/// is never part of what is shown.
pub(crate) fn set_credential(home: &Path, name: &str, value: &str) -> Result<String> {
    let name = name.trim();
    if !credential_name(name) {
        bail!("`{name}` is not an UPPER_SNAKE name for credentials.env");
    }
    let value = value.trim();
    if value.contains(['\n', '\r']) {
        bail!("{name}: the value must be one line");
    }
    let mut creds = Credentials::load(home).map_err(|e| anyhow!(e))?;
    let path = Credentials::path(home);
    if value.is_empty() {
        if !creds.remove(name) {
            return Ok(format!("{name} is not set in {}", path.display()));
        }
        creds.save().map_err(|e| anyhow!(e))?;
        return Ok(format!("{name} removed from {}", path.display()));
    }
    creds.set(name, value);
    creds.save().map_err(|e| anyhow!(e))?;
    let mut out = format!(
        "{name} saved to {} (mode 600; the value is not shown)",
        path.display()
    );
    if env(name).is_some() {
        out.push_str(&format!(
            "\nnote: {name} is also set in the environment, which wins over the file"
        ));
    }
    Ok(out)
}

/// A value given as `-`: the first line of stdin, read hidden on a
/// terminal.
fn value_from_stdin(name: &str) -> Result<String> {
    use std::io::BufRead;
    if crate::setup::terminal() {
        return crate::setup::read_hidden(&format!("{name} (input hidden): "));
    }
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_string())
}

/// Check and write one setting (`oscar config set`, the dashboard); the
/// lines to show. Secrets are refused.
pub(crate) fn set_key(home: &Path, key: &str, value: &str) -> Result<String> {
    let Some(canon) = canonical(key) else {
        if is_secret_name(key) {
            refuse_secret(key, home)?;
        }
        let hint = suggestion(&key.to_ascii_lowercase())
            .map(|k| format!(" — did you mean `{k}`?"))
            .unwrap_or_default();
        bail!("unknown key `{key}`{hint} (see `oscar config show`)");
    };
    if crate::config::LIST_KEYS.contains(&canon) {
        bail!(
            "{canon} is a list of patterns: use `oscar approvals add{} \"PATTERN\"` (and `oscar \
             approvals remove`)",
            if canon == "deny" { " --deny" } else { "" }
        );
    }
    // Aliases and custom providers in config.toml count in a fallback list.
    let file = crate::config::FileConfig::load(home).ok().flatten();
    validate_in(canon, value, file.as_ref()).map_err(|why| anyhow!("{canon}: {why}"))?;
    let value = normalise(canon, value)?;
    let text = read_config(home)?;
    let updated = set_in(&text, canon, &value);
    write_config(home, &updated)?;
    let mut out = format!(
        "{canon} = {} — written to {}",
        quote(&value),
        FileConfig::path(home).display()
    );
    if let Some(var) = variable(canon)
        && env(var).is_some()
    {
        out.push_str(&format!(
            "\nnote: {var} is set in the environment and still overrides it"
        ));
    }
    // Whether the configured model takes it (as `oscar doctor` says): a
    // model with no reasoning setting ignores it, and the reply should say
    // so rather than promise a level.
    if canon == "reasoning_effort"
        && let Some(note) = reasoning_note(file.as_ref(), &value)
    {
        out.push_str(&format!("\nnote: {note}"));
    }
    Ok(out)
}

/// What `reasoning_effort = value` does for the model config.toml names:
/// ignored (no reasoning setting known), or sent as a nearer level.
fn reasoning_note(file: Option<&FileConfig>, value: &str) -> Option<String> {
    let effort = oscar_core::ReasoningEffort::parse(value)?;
    let file = file?;
    let model = file.model.as_deref()?.trim();
    let (provider, model) = match (file.provider.as_deref(), model.split_once(':')) {
        (Some(p), _) => (p.trim().to_string(), model.to_string()),
        (None, Some((p, m))) => (p.to_string(), m.to_string()),
        (None, None) => return None,
    };
    let id = oscar_providers::ProviderId::parse(&provider)?;
    let target = oscar_providers::Target::new(id, &model, file.base_url.as_deref());
    match oscar_providers::reasoning_support(&target) {
        None => Some(format!(
            "{provider}:{model} has no reasoning setting Oscar knows of, so it ignores this \
             (it applies to models that have one; `oscar doctor` shows it)"
        )),
        Some(_) => oscar_providers::effort_sent(&target, effort)
            .filter(|sent| sent != effort.as_str())
            .map(|sent| format!("{provider}:{model} has no `{effort}`; it is sent as {sent}")),
    }
}

/// Remove one setting from config.toml; the line to show.
pub(crate) fn unset_key(home: &Path, key: &str) -> Result<String> {
    let canon = canonical(key).ok_or_else(|| anyhow!("unknown key `{key}`"))?;
    let text = read_config(home)?;
    let (updated, found) = unset_in(&text, canon);
    if !found {
        return Ok(format!("{canon} is not set in config.toml"));
    }
    write_config(home, &updated)?;
    Ok(format!(
        "{canon} removed from {}",
        FileConfig::path(home).display()
    ))
}

/// The settings config.toml holds now, by key (values as written; an
/// unreadable value is left out).
pub(crate) fn current(home: &Path) -> Result<std::collections::BTreeMap<String, String>> {
    let text = read_config(home)?;
    Ok(text
        .lines()
        // Keys after the first table header belong to [[hooks]].
        .take_while(|line| !line.trim_start().starts_with('['))
        .filter_map(|line| {
            let key = line_key(line)?;
            let value = line
                .split_once('=')
                .and_then(|(_, rest)| parse_string(rest.trim()).ok())?;
            Some((key.to_string(), value))
        })
        .collect())
}

pub(crate) fn run(home: &Path, cmd: ConfigCmd) -> Result<()> {
    match cmd {
        ConfigCmd::Path => {
            println!("{}", FileConfig::path(home).display());
            Ok(())
        }
        ConfigCmd::Show => show(home),
        ConfigCmd::Get { key } => {
            let Some(canon) = canonical(&key) else {
                if is_secret_name(&key) {
                    bail!("`{key}` is a secret; its value is never shown");
                }
                bail!("unknown key `{key}` (see `oscar config show`)");
            };
            let text = read_config(home)?;
            let file = FileConfig::parse(&text)
                .map_err(|e| anyhow!("{}: {e}", FileConfig::path(home).display()))?;
            let value = match canon {
                "provider" => file.provider.clone(),
                "model" => file.model.clone(),
                "base_url" => file.base_url.clone(),
                "workspace" => file.workspace.clone(),
                "approve" => file.approve.clone(),
                "sandbox" => file.sandbox.clone(),
                "allow" => (!file.allow.is_empty()).then(|| file.allow.join("\n")),
                "deny" => (!file.deny.is_empty()).then(|| file.deny.join("\n")),
                other => file.connectors.get(other).cloned(),
            };
            if let Some(var) = variable(canon)
                && let Some(over) = env(var)
            {
                eprintln!(
                    "note: {var} is set in the environment ({}) and overrides config.toml",
                    mask_text(&over)
                );
            }
            match value {
                Some(v) => {
                    println!("{v}");
                    Ok(())
                }
                None => crate::exit(1),
            }
        }
        ConfigCmd::Set { key, value } => {
            let value = if value == "-" {
                value_from_stdin(&key)?
            } else {
                value
            };
            if credential_name(&key) {
                println!("{}", set_credential(home, &key, &value)?);
            } else {
                println!("{}", set_key(home, &key, &value)?);
            }
            Ok(())
        }
        ConfigCmd::Unset { key } => {
            if credential_name(&key) {
                println!("{}", set_credential(home, &key, "")?);
            } else {
                println!("{}", unset_key(home, &key)?);
            }
            Ok(())
        }
        ConfigCmd::Check => {
            let report = check(home)?;
            if report.0 == 0 {
                println!(
                    "{}: ok{}",
                    FileConfig::path(home).display(),
                    if report.1 > 0 {
                        format!(" ({} warning(s))", report.1)
                    } else {
                        String::new()
                    }
                );
                Ok(())
            } else {
                bail!("{} problem(s) found", report.0)
            }
        }
        ConfigCmd::Edit => edit(home),
    }
}

/// Print every problem; (errors, warnings).
fn check(home: &Path) -> Result<(usize, usize)> {
    let path = FileConfig::path(home);
    let text = read_config(home)?;
    let lookup = crate::config::config_var_lookup(home);
    let mut problems: Vec<(String, Problem)> = check_text_in(&text, &lookup)
        .into_iter()
        .map(|p| (path.display().to_string(), p))
        .collect();
    problems.extend(check_credentials(home));
    let (mut errors, mut warnings) = (0, 0);
    for (file, p) in &problems {
        let at = match p.line {
            Some(n) => format!("{file}:{n}"),
            None => file.clone(),
        };
        if p.warning {
            warnings += 1;
            println!("{at}: warning: {}", p.message);
        } else {
            errors += 1;
            println!("{at}: {}", p.message);
        }
    }
    Ok((errors, warnings))
}

fn edit(home: &Path) -> Result<()> {
    if !crate::setup::terminal() {
        bail!("`oscar config edit` needs a terminal; use `oscar config set KEY VALUE` instead");
    }
    let path = FileConfig::path(home);
    if !path.exists() {
        write_config(home, "")?;
    }
    let editor = env("VISUAL")
        .or_else(|| env("EDITOR"))
        .unwrap_or_else(|| "vi".to_string());
    loop {
        // Through the shell, so an editor with arguments ("code -w") works.
        let status = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{editor} \"$1\""))
            .arg("sh")
            .arg(&path)
            .status()
            .with_context(|| format!("could not run {editor}"))?;
        if !status.success() {
            bail!("{editor} exited with {status}");
        }
        let (errors, _) = check(home)?;
        if errors == 0 {
            println!("{}: ok", path.display());
            return Ok(());
        }
        if !crate::setup::confirm("Edit again to fix it?", true)? {
            bail!("{errors} problem(s) left in {}", path.display());
        }
    }
}

fn show(home: &Path) -> Result<()> {
    print!("{}", show_text(home)?);
    Ok(())
}

/// What `oscar config show` (and `/config` in the chats) shows: secrets
/// masked, credentials.env by name only.
pub(crate) fn show_text(home: &Path) -> Result<String> {
    use std::fmt::Write;
    let mut out = String::new();
    macro_rules! say {
        ($($t:tt)*) => {{
            let _ = writeln!(out, $($t)*);
        }};
    }
    let path = FileConfig::path(home);
    let text = read_config(home)?;
    say!("# {}", path.display());
    let mut any = false;
    let width = text
        .lines()
        .filter_map(line_key)
        .map(str::len)
        .max()
        .unwrap_or(10);
    for line in text.lines() {
        let Some(key) = line_key(line) else { continue };
        if crate::config::LIST_KEYS.contains(&key) {
            let shown = line
                .split_once('=')
                .and_then(|(_, rest)| crate::config::parse_list(rest.trim()).ok())
                .map(|items| crate::config::render_list(&items))
                .unwrap_or_else(|| "(unreadable; see `oscar config check`)".into());
            say!("{key:<width$} = {shown}");
            any = true;
            continue;
        }
        let value = line
            .split_once('=')
            .and_then(|(_, rest)| parse_string(rest.trim()).ok())
            .unwrap_or_else(|| "(unreadable; see `oscar config check`)".into());
        let shown = if is_secret_name(key) {
            "********".to_string()
        } else {
            quote(&mask_text(&value))
        };
        say!("{key:<width$} = {shown}");
        any = true;
    }
    if !any {
        say!("(nothing set)");
    }
    let overrides: Vec<(String, &str)> = CORE_VARS
        .iter()
        .chain(CONNECTOR_KEYS.iter())
        .filter_map(|(key, var)| env(var).map(|v| (format!("{var}={}", mask_text(&v)), *key)))
        .collect();
    if !overrides.is_empty() {
        say!("\n# set in the environment (these win over config.toml)");
        for (shown, key) in overrides {
            say!("{shown}    ({key})");
        }
    }
    let creds = Credentials::path(home);
    if let Ok(text) = std::fs::read_to_string(&creds) {
        let mode = Credentials::mode(home)
            .map(|m| format!(", mode {m:o}"))
            .unwrap_or_default();
        say!("\n# {}{mode} — values not shown", creds.display());
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let line = line.strip_prefix("export ").unwrap_or(line);
            if let Some((name, value)) = line.split_once('=') {
                let state = if value.trim().is_empty() {
                    "(empty)"
                } else {
                    "********"
                };
                say!("{} = {state}", name.trim());
            }
        }
    }
    // Other secret files in the home: names only.
    let mut others: Vec<String> = std::fs::read_dir(home)
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .filter(|n| n.ends_with(".env") && n != crate::config::CREDENTIALS_FILE)
                .collect()
        })
        .unwrap_or_default();
    others.sort();
    if !others.is_empty() {
        say!(
            "\n# other environment files (read by the gateway service): {}",
            others.join(", ")
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upper_snake_names_that_are_no_setting_go_to_credentials() {
        assert!(credential_name("OPENAI_API_KEY"));
        assert!(credential_name("MATRIX_HOMESERVER"));
        assert!(!credential_name("OSCAR_THEME"), "a setting's variable");
        assert!(!credential_name("theme"));
        assert!(!credential_name("Mixed_Case"));
        assert!(!credential_name("API KEY"));
        assert!(!credential_name("1ABC"));
    }

    #[test]
    fn check_expands_references_and_warns_about_unresolved_ones() {
        let lookup = |name: &str| (name == "URL").then(|| "https://x.example".to_string());
        let text = "base_url = \"${URL}\"\nupdate_repo = \"${NOT_SET}\"\n";
        let problems = check_text_in(text, &lookup);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].warning);
        assert_eq!(problems[0].line, Some(2));
        assert!(problems[0].message.contains("${NOT_SET}"), "{problems:?}");
        // An expanded value is checked like a written one.
        let bad = |name: &str| (name == "URL").then(|| "ftp://x".to_string());
        let problems = check_text_in("base_url = \"${URL}\"\n", &bad);
        assert!(problems.iter().any(|p| !p.warning), "{problems:?}");
        // A reference is accepted by `set` (checked once expanded).
        assert!(validate("base_url", "${URL}").is_ok());
    }

    #[test]
    fn keys_are_found_by_name_or_variable() {
        assert_eq!(canonical("theme"), Some("theme"));
        assert_eq!(canonical("THEME"), Some("theme"));
        assert_eq!(canonical("OSCAR_THEME"), Some("theme"));
        assert_eq!(canonical("OSCAR_MODEL"), Some("model"));
        assert_eq!(canonical("update_channel"), Some("update_channel"));
        assert_eq!(canonical("modle"), None);
        assert_eq!(suggestion("modle"), Some("model"));
        assert_eq!(suggestion("thme"), Some("theme"));
        assert_eq!(variable("theme"), Some("OSCAR_THEME"));
    }

    #[test]
    fn values_are_checked() {
        assert!(validate("approve", "auto").is_ok());
        assert!(validate("approve", "always").is_err());
        assert!(validate("approve", "off").is_ok() && validate("approve", "manual").is_ok());
        assert!(validate("sandbox", "workspace").is_ok());
        assert!(validate("sandbox", "docker").is_ok());
        assert!(validate("sandbox", "ssh").is_ok());
        assert!(validate("sandbox", "moon").is_err());
        assert!(validate("provider", "openrouter").is_ok());
        assert!(validate("provider", "nope").is_err());
        assert!(validate("theme", "gruvbox").is_ok());
        assert!(validate("theme", "neon").is_err());
        assert!(validate("browser", "cdp").is_ok());
        assert!(validate("browser", "firefox").is_err());
        assert!(validate("max_spawn_depth", "3").is_ok());
        assert!(validate("max_spawn_depth", "4").is_err());
        assert!(validate("update_channel", "beta").is_ok());
        assert!(validate("update_channel", "nightly").is_err());
        assert!(validate("update_repo", "ArkHost/OscarAgent").is_ok());
        assert!(validate("update_repo", "../x").is_err());
        assert!(validate("base_url", "ftp://x").is_err());
        assert!(validate("memory_provider", "honcho").is_ok());
        assert!(validate("memory_provider", "zep").is_err());
        assert!(validate("telegram_require_mention", "yes").is_ok());
        assert!(validate("telegram_require_mention", "maybe").is_err());
        assert!(validate("fallback", "openrouter:x, nope:y").is_err());
        // Anything shaped like a key is refused, whatever the key.
        assert!(validate("model", "sk-abcdefghijklmnopqrstuvwxyz").is_err());
        // Empty means unset.
        assert!(validate("approve", "").is_ok());
    }

    #[test]
    fn set_and_unset_leave_the_tables_alone() {
        let text = "model = \"a\"\n\n[rooms.\"telegram:-1\"]\nmodel = \"room\"\n\n[[webhooks]]\nname = \"gh\"\nsignature = \"github\"\nsecret_env = \"S\"\nprompt = \"p\"\n";
        let out = set_in(text, "model", "b");
        assert!(out.starts_with("model = \"b\"\n"), "{out}");
        assert!(
            out.contains("[rooms.\"telegram:-1\"]\nmodel = \"room\""),
            "{out}"
        );
        // A new key goes before the first table.
        let out = set_in(&out, "theme", "gruvbox");
        let theme = out.find("theme = \"gruvbox\"").unwrap();
        assert!(theme < out.find("[rooms").unwrap(), "{out}");
        let parsed = FileConfig::parse(&out).unwrap();
        assert_eq!(parsed.model.as_deref(), Some("b"));
        assert_eq!(parsed.webhooks.len(), 1);
        let (out, found) = unset_in(&out, "model");
        assert!(found);
        assert!(
            out.contains("model = \"room\""),
            "the room's model stays: {out}"
        );
        // `check` reads the tables through the parser.
        assert!(check_text(&out).is_empty(), "{:?}", check_text(&out));
        let broken = "[rooms.\"telegram:-1\"]\ncolour = \"red\"\n";
        let problems = check_text(broken);
        assert!(
            problems
                .iter()
                .any(|p| p.message.contains("unknown key `colour`")),
            "{problems:?}"
        );
    }

    #[test]
    fn set_keeps_comments_spacing_and_other_lines() {
        let text = "# My settings\nprovider  = \"openrouter\"   # the main one\n\n# theme below\ntheme = 'oscar'\n";
        let out = set_in(text, "provider", "anthropic");
        assert_eq!(
            out,
            "# My settings\nprovider  = \"anthropic\"   # the main one\n\n# theme below\ntheme = 'oscar'\n"
        );
        let out = set_in(&out, "theme", "gruvbox");
        assert!(out.contains("theme = \"gruvbox\"\n"), "{out}");
        let out = set_in(&out, "model", "x/y");
        assert!(out.ends_with("model = \"x/y\"\n"), "{out}");
        assert!(FileConfig::parse(&out).is_ok());
        // Duplicates collapse into the first.
        let out = set_in("model = \"a\"\nmodel = \"b\"\n", "model", "c");
        assert_eq!(out, "model = \"c\"\n");
        let (out, found) = unset_in("# c\nmodel = \"a\" # x\ntheme = \"oscar\"\n", "model");
        assert!(found);
        assert_eq!(out, "# c\ntheme = \"oscar\"\n");
        let (_, found) = unset_in("theme = \"oscar\"\n", "model");
        assert!(!found);
    }

    #[test]
    fn check_reports_lines() {
        let text = "provider = \"openrouter\"\nmodle = \"x\"\napprove = \"always\"\n[table]\ntheme = oscar\nprovider = \"anthropic\"\nOPENAI_API_KEY = \"x\"\n";
        let problems = check_text(text);
        let at = |n: usize| {
            problems
                .iter()
                .find(|p| p.line == Some(n))
                .map(|p| p.message.clone())
                .unwrap_or_default()
        };
        assert!(at(2).contains("unknown key `modle`") && at(2).contains("model"));
        assert!(at(3).contains("approve") && at(3).contains("ask, auto, never"));
        assert!(at(4).contains("tables"));
        assert!(at(5).contains("quoted"));
        assert!(at(6).contains("set again"));
        assert!(at(7).contains("credentials.env"));
        assert!(check_text("# nothing\n\nmodel = \"m\"\n").is_empty());
    }
}

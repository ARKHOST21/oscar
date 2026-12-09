//! The model tables of config.toml, and how a model choice is read.
//!
//! - `[model_aliases]`: short names for `provider:model` choices
//!   (`fav = "openrouter:anthropic/claude-sonnet-5"`), usable wherever a
//!   model is named: `-m`, `/model`, `oscar model set`, the fallback list,
//!   helper routing and the side-task models.
//! - `[providers.<name>]`: a named custom provider (an endpoint you run or
//!   rent), usable as `<name>:<model>` everywhere a provider id is. Its key
//!   comes from a variable (`key_env`, in the environment or credentials.env)
//!   or a command run without a shell (`key_cmd`); the value stays in memory.
//! - `[models."<provider>:<model>"]`: per-model overrides (window, output
//!   cap, compression threshold, reasoning effort, vision, cache lifetime),
//!   read by `tuning` before any catalogue.
//! - `[provider_settings.<id>]`: how a built-in provider is reached (its
//!   read and connect timeouts, whole replies instead of a stream where the
//!   API allows, retries), over the settings for every provider. A custom
//!   provider keeps these in its own `[providers.<name>]` table.

use crate::config::{FileConfig, SettingValue, parse_string, quote};
use oscar_providers::{ApiMode, CustomWire, ProviderId};
use std::collections::BTreeMap;

/// Keys a `[providers.<name>]` table may hold.
pub const PROVIDER_KEYS: [&str; 12] = [
    "api",
    "base_url",
    "key_env",
    "key_cmd",
    "extra_headers",
    "extra_body",
    "context_length",
    "max_output_tokens",
    "models",
    "streaming",
    "request_timeout",
    "ca_bundle",
];

/// Keys a `[provider_settings.<id>]` table may hold.
pub const PROVIDER_SETTINGS_KEYS: [&str; 4] = [
    "request_timeout",
    "connect_timeout",
    "streaming",
    "max_retries",
];

/// One `[provider_settings.<id>]` table: a built-in provider's own request
/// settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderSettings {
    /// The provider's id (as the table names it, normalised).
    pub id: String,
    /// Seconds a reply may take to start, and a stream to send something
    /// (over `request_timeout`).
    pub request_timeout: Option<u64>,
    /// Seconds connecting may take (default 30).
    pub connect_timeout: Option<u64>,
    /// `false`: ask for whole replies (chat-completions APIs only; the
    /// others always stream).
    pub streaming: Option<bool>,
    /// Retries after a rate limit or server error (over
    /// `provider_retries`), 0 to 5.
    pub max_retries: Option<u32>,
}

impl ProviderSettings {
    fn set(&mut self, key: &str, rest: &str) -> Result<(), String> {
        let id = self.id.clone();
        let word = rest.split('#').next().unwrap_or("").trim();
        let number = |what: &str, min: u64, max: u64| -> Result<u64, String> {
            match word.replace('_', "").parse::<u64>() {
                Ok(n) if (min..=max).contains(&n) => Ok(n),
                _ => Err(format!(
                    "[provider_settings.{id}] {what} must be a number from {min} to {max} (got \
                     `{word}`)"
                )),
            }
        };
        match key {
            "request_timeout" => self.request_timeout = Some(number(key, 5, 86_400)?),
            "connect_timeout" => self.connect_timeout = Some(number(key, 1, 600)?),
            "max_retries" => self.max_retries = Some(number(key, 0, 5)? as u32),
            "streaming" => {
                self.streaming = Some(match word {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!(
                            "[provider_settings.{id}] streaming must be true or false"
                        ));
                    }
                })
            }
            other => {
                return Err(format!(
                    "unknown key `{other}` in [provider_settings.{id}] (known: {})",
                    PROVIDER_SETTINGS_KEYS.join(", ")
                ));
            }
        }
        Ok(())
    }

    fn render(&self) -> String {
        let mut out = format!("\n[provider_settings.{}]\n", self.id);
        for (key, value) in [
            ("request_timeout", self.request_timeout),
            ("connect_timeout", self.connect_timeout),
            ("max_retries", self.max_retries.map(u64::from)),
        ] {
            if let Some(n) = value {
                out.push_str(&format!("{key} = {n}\n"));
            }
        }
        if let Some(streaming) = self.streaming {
            out.push_str(&format!("streaming = {streaming}\n"));
        }
        out
    }

    /// Use these settings for requests to `target` from now on: its read
    /// and connect limits (for adapters built after this call).
    pub fn apply_to(&self, target: &oscar_providers::Target) {
        let bases = [target.base.clone(), target.effective_base()];
        if let Some(secs) = self.request_timeout {
            let limit = std::time::Duration::from_secs(secs.clamp(5, 86_400));
            for base in &bases {
                oscar_providers::http::set_base_timeout(base, limit);
            }
        }
        if let Some(secs) = self.connect_timeout {
            let limit = std::time::Duration::from_secs(secs.clamp(1, 600));
            for base in &bases {
                oscar_providers::http::set_base_connect_timeout(base, limit);
            }
        }
    }

    /// What is set, in words (for `oscar doctor`).
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(t) = self.request_timeout {
            parts.push(format!("{t}s request timeout"));
        }
        if let Some(t) = self.connect_timeout {
            parts.push(format!("{t}s connect timeout"));
        }
        if self.streaming == Some(false) {
            parts.push("whole replies (chat completions)".into());
        }
        if let Some(n) = self.max_retries {
            parts.push(format!("{n} retries"));
        }
        if parts.is_empty() {
            "nothing set".into()
        } else {
            parts.join(", ")
        }
    }
}

/// `[provider_settings.<id>]`: the id as written.
pub fn provider_settings_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.starts_with('[') {
        return None;
    }
    let name = inner.strip_prefix("provider_settings.")?.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(name);
    (!name.is_empty() && name.len() <= 64).then(|| name.to_string())
}

/// Keys a `[models."<provider>:<model>"]` table may hold.
pub const MODEL_KEYS: [&str; 7] = [
    "context_window",
    "codex_context",
    "max_output_tokens",
    "compression_threshold",
    "reasoning_effort",
    "supports_vision",
    "prompt_cache_ttl",
];

/// One `[providers.<name>]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CustomProvider {
    pub name: String,
    /// `openai` (chat completions, the default), `anthropic` (messages) or
    /// `responses` (OpenAI Responses).
    pub api: Option<String>,
    pub base_url: Option<String>,
    /// The variable (environment or credentials.env) holding the key.
    pub key_env: Option<String>,
    /// A command that prints the key, run without a shell (program and
    /// arguments). Run once per process; the value is kept in memory only.
    pub key_cmd: Vec<String>,
    pub extra_headers: Vec<(String, String)>,
    pub extra_body: Vec<(String, serde_json::Value)>,
    pub context_length: Option<u64>,
    pub max_output_tokens: Option<u64>,
    /// Models offered in the pickers.
    pub models: Vec<String>,
    /// `false`: ask for whole replies (chat completions only).
    pub streaming: Option<bool>,
    /// Seconds a reply may take to start (overrides `request_timeout`).
    pub request_timeout: Option<u64>,
    /// A PEM file of extra certificates to trust for this endpoint (its own
    /// CA), besides the usual roots and the global `ca_bundle`.
    pub ca_bundle: Option<String>,
}

impl CustomProvider {
    pub fn mode(&self) -> Option<ApiMode> {
        match self.api.as_deref().map(str::trim) {
            None | Some("") | Some("openai") | Some("chat") | Some("chat-completions") => {
                Some(ApiMode::ChatCompletions)
            }
            Some("anthropic") | Some("anthropic-messages") => Some(ApiMode::AnthropicMessages),
            Some("responses") | Some("openai-responses") => Some(ApiMode::Responses),
            Some(_) => None,
        }
    }

    /// The request details a target for this provider carries.
    pub fn wire(&self) -> CustomWire {
        CustomWire {
            name: self.name.clone(),
            mode: self.mode(),
            headers: self.extra_headers.clone(),
            body: self.extra_body.clone(),
            streaming: self.streaming.unwrap_or(true),
        }
    }

    fn check(&self) -> Result<(), String> {
        let name = &self.name;
        if self.mode().is_none() {
            return Err(format!(
                "[providers.{name}] api must be \"openai\", \"anthropic\" or \"responses\" (got `{}`)",
                self.api.as_deref().unwrap_or_default()
            ));
        }
        match self.base_url.as_deref().map(str::trim) {
            None | Some("") => {
                return Err(format!(
                    "[providers.{name}] needs base_url (e.g. \"http://127.0.0.1:8000/v1\")"
                ));
            }
            Some(url) if reqwest::Url::parse(url).is_err() => {
                return Err(format!("[providers.{name}] base_url `{url}` is not a URL"));
            }
            _ => {}
        }
        if self.key_env.is_some() && !self.key_cmd.is_empty() {
            return Err(format!(
                "[providers.{name}] has both key_env and key_cmd; keep one"
            ));
        }
        if let Some(var) = &self.key_env
            && (var.is_empty() || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
        {
            return Err(format!(
                "[providers.{name}] key_env must name a variable (letters, digits, _), not hold \
                 a key; keys never go in config.toml"
            ));
        }
        if self.streaming == Some(false) && self.mode() != Some(ApiMode::ChatCompletions) {
            return Err(format!(
                "[providers.{name}] streaming = false works with api = \"openai\" only"
            ));
        }
        for (header, _) in &self.extra_headers {
            let lower = header.to_ascii_lowercase();
            if matches!(lower.as_str(), "authorization" | "x-api-key" | "api-key") {
                return Err(format!(
                    "[providers.{name}] extra_headers must not carry the key ({header}); use \
                     key_env or key_cmd"
                ));
            }
        }
        Ok(())
    }

    fn set(&mut self, key: &str, rest: &str) -> Result<(), String> {
        let name = self.name.clone();
        let rest = rest.trim();
        let number = |what: &str| -> Result<u64, String> {
            let word = rest.split('#').next().unwrap_or("").trim().replace('_', "");
            word.parse::<u64>()
                .map_err(|_| format!("[providers.{name}] {what} must be a number (got `{rest}`)"))
        };
        match key {
            "api" => self.api = Some(parse_string(rest)?),
            "base_url" => self.base_url = Some(parse_string(rest)?),
            "key_env" => self.key_env = Some(parse_string(rest)?.trim().to_string()),
            "key_cmd" => {
                self.key_cmd = if rest.starts_with('[') {
                    crate::config::parse_list(rest)?
                } else {
                    parse_string(rest)?
                        .split_whitespace()
                        .map(str::to_string)
                        .collect()
                };
                if self.key_cmd.is_empty() {
                    return Err(format!("[providers.{name}] key_cmd is empty"));
                }
            }
            "extra_headers" => {
                self.extra_headers = parse_inline_table(rest)?
                    .into_iter()
                    .map(|(k, v)| (k, v.to_string()))
                    .collect();
            }
            "extra_body" => {
                self.extra_body = if rest.starts_with('{') {
                    parse_inline_table(rest)?
                        .into_iter()
                        .map(|(k, v)| {
                            let value = match v {
                                SettingValue::Text(t) => serde_json::Value::String(t),
                                SettingValue::Number(n) => serde_json::json!(n),
                                SettingValue::Flag(b) => serde_json::Value::Bool(b),
                                SettingValue::List(items) => serde_json::json!(items),
                            };
                            (k, value)
                        })
                        .collect()
                } else {
                    // A JSON object in a string, for nested values.
                    let text = parse_string(rest)?;
                    match serde_json::from_str::<serde_json::Value>(&text) {
                        Ok(serde_json::Value::Object(map)) => map.into_iter().collect(),
                        _ => {
                            return Err(format!(
                                "[providers.{name}] extra_body must be an inline table \
                                 ({{ top_k = 20 }}) or a JSON object in a string"
                            ));
                        }
                    }
                };
            }
            "context_length" => self.context_length = Some(number("context_length")?),
            "max_output_tokens" => self.max_output_tokens = Some(number("max_output_tokens")?),
            "request_timeout" => self.request_timeout = Some(number("request_timeout")?),
            "ca_bundle" => self.ca_bundle = Some(parse_string(rest)?.trim().to_string()),
            "models" => self.models = crate::config::parse_list(rest)?,
            "streaming" => {
                self.streaming = Some(match rest.split('#').next().unwrap_or("").trim() {
                    "true" => true,
                    "false" => false,
                    _ => {
                        return Err(format!(
                            "[providers.{name}] streaming must be true or false"
                        ));
                    }
                })
            }
            other => {
                return Err(format!(
                    "unknown key `{other}` in [providers.{name}] (known: {})",
                    PROVIDER_KEYS.join(", ")
                ));
            }
        }
        Ok(())
    }

    fn render(&self) -> String {
        let mut out = format!("\n[providers.{}]\n", self.name);
        for (key, value) in [
            ("api", &self.api),
            ("base_url", &self.base_url),
            ("key_env", &self.key_env),
            ("ca_bundle", &self.ca_bundle),
        ] {
            if let Some(value) = value {
                out.push_str(&format!("{key} = {}\n", quote(value)));
            }
        }
        if !self.key_cmd.is_empty() {
            out.push_str(&format!(
                "key_cmd = {}\n",
                crate::config::render_list(&self.key_cmd)
            ));
        }
        if !self.extra_headers.is_empty() {
            let parts: Vec<String> = self
                .extra_headers
                .iter()
                .map(|(k, v)| format!("{} = {}", quote(k), quote(v)))
                .collect();
            out.push_str(&format!("extra_headers = {{ {} }}\n", parts.join(", ")));
        }
        if !self.extra_body.is_empty() {
            // Plain values as an inline table (their order kept); anything
            // nested as a JSON object in a string.
            let scalar = |v: &serde_json::Value| match v {
                serde_json::Value::String(s) => Some(quote(s)),
                serde_json::Value::Bool(b) => Some(b.to_string()),
                serde_json::Value::Number(n) => n.as_i64().map(|n| n.to_string()),
                _ => None,
            };
            let parts: Option<Vec<String>> = self
                .extra_body
                .iter()
                .map(|(k, v)| scalar(v).map(|v| format!("{} = {v}", quote(k))))
                .collect();
            match parts {
                Some(parts) => out.push_str(&format!("extra_body = {{ {} }}\n", parts.join(", "))),
                None => {
                    let map: serde_json::Map<String, serde_json::Value> =
                        self.extra_body.iter().cloned().collect();
                    out.push_str(&format!(
                        "extra_body = {}\n",
                        quote(&serde_json::Value::Object(map).to_string())
                    ));
                }
            }
        }
        for (key, value) in [
            ("context_length", self.context_length),
            ("max_output_tokens", self.max_output_tokens),
            ("request_timeout", self.request_timeout),
        ] {
            if let Some(n) = value {
                out.push_str(&format!("{key} = {n}\n"));
            }
        }
        if !self.models.is_empty() {
            out.push_str(&format!(
                "models = {}\n",
                crate::config::render_list(&self.models)
            ));
        }
        if let Some(streaming) = self.streaming {
            out.push_str(&format!("streaming = {streaming}\n"));
        }
        out
    }
}

/// A one-line inline table: `{ "X-Title" = "Oscar", top_k = 20 }`.
pub fn parse_inline_table(input: &str) -> Result<Vec<(String, SettingValue)>, String> {
    let mut rest = input
        .trim()
        .strip_prefix('{')
        .ok_or_else(|| {
            format!("expected an inline table like {{ key = \"value\" }}, got `{input}`")
        })?
        .trim_start();
    let mut out = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix('}') {
            let after = after.trim();
            if !after.is_empty() && !after.starts_with('#') {
                return Err(format!("unexpected text after the table: `{after}`"));
            }
            return Ok(out);
        }
        // The key: bare or quoted.
        let (key, after) = if rest.starts_with('"') || rest.starts_with('\'') {
            let quote_char = rest.chars().next().unwrap_or('"');
            let end = rest[1..]
                .find(quote_char)
                .ok_or("unterminated key in the inline table")?;
            (rest[1..=end].to_string(), &rest[end + 2..])
        } else {
            let end = rest
                .find(|c: char| c == '=' || c.is_whitespace())
                .ok_or("expected `key = value` in the inline table")?;
            (rest[..end].to_string(), &rest[end..])
        };
        if key.is_empty() {
            return Err("an inline table key is empty".into());
        }
        let after = after
            .trim_start()
            .strip_prefix('=')
            .ok_or_else(|| format!("expected `=` after `{key}` in the inline table"))?
            .trim_start();
        // The value runs to the next top-level `,` or `}`.
        let mut end = None;
        let mut in_str: Option<char> = None;
        let mut escaped = false;
        let mut depth = 0usize;
        for (i, c) in after.char_indices() {
            if let Some(q) = in_str {
                if q == '"' && escaped {
                    escaped = false;
                } else if q == '"' && c == '\\' {
                    escaped = true;
                } else if c == q {
                    in_str = None;
                }
                continue;
            }
            match c {
                '"' | '\'' => in_str = Some(c),
                '[' => depth += 1,
                ']' => depth = depth.saturating_sub(1),
                ',' | '}' if depth == 0 => {
                    end = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let end = end.ok_or("unterminated inline table (tables must be on one line)")?;
        let value = SettingValue::parse_value(after[..end].trim())?;
        out.push((key, value));
        rest = after[end..].trim_start();
        if let Some(after) = rest.strip_prefix(',') {
            rest = after.trim_start();
        }
    }
}

/// `[providers.<name>]`: the provider's name.
pub fn provider_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.starts_with('[') {
        return None;
    }
    let name = inner.strip_prefix("providers.")?.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(name);
    valid_name(name).then(|| name.to_string())
}

/// `[models."<provider>:<model>"]`: the table's name.
pub fn model_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.starts_with('[') {
        return None;
    }
    let name = inner.strip_prefix("models.")?.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(name);
    let ok = name.len() <= 300
        && !name.chars().any(|c| c.is_control() || c == '"')
        && name
            .split_once(':')
            .is_some_and(|(p, m)| !p.trim().is_empty() && !m.trim().is_empty());
    ok.then(|| name.to_string())
}

/// A custom provider or alias name: lowercase letters, digits, `-`, `_`.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
}

/// Parse state for the model tables, driven by `FileConfig::parse`.
#[derive(Debug, Default)]
pub enum Table {
    #[default]
    None,
    Aliases,
    Provider(String),
    Model(String),
    /// `[provider_settings.<id>]`, by the provider's id.
    ProviderSettings(String),
    /// `[moa.<preset>]`, by the preset's name.
    Moa(String),
}

impl Table {
    /// The table `header` starts, if it is one of these.
    pub fn start(header: &str, out: &mut FileConfig) -> Result<Option<Self>, String> {
        if header == "[model_aliases]" {
            return Ok(Some(Self::Aliases));
        }
        if let Some(name) = provider_table(header) {
            if ProviderId::parse(&name).is_some() || name == "auto" {
                return Err(format!(
                    "[providers.{name}]: `{name}` is a built-in provider; name yours differently \
                     (its own settings go in the top-level keys)"
                ));
            }
            out.providers
                .entry(name.clone())
                .or_insert_with(|| CustomProvider {
                    name: name.clone(),
                    ..Default::default()
                });
            return Ok(Some(Self::Provider(name)));
        }
        if let Some(name) = model_table(header) {
            out.models.entry(name.clone()).or_default();
            return Ok(Some(Self::Model(name)));
        }
        if let Some(name) = provider_settings_table(header) {
            let Some(provider) = ProviderId::parse(&name) else {
                return Err(if out.providers.contains_key(&name) {
                    format!(
                        "[provider_settings.{name}]: `{name}` is a custom provider; its \
                         request_timeout and streaming go in [providers.{name}]"
                    )
                } else {
                    format!(
                        "[provider_settings.{name}]: `{name}` is not a built-in provider (known: \
                         {})",
                        ProviderId::ids()
                    )
                });
            };
            let id = provider.id().to_string();
            out.provider_settings
                .entry(id.clone())
                .or_insert_with(|| ProviderSettings {
                    id: id.clone(),
                    ..Default::default()
                });
            return Ok(Some(Self::ProviderSettings(id)));
        }
        if let Some(name) = crate::moa::moa_table(header) {
            out.moa
                .entry(name.clone())
                .or_insert_with(|| crate::moa::Preset {
                    name: name.clone(),
                    ..Default::default()
                });
            return Ok(Some(Self::Moa(name)));
        }
        Ok(None)
    }

    /// Whether `header` is one of these tables (for `known_table`).
    pub fn known(header: &str) -> bool {
        header == "[model_aliases]"
            || provider_table(header).is_some()
            || model_table(header).is_some()
            || provider_settings_table(header).is_some()
            || crate::moa::moa_table(header).is_some()
    }

    /// A `key = value` line inside the table; `false` when not in one.
    pub fn set(&self, out: &mut FileConfig, key: &str, rest: &str) -> Result<bool, String> {
        let key = key.trim().trim_matches('"');
        match self {
            Self::None => Ok(false),
            Self::Aliases => {
                if !valid_name(key) {
                    return Err(format!(
                        "alias `{key}` must be lowercase letters, digits, - and _"
                    ));
                }
                if ProviderId::parse(key).is_some() || out.providers.contains_key(key) {
                    return Err(format!("alias `{key}` is a provider's name; pick another"));
                }
                let value = parse_string(rest)?;
                if value.trim().is_empty() {
                    return Err(format!("alias `{key}` is empty"));
                }
                out.model_aliases
                    .insert(key.to_string(), value.trim().to_string());
                Ok(true)
            }
            Self::Provider(name) => {
                let entry = out.providers.get_mut(name).ok_or("lost table")?;
                entry.set(key, rest)?;
                Ok(true)
            }
            Self::ProviderSettings(id) => {
                let entry = out.provider_settings.get_mut(id).ok_or("lost table")?;
                entry.set(key, rest)?;
                Ok(true)
            }
            Self::Moa(name) => {
                let entry = out.moa.get_mut(name).ok_or("lost table")?;
                entry.set(key, rest)?;
                Ok(true)
            }
            Self::Model(name) => {
                if !MODEL_KEYS.contains(&key) {
                    return Err(format!(
                        "unknown key `{key}` in [models.\"{name}\"] (known: {})",
                        MODEL_KEYS.join(", ")
                    ));
                }
                let value = SettingValue::parse_value(rest)?;
                let ok = match key {
                    "context_window" | "max_output_tokens" => {
                        matches!(value, SettingValue::Number(n) if n > 0)
                    }
                    "supports_vision" => matches!(value, SettingValue::Flag(_)),
                    "compression_threshold" => match &value {
                        SettingValue::Text(t) => crate::tuning::parse_share(t).is_some(),
                        SettingValue::Number(n) => {
                            crate::tuning::parse_share(&n.to_string()).is_some()
                        }
                        _ => false,
                    },
                    "reasoning_effort" => matches!(&value, SettingValue::Text(t)
                        if oscar_core::ReasoningEffort::parse(t).is_some()),
                    "prompt_cache_ttl" => matches!(&value, SettingValue::Text(t)
                        if oscar_core::CacheTtl::parse(t).is_some()),
                    "codex_context" => matches!(&value, SettingValue::Text(t)
                        if crate::tuning::parse_codex_context(t).is_some()),
                    _ => true,
                };
                if !ok {
                    return Err(format!(
                        "[models.\"{name}\"] {key}: {}",
                        match key {
                            "context_window" | "max_output_tokens" => "a positive number",
                            "supports_vision" => "true or false",
                            "compression_threshold" => "a share of the window, \"60%\" or \"0.6\"",
                            "reasoning_effort" => oscar_core::ReasoningEffort::NAMES,
                            "codex_context" => "\"standard\" or \"extended\"",
                            _ => "\"5m\" or \"1h\"",
                        }
                    ));
                }
                out.models
                    .entry(name.clone())
                    .or_default()
                    .insert(key.to_string(), value);
                Ok(true)
            }
        }
    }

    /// The table being left: checked.
    pub fn finish(&self, out: &FileConfig) -> Result<(), String> {
        if let Self::Provider(name) = self
            && let Some(provider) = out.providers.get(name)
        {
            provider.check()?;
        }
        if let Self::Moa(name) = self
            && let Some(preset) = out.moa.get(name)
        {
            preset.check()?;
        }
        Ok(())
    }
}

/// The model tables as config.toml writes them.
pub fn render(out: &mut String, file: &FileConfig) {
    if !file.model_aliases.is_empty() {
        out.push_str("\n[model_aliases]\n");
        for (name, value) in &file.model_aliases {
            out.push_str(&format!("{name} = {}\n", quote(value)));
        }
    }
    for provider in file.providers.values() {
        out.push_str(&provider.render());
    }
    for (name, settings) in &file.models {
        out.push_str(&format!("\n[models.{}]\n", quote(name)));
        for (key, value) in settings {
            out.push_str(&format!("{key} = {}\n", value.render()));
        }
    }
    for settings in file.provider_settings.values() {
        out.push_str(&settings.render());
    }
    for preset in file.moa.values() {
        out.push_str(&preset.render());
    }
}

// ---- Reading a model choice -------------------------------------------------------

/// What a provider word names: a provider of the table, or a custom one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderChoice {
    Builtin(ProviderId),
    Custom(Box<CustomProvider>),
    /// `moa`: a mixture-of-agents preset (`moa:<preset>`, see `moa`).
    Moa,
}

impl ProviderChoice {
    /// The id or the custom name.
    pub fn label(&self) -> String {
        match self {
            Self::Builtin(p) => p.id().to_string(),
            Self::Custom(c) => c.name.clone(),
            Self::Moa => "moa".to_string(),
        }
    }

    /// The table row requests go through (`custom` for a custom provider).
    pub fn id(&self) -> ProviderId {
        match self {
            Self::Builtin(p) => *p,
            // A mixture is resolved through its aggregator before any
            // request; this row is never used for it.
            Self::Custom(_) | Self::Moa => {
                ProviderId::parse("custom").unwrap_or(ProviderId::OpenAiCompatible)
            }
        }
    }
}

/// `value` as a provider: an id or alias from the table, `moa` (a
/// mixture-of-agents preset follows), else a custom provider's name from
/// config.toml.
pub fn parse_provider(value: &str, file: Option<&FileConfig>) -> Option<ProviderChoice> {
    if let Some(p) = ProviderId::parse(value) {
        return Some(ProviderChoice::Builtin(p));
    }
    let name = value.trim().to_ascii_lowercase();
    if name == "moa" && file.is_none_or(|f| !f.providers.contains_key("moa")) {
        return Some(ProviderChoice::Moa);
    }
    file.and_then(|f| f.providers.get(&name))
        .map(|c| ProviderChoice::Custom(Box::new(c.clone())))
}

/// Every provider name known here, for error messages: the table's, then
/// the custom ones.
pub fn known_providers(file: Option<&FileConfig>) -> String {
    let mut out = ProviderId::ids();
    if let Some(file) = file
        && !file.providers.is_empty()
    {
        out.push_str(&format!(
            "; custom: {}",
            file.providers
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    out
}

/// `text` with an alias replaced by what it stands for (aliases may name
/// aliases, up to a few levels); anything else as it is.
pub fn expand_alias(text: &str, file: Option<&FileConfig>) -> String {
    let mut current = text.trim().to_string();
    let Some(file) = file else { return current };
    for _ in 0..4 {
        match file.model_aliases.get(&current.to_ascii_lowercase()) {
            Some(next) if *next != current => current = next.trim().to_string(),
            _ => break,
        }
    }
    current
}

/// A model choice: an alias, `provider:model` (the provider a table id or
/// alias, or a custom provider's name), or a bare model id. The provider
/// part is split off only when it names a provider, so `qwen3:8b` stays a
/// model id.
pub fn split_spec(text: &str, file: Option<&FileConfig>) -> (Option<ProviderChoice>, String) {
    let expanded = expand_alias(text, file);
    if let Some((provider, model)) = expanded.split_once(':') {
        let model = model.trim();
        if !model.is_empty()
            && let Some(choice) = parse_provider(provider.trim(), file)
        {
            return (Some(choice), model.to_string());
        }
    }
    (None, expanded)
}

/// One per-model override table for `provider` (id or custom name) and
/// `model`: the exact `provider:model` table, else a table for the model
/// alone (`[models."*:model"]` is not supported; the provider is part of
/// the name).
pub fn model_overrides<'a>(
    file: Option<&'a FileConfig>,
    provider: &str,
    model: &str,
) -> Option<&'a BTreeMap<String, SettingValue>> {
    let file = file?;
    let want = format!("{provider}:{model}").to_ascii_lowercase();
    file.models
        .iter()
        .find(|(name, _)| name.to_ascii_lowercase() == want)
        .map(|(_, table)| table)
}

// ---- key_cmd ---------------------------------------------------------------------------

/// Keys printed by `key_cmd`, by provider and command, for this process.
fn key_cache() -> &'static std::sync::Mutex<BTreeMap<String, Result<String, String>>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<BTreeMap<String, Result<String, String>>>> =
        std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Run `command` (no shell: the first word is the program) and take the
/// first line it prints as the key. Once per process per command; the key
/// is never written anywhere. A failure says why, without the output.
pub fn run_key_cmd(name: &str, command: &[String]) -> Result<String, String> {
    let slot = format!("{name}\u{0}{}", command.join("\u{0}"));
    if let Some(known) = key_cache().lock().ok().and_then(|c| c.get(&slot).cloned()) {
        return known;
    }
    let result = (|| {
        let (program, args) = command
            .split_first()
            .ok_or_else(|| format!("[providers.{name}] key_cmd is empty"))?;
        let output = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("[providers.{name}] key_cmd `{program}` could not run: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "[providers.{name}] key_cmd `{program}` failed ({})",
                output.status
            ));
        }
        let text = String::from_utf8_lossy(&output.stdout);
        let key = text.lines().next().unwrap_or("").trim().to_string();
        if key.is_empty() {
            return Err(format!(
                "[providers.{name}] key_cmd `{program}` printed nothing"
            ));
        }
        Ok(key)
    })();
    if let Ok(mut cache) = key_cache().lock() {
        cache.insert(slot, result.clone());
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> FileConfig {
        FileConfig::parse(text).unwrap()
    }

    const SAMPLE: &str = r#"
provider = "mylab"
model = "qwen3-coder"

[model_aliases]
fav = "openrouter:anthropic/claude-sonnet-5"
lab = "mylab:qwen3-coder"

[providers.mylab]
api = "openai"
base_url = "http://127.0.0.1:8000/v1"
key_env = "MYLAB_KEY"
extra_headers = { "X-Team" = "oscar", Accept-Language = "en" }
extra_body = { top_k = 20, safe = true, tag = "x" }
context_length = 65536
max_output_tokens = 8192
models = ["qwen3-coder", "qwen3-32b"]
streaming = false
request_timeout = 300

[providers.claude-proxy]
api = "anthropic"
base_url = "https://proxy.example/anthropic"
key_cmd = ["pass", "show", "proxy"]
extra_body = '{"metadata": {"user_id": "u1"}}'

[models."openrouter:anthropic/claude-sonnet-5"]
context_window = 200000
reasoning_effort = "max"
supports_vision = true
compression_threshold = "70%"
prompt_cache_ttl = "1h"
"#;

    #[test]
    fn model_tables_parse_and_render_back() {
        let f = file(SAMPLE);
        assert_eq!(
            f.model_aliases["fav"],
            "openrouter:anthropic/claude-sonnet-5"
        );
        let lab = &f.providers["mylab"];
        assert_eq!(lab.mode(), Some(ApiMode::ChatCompletions));
        assert_eq!(lab.key_env.as_deref(), Some("MYLAB_KEY"));
        assert_eq!(
            lab.extra_headers,
            vec![
                ("X-Team".to_string(), "oscar".to_string()),
                ("Accept-Language".to_string(), "en".to_string())
            ]
        );
        assert_eq!(lab.extra_body.len(), 3);
        assert_eq!(lab.streaming, Some(false));
        assert_eq!(lab.models, ["qwen3-coder", "qwen3-32b"]);
        let proxy = &f.providers["claude-proxy"];
        assert_eq!(proxy.mode(), Some(ApiMode::AnthropicMessages));
        assert_eq!(proxy.key_cmd, ["pass", "show", "proxy"]);
        assert_eq!(proxy.extra_body[0].0, "metadata");
        let m = &f.models["openrouter:anthropic/claude-sonnet-5"];
        assert_eq!(m["context_window"], SettingValue::Number(200_000));
        // Written and read again, the same.
        let again = file(&f.render());
        assert_eq!(again.providers, f.providers);
        assert_eq!(again.model_aliases, f.model_aliases);
        assert_eq!(again.models, f.models);
    }

    #[test]
    fn mistakes_in_model_tables_are_errors() {
        for (text, says) in [
            (
                "[providers.openrouter]\nbase_url = \"http://x\"\n",
                "built-in provider",
            ),
            (
                "[providers.x]\napi = \"grpc\"\nbase_url = \"http://x\"\n",
                "api must be",
            ),
            ("[providers.x]\napi = \"openai\"\n", "needs base_url"),
            (
                "[providers.x]\nbase_url = \"http://x\"\nkey_env = \"sk-abc-123 456\"\n",
                "key_env must name a variable",
            ),
            (
                "[providers.x]\nbase_url = \"http://x\"\nextra_headers = { Authorization = \"Bearer k\" }\n",
                "must not carry the key",
            ),
            (
                "[providers.x]\napi = \"anthropic\"\nbase_url = \"http://x\"\nstreaming = false\n",
                "streaming = false",
            ),
            (
                "[providers.x]\nbase_url = \"http://x\"\ncolour = \"red\"\n",
                "unknown key",
            ),
            (
                "[models.\"a:b\"]\ncontext_window = \"big\"\n",
                "positive number",
            ),
            ("[models.\"a:b\"]\nreasoning_effort = \"loud\"\n", "minimal"),
            ("[model_aliases]\nopenrouter = \"x:y\"\n", "provider's name"),
        ] {
            let err = FileConfig::parse(text).unwrap_err();
            assert!(err.contains(says), "{text}: {err}");
        }
    }

    #[test]
    fn built_in_providers_take_their_own_request_settings() {
        let f = file(
            "[provider_settings.openrouter]\nrequest_timeout = 300\nconnect_timeout = 10\n\
             streaming = false\nmax_retries = 1\n\n[provider_settings.claude]\nmax_retries = 0\n",
        );
        let or = &f.provider_settings["openrouter"];
        assert_eq!(or.request_timeout, Some(300));
        assert_eq!(or.connect_timeout, Some(10));
        assert_eq!(or.streaming, Some(false));
        assert_eq!(or.max_retries, Some(1));
        assert!(or.describe().contains("300s request timeout"));
        // An alias is read as its provider's id.
        assert!(
            f.provider_settings.contains_key("anthropic"),
            "{:?}",
            f.provider_settings
        );
        let again = file(&f.render());
        assert_eq!(again.provider_settings, f.provider_settings);
        for (text, says) in [
            (
                "[provider_settings.nosuch]\nmax_retries = 1\n",
                "not a built-in provider",
            ),
            (
                "[providers.lab]\nbase_url = \"http://x\"\n\n[provider_settings.lab]\nmax_retries = 1\n",
                "custom provider",
            ),
            (
                "[provider_settings.openrouter]\nmax_retries = 9\n",
                "0 to 5",
            ),
            (
                "[provider_settings.openrouter]\nrequest_timeout = 1\n",
                "5 to 86400",
            ),
            (
                "[provider_settings.openrouter]\nstreaming = \"no\"\n",
                "true or false",
            ),
            (
                "[provider_settings.openrouter]\ncolour = 1\n",
                "unknown key",
            ),
        ] {
            let err = FileConfig::parse(text).unwrap_err();
            assert!(err.contains(says), "{text}: {err}");
        }
    }

    #[test]
    fn choices_read_aliases_custom_providers_and_colons_in_ids() {
        let f = file(SAMPLE);
        let (p, m) = split_spec("fav", Some(&f));
        assert_eq!(p.unwrap().label(), "openrouter");
        assert_eq!(m, "anthropic/claude-sonnet-5");
        let (p, m) = split_spec("lab", Some(&f));
        assert_eq!(p.as_ref().unwrap().label(), "mylab");
        assert_eq!(p.unwrap().id().id(), "custom");
        assert_eq!(m, "qwen3-coder");
        let (p, m) = split_spec("qwen3:8b", Some(&f));
        assert!(p.is_none());
        assert_eq!(m, "qwen3:8b");
        let (p, m) = split_spec("claude-proxy:claude-sonnet-5", Some(&f));
        assert_eq!(p.unwrap().label(), "claude-proxy");
        assert_eq!(m, "claude-sonnet-5");
        assert!(model_overrides(Some(&f), "openrouter", "anthropic/claude-sonnet-5").is_some());
        assert!(known_providers(Some(&f)).contains("custom: claude-proxy, mylab"));
    }

    #[test]
    fn key_commands_run_without_a_shell_and_are_remembered() {
        let echo = vec!["echo".to_string(), "sk-from-cmd-1".to_string()];
        assert_eq!(run_key_cmd("t-echo", &echo).unwrap(), "sk-from-cmd-1");
        // A shell construct is just an argument: nothing is interpreted.
        let tricky = vec!["echo".to_string(), "$(id)".to_string()];
        assert_eq!(run_key_cmd("t-tricky", &tricky).unwrap(), "$(id)");
        let missing = vec!["/nonexistent/oscar-key-helper".to_string()];
        assert!(
            run_key_cmd("t-missing", &missing)
                .unwrap_err()
                .contains("could not run")
        );
        let failing = vec!["false".to_string()];
        assert!(
            run_key_cmd("t-false", &failing)
                .unwrap_err()
                .contains("failed")
        );
    }
}

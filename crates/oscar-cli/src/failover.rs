//! Fallback providers, key pools and retries: how they are configured and
//! what `oscar doctor` says about them. The providers that do the work are
//! in `oscar_providers::failover`.
//!
//! - `fallback = "openrouter:moonshotai/kimi-k3, anthropic:claude-sonnet-5"`
//!   (config.toml, or `OSCAR_FALLBACK`): tried in order when the primary
//!   fails in a way another provider can fix. Each entry is `provider:model`;
//!   its key, sign-in and base URL are found the same way as the primary's.
//! - Key pools: `OPENROUTER_API_KEY`, `OPENROUTER_API_KEY_2` … `_16`, and/or
//!   a comma-separated `OPENROUTER_API_KEYS`, in the environment or in
//!   credentials.env (any provider's key variable works the same way).
//! - `provider_retries` (`OSCAR_PROVIDER_RETRIES`, 0–5, default 3): pauses
//!   and retries after a rate limit or server error, before falling back.
//!   A `Retry-After` from the provider wins when it asks for longer (up to
//!   two minutes). Once the retries and every fallback are spent, the agent
//!   loop's automatic recovery tries again (`auto_recovery_cycles`).

use crate::config::{Settings, Source};
use oscar_providers::failover::{Cooldowns, fingerprint};
use oscar_providers::{ProviderId, Target};

/// Numbered pool variables checked per key variable: `_2` … `_16`.
pub const POOL_MAX: usize = 16;

/// Retries when nothing says otherwise.
pub const DEFAULT_RETRIES: u32 = 3;

/// One entry of the fallback chain as written, and what it resolved to.
#[derive(Debug, Clone)]
pub struct Fallback {
    /// The entry as written (`openrouter:moonshotai/kimi-k3`).
    pub entry: String,
    /// The fallback's own settings (provider, model, base, key or sign-in),
    /// or why the entry is unusable.
    pub resolved: Result<Settings, String>,
}

/// One chain entry: `(provider, model)`, or why it is malformed.
pub type Parsed = Result<(ProviderId, String), String>;

/// One entry of [`parse_chain_in`]: (provider id or custom name, model), or
/// why the entry is malformed.
pub type ParsedIn = Result<(String, String), String>;

/// Split a fallback list into `(provider, model)` pairs, or why an entry is
/// malformed. Entries are separated by commas (or new lines); each is
/// `provider:model`, split at the first colon (model ids may contain more).
pub fn parse_chain(raw: &str) -> Vec<(String, Parsed)> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|entry| {
            let parsed = match entry.split_once(':') {
                Some((provider, model)) if !model.trim().is_empty() => {
                    ProviderId::parse(provider.trim())
                        .map(|p| (p, model.trim().to_string()))
                        .ok_or_else(|| {
                            format!(
                                "unknown provider `{}` (known: {})",
                                provider.trim(),
                                ProviderId::ids()
                            )
                        })
                }
                _ => Err(format!(
                    "write provider:model, e.g. openrouter:moonshotai/kimi-k3 (got `{entry}`)"
                )),
            };
            (entry.to_string(), parsed)
        })
        .collect()
}

/// [`parse_chain`] reading config.toml's names too: an entry may be an
/// alias (`[model_aliases]`) or name a custom provider
/// (`[providers.<name>]`). Each parsed entry is (provider id or custom
/// name, model).
pub fn parse_chain_in(
    raw: &str,
    file: Option<&crate::config::FileConfig>,
) -> Vec<(String, ParsedIn)> {
    raw.split([',', '\n'])
        .map(str::trim)
        .filter(|e| !e.is_empty())
        .map(|entry| {
            let parsed = match crate::model_config::split_spec(entry, file) {
                (Some(provider), model) => Ok((provider.label(), model)),
                (None, expanded) => match expanded.split_once(':') {
                    Some((provider, model)) if !model.trim().is_empty() => Err(format!(
                        "unknown provider `{}` (known: {})",
                        provider.trim(),
                        crate::model_config::known_providers(file)
                    )),
                    _ => Err(format!(
                        "write provider:model, e.g. openrouter:moonshotai/kimi-k3 (got `{entry}`)"
                    )),
                },
            };
            (entry.to_string(), parsed)
        })
        .collect()
}

/// `provider:model` as one model choice (`-m openrouter:x/y`, `oscar model
/// anthropic:claude-…`): the provider and the model when the part before
/// the first colon is a known provider (or alias); `None` otherwise, so a
/// model id with a colon of its own (`qwen3:8b`) stays a model id.
pub fn split_provider_model(text: &str) -> Option<(ProviderId, String)> {
    let (provider, model) = text.trim().split_once(':')?;
    let model = model.trim();
    if model.is_empty() {
        return None;
    }
    ProviderId::parse(provider.trim()).map(|p| (p, model.to_string()))
}

/// The variable names a provider's pool is read from, in order: each key
/// variable, its numbered variants and its plural list form (`true`: holds
/// a comma-separated list).
pub fn pool_names(provider: ProviderId) -> Vec<(String, bool)> {
    let vars: Vec<&str> = provider.spec().key_envs().collect();
    pool_names_for(&vars)
}

/// [`pool_names`] for any key variables (a custom provider's `key_env`).
pub fn pool_names_for(vars: &[&str]) -> Vec<(String, bool)> {
    let mut names = Vec::new();
    for var in vars {
        names.push((var.to_string(), false));
        names.extend((2..=POOL_MAX).map(|i| (format!("{var}_{i}"), false)));
        names.push((format!("{var}S"), true));
    }
    names
}

/// The pool: the resolved key first, then every other distinct key found
/// under [`pool_names`], each with the variable it came from. A plural
/// variable holds a comma-separated list; its members are named `VAR[n]`.
pub fn collect_pool(
    provider: ProviderId,
    first: Option<&(oscar_core::Secret, Source)>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<(oscar_core::Secret, String)> {
    let Some((key, _)) = first else {
        return Vec::new();
    };
    let default = provider
        .spec()
        .key_envs()
        .find(|name| lookup(name).as_deref() == Some(key.expose()))
        .unwrap_or(provider.spec().key_env);
    collect_pool_named(&pool_names(provider), default, first, lookup)
}

/// [`collect_pool`] over `names`; `default` names the first key when its
/// source is not a variable.
pub fn collect_pool_named(
    names: &[(String, bool)],
    default: &str,
    first: Option<&(oscar_core::Secret, Source)>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<(oscar_core::Secret, String)> {
    let mut pool: Vec<(oscar_core::Secret, String)> = Vec::new();
    let Some((key, source)) = first else {
        return pool;
    };
    let first_name = match source {
        Source::Env(name) => name.clone(),
        _ => default.to_string(),
    };
    pool.push((key.clone(), first_name));
    let mut push = |value: &str, name: String| {
        let value = value.trim();
        if !value.is_empty() && !pool.iter().any(|(k, _)| k.expose() == value) {
            pool.push((oscar_core::Secret::new(value), name));
        }
    };
    for (name, plural) in names.iter().cloned() {
        let Some(value) = lookup(&name) else { continue };
        if plural {
            for (i, member) in value.split(',').enumerate() {
                push(member, format!("{name}[{}]", i + 1));
            }
        } else {
            push(&value, name);
        }
    }
    pool
}

/// `provider_retries` as configured, clamped to 0–5.
pub fn retries(lookup: &dyn Fn(&str) -> Option<String>) -> (u32, Source) {
    match lookup("OSCAR_PROVIDER_RETRIES").and_then(|v| v.trim().parse::<u32>().ok()) {
        Some(n) => (n.min(5), Source::Derived("provider_retries".into())),
        None => (DEFAULT_RETRIES, Source::Default),
    }
}

fn remaining(until: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let left = until.saturating_sub(now);
    if left >= 120 {
        format!("{}m", left.div_ceil(60))
    } else {
        format!("{left}s")
    }
}

/// The pool of `settings` for `oscar doctor`: how many keys, which variable
/// each comes from, which are cooling down. Never a value.
fn pool_line(settings: &Settings) -> Option<String> {
    let provider = settings.provider_id()?;
    let pool = settings.pool();
    if pool.len() < 2 {
        return None;
    }
    let cooldowns = Cooldowns::at(Cooldowns::file(&settings.home));
    let members: Vec<String> = pool
        .iter()
        .enumerate()
        .map(|(i, (key, name))| {
            let state = cooldowns
                .get(provider, &fingerprint(provider, key.expose()))
                .map(|c| format!(", cooling down {}: {}", remaining(c.until), c.reason))
                .unwrap_or_default();
            format!("#{} {name}{state}", i + 1)
        })
        .collect();
    let cooling = members.iter().filter(|m| m.contains("cooling")).count();
    let strategy = match settings.pool_strategy {
        oscar_providers::Strategy::FillFirst => String::new(),
        other => format!("; pool_strategy {}", other.id()),
    };
    Some(format!(
        "{} keys for {}, {} cooling down — {}{strategy}",
        pool.len(),
        settings.provider_label().unwrap_or_default(),
        cooling,
        members.join("; ")
    ))
}

/// What `oscar doctor` prints about retries, pools and the fallback chain.
pub fn report(settings: &Settings) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    if settings.provider_id().is_none() {
        return lines;
    }
    if let Some(line) = pool_line(settings) {
        lines.push(("keys", line));
    }
    for note in &settings.notes {
        lines.push(("  note", note.clone()));
    }
    let (retries, source) = settings.retries();
    lines.push((
        "retries",
        format!("{retries} after a rate limit or server error ({source})"),
    ));
    if settings.fallbacks.is_empty() {
        lines.push((
            "fallback",
            "none — set `fallback = \"provider:model, …\"` in config.toml to stay up when \
             the provider fails"
                .into(),
        ));
        return lines;
    }
    let mut chain = Vec::new();
    for (i, fallback) in settings.fallbacks.iter().enumerate() {
        let line = match &fallback.resolved {
            Ok(fb) => match fb
                .target()
                .and_then(|t| fb.credential(t.provider).map(|_| t))
            {
                Ok(target) => {
                    let keys = fb.pool().len();
                    let how = match fb.key_source() {
                        Some(source) if keys > 1 => format!("{keys} keys, first from {source}"),
                        Some(source) => format!("key from {source}"),
                        None => match fb.special() {
                            Some(Ok((_, source))) => format!("signed in, {source}"),
                            _ => "no key needed".into(),
                        },
                    };
                    let window = context_window(fb, &target)
                        .map(|w| format!(", {w}-token window"))
                        .unwrap_or_default();
                    format!(
                        "{}. {} · {} ({how}{window})",
                        i + 1,
                        target.label(),
                        target.model
                    )
                }
                Err(why) => format!("{}. {} — skipped: {why}", i + 1, fallback.entry),
            },
            Err(why) => format!("{}. {} — skipped: {why}", i + 1, fallback.entry),
        };
        chain.push(line);
    }
    lines.push(("fallback", chain.join("\n            ")));
    lines
}

/// A model's context window from the cached catalogue, when it states one.
pub fn context_window(settings: &Settings, target: &Target) -> Option<u64> {
    oscar_providers::cached_catalog(
        target.provider,
        Some(&target.base),
        &settings.home.join("cache"),
    )?
    .find(&target.model)?
    .context
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn chains_parse_and_bad_entries_say_why() {
        let chain = parse_chain(
            "openrouter:moonshotai/kimi-k3, anthropic:claude-sonnet-5,\n \
             bedrock:us.amazon.nova-pro-v1:0, nope:model, openrouter",
        );
        assert_eq!(chain.len(), 5);
        assert_eq!(
            chain[0].1.as_ref().unwrap(),
            &(ProviderId::OpenRouter, "moonshotai/kimi-k3".to_string())
        );
        assert_eq!(chain[1].1.as_ref().unwrap().0, ProviderId::Anthropic);
        assert_eq!(chain[2].1.as_ref().unwrap().1, "us.amazon.nova-pro-v1:0");
        assert!(
            chain[3]
                .1
                .as_ref()
                .unwrap_err()
                .contains("unknown provider")
        );
        assert!(chain[4].1.as_ref().unwrap_err().contains("provider:model"));
    }

    #[test]
    fn one_model_choice_names_its_provider_only_when_it_is_one() {
        assert_eq!(
            split_provider_model("openrouter:anthropic/claude-x"),
            Some((ProviderId::OpenRouter, "anthropic/claude-x".to_string()))
        );
        assert_eq!(
            split_provider_model("bedrock:us.amazon.nova-pro-v1:0").map(|(_, m)| m),
            Some("us.amazon.nova-pro-v1:0".to_string())
        );
        assert_eq!(
            split_provider_model("qwen3:8b"),
            None,
            "a model id with a colon"
        );
        assert_eq!(split_provider_model("openrouter:"), None);
        assert_eq!(split_provider_model("gpt-5"), None);
    }

    #[test]
    fn pools_gather_numbered_and_listed_keys_without_duplicates() {
        let vars: BTreeMap<&str, &str> = [
            ("OPENROUTER_API_KEY", "k1"),
            ("OPENROUTER_API_KEY_2", "k2"),
            ("OPENROUTER_API_KEY_5", "k5"),
            ("OPENROUTER_API_KEYS", "k6, k1 ,k7"),
        ]
        .into_iter()
        .collect();
        let lookup = |name: &str| vars.get(name).map(|v| v.to_string());
        let first = (
            oscar_core::Secret::new("k1"),
            Source::Env("OPENROUTER_API_KEY".into()),
        );
        let pool = collect_pool(ProviderId::OpenRouter, Some(&first), &lookup);
        let names: Vec<&str> = pool.iter().map(|(_, n)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "OPENROUTER_API_KEY",
                "OPENROUTER_API_KEY_2",
                "OPENROUTER_API_KEY_5",
                "OPENROUTER_API_KEYS[1]",
                "OPENROUTER_API_KEYS[3]"
            ]
        );
        let values: Vec<&str> = pool.iter().map(|(k, _)| k.expose()).collect();
        assert_eq!(values, ["k1", "k2", "k5", "k6", "k7"]);
        assert!(collect_pool(ProviderId::OpenRouter, None, &lookup).is_empty());
    }

    #[test]
    fn retries_default_and_clamp() {
        assert_eq!(retries(&|_| None).0, DEFAULT_RETRIES);
        assert_eq!(retries(&|_| Some("0".into())).0, 0);
        assert_eq!(retries(&|_| Some("40".into())).0, 5);
        assert_eq!(retries(&|_| Some("x".into())).0, DEFAULT_RETRIES);
    }
}

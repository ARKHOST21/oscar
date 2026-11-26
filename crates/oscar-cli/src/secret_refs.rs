//! API keys kept in a secret manager: a value in `credentials.env` or the
//! environment written as `op://vault/item/field` (1Password CLI),
//! `bw://item/field` (Bitwarden CLI), `bws://<secret id>` (Bitwarden
//! Secrets Manager CLI, with `BWS_ACCESS_TOKEN` passed to it alone) or
//! `cmd:<command>` (run without a shell; its output is the value) is
//! resolved through the vault's backends when Oscar starts (see
//! `oscar_vault::Reference`).
//!
//! Resolved values live in this process's memory only: they are never
//! written back (`credentials.env` keeps the reference), never logged, and
//! each reference is resolved once per process. A reference that cannot be
//! resolved leaves its variable unset; `oscar doctor` names the variable
//! and the kind of failure, never the reference or a value.

use oscar_core::Secret;
use oscar_vault::{Programs, Reference};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};

/// Reference text → its value, or why it failed (in fixed words).
type Cache = HashMap<String, Result<Secret, String>>;

fn cache() -> &'static Mutex<Cache> {
    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// Variable → (where its value comes from, the failure if any).
type Outcomes = BTreeMap<String, (&'static str, Option<String>)>;

fn outcomes() -> &'static Mutex<Outcomes> {
    static OUTCOMES: OnceLock<Mutex<Outcomes>> = OnceLock::new();
    OUTCOMES.get_or_init(Default::default)
}

/// Whether `value` is written as a secret-manager reference.
pub fn is_reference(value: &str) -> bool {
    Reference::parse(value).is_some()
}

fn record(name: &str, kind: &'static str, failure: Option<String>) {
    if let Ok(mut map) = outcomes().lock() {
        map.insert(name.to_string(), (kind, failure));
    }
}

fn kind_of(reference: &Result<Reference, String>) -> &'static str {
    match reference {
        Ok(r) => r.name(),
        Err(_) => "a secret manager",
    }
}

/// Resolve every reference among `values` (variable → value as written),
/// in parallel, through the cache. Returns the resolved values; variables
/// whose reference failed are left out. `programs` say which CLIs to run.
pub fn resolve_all(
    values: &BTreeMap<String, String>,
    programs: &Programs,
) -> BTreeMap<String, String> {
    let wanted: Vec<(&String, &String, Result<Reference, String>)> = values
        .iter()
        .filter_map(|(name, value)| Reference::parse(value).map(|r| (name, value, r)))
        .collect();
    if wanted.is_empty() {
        return BTreeMap::new();
    }
    // Run what is not cached yet, one thread per reference.
    let missing: Vec<(&String, &Reference)> = {
        let cached = cache().lock().map(|c| c.clone()).unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        wanted
            .iter()
            .filter(|(_, value, _)| !cached.contains_key(value.as_str()))
            .filter_map(|(_, value, r)| r.as_ref().ok().map(|r| (*value, r)))
            .filter(|(value, _)| seen.insert(value.as_str()))
            .collect()
    };
    let fresh: Vec<(String, Result<Secret, String>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = missing
            .iter()
            .map(|(value, reference)| {
                scope.spawn(move || {
                    (
                        (*value).clone(),
                        oscar_vault::resolve_reference(reference, programs),
                    )
                })
            })
            .collect();
        handles.into_iter().filter_map(|h| h.join().ok()).collect()
    });
    if let Ok(mut c) = cache().lock() {
        for (value, outcome) in fresh {
            if let Ok(secret) = &outcome {
                // Tool output and logs are redacted of it from now on.
                oscar_core::register_secret(secret.expose());
            }
            c.insert(value, outcome);
        }
    }
    let cached = cache().lock().map(|c| c.clone()).unwrap_or_default();
    let mut out = BTreeMap::new();
    for (name, value, reference) in wanted {
        let kind = kind_of(&reference);
        let outcome = match &reference {
            Err(why) => Err(why.clone()),
            Ok(_) => cached
                .get(value.as_str())
                .cloned()
                .unwrap_or_else(|| Err("not resolved".into())),
        };
        match outcome {
            Ok(secret) => {
                record(name, kind, None);
                out.insert(name.clone(), secret.expose().to_string());
            }
            Err(why) => {
                // Once per variable and reason, however often it is asked.
                static WARNED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
                let key = format!("{name}\u{0}{why}");
                let first = WARNED
                    .lock()
                    .map(|mut w| {
                        let new = !w.contains(&key);
                        if new {
                            w.push(key);
                        }
                        new
                    })
                    .unwrap_or(true);
                if first {
                    tracing::warn!("{name} could not be read from {kind}: {why}");
                }
                record(name, kind, Some(why));
            }
        }
    }
    out
}

/// `value` of variable `name` as Oscar should use it: itself when it is a
/// plain value, the resolved secret when it is a reference, `None` when the
/// reference could not be resolved.
pub fn resolve_one(name: &str, value: &str, programs: &Programs) -> Option<String> {
    if !is_reference(value) {
        return Some(value.to_string());
    }
    let mut one = BTreeMap::new();
    one.insert(name.to_string(), value.to_string());
    resolve_all(&one, programs).remove(name)
}

/// The programs that resolve references, from the environment and the
/// vault settings in `credentials.env` (`raw`) and `config.toml`.
pub fn programs(home: &std::path::Path, raw: &BTreeMap<String, String>) -> Programs {
    let file = crate::config::FileConfig::load(home).ok().flatten();
    Programs::from_lookup(&|name| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| raw.get(name).cloned())
            .or_else(|| {
                file.as_ref()
                    .and_then(|f| f.connector(name))
                    .map(str::to_string)
            })
    })
}

/// An environment variable, a reference in it resolved. `home` supplies
/// the vault settings for the programs.
pub fn env_var(home: &std::path::Path, name: &str) -> Option<String> {
    let value = std::env::var(name).ok()?;
    if !is_reference(&value) {
        return Some(value);
    }
    resolve_one(name, &value, &programs(home, &BTreeMap::new()))
}

/// Why the reference variable `name` holds could not be read, with the
/// kind of secret manager; `None` when it was read or is no reference.
pub fn failure(name: &str) -> Option<(&'static str, String)> {
    let map = outcomes().lock().ok()?;
    let (kind, failure) = map.get(name)?;
    failure.clone().map(|why| (*kind, why))
}

/// What `oscar doctor` says: variables read from secret managers, and
/// those that could not be (by name and kind of failure only).
pub fn report() -> Option<String> {
    let map = outcomes().lock().ok()?.clone();
    if map.is_empty() {
        return None;
    }
    let ok: Vec<String> = map
        .iter()
        .filter(|(_, (_, failure))| failure.is_none())
        .map(|(name, (kind, _))| format!("{name} ({kind})"))
        .collect();
    let failed: Vec<String> = map
        .iter()
        .filter_map(|(name, (_, failure))| failure.as_ref().map(|why| format!("{name}: {why}")))
        .collect();
    let mut line = if ok.is_empty() {
        "none read".to_string()
    } else {
        format!("read from secret managers: {}", ok.join(", "))
    };
    if !failed.is_empty() {
        line.push_str(&format!("; NOT READ (left unset): {}", failed.join("; ")));
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_resolve_once_and_failures_name_the_variable_only() {
        let mut values = BTreeMap::new();
        values.insert("PLAIN_KEY".to_string(), "plain".to_string());
        values.insert(
            "REF_TEST_A_KEY".to_string(),
            "cmd:printf ref-test-value-a".to_string(),
        );
        values.insert("REF_TEST_B_KEY".to_string(), "cmd:false".to_string());
        values.insert("REF_TEST_C_KEY".to_string(), "op://broken".to_string());
        let resolved = resolve_all(&values, &Programs::default());
        assert_eq!(
            resolved.get("REF_TEST_A_KEY").map(String::as_str),
            Some("ref-test-value-a")
        );
        assert!(!resolved.contains_key("PLAIN_KEY"), "only references");
        assert!(!resolved.contains_key("REF_TEST_B_KEY"));
        assert!(!resolved.contains_key("REF_TEST_C_KEY"));
        let report = report().unwrap();
        assert!(report.contains("REF_TEST_A_KEY (command)"), "{report}");
        assert!(
            report.contains("REF_TEST_B_KEY: command: the program failed"),
            "{report}"
        );
        assert!(report.contains("REF_TEST_C_KEY"), "{report}");
        assert!(!report.contains("ref-test-value-a"), "never the value");
        assert!(!report.contains("printf"), "never the reference");
        assert_eq!(
            resolve_one("X", "plain", &Programs::default()).as_deref(),
            Some("plain")
        );
    }
}

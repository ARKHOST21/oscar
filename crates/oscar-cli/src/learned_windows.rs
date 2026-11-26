//! Context windows learned from providers' "too long" answers, kept per
//! provider, endpoint and model in `cache/context-windows.json`, so every
//! later agent starts from the real window and compacts in time (a chat
//! gateway builds an agent per message; the same model can have different
//! windows at different providers, or a free variant a smaller one). An
//! entry is used for 30 days, then the catalogues are trusted again (a
//! provider may raise its limit).

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const FILE: &str = "context-windows.json";
const KEEP_SECS: u64 = 30 * 24 * 3600;

fn path(home: &Path) -> PathBuf {
    home.join("cache").join(FILE)
}

fn key(provider: &str, base: &str, model: &str) -> String {
    format!("{provider}|{}|{model}", base.trim_end_matches('/'))
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn load(home: &Path) -> Value {
    std::fs::read_to_string(path(home))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
}

/// The window learned for this provider, endpoint and model, when one was
/// learned in the last 30 days.
pub(crate) fn get(home: &Path, provider: &str, base: &str, model: &str) -> Option<u64> {
    let all = load(home);
    let entry = &all[key(provider, base, model)];
    let at = entry["learned_at"].as_u64()?;
    if now().saturating_sub(at) > KEEP_SECS {
        return None;
    }
    entry["tokens"].as_u64().filter(|n| *n > 0)
}

/// Keep `tokens` as the window for this provider, endpoint and model.
pub(crate) fn save(home: &Path, provider: &str, base: &str, model: &str, tokens: u64) {
    if tokens == 0 {
        return;
    }
    let mut all = load(home);
    all[key(provider, base, model)] = json!({"tokens": tokens, "learned_at": now()});
    let file = path(home);
    let Some(dir) = file.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    // Written whole and renamed: a reader never sees half a file.
    let tmp = dir.join(format!(".{FILE}.{}", std::process::id()));
    if std::fs::write(&tmp, all.to_string()).is_ok() && std::fs::rename(&tmp, &file).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_learned_window_is_kept_per_provider_endpoint_and_model() {
        let dir = oscar_testkit::TempDir::new("learned-windows");
        let home = dir.path();
        assert_eq!(get(home, "opencode-go", "https://x/v1", "m-free"), None);
        save(home, "opencode-go", "https://x/v1/", "m-free", 200_000);
        assert_eq!(
            get(home, "opencode-go", "https://x/v1", "m-free"),
            Some(200_000),
            "a trailing slash is the same endpoint"
        );
        assert_eq!(
            get(home, "opencode-go", "https://x/v1", "m"),
            None,
            "another model"
        );
        assert_eq!(
            get(home, "openrouter", "https://x/v1", "m-free"),
            None,
            "another provider"
        );
    }

    #[test]
    fn an_old_entry_is_not_used() {
        let dir = oscar_testkit::TempDir::new("learned-windows-old");
        let home = dir.path();
        std::fs::create_dir_all(home.join("cache")).unwrap();
        let old = now() - KEEP_SECS - 10;
        std::fs::write(
            home.join("cache").join(FILE),
            json!({"p|b|m": {"tokens": 1000, "learned_at": old}}).to_string(),
        )
        .unwrap();
        assert_eq!(get(home, "p", "b", "m"), None);
    }
}

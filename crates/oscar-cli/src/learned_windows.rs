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
    load_file(&path(home))
}

fn load_file(file: &Path) -> Value {
    std::fs::read_to_string(file)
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
    /// One save at a time in this process: several turns can learn a
    /// window at once (the HTTP API runs turns side by side), and each
    /// save reads the file, adds its entry and writes it back.
    static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    /// Told apart from another save's temporary file of this process.
    static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if tokens == 0 {
        return;
    }
    let _one = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let mut all = load(home);
    all[key(provider, base, model)] = json!({"tokens": tokens, "learned_at": now()});
    write(&path(home), FILE, &all, &SAVES);
}

/// Write `all` to `file` whole: a temporary file, renamed.
fn write(file: &Path, name: &str, all: &Value, saves: &std::sync::atomic::AtomicU64) {
    let Some(dir) = file.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    // Written whole and renamed: a reader never sees half a file. The
    // temporary file is this save's own, so another process (or a save
    // that died) never has its bytes mixed in.
    let tmp = dir.join(format!(
        ".{name}.{}.{}",
        std::process::id(),
        saves.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    if std::fs::write(&tmp, all.to_string()).is_err() || std::fs::rename(&tmp, file).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// How the model counts tokens against Oscar's estimate (≈4 characters a
/// token), learned from reported prompt sizes and kept in
/// `cache/token-ratios.json` the same way, so an agent decides on
/// compaction with it before its first request.
const RATIOS: &str = "token-ratios.json";

fn ratios_path(home: &Path) -> PathBuf {
    home.join("cache").join(RATIOS)
}

/// The ratio learned for this provider, endpoint and model in the last 30
/// days.
pub(crate) fn get_ratio(home: &Path, provider: &str, base: &str, model: &str) -> Option<f64> {
    let all = load_file(&ratios_path(home));
    let entry = &all[key(provider, base, model)];
    let at = entry["learned_at"].as_u64()?;
    if now().saturating_sub(at) > KEEP_SECS {
        return None;
    }
    entry["ratio"]
        .as_f64()
        .filter(|r| r.is_finite() && *r > 0.0)
}

/// Keep `ratio` for this provider, endpoint and model.
pub(crate) fn save_ratio(home: &Path, provider: &str, base: &str, model: &str, ratio: f64) {
    static SAVING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if !ratio.is_finite() || ratio <= 0.0 {
        return;
    }
    let _one = SAVING.lock().unwrap_or_else(|e| e.into_inner());
    let file = ratios_path(home);
    let mut all = load_file(&file);
    let rounded = (ratio * 1000.0).round() / 1000.0;
    all[key(provider, base, model)] = json!({"ratio": rounded, "learned_at": now()});
    write(&file, RATIOS, &all, &SAVES);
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
    fn a_learned_token_ratio_is_kept_beside_the_windows() {
        let dir = oscar_testkit::TempDir::new("learned-ratios");
        let home = dir.path();
        assert_eq!(
            get_ratio(home, "opencode-go", "https://x/v1", "claude-haiku"),
            None
        );
        save_ratio(home, "opencode-go", "https://x/v1/", "claude-haiku", 1.5678);
        assert_eq!(
            get_ratio(home, "opencode-go", "https://x/v1", "claude-haiku"),
            Some(1.568)
        );
        assert_eq!(get_ratio(home, "opencode-go", "https://x/v1", "glm"), None);
        // The windows' file is a file of its own.
        save(home, "opencode-go", "https://x/v1", "claude-haiku", 200_000);
        assert_eq!(
            get(home, "opencode-go", "https://x/v1", "claude-haiku"),
            Some(200_000)
        );
        assert_eq!(
            get_ratio(home, "opencode-go", "https://x/v1", "claude-haiku"),
            Some(1.568)
        );
        save_ratio(home, "p", "b", "m", f64::NAN);
        assert_eq!(get_ratio(home, "p", "b", "m"), None);
    }

    #[test]
    fn windows_learned_at_the_same_time_are_all_kept() {
        let dir = oscar_testkit::TempDir::new("learned-windows-together");
        let home = dir.path();
        // Turns running side by side, each learning its model's window.
        std::thread::scope(|scope| {
            for i in 0..24u64 {
                scope.spawn(move || {
                    for round in 0..4 {
                        save(
                            home,
                            "p",
                            "https://x/v1",
                            &format!("m{i}"),
                            10_000 + i + round,
                        );
                    }
                });
            }
        });
        for i in 0..24u64 {
            assert_eq!(
                get(home, "p", "https://x/v1", &format!("m{i}")),
                Some(10_003 + i),
                "model m{i}"
            );
        }
        // The file is whole, and no temporary file stays behind.
        let text = std::fs::read_to_string(path(home)).unwrap();
        let kept: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(kept.as_object().unwrap().len(), 24);
        let names: Vec<String> = std::fs::read_dir(home.join("cache"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, [FILE], "{names:?}");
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

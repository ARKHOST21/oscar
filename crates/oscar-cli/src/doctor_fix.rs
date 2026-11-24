//! `oscar doctor --fix` and the doctor's verdict.
//!
//! The fixes are the ones that cannot lose anything: file modes (0600 for
//! files that hold keys or tokens, 0700 for private folders), folders Oscar
//! expects, temporary files left by a process that is gone, and the bundled
//! skills. Nothing is deleted that a running Oscar could still be writing,
//! and the user's own edits to bundled skills are kept.
//!
//! The verdict: what keeps a configured Oscar from working (a provider
//! without its model, key or sign-in; a failed `--probe`), so `oscar
//! doctor` exits 1 and a health check can rely on it. Nothing set up yet,
//! warnings (keys others can read: `--fix` repairs that), values doctor
//! corrects on its own (a limit above its cap) and optional parts that are
//! off are notes, not problems.

use crate::Cfg;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Files directly in the home that hold secrets.
fn secret_files(home: &Path) -> Vec<std::path::PathBuf> {
    let mut out: Vec<std::path::PathBuf> = std::fs::read_dir(home)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "env"))
                .collect()
        })
        .unwrap_or_default();
    out.push(home.join("dashboard.token"));
    out.retain(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()));
    out.sort();
    out
}

/// Folders whose every file is private (sign-ins, the vault, audit logs).
const PRIVATE_DIRS: [&str; 3] = ["auth", "vault", "audit"];

/// Folders Oscar expects in its home.
const EXPECTED_DIRS: [&str; 3] = ["skills", "logs", "cache"];

/// Set `path`'s mode to `mode` when it allows more (never a symlink).
/// Returns what was done.
fn tighten(path: &Path, mode: u32) -> Option<String> {
    let meta = path.symlink_metadata().ok()?;
    if meta.file_type().is_symlink() {
        return None;
    }
    let current = meta.permissions().mode() & 0o777;
    if current & !mode == 0 {
        return None;
    }
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).ok()?;
    Some(format!("{}: mode {current:o} → {mode:o}", path.display()))
}

/// Whether process `pid` is alive.
fn alive(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// `.<name>.tmp-<pid>`: a temporary file `write_atomic` makes; the pid.
fn temp_owner(name: &str) -> Option<u32> {
    let rest = name.strip_prefix('.')?;
    let (_, pid) = rest.rsplit_once(".tmp-")?;
    pid.parse().ok()
}

/// Apply the safe fixes to `home`; one line per change.
pub(crate) fn fix(home: &Path) -> Vec<String> {
    let mut done = Vec::new();
    if !home.exists() {
        if crate::profile_cmd::create_private_dir(home).is_ok() {
            done.push(format!("{}: created (mode 700)", home.display()));
        }
        return done;
    }
    done.extend(tighten(home, 0o700));
    for file in secret_files(home) {
        done.extend(tighten(&file, 0o600));
    }
    for dir in PRIVATE_DIRS {
        let dir = home.join(dir);
        if !dir.is_dir() {
            continue;
        }
        done.extend(tighten(&dir, 0o700));
        let mut stack = vec![dir];
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                match path.symlink_metadata() {
                    Ok(m) if m.is_dir() => {
                        done.extend(tighten(&path, 0o700));
                        stack.push(path);
                    }
                    Ok(m) if m.is_file() => done.extend(tighten(&path, 0o600)),
                    _ => {}
                }
            }
        }
    }
    for dir in EXPECTED_DIRS {
        let dir = home.join(dir);
        if !dir.exists() && crate::profile_cmd::create_private_dir(&dir).is_ok() {
            done.push(format!("{}: created", dir.display()));
        }
    }
    // Temporary files whose writer is gone (a crash between write and
    // rename); the real file was never replaced by them.
    if let Ok(entries) = std::fs::read_dir(home) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if let Some(pid) = temp_owner(&name)
                && !alive(pid)
                && entry.path().symlink_metadata().is_ok_and(|m| m.is_file())
                && std::fs::remove_file(entry.path()).is_ok()
            {
                done.push(format!(
                    "{}: removed (left by process {pid}, which is gone)",
                    entry.path().display()
                ));
            }
        }
    }
    if std::env::var_os("OSCAR_BUNDLED_SKILLS").is_none() {
        match oscar_skills::bundled::sync(&home.join("skills-bundled")) {
            Ok(report) if !report.installed.is_empty() || !report.updated.is_empty() => {
                done.push(format!(
                    "bundled skills: {} installed, {} updated ({} kept as you edited them)",
                    report.installed.len(),
                    report.updated.len(),
                    report.kept_user_changes.len()
                ))
            }
            Ok(_) => {}
            Err(e) => done.push(format!("bundled skills not synced: {e}")),
        }
    }
    done
}

/// What is broken, one line each (empty: nothing is).
pub(crate) fn problems(cfg: &Cfg) -> Vec<String> {
    let mut out = Vec::new();
    let settings = &cfg.settings;
    // Nothing set up yet is not broken: doctor says to run `oscar setup`.
    // A provider without its model or its key is.
    if let Some(provider) = settings.provider_id() {
        if let Err(why) = settings.target() {
            out.push(why);
        }
        if let Err(why) = settings.credential(provider) {
            out.push(why);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_are_tightened_and_temp_files_of_dead_writers_go() {
        let home = oscar_testkit::TempDir::new("doctor-fix");
        std::fs::create_dir_all(home.join("auth")).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(home.join("credentials.env"), "X=1\n").unwrap();
        std::fs::set_permissions(
            home.join("credentials.env"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        std::fs::write(home.join("auth/openai-codex.json"), "{}").unwrap();
        std::fs::set_permissions(
            home.join("auth/openai-codex.json"),
            std::fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        // A pid that cannot be running.
        std::fs::write(home.join(".config.toml.tmp-4194999"), "x").unwrap();
        std::fs::write(home.join("config.toml"), "").unwrap();
        // SAFETY of the test: the bundled skills go to this temp home only.
        let done = fix(&home);
        let mode = |p: &Path| p.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home), 0o700, "{done:?}");
        assert_eq!(mode(&home.join("credentials.env")), 0o600);
        assert_eq!(mode(&home.join("auth/openai-codex.json")), 0o600);
        assert!(!home.join(".config.toml.tmp-4194999").exists());
        assert!(home.join("config.toml").exists(), "real files stay");
        assert!(home.join("skills").is_dir() && home.join("logs").is_dir());
        // A second run has nothing left to do but say so.
        let again = fix(&home);
        assert!(again.iter().all(|l| l.starts_with("bundled")), "{again:?}");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn temp_files_name_their_writer() {
        assert_eq!(temp_owner(".config.toml.tmp-123"), Some(123));
        assert_eq!(temp_owner("config.toml"), None);
        assert_eq!(temp_owner(".x.tmp-abc"), None);
    }
}

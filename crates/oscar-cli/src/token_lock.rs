//! One bot token, one gateway: two gateways (two profiles, or a profile
//! started twice) polling the same Telegram, Discord, Slack or Matrix token steal
//! each other's messages and answer twice. Before a platform starts, its
//! gateway takes a lock named after a hash of the token, in a folder every
//! profile of the user shares; a second gateway finds it taken and leaves
//! that platform off, saying which gateway has it.
//!
//! - The lock is the operating system's (`flock`): it ends with the process
//!   that holds it, even after a crash, so a stale file never blocks.
//! - The file's name is `<platform>-<first 16 hex digits of SHA-256 of
//!   the token>.lock`; it holds the holder's process id and Oscar home,
//!   never the token.
//! - The folder: `OSCAR_LOCK_DIR` when set, else `$XDG_STATE_HOME/oscar/
//!   locks` (`~/.local/state/oscar/locks`), shared by every profile, made
//!   private (0700).

use sha2::Digest;
use std::collections::HashMap;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Where the locks are, unless `OSCAR_LOCK_DIR` says otherwise.
pub fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("OSCAR_LOCK_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let state = std::env::var_os("XDG_STATE_HOME")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|d| !d.is_empty())
                .map(|h| PathBuf::from(h).join(".local").join("state"))
        })?;
    Some(state.join("oscar").join("locks"))
}

/// The lock file's name for `token` on `platform`: no part of the token.
pub fn file_name(platform: &str, token: &str) -> String {
    let digest = sha2::Sha256::digest(format!("oscar-token-lock\0{}", token.trim()).as_bytes());
    let hex: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
    format!("{platform}-{hex}.lock")
}

/// The locks this process holds, by path (kept until it ends).
fn held() -> &'static Mutex<HashMap<PathBuf, std::fs::File>> {
    static HELD: OnceLock<Mutex<HashMap<PathBuf, std::fs::File>>> = OnceLock::new();
    HELD.get_or_init(Default::default)
}

/// Take the lock for `token` on `platform` in `dir` for this process, whose
/// Oscar home is `home`. Already held by this process: fine. Held by
/// another: the error says by which gateway.
pub fn claim_in(dir: &Path, platform: &str, token: &str, home: &Path) -> Result<(), String> {
    let path = dir.join(file_name(platform, token));
    let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
    if held.contains_key(&path) {
        return Ok(());
    }
    create_private_dir(dir).map_err(|e| {
        format!(
            "{platform}: cannot make the lock folder {}: {e}",
            dir.display()
        )
    })?;
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|e| format!("{platform}: cannot open the lock {}: {e}", path.display()))?;
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            let mut holder = String::new();
            let _ = file.read_to_string(&mut holder);
            return Err(refusal(platform, &holder, &path));
        }
        Err(std::fs::TryLockError::Error(e)) => {
            return Err(format!("{platform}: cannot lock {}: {e}", path.display()));
        }
    }
    let note = format!("pid={}\nhome={}\n", std::process::id(), home.display());
    let _ = file.set_len(0);
    let _ = file.rewind();
    let _ = file.write_all(note.as_bytes());
    let _ = file.flush();
    held.insert(path, file);
    Ok(())
}

/// Take the lock in the shared folder (see [`default_dir`]). Without a
/// folder to use (no home), nothing is locked.
pub fn claim(platform: &str, token: &str, home: &Path) -> Result<(), String> {
    match default_dir() {
        Some(dir) => claim_in(&dir, platform, token, home),
        None => Ok(()),
    }
}

/// Give back a lock this process took with [`claim_in`] (nothing when it
/// holds none).
pub fn release_in(dir: &Path, platform: &str, token: &str) {
    let path = dir.join(file_name(platform, token));
    let mut held = held().lock().unwrap_or_else(|e| e.into_inner());
    // Closing the file ends the lock.
    held.remove(&path);
}

/// [`release_in`] in the shared folder.
pub fn release(platform: &str, token: &str) {
    if let Some(dir) = default_dir() {
        release_in(&dir, platform, token);
    }
}

/// The variable holding `platform`'s token.
pub fn token_var(platform: &str) -> Option<&'static str> {
    match platform {
        "telegram" => Some("TELEGRAM_BOT_TOKEN"),
        "discord" => Some("DISCORD_BOT_TOKEN"),
        // Slack hands each event to one of the app's Socket Mode
        // connections: two gateways on one app would each miss some.
        "slack" => Some("SLACK_APP_TOKEN"),
        "matrix" => Some("MATRIX_ACCESS_TOKEN"),
        _ => None,
    }
}

/// What the second gateway says.
fn refusal(platform: &str, holder: &str, path: &Path) -> String {
    let field = |name: &str| {
        holder
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name}=")))
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    };
    let who = match (field("home"), field("pid")) {
        (Some(home), Some(pid)) => format!("the gateway of {home} (pid {pid})"),
        (Some(home), None) => format!("the gateway of {home}"),
        (None, Some(pid)) => format!("another gateway (pid {pid})"),
        (None, None) => "another gateway".to_string(),
    };
    format!(
        "{platform}: this bot token is already in use by {who}; two gateways must not share a \
         token (they would steal each other's messages). Stop that gateway, or give this profile \
         its own bot token. (lock: {})",
        path.display()
    )
}

fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_released_lock_can_be_taken_again() {
        let dir = oscar_testkit::TempDir::new("oscar-lock-release");
        // Split so code scanners don't take the fake for a real token.
        let token = concat!("xap", "p-1-A1-1-releasetoken");
        claim_in(dir.path(), "slack", token, Path::new("/srv/a")).unwrap();
        // Another process would be refused now; this one gives it back.
        release_in(dir.path(), "slack", token);
        let path = dir.path().join(file_name("slack", token));
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(file.try_lock().is_ok(), "free after release");
        drop(file);
        release_in(dir.path(), "slack", "never-claimed");
    }

    #[test]
    fn the_file_name_hides_the_token() {
        let token = "123456:AAH-secret-token-value";
        let name = file_name("telegram", token);
        assert!(name.starts_with("telegram-") && name.ends_with(".lock"));
        assert!(
            !name.contains("123456") && !name.contains("secret"),
            "{name}"
        );
        assert_eq!(name, file_name("telegram", token), "stable");
        assert_ne!(name, file_name("telegram", "another-token"));
        assert_ne!(name, file_name("discord", token));
    }

    #[test]
    fn a_second_holder_is_refused_and_told_who_has_it() {
        let dir = oscar_testkit::TempDir::new("token-lock");
        let locks = dir.path().join("locks");
        let token = "999:secret-for-the-lock-test";
        claim_in(&locks, "telegram", token, Path::new("/srv/profile-a")).unwrap();
        // The same process again (a platform restarted): fine.
        claim_in(&locks, "telegram", token, Path::new("/srv/profile-a")).unwrap();
        let path = locks.join(file_name("telegram", token));
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("home=/srv/profile-a"), "{written}");
        assert!(!written.contains("secret"), "{written}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&locks).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        // Another gateway: a second open file description, as another
        // process would have.
        let other = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        assert!(matches!(
            other.try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));
        let message = refusal("telegram", &written, &path);
        assert!(message.contains("/srv/profile-a"), "{message}");
        assert!(message.contains("already in use"), "{message}");
        assert!(!message.contains("secret"), "{message}");

        // Another token is free.
        claim_in(
            &locks,
            "telegram",
            "another-token",
            Path::new("/srv/profile-b"),
        )
        .unwrap();
    }

    #[test]
    fn a_lock_held_elsewhere_refuses_the_platform() {
        let dir = oscar_testkit::TempDir::new("token-lock-held");
        let token = "777:held-by-someone-else";
        let path = dir.path().join(file_name("discord", token));
        std::fs::write(&path, "pid=4242\nhome=/srv/other\n").unwrap();
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        holder.try_lock().unwrap();
        let err = claim_in(dir.path(), "discord", token, Path::new("/srv/me")).unwrap_err();
        assert!(
            err.starts_with("discord: this bot token is already in use"),
            "{err}"
        );
        assert!(err.contains("/srv/other (pid 4242)"), "{err}");
        drop(holder);
        // Once the other one is gone, the lock is free.
        claim_in(dir.path(), "discord", token, Path::new("/srv/me")).unwrap();
    }
}

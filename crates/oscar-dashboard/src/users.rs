//! Dashboard users: names and Argon2id password hashes, for signing in to
//! the dashboard with a user name and password instead of the access key
//! (`oscar dashboard user add | remove | passwd | list`).
//!
//! The file is `dashboard-users.json` in Oscar's home, mode 0600. It holds
//! PHC strings (`$argon2id$v=19$…`: the salt and the parameters with the
//! hash), never a password. Checking a password takes the same time
//! whether or not the user exists.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The file, inside Oscar's home.
pub const FILE: &str = "dashboard-users.json";
/// Shortest password accepted.
pub const MIN_PASSWORD: usize = 12;
/// Longest password accepted (Argon2 takes any length; this keeps the
/// login form small).
pub const MAX_PASSWORD: usize = 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct User {
    pub name: String,
    /// The PHC string.
    pub hash: String,
    #[serde(default)]
    pub created: String,
    #[serde(default)]
    pub changed: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Users {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub users: Vec<User>,
}

/// A user name: 1 to 32 of a-z, 0-9, `.`, `_` and `-`, starting with a
/// letter or digit.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
}

/// Why a password is refused, if it is.
pub fn check_password(password: &str) -> Result<(), String> {
    let n = password.chars().count();
    if n < MIN_PASSWORD {
        return Err(format!(
            "a dashboard password has at least {MIN_PASSWORD} characters"
        ));
    }
    if n > MAX_PASSWORD {
        return Err(format!(
            "a dashboard password has at most {MAX_PASSWORD} characters"
        ));
    }
    if password.chars().any(char::is_control) {
        return Err("a dashboard password is one line of text".into());
    }
    Ok(())
}

/// The PHC string of `password` (Argon2id, default parameters, a random
/// salt).
pub fn hash_password(password: &str) -> Result<String, String> {
    use argon2::password_hash::PasswordHasher;
    argon2::Argon2::default()
        .hash_password(password.as_bytes())
        .map(|h| h.to_string())
        .map_err(|e| format!("could not hash the password: {e}"))
}

/// Whether `password` matches the PHC string `hash`.
pub fn verify_password(password: &str, hash: &str) -> bool {
    use argon2::password_hash::{PasswordVerifier, phc::PasswordHash};
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    argon2::Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

/// A hash no password matches, checked for unknown users so that a wrong
/// name takes as long as a wrong password.
fn decoy() -> &'static str {
    static DECOY: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    DECOY.get_or_init(|| {
        let mut random = [0u8; 24];
        let _ = getrandom::fill(&mut random);
        let word: String = random.iter().map(|b| format!("{b:02x}")).collect();
        hash_password(&word).unwrap_or_default()
    })
}

impl Users {
    pub fn path(home: &Path) -> PathBuf {
        home.join(FILE)
    }

    /// The users (none when the file does not exist).
    pub fn load(home: &Path) -> Result<Self, String> {
        let path = Self::path(home);
        match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Write the file: mode 0600 from the first byte, then renamed in place.
    pub fn save(&self, home: &Path) -> Result<(), String> {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let path = Self::path(home);
        std::fs::create_dir_all(home).map_err(|e| format!("{}: {e}", home.display()))?;
        let mut copy = self.clone();
        copy.version = 1;
        let text = serde_json::to_string_pretty(&copy).map_err(|e| e.to_string())?;
        let tmp = home.join(format!(".{FILE}.tmp-{}", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        file.write_all(text.as_bytes())
            .and_then(|_| file.sync_all())
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    pub fn get(&self, name: &str) -> Option<&User> {
        self.users.iter().find(|u| u.name == name)
    }

    /// Add a user, or with `replace` set the password of one.
    pub fn set(&mut self, name: &str, password: &str, replace: bool) -> Result<(), String> {
        if !valid_name(name) {
            return Err(format!(
                "`{name}` is not a user name: 1-32 of a-z, 0-9, '.', '_' and '-'"
            ));
        }
        check_password(password)?;
        let hash = hash_password(password)?;
        let now = chrono_now();
        match self.users.iter_mut().find(|u| u.name == name) {
            Some(_) if !replace => Err(format!(
                "user `{name}` exists; `oscar dashboard user passwd {name}` changes the password"
            )),
            Some(user) => {
                user.hash = hash;
                user.changed = now;
                Ok(())
            }
            None if replace => Err(format!("no dashboard user `{name}`")),
            None => {
                self.users.push(User {
                    name: name.to_string(),
                    hash,
                    created: now.clone(),
                    changed: now,
                });
                Ok(())
            }
        }
    }

    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.users.len();
        self.users.retain(|u| u.name != name);
        before != self.users.len()
    }

    /// Whether `name` and `password` belong together. An unknown name is
    /// checked against a decoy hash, so it costs the same time.
    pub fn verify(&self, name: &str, password: &str) -> bool {
        match self.get(name) {
            Some(user) => verify_password(password, &user.hash),
            None => {
                let _ = verify_password(password, decoy());
                false
            }
        }
    }
}

fn chrono_now() -> String {
    // Seconds since the epoch, as text: no date library in this crate.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    format!("{secs}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_hashed_with_argon2id_and_checked() {
        let hash = hash_password("correct horse battery").unwrap();
        assert!(hash.starts_with("$argon2id$"), "{hash}");
        assert!(!hash.contains("correct horse"));
        assert!(verify_password("correct horse battery", &hash));
        assert!(!verify_password("correct horse batterY", &hash));
        assert!(!verify_password("x", "not a phc string"));
        assert_ne!(
            hash,
            hash_password("correct horse battery").unwrap(),
            "salted"
        );
    }

    #[test]
    fn users_are_added_changed_removed_and_kept_private() {
        let home = oscar_testkit::TempDir::new("dash-users");
        let mut users = Users::load(&home).unwrap();
        assert!(users.users.is_empty());
        assert!(
            users
                .set("Bad Name", "long enough password", false)
                .is_err()
        );
        assert!(users.set("ana", "short", false).unwrap_err().contains("12"));
        users.set("ana", "long enough password", false).unwrap();
        assert!(users.set("ana", "another long password", false).is_err());
        assert!(users.set("bo", "another long password", true).is_err());
        users.set("ana", "another long password", true).unwrap();
        users.save(&home).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(Users::path(&home))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let text = std::fs::read_to_string(Users::path(&home)).unwrap();
        assert!(!text.contains("another long password"));
        let users = Users::load(&home).unwrap();
        assert!(users.verify("ana", "another long password"));
        assert!(!users.verify("ana", "long enough password"));
        assert!(!users.verify("nobody", "another long password"));
        let mut users = users;
        assert!(users.remove("ana"));
        assert!(!users.remove("ana"));
        let _ = std::fs::remove_dir_all(&home);
    }
}

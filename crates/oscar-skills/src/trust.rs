//! Trust for skill folders from outside Oscar's home: a project's
//! `.oscar/skills/` and the folders in `skill_dirs`.
//!
//! What a repository contains was written by someone else, and a skill is
//! instructions the model follows. So such a folder is used only after the
//! user trusts it, and the trust is for the folder *as it was*: the record
//! keeps the folder's path and a hash of its contents, and any change to
//! the files (a `git pull`) asks again. A folder the user declined is
//! remembered too, so they are not asked about it again until it changes.
//!
//! The records live in `$OSCAR_HOME/skill-trust.json`, which tools cannot
//! write: the model cannot trust a folder on the user's behalf.

use chrono::Utc;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const TRUST_FILE: &str = "skill-trust.json";

/// Files hashed per folder at most, and bytes; a folder past either is
/// not trusted (a skill folder that large is not a skill folder).
const MAX_FILES: usize = 5_000;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

/// Where a folder stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// Trusted as it is now.
    Trusted,
    /// Never decided.
    Unknown,
    /// Declined as it is now: not asked again until it changes.
    Declined,
    /// Trusted or declined before, but its files changed since.
    Changed,
    /// It could not be read or is too large to hash.
    Unreadable(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Record {
    hash: String,
    trusted: bool,
    at: String,
}

/// The trust records.
pub struct TrustStore {
    path: PathBuf,
}

impl TrustStore {
    pub fn new(home: &Path) -> Self {
        Self {
            path: home.join(TRUST_FILE),
        }
    }

    fn load(&self) -> BTreeMap<String, Record> {
        std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    fn save(&self, records: &BTreeMap<String, Record>) -> Result<(), String> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        let text = serde_json::to_string_pretty(records).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &self.path).map_err(|e| format!("{}: {e}", self.path.display()))
    }

    /// Where `dir` stands now.
    pub fn state(&self, dir: &Path) -> State {
        let (key, hash) = match (canonical(dir), folder_hash(dir)) {
            (Ok(key), Ok(hash)) => (key, hash),
            (Err(e), _) | (_, Err(e)) => return State::Unreadable(e),
        };
        match self.load().get(&key) {
            None => State::Unknown,
            Some(r) if r.hash != hash => State::Changed,
            Some(r) if r.trusted => State::Trusted,
            Some(_) => State::Declined,
        }
    }

    /// Record the user's decision about `dir` as it is now.
    pub fn decide(&self, dir: &Path, trusted: bool) -> Result<(), String> {
        let key = canonical(dir)?;
        let hash = folder_hash(dir)?;
        let mut records = self.load();
        records.insert(
            key,
            Record {
                hash,
                trusted,
                at: Utc::now().to_rfc3339(),
            },
        );
        self.save(&records)
    }

    /// Forget `dir` (it is asked about again). Whether it was known.
    pub fn forget(&self, dir: &Path) -> Result<bool, String> {
        let key = canonical(dir).unwrap_or_else(|_| dir.display().to_string());
        let mut records = self.load();
        let known = records.remove(&key).is_some();
        if known {
            self.save(&records)?;
        }
        Ok(known)
    }
}

fn canonical(dir: &Path) -> Result<String, String> {
    dir.canonicalize()
        .map(|p| p.display().to_string())
        .map_err(|e| format!("{}: {e}", dir.display()))
}

/// SHA-256 over every file in `dir` (relative path, then contents; symlinks
/// by where they point), in a stable order, skipping `.git`.
pub fn folder_hash(dir: &Path) -> Result<String, String> {
    let mut files: Vec<(String, PathBuf)> = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let entries =
            std::fs::read_dir(&current).map_err(|e| format!("{}: {e}", current.display()))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if entry.file_name() == ".git" {
                continue;
            }
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let rel = path
                .strip_prefix(dir)
                .map(|r| r.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            if kind.is_dir() {
                stack.push(path);
            } else {
                files.push((rel, path));
            }
            if files.len() > MAX_FILES {
                return Err(format!("{} has more than {MAX_FILES} files", dir.display()));
            }
        }
    }
    files.sort();
    let mut hasher = Sha256::new();
    let mut total = 0u64;
    for (rel, path) in files {
        hasher.update(rel.as_bytes());
        hasher.update([0u8]);
        let meta = std::fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            let target = std::fs::read_link(&path).map_err(|e| e.to_string())?;
            hasher.update(b"link:");
            hasher.update(target.to_string_lossy().as_bytes());
        } else {
            total += meta.len();
            if total > MAX_BYTES {
                return Err(format!("{} is larger than 64 MB", dir.display()));
            }
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            hasher.update((bytes.len() as u64).to_le_bytes());
            hasher.update(&bytes);
        }
        hasher.update([0u8]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_is_for_the_folder_as_it_was() {
        let root = oscar_testkit::TempDir::new("trust");
        let folder = root.join("repo/.oscar/skills");
        std::fs::create_dir_all(folder.join("deploy")).unwrap();
        std::fs::create_dir_all(folder.join(".git")).unwrap();
        std::fs::write(folder.join("deploy/SKILL.md"), "one").unwrap();
        let store = TrustStore::new(&root.join("home"));
        assert_eq!(store.state(&folder), State::Unknown);
        store.decide(&folder, true).unwrap();
        assert_eq!(store.state(&folder), State::Trusted);
        // `.git` does not count.
        std::fs::write(folder.join(".git/HEAD"), "x").unwrap();
        assert_eq!(store.state(&folder), State::Trusted);
        std::fs::write(folder.join("deploy/SKILL.md"), "two").unwrap();
        assert_eq!(store.state(&folder), State::Changed);
        store.decide(&folder, false).unwrap();
        assert_eq!(store.state(&folder), State::Declined);
        std::fs::write(folder.join("deploy/run.sh"), "echo").unwrap();
        assert_eq!(store.state(&folder), State::Changed, "a new file counts");
        assert!(store.forget(&folder).unwrap());
        assert_eq!(store.state(&folder), State::Unknown);
        assert!(matches!(
            store.state(&root.join("missing")),
            State::Unreadable(_)
        ));
        let _ = std::fs::remove_dir_all(&root);
    }
}

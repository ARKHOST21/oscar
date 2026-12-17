//! The change ledger: every automatic change to a skill, with a backup of
//! the skill as it was, so any one change can be rolled back.
//!
//! Who writes it: the curator (stale, archive, purge), the background
//! review and `/learn` when they apply a change directly, accepted
//! proposals, the agent's own `skill_manage` changes, and the user's
//! commands that move skills (`adopt`, `rollback`, `journey delete`).
//!
//! Where: `$OSCAR_HOME/skills/.ledger/changes.jsonl` (one change per line,
//! oldest first) and `.ledger/backups/<change>/` (a copy of the skill's
//! folder before the change). Tools cannot write there: it is inside
//! Oscar's home.
//!
//! Rolling a change back puts the skill back as the backup has it; the
//! state it replaces is backed up first, as a `rollback` change of its
//! own, so a rollback can be rolled back too.

use crate::{Library, SkillError, copy_dir, move_dir};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Backups kept at most; the oldest go first.
pub const MAX_BACKUPS: usize = 300;

/// One change to one skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Change {
    pub id: String,
    pub at: DateTime<Utc>,
    pub skill: String,
    /// `create`, `edit`, `patch`, `write_file`, `remove_file`, `delete`,
    /// `stale`, `archive`, `purge`, `adopt`, `accept`, `rollback`.
    pub action: String,
    /// `curator`, `review`, `learn`, `agent`, `user`.
    pub actor: String,
    /// The backup of the skill before the change (a folder name under
    /// `backups/`); `None` when there was nothing to back up (a new skill)
    /// or the change needs none (marking stale).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup: Option<String>,
    /// Where the skill was before the change: `live` or `archive`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    /// For a `rollback`: the change it undid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub undoes: Option<String>,
}

/// The ledger of one skill library.
pub struct Ledger {
    dir: PathBuf,
}

fn io(e: impl std::fmt::Display) -> SkillError {
    SkillError::Io(e.to_string())
}

/// A change id: time-ordered and unique within the process.
fn new_id() -> String {
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 1000;
    format!(
        "c{}-{:03}{}",
        Utc::now().format("%Y%m%d%H%M%S%3f"),
        n,
        std::process::id() % 1000
    )
}

impl Ledger {
    pub fn of(library: &Library) -> Self {
        Self {
            dir: library.root().join(".ledger"),
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file(&self) -> PathBuf {
        self.dir.join("changes.jsonl")
    }

    fn backups(&self) -> PathBuf {
        self.dir.join("backups")
    }

    /// Where `name` is now: its live folder, or its folder in the archive.
    fn locate(library: &Library, name: &str) -> Option<(PathBuf, &'static str)> {
        let live = library.skill_dir(name);
        if live.join("SKILL.md").is_file() {
            return Some((live, "live"));
        }
        let archived = library.root().join(".archive").join(name);
        archived.is_dir().then_some((archived, "archive"))
    }

    /// Start a change: back the skill up as it is now (when it exists).
    /// Nothing is written to the ledger until [`Ledger::commit`].
    pub fn begin(
        &self,
        library: &Library,
        skill: &str,
        action: &str,
        actor: &str,
        note: &str,
    ) -> Result<Change, SkillError> {
        match Self::locate(library, skill).filter(|_| action != "stale") {
            Some((dir, from)) => self.begin_at(&dir, from, skill, action, actor, note),
            None => Ok(Change {
                id: new_id(),
                at: Utc::now(),
                skill: skill.to_string(),
                action: action.to_string(),
                actor: actor.to_string(),
                backup: None,
                from: None,
                note: note.to_string(),
                undoes: None,
            }),
        }
    }

    /// [`Ledger::begin`] for the notes on `skill` (see [`crate::notes`]):
    /// their folder is backed up when they exist, and the change is marked
    /// as a notes change (`from: notes`), which a rollback restores as notes.
    pub fn begin_notes(
        &self,
        library: &Library,
        skill: &str,
        action: &str,
        actor: &str,
        note: &str,
    ) -> Result<Change, SkillError> {
        let dir = library.notes_dir(skill);
        if dir.join(crate::notes::NOTES_FILE).is_file() {
            return self.begin_at(&dir, "notes", skill, action, actor, note);
        }
        Ok(Change {
            id: new_id(),
            at: Utc::now(),
            skill: skill.to_string(),
            action: action.to_string(),
            actor: actor.to_string(),
            backup: None,
            from: Some("notes".into()),
            note: note.to_string(),
            undoes: None,
        })
    }

    /// [`Ledger::begin`] backing up `dir` (`from`: `live` or `archive`).
    pub fn begin_at(
        &self,
        dir: &Path,
        from: &str,
        skill: &str,
        action: &str,
        actor: &str,
        note: &str,
    ) -> Result<Change, SkillError> {
        let id = new_id();
        copy_dir(dir, &self.backups().join(&id)).map_err(io)?;
        Ok(Change {
            id: id.clone(),
            at: Utc::now(),
            skill: skill.to_string(),
            action: action.to_string(),
            actor: actor.to_string(),
            backup: Some(id),
            from: Some(from.to_string()),
            note: note.to_string(),
            undoes: None,
        })
    }

    /// Record a change (after it was made).
    pub fn commit(&self, change: &Change) -> Result<(), SkillError> {
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        let line = serde_json::to_string(change).map_err(|e| SkillError::Parse(e.to_string()))?;
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.file())
            .map_err(io)?;
        // One write for the whole line, so writers never splice lines.
        file.write_all(format!("{line}\n").as_bytes()).map_err(io)?;
        self.prune();
        Ok(())
    }

    /// A change that failed: its backup goes again.
    pub fn abandon(&self, change: &Change) {
        if let Some(backup) = &change.backup {
            let _ = std::fs::remove_dir_all(self.backups().join(backup));
        }
    }

    /// Back up, make the change with `apply`, record it. The ledger is
    /// telemetry: when the backup cannot be made the change still goes
    /// ahead, unrecorded (and the error is returned beside the result).
    pub fn track<T>(
        &self,
        library: &Library,
        skill: &str,
        action: &str,
        actor: &str,
        note: &str,
        apply: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let change = self.begin(library, skill, action, actor, note).ok();
        match apply() {
            Ok(value) => {
                if let Some(change) = &change {
                    let _ = self.commit(change);
                }
                Ok(value)
            }
            Err(e) => {
                if let Some(change) = &change {
                    self.abandon(change);
                }
                Err(e)
            }
        }
    }

    /// Every change, oldest first; with `skill`, that skill's only.
    pub fn history(&self, skill: Option<&str>) -> Vec<Change> {
        let Ok(text) = std::fs::read_to_string(self.file()) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| serde_json::from_str::<Change>(l).ok())
            .filter(|c| skill.is_none_or(|s| c.skill == s))
            .collect()
    }

    /// Changes already undone by a rollback.
    fn undone(&self) -> Vec<String> {
        self.history(None)
            .into_iter()
            .filter_map(|c| c.undoes)
            .collect()
    }

    /// The change `rollback` would undo for `skill`: `id`, or the newest one
    /// not undone yet (rollbacks themselves are not picked by default).
    pub fn target(&self, skill: &str, id: Option<&str>) -> Result<Change, SkillError> {
        let history = self.history(Some(skill));
        if history.is_empty() {
            return Err(SkillError::NotFound(format!(
                "{skill} (no recorded changes)"
            )));
        }
        match id {
            Some(id) => history
                .into_iter()
                .find(|c| c.id == id || c.id.ends_with(id))
                .ok_or_else(|| SkillError::NotFound(format!("change {id} of {skill}"))),
            None => {
                let undone = self.undone();
                history
                    .into_iter()
                    .rev()
                    .find(|c| c.action != "rollback" && !undone.contains(&c.id))
                    .ok_or_else(|| {
                        SkillError::NotFound(format!(
                            "{skill}: every recorded change is rolled back already"
                        ))
                    })
            }
        }
    }

    /// Undo one change of `skill` (`id`, or the newest not undone). The
    /// state it replaces is backed up first as a `rollback` change. Says
    /// what was done.
    pub fn rollback(
        &self,
        library: &Library,
        skill: &str,
        id: Option<&str>,
    ) -> Result<String, SkillError> {
        let target = self.target(skill, id)?;
        let what = format!("undid {} {}", target.action, target.id);
        // Undoing a notes change backs the notes up, not the skill, under
        // their lock from the backup to the restore (see `Library::notes_lock`).
        let notes = target.from.as_deref() == Some("notes");
        let _lock = if notes {
            Some(library.notes_lock(skill)?)
        } else {
            None
        };
        let mut undo = if notes {
            self.begin_notes(library, skill, "rollback", "user", &what)?
        } else {
            self.begin(library, skill, "rollback", "user", &what)?
        };
        undo.undoes = Some(target.id.clone());
        let result = self.restore(library, &target);
        match result {
            Ok(what) => {
                self.commit(&undo)?;
                Ok(what)
            }
            Err(e) => {
                self.abandon(&undo);
                Err(e)
            }
        }
    }

    /// Put the notes on a skill back as `change` found them: its backup,
    /// or none at all when there were none before it.
    fn restore_notes(&self, library: &Library, change: &Change) -> Result<String, SkillError> {
        // Under the notes' lock, taken by `rollback`.
        let name = &change.skill;
        let dir = library.notes_dir(name);
        match &change.backup {
            Some(backup) => {
                let saved = self.backups().join(backup);
                if !saved.join(crate::notes::NOTES_FILE).is_file() {
                    return Err(SkillError::NotFound(format!(
                        "the backup of the notes on {name} for {} (pruned?)",
                        change.id
                    )));
                }
                if dir.exists() {
                    std::fs::remove_dir_all(&dir).map_err(io)?;
                }
                copy_dir(&saved, &dir).map_err(io)?;
                Ok(format!(
                    "the notes on {name} are back as they were before that change"
                ))
            }
            None => {
                if dir.exists() {
                    std::fs::remove_dir_all(&dir).map_err(io)?;
                }
                Ok(format!(
                    "{name} had no notes before that change; it has none now"
                ))
            }
        }
    }

    fn restore(&self, library: &Library, change: &Change) -> Result<String, SkillError> {
        if change.from.as_deref() == Some("notes") {
            return self.restore_notes(library, change);
        }
        let name = &change.skill;
        let live = library.skill_dir(name);
        let archive_root = library.root().join(".archive");
        let archived = archive_root.join(name);
        match (change.action.as_str(), &change.backup) {
            ("stale", _) => {
                library.set_stale(name, false)?;
                Ok(format!("{name} is no longer marked stale"))
            }
            // A new skill: nothing was there before it, so it goes to the
            // archive (never deleted).
            (_, None) => {
                if !live.join("SKILL.md").is_file() {
                    return Err(SkillError::NotFound(name.clone()));
                }
                if archived.exists() {
                    let stamp = Utc::now().format("%Y%m%d%H%M%S");
                    move_dir(&archived, &archive_root.join(format!("{name}.{stamp}")))
                        .map_err(io)?;
                }
                library.archive(name)?;
                Ok(format!(
                    "{name} did not exist before that change; it is in the archive now"
                ))
            }
            (_, Some(backup)) => {
                let saved = self.backups().join(backup);
                if !saved.join("SKILL.md").is_file() {
                    return Err(SkillError::NotFound(format!(
                        "the backup of {name} for {} (pruned?)",
                        change.id
                    )));
                }
                let into_archive = change.from.as_deref() == Some("archive");
                let target = if into_archive { &archived } else { &live };
                // What is there now is in the rollback's own backup.
                let set_aside = |dir: &Path| -> Result<(), SkillError> {
                    if dir.exists() {
                        std::fs::remove_dir_all(dir).map_err(io)?;
                    }
                    Ok(())
                };
                set_aside(target)?;
                // The skill is in one place: the copy on the other side
                // (live or archived) goes when it is the same skill.
                let other = if into_archive { &live } else { &archived };
                if other.join("SKILL.md").is_file() {
                    let current = std::fs::read(other.join("SKILL.md")).ok();
                    let wanted = std::fs::read(saved.join("SKILL.md")).ok();
                    if current == wanted || into_archive {
                        set_aside(other)?;
                    }
                }
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent).map_err(io)?;
                }
                copy_dir(&saved, target).map_err(io)?;
                if !into_archive {
                    let _ = library.set_stale(name, false);
                }
                Ok(format!(
                    "{name} is back as it was before {} {} ({})",
                    change.action,
                    change.id,
                    if into_archive {
                        "in the archive"
                    } else {
                        "in use"
                    }
                ))
            }
        }
    }

    /// Keep at most [`MAX_BACKUPS`] backups (the oldest go).
    fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(self.backups()) else {
            return;
        };
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        if names.len() <= MAX_BACKUPS {
            return;
        }
        names.sort();
        for name in &names[..names.len() - MAX_BACKUPS] {
            let _ = std::fs::remove_dir_all(self.backups().join(name));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, name: &str, body: &str) {
        let dir = root.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: Does one thing.\nauthor: Oscar\nmetadata:\n  oscar:\n    created_by: agent\n---\n{body}\n"
            ),
        )
        .unwrap();
    }

    fn temp(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("ledger-{tag}"))
    }

    #[test]
    fn an_edit_is_backed_up_and_rolled_back_and_the_rollback_too() {
        let root = temp("edit");
        let lib = Library::new(&root);
        write(&root, "deploy", "## When to Use\n\nfirst");
        let ledger = Ledger::of(&lib);
        ledger
            .track(&lib, "deploy", "edit", "review", "", || {
                write(&root, "deploy", "## When to Use\n\nsecond");
                Ok(())
            })
            .unwrap();
        assert_eq!(ledger.history(Some("deploy")).len(), 1);
        let said = ledger.rollback(&lib, "deploy", None).unwrap();
        assert!(said.contains("back as it was"), "{said}");
        let text = std::fs::read_to_string(root.join("deploy/SKILL.md")).unwrap();
        assert!(text.contains("first") && !text.contains("second"), "{text}");
        // The rollback is a change of its own: undo it and the edit is back.
        let undo = ledger.history(Some("deploy")).pop().unwrap();
        assert_eq!(undo.action, "rollback");
        ledger.rollback(&lib, "deploy", Some(&undo.id)).unwrap();
        let text = std::fs::read_to_string(root.join("deploy/SKILL.md")).unwrap();
        assert!(text.contains("second"), "{text}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_archive_and_a_creation_roll_back() {
        let root = temp("archive");
        let lib = Library::new(&root);
        write(&root, "old", "## When to Use\n\nold");
        let ledger = Ledger::of(&lib);
        ledger
            .track(&lib, "old", "archive", "curator", "", || {
                lib.archive("old").map(|_| ()).map_err(|e| e.to_string())
            })
            .unwrap();
        assert!(!root.join("old").exists());
        ledger.rollback(&lib, "old", None).unwrap();
        assert!(root.join("old/SKILL.md").is_file());
        assert!(!root.join(".archive/old").exists(), "not left twice");

        ledger
            .track(&lib, "fresh", "create", "learn", "", || {
                write(&root, "fresh", "## When to Use\n\nnew");
                Ok(())
            })
            .unwrap();
        assert!(ledger.history(Some("fresh"))[0].backup.is_none());
        ledger.rollback(&lib, "fresh", None).unwrap();
        assert!(!root.join("fresh").exists());
        assert!(
            root.join(".archive/fresh/SKILL.md").is_file(),
            "never deleted"
        );
        assert!(ledger.rollback(&lib, "nothing", None).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }
}

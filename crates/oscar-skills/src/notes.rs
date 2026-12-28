//! Local notes on a skill that ships with Oscar or a plugin: what Oscar
//! learned about it here, approved by the user, kept apart from the skill's
//! own text, so the skill still takes every update of its own. (A project's
//! or an extra folder's skills are only unique within their folder, so they
//! take no notes kept by name.)
//!
//! Where: `$OSCAR_HOME/skills/.notes/<skill>/NOTES.md`: a frontmatter with
//! the skill's name and the fingerprint of the skill's text the notes were
//! last checked against (`base`), then the notes in Markdown. Whatever loads
//! the skill gets them under "Local notes" ([`Library::with_notes`]); when
//! the skill's text changed since, they say so, until the user checks them
//! ([`Library::check_notes`]) or clears them ([`Library::clear_notes`]), or
//! accepts what a comparison with the new text proposed
//! ([`Library::revise_notes`]): the first conversation that reads the skill
//! after an update has the review model compare the notes with it, part by
//! part ([`blocks`]), once per version ([`Library::mark_compared`]).
//!
//! Every change is in the skill ledger as a notes change (`from: notes`),
//! so `oscar skills history <skill>` shows it and `oscar skills rollback
//! <skill>` undoes it.

use crate::ledger::Ledger;
use crate::{Library, Origin, Skill, SkillError};
use std::path::PathBuf;

/// The notes' file in their folder.
pub const NOTES_FILE: &str = "NOTES.md";

/// The notes kept on one skill.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notes {
    pub skill: String,
    /// The fingerprint ([`fingerprint`]) of the skill's text they were
    /// last checked against.
    pub base: String,
    /// The fingerprint of the skill's text Oscar last compared them with
    /// after an update (empty: none), so it compares them once per version.
    pub compared: String,
    /// The notes, Markdown.
    pub text: String,
}

/// The fingerprint of a skill's text: its version and a hash of its body,
/// so a change that keeps the version shows too.
pub fn fingerprint(skill: &Skill) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in skill.body.trim().as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{}/{:08x}", skill.version, hash & 0xffff_ffff)
}

/// Whether notes may be kept on `skill`: one that ships with Oscar or a
/// plugin (one of that name per install), named so the name can be their
/// folder (a plugin's skill only has to parse, so `pdf_tools` can occur).
/// The user's own skills take the lesson in their text instead; a
/// project's are unique only in its folder.
pub fn takes_notes(skill: &Skill) -> bool {
    skill.origin == Origin::Bundled && valid(&skill.name)
}

/// A skill name safe as a folder name: lowercase letters, digits, hyphens.
fn valid(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
}

fn io(e: impl std::fmt::Display) -> SkillError {
    SkillError::Io(e.to_string())
}

fn render(notes: &Notes) -> String {
    let compared = if notes.compared.is_empty() {
        String::new()
    } else {
        format!("compared: {}\n", notes.compared)
    };
    format!(
        "---\nskill: {}\nbase: {}\n{compared}---\n\n{}\n",
        notes.skill,
        notes.base,
        notes.text.trim()
    )
}

fn parse(text: &str) -> Option<Notes> {
    // A file saved with Windows line endings reads the same.
    let text = text.replace("\r\n", "\n");
    let rest = text.strip_prefix("---\n")?;
    let (front, body) = rest.split_once("\n---\n")?;
    let field = |key: &str| {
        front.lines().find_map(|l| {
            l.strip_prefix(key)
                .and_then(|v| v.strip_prefix(':'))
                .map(|v| v.trim().to_string())
        })
    };
    Some(Notes {
        skill: field("skill")?,
        base: field("base").unwrap_or_default(),
        compared: field("compared").unwrap_or_default(),
        text: body.trim().to_string(),
    })
}

/// One block of notes as a comparison reads them: a heading, or a part (a
/// paragraph, or one item of a list at the left margin with what is
/// indented under it; a fenced block stays whole).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    /// A blank line stood before it (else a line break; nothing before
    /// the first).
    pub blank_before: bool,
    pub text: String,
    /// A heading's level (its number of `#`); 0 for a part.
    pub heading: usize,
}

/// A Markdown heading's level (0: not a heading).
fn heading_level(line: &str) -> usize {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return 0;
    }
    let rest = &line[indent..];
    let hashes = rest.len() - rest.trim_start_matches('#').len();
    let after = &rest[hashes..];
    if (1..=6).contains(&hashes) && (after.is_empty() || after.starts_with([' ', '\t'])) {
        hashes
    } else {
        0
    }
}

/// Whether `line` starts an item of a list at the left margin (`- `, `* `,
/// `+ `, `1. `, `1) `).
fn starts_item(line: &str) -> bool {
    if ["- ", "* ", "+ "].iter().any(|m| line.starts_with(m)) {
        return true;
    }
    let digits = line.len() - line.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    (1..=9).contains(&digits)
        && (line[digits..].starts_with(". ") || line[digits..].starts_with(") "))
}

/// The marker of a code fence `line` opens (three or more backticks or
/// tildes; not one closed on the same line).
fn opens_fence(line: &str) -> Option<String> {
    let t = line.trim_start();
    ['`', '~'].into_iter().find_map(|ch| {
        let n = t.len() - t.trim_start_matches(ch).len();
        let marker = ch.to_string().repeat(n);
        (n >= 3 && !t[n..].contains(&marker)).then_some(marker)
    })
}

/// The notes in blocks (see [`Block`]), in order.
pub fn blocks(text: &str) -> Vec<Block> {
    let mut out: Vec<Block> = Vec::new();
    let mut current: Option<Block> = None;
    let mut blank = false;
    let mut fence: Option<String> = None;
    for line in text.lines() {
        if let Some(marker) = &fence {
            if let Some(block) = current.as_mut() {
                block.text.push('\n');
                block.text.push_str(line);
            }
            let t = line.trim();
            if t.starts_with(marker.as_str()) && t.chars().all(|c| marker.starts_with(c)) {
                fence = None;
            }
            continue;
        }
        if line.trim().is_empty() {
            out.extend(current.take());
            blank = true;
            continue;
        }
        let level = heading_level(line);
        // An item's indented text after a blank line is still the item's.
        let indented = line.starts_with("  ") || line.starts_with('\t');
        if current.is_none()
            && level == 0
            && indented
            && out
                .last()
                .is_some_and(|b| b.heading == 0 && starts_item(b.text.lines().next().unwrap_or("")))
            && let Some(mut block) = out.pop()
        {
            block.text.push_str("\n\n");
            block.text.push_str(line);
            current = Some(block);
            blank = false;
            fence = opens_fence(line);
            continue;
        }
        let starts = match &current {
            None => true,
            Some(block) => level > 0 || block.heading > 0 || starts_item(line),
        };
        if starts {
            out.extend(current.take());
            current = Some(Block {
                blank_before: blank,
                text: line.to_string(),
                heading: level,
            });
        } else if let Some(block) = current.as_mut() {
            block.text.push('\n');
            block.text.push_str(line);
        }
        blank = false;
        if level == 0 {
            fence = opens_fence(line);
        }
    }
    out.extend(current);
    out
}

/// Which of `blocks` stay when the parts numbered `drop` go (numbered from
/// 1, headings not counted, as [`numbered`] shows them): a heading stays
/// while a part under it does (or when none was ever under it).
pub fn keep_blocks(blocks: &[Block], drop: &[usize]) -> Vec<bool> {
    let mut keep = vec![true; blocks.len()];
    let mut n = 0;
    for (i, block) in blocks.iter().enumerate() {
        if block.heading == 0 {
            n += 1;
            keep[i] = !drop.contains(&n);
        }
    }
    for (i, block) in blocks.iter().enumerate() {
        if block.heading == 0 {
            continue;
        }
        // Its section: to the next heading of its level or above.
        let parts: Vec<usize> = (i + 1..blocks.len())
            .take_while(|&j| blocks[j].heading == 0 || blocks[j].heading > block.heading)
            .filter(|&j| blocks[j].heading == 0)
            .collect();
        keep[i] = parts.is_empty() || parts.iter().any(|&j| keep[j]);
    }
    keep
}

/// Whether `text` already says `part` (trimmed), as whole lines: one that is
/// only the start of a longer line there may say something else.
pub fn holds(text: &str, part: &str) -> bool {
    let part = part.trim();
    part.is_empty()
        || text.match_indices(part).any(|(at, _)| {
            let before = text[..at].rsplit('\n').next().unwrap_or("");
            let after = text[at + part.len()..].split('\n').next().unwrap_or("");
            before.trim().is_empty() && after.trim().is_empty()
        })
}

/// The blocks that stay, joined as they stood (a blank line where one
/// stood before them or before a block that went between).
pub fn join_blocks(blocks: &[Block], keep: &[bool]) -> String {
    let mut out = String::new();
    let mut blank = false;
    for (block, &kept) in blocks.iter().zip(keep) {
        blank |= block.blank_before;
        if !kept {
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank { "\n\n" } else { "\n" });
        }
        out.push_str(&block.text);
        blank = false;
    }
    out
}

/// The notes as a comparison reads them: each part numbered `[n]` from 1,
/// headings as they stand; and how many parts there are.
pub fn numbered(blocks: &[Block]) -> (String, usize) {
    let mut out = String::new();
    let mut n = 0;
    for block in blocks {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        if block.heading == 0 {
            n += 1;
            out.push_str(&format!("[{n}] {}", block.text));
        } else {
            out.push_str(&block.text);
        }
    }
    (out, n)
}

impl Library {
    /// The folder of `name`'s notes (it may not exist).
    pub fn notes_dir(&self, name: &str) -> PathBuf {
        self.root().join(".notes").join(name)
    }

    /// Held while one writer changes `name`'s notes: each change reads,
    /// changes and writes them under it, so two writers at once (two
    /// admins, an accept and the comparison, the gateway and a shell) never
    /// lose each other's change. A lock file beside the notes' folder, so
    /// the folder (copied into the ledger) never holds it; released when
    /// the file is dropped.
    pub(crate) fn notes_lock(&self, name: &str) -> Result<std::fs::File, SkillError> {
        if !valid(name) {
            return Err(SkillError::NotFound(name.to_string()));
        }
        let parent = self.root().join(".notes");
        std::fs::create_dir_all(&parent).map_err(io)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(parent.join(format!(".{name}.lock")))
            .map_err(io)?;
        file.lock().map_err(io)?;
        Ok(file)
    }

    /// Write `notes` for `name` in one step (a temporary file beside the
    /// folder, renamed into place), so a reader or a ledger copy never
    /// sees half of them.
    fn write_notes(&self, name: &str, notes: &Notes) -> std::io::Result<()> {
        let parent = self.root().join(".notes");
        let dir = parent.join(name);
        std::fs::create_dir_all(&dir)?;
        let tmp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
        std::fs::write(&tmp, render(notes))?;
        std::fs::rename(&tmp, dir.join(NOTES_FILE))
    }

    /// The notes kept on `name`, if any.
    pub fn notes(&self, name: &str) -> Option<Notes> {
        if !valid(name) {
            return None;
        }
        let text = std::fs::read_to_string(self.notes_dir(name).join(NOTES_FILE)).ok()?;
        parse(&text).filter(|n| !n.text.is_empty())
    }

    /// The skills that have notes, sorted (one no longer installed too).
    pub fn noted(&self) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir(self.root().join(".notes")) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| self.notes(n).is_some())
            .collect();
        names.sort();
        names
    }

    /// Whether `skill`'s notes were checked against an earlier text of it
    /// (`false` when it has none, or takes none).
    pub fn notes_stale(&self, skill: &Skill) -> bool {
        takes_notes(skill)
            && self
                .notes(&skill.name)
                .is_some_and(|n| n.base != fingerprint(skill))
    }

    /// The "Local notes" section for `skill`, when it takes notes and has
    /// some: their lead (saying when the skill changed since they were
    /// checked), then the notes.
    pub fn notes_section(&self, skill: &Skill) -> Option<String> {
        if !takes_notes(skill) {
            return None;
        }
        let notes = self.notes(&skill.name)?;
        let lead = if notes.base == fingerprint(skill) {
            "Kept on this machine beside the skill: what earlier work here added to it, \
             approved by the user. Where they differ from the text above, they hold."
        } else {
            "Kept on this machine beside the skill, and written for an earlier version of it: \
             check that they still hold before you rely on them."
        };
        Some(format!(
            "## Local notes\n\n{lead}\n\n{}\n",
            notes.text.trim()
        ))
    }

    /// `skill` with its notes under its own text: what loads a skill into
    /// a conversation gives this. Only a skill that takes notes gets them
    /// (a skill of the user's that took the name gets none).
    pub fn with_notes(&self, mut skill: Skill) -> Skill {
        if let Some(section) = self.notes_section(&skill) {
            skill.body = format!("{}\n\n{section}", skill.body.trim_end());
        }
        skill
    }

    /// Add `text` to the notes on `name` (a skill that takes notes), as
    /// written against the skill text `base` (see [`Library::change_notes`]).
    pub fn add_notes(
        &self,
        name: &str,
        text: &str,
        base: &str,
        actor: &str,
        note: &str,
    ) -> Result<PathBuf, SkillError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(SkillError::Lint("the notes are empty".into()));
        }
        self.change_notes(name, base, actor, note, |kept| {
            Ok(if holds(kept, text) {
                kept.to_string()
            } else {
                crate::sections::add(kept, text)
            })
        })
    }

    /// Change the notes on `name` (a skill that takes notes) into what
    /// `change` makes of them (empty: there are none yet), as written
    /// against the skill text `base`: a new file gets that base, a file
    /// already there keeps its own (notes that need a check still say so).
    /// In the ledger as a notes change by `actor`; nothing is written when
    /// they stay the same.
    pub fn change_notes(
        &self,
        name: &str,
        base: &str,
        actor: &str,
        note: &str,
        change: impl FnOnce(&str) -> Result<String, String>,
    ) -> Result<PathBuf, SkillError> {
        if !valid(name) {
            return Err(SkillError::NotFound(name.to_string()));
        }
        let skill = self.get(name)?;
        if !takes_notes(&skill) {
            return Err(SkillError::Lint(format!(
                "{name} is a skill of yours: change its text instead (notes are for skills \
                 Oscar does not change)"
            )));
        }
        if self.is_locked(name) {
            return Err(SkillError::Lint(format!(
                "{name} is locked: nothing is added to it"
            )));
        }
        let _lock = self.notes_lock(name)?;
        let kept = self.notes(name);
        let was = kept.as_ref().map_or("", |k| k.text.trim());
        let text = change(was).map_err(SkillError::Lint)?.trim().to_string();
        if text == was || text.is_empty() {
            return Ok(self.notes_dir(name).join(NOTES_FILE));
        }
        let ledger = Ledger::of(self);
        let entry = ledger.begin_notes(self, name, "notes", actor, note)?;
        let notes = match kept {
            Some(mut old) => {
                old.text = text;
                // Written against an earlier text of the skill: the notes as
                // a whole want a check again, and a comparison with the
                // skill's text now, which this part has not had.
                let current = fingerprint(&skill);
                if old.base == current && base != current {
                    old.base = base.to_string();
                    old.compared.clear();
                }
                old
            }
            None => Notes {
                skill: name.to_string(),
                base: base.to_string(),
                text,
                ..Notes::default()
            },
        };
        match self.write_notes(name, &notes) {
            Ok(()) => {
                ledger.commit(&entry)?;
                Ok(self.notes_dir(name).join(NOTES_FILE))
            }
            Err(e) => {
                ledger.abandon(&entry);
                Err(io(e))
            }
        }
    }

    /// Mark the notes on `name` as checked against the skill's text as it
    /// is now. `false` when there are none; refused when they do not load
    /// (a skill of the user's or a folder's has the name).
    pub fn check_notes(&self, name: &str, actor: &str) -> Result<bool, SkillError> {
        if self.notes(name).is_none() {
            return Ok(false);
        }
        let skill = self.get(name)?;
        if !takes_notes(&skill) {
            return Err(SkillError::Lint(format!(
                "the notes on {name} do not load now (a skill of yours or another folder's has \
                 the name), so there is no text to check them against"
            )));
        }
        let _lock = self.notes_lock(name)?;
        let Some(mut notes) = self.notes(name) else {
            return Ok(false);
        };
        let ledger = Ledger::of(self);
        let change = ledger.begin_notes(self, name, "notes-checked", actor, "")?;
        notes.base = fingerprint(&skill);
        match self.write_notes(name, &notes) {
            Ok(()) => {
                ledger.commit(&change)?;
                Ok(true)
            }
            Err(e) => {
                ledger.abandon(&change);
                Err(io(e))
            }
        }
    }

    /// Whether an update overtook `skill`'s notes: written for an earlier
    /// text of it, and not compared with this one yet (see
    /// [`Library::mark_compared`]).
    pub fn notes_overtaken(&self, skill: &Skill) -> bool {
        let now = fingerprint(skill);
        takes_notes(skill)
            && self
                .notes(&skill.name)
                .is_some_and(|n| n.base != now && n.compared != now)
    }

    /// Note that the notes on `name` were compared with the skill's text
    /// `fingerprint`, so they are not compared with it again (an empty one
    /// forgets it). The notes themselves do not change: not in the ledger.
    /// `false` when there are none.
    pub fn mark_compared(&self, name: &str, fingerprint: &str) -> Result<bool, SkillError> {
        if self.notes(name).is_none() {
            return Ok(false);
        }
        let _lock = self.notes_lock(name)?;
        let Some(mut notes) = self.notes(name) else {
            return Ok(false);
        };
        notes.compared = fingerprint.to_string();
        self.write_notes(name, &notes).map_err(io)?;
        Ok(true)
    }

    /// Replace the notes on `name`, which must still read `was`, with
    /// `text`: what of them still adds to the skill's text `base` (they
    /// count as checked against it); remove them when `text` is empty.
    /// Notes added at their end since (a lesson accepted meanwhile) stay
    /// after `text`, and the notes are compared again later, as that part
    /// was not; notes that changed otherwise are left as they are and
    /// compared again later. In the ledger as a notes change
    /// by `actor`: `oscar skills rollback <name>` brings the old ones back.
    /// The path of the notes (their folder when removed).
    pub fn revise_notes(
        &self,
        name: &str,
        text: &str,
        base: &str,
        was: &str,
        actor: &str,
        note: &str,
    ) -> Result<PathBuf, SkillError> {
        if !valid(name) {
            return Err(SkillError::NotFound(name.to_string()));
        }
        let skill = self.get(name)?;
        if !takes_notes(&skill) {
            return Err(SkillError::Lint(format!(
                "{name} is not a bundled skill now: its notes do not load"
            )));
        }
        if self.is_locked(name) {
            return Err(SkillError::Lint(format!(
                "{name} is locked: nothing is changed on it"
            )));
        }
        let _lock = self.notes_lock(name)?;
        let Some(mut notes) = self.notes(name) else {
            return Err(SkillError::Lint(format!("{name} has no local notes")));
        };
        // Checked under the lock: nothing can land between this and the write.
        // Notes added at their end since (a lesson accepted meanwhile) stay
        // after what the comparison keeps; any other change refuses it.
        let now = notes.text.trim();
        let was = was.trim();
        let added = match now.strip_prefix(was) {
            Some("") => None,
            Some(rest) if rest.starts_with('\n') => Some(rest.trim().to_string()),
            _ => {
                notes.compared.clear();
                let _ = self.write_notes(name, &notes);
                return Err(SkillError::Lint(format!(
                    "the notes on '{name}' changed since this proposal was made; `oscar skills \
                     notes {name}` shows them as they are (they are compared again the next time \
                     the skill is read)"
                )));
            }
        };
        let text = match (text.trim(), &added) {
            (kept, None) => kept.to_string(),
            ("", Some(added)) => added.clone(),
            (kept, Some(added)) => format!("{kept}\n\n{added}"),
        };
        let dir = self.notes_dir(name);
        let action = if text.is_empty() {
            "notes-clear"
        } else {
            "notes-trim"
        };
        let ledger = Ledger::of(self);
        let change = ledger.begin_notes(self, name, action, actor, note)?;
        let done = if text.is_empty() {
            std::fs::remove_dir_all(&dir)
        } else {
            notes.text = text.clone();
            if added.is_none() {
                notes.base = base.to_string();
            } else {
                // What was added since was not compared with this version:
                // the notes are compared again the next time it is read.
                notes.compared.clear();
            }
            self.write_notes(name, &notes)
        };
        match done {
            Ok(()) => {
                ledger.commit(&change)?;
                Ok(if text.is_empty() {
                    dir
                } else {
                    dir.join(NOTES_FILE)
                })
            }
            Err(e) => {
                ledger.abandon(&change);
                Err(io(e))
            }
        }
    }

    /// Remove the notes on `name` (the ledger keeps a copy: `oscar skills
    /// rollback <name>` brings them back). `false` when there were none.
    pub fn clear_notes(&self, name: &str, actor: &str) -> Result<bool, SkillError> {
        if !valid(name) || !self.notes_dir(name).exists() {
            return Ok(false);
        }
        let _lock = self.notes_lock(name)?;
        if !self.notes_dir(name).exists() {
            return Ok(false);
        }
        let ledger = Ledger::of(self);
        let change = ledger.begin_notes(self, name, "notes-clear", actor, "")?;
        match std::fs::remove_dir_all(self.notes_dir(name)) {
            Ok(()) => {
                ledger.commit(&change)?;
                Ok(true)
            }
            Err(e) => {
                ledger.abandon(&change);
                Err(io(e))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_round_trip_through_their_file() {
        let mut notes = Notes {
            skill: "himalaya".into(),
            base: "2.0.0/0a1b2c3d".into(),
            text: "## Accounts\n\n- `-a` is an option".into(),
            ..Notes::default()
        };
        assert_eq!(parse(&render(&notes)), Some(notes.clone()));
        assert!(!render(&notes).contains("compared"));
        notes.compared = "2.1.0/0a1b2c3e".into();
        assert_eq!(parse(&render(&notes)), Some(notes));
        assert!(!valid("../x") && !valid("A") && !valid("") && valid("oscar-agent"));
    }

    #[test]
    fn a_plugin_skill_whose_name_cannot_be_a_folder_takes_no_notes() {
        let skill = |name: &str| Skill {
            name: name.into(),
            description: "Tools for PDFs.".into(),
            version: "1.0.0".into(),
            author: "a plugin".into(),
            platforms: vec![],
            origin: Origin::Bundled,
            agent_managed: false,
            pinned: false,
            body: "# PDF".into(),
            path: PathBuf::new(),
        };
        assert!(takes_notes(&skill("pdf-tools")));
        assert!(!takes_notes(&skill("pdf_tools")));
        assert!(!takes_notes(&skill("PDF")));
        // Windows line endings read the same.
        let crlf = "---\r\nskill: himalaya\r\nbase: 1/0\r\n---\r\n\r\n- a note\r\n";
        assert_eq!(parse(crlf).map(|n| n.text), Some("- a note".to_string()));
    }

    const NOTES: &str = "## Accounts\n\n- `-a work` goes before the query\n- the inbox is `INBOX`\n  (capitals)\n\nMail sent from cron needs `-c`.\n\n```sh\nhimalaya list\n\nhimalaya read 1\n```\n\n## Folders\n\n### Sent\n\n- `Sent Items` on work";

    #[test]
    fn notes_come_apart_in_parts_and_go_back_together() {
        let blocks = blocks(NOTES);
        let (shown, parts) = numbered(&blocks);
        assert_eq!(parts, 5);
        assert_eq!(
            shown,
            "## Accounts\n\n[1] - `-a work` goes before the query\n\n[2] - the inbox is \
             `INBOX`\n  (capitals)\n\n[3] Mail sent from cron needs `-c`.\n\n[4] ```sh\nhimalaya \
             list\n\nhimalaya read 1\n```\n\n## Folders\n\n### Sent\n\n[5] - `Sent Items` on work"
        );
        // Nothing dropped: the notes as they were.
        assert_eq!(join_blocks(&blocks, &keep_blocks(&blocks, &[])), NOTES);
        // One item of a list: the rest of it, under its heading.
        assert_eq!(
            join_blocks(&blocks, &keep_blocks(&blocks, &[1])),
            NOTES.replace("- `-a work` goes before the query\n", "")
        );
        // Every part under a heading: the heading goes too, and a heading
        // over only that one; one with parts left keeps its heading.
        assert_eq!(
            join_blocks(&blocks, &keep_blocks(&blocks, &[5])),
            NOTES.split("\n\n## Folders").next().unwrap()
        );
        assert_eq!(
            join_blocks(&blocks, &keep_blocks(&blocks, &[1, 2])),
            "## Accounts\n\nMail sent from cron needs `-c`.\n\n```sh\nhimalaya list\n\nhimalaya read 1\n```\n\n\
             ## Folders\n\n### Sent\n\n- `Sent Items` on work"
        );
        assert_eq!(
            join_blocks(&blocks, &keep_blocks(&blocks, &[1, 2, 3, 4, 5])),
            ""
        );
        // An item's indented text after a blank line stays with the item.
        let item = super::blocks("- item one\n\n  more about item one\n\n- item two");
        assert_eq!(numbered(&item).1, 2, "{item:?}");
        assert_eq!(
            join_blocks(&item, &keep_blocks(&item, &[1])),
            "- item two",
            "nothing of item one is left behind"
        );
        // A fence closed on its own line only; a heading inside stays code.
        let fenced = super::blocks("```\n# not a heading\n\n- nor an item\n```\nafter");
        assert_eq!(fenced.len(), 1, "{fenced:?}");
    }
}

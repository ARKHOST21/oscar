//! Proposals: durable, reviewable, never applied implicitly.

use crate::lines;
use chrono::{DateTime, Utc};
use oscar_skills::notes::holds;
use oscar_skills::{Library, Origin, Severity, Skill};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Scores {
    pub reusability: u8,
    pub generality: u8,
    pub verifiability: u8,
    pub novelty: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Kind {
    Create,
    Patch {
        base_body: String,
    },
    /// Local notes on a bundled or plugin skill: accepted, `body` is added
    /// to them; the skill's own text never changes. `base`: the fingerprint
    /// of the skill's text they were written against (see
    /// `oscar_skills::notes`).
    Notes {
        base: String,
        /// After an update: the notes as they read when they were compared
        /// with the skill's new text. Accepted, `body` (what of them it
        /// still lacks) replaces them, or they go when it is empty; refused
        /// when they changed since.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replaces: Option<String>,
        /// The lesson `body` worked into the notes there were, when it
        /// stands in place of something they said.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rework: Option<Rework>,
    },
}

/// A text with a lesson worked into it: how it read when the lesson was
/// written, and how it reads with it. Accepted, both that change and any
/// made since are kept (see [`carried`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rework {
    pub was: String,
    pub now: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Proposal {
    pub id: String,
    pub kind: Kind,
    pub name: String,
    pub description: String,
    pub body: String,
    /// Human-readable diff, kept for review. Applying uses `base_body`, not
    /// diff parsing — an optimistic-concurrency check is safer than patching.
    pub diff: String,
    pub scores: Scores,
    pub rationale: String,
    pub created_at: DateTime<Utc>,
    /// Supporting files written with the skill (`references/<topic>.md` of
    /// a knowledge-base skill learned from a large source).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<ProposalFile>,
    /// Where it came from: `review` (the background review) or `learn`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// A read-only skill (built in, a plugin's or a project's) this new
    /// skill is close to: it is never written at once, it waits for the
    /// user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlaps: Option<String>,
    /// Only in files Oscar 0.1.76 and 0.1.77 wrote: later proposals for the
    /// same skill whose lessons were added to this one. They wait on their
    /// own again as soon as the proposals are read
    /// ([`ProposalStore::list`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<String>,
}

impl Proposal {
    /// What accepting it adds, in a line: of an update or notes the lesson
    /// (its skill's description would read the same for every update of
    /// that skill), else its description.
    pub fn about(&self) -> String {
        match (&self.kind, appended(self)) {
            (_, Some(added)) => notes_summary(added),
            (Kind::Notes { replaces: None, .. }, _) => notes_summary(&self.body),
            // Parts moved to files: said in its description.
            (Kind::Patch { .. }, None) if self.is_split() => self.description.clone(),
            (Kind::Patch { base_body }, None) => rework_summary(base_body, &self.body)
                // Only a file of it changes.
                .or_else(|| self.files.first().map(|f| format!("changes {}", f.path)))
                .unwrap_or_else(|| self.description.clone()),
            _ => self.description.clone(),
        }
    }

    /// Whether it moves parts of a long skill to files of it, word for word
    /// (see [`crate::split`]).
    pub fn is_split(&self) -> bool {
        self.source.as_deref() == Some(crate::split::SOURCE)
    }

    /// The text of notes as the person deciding is to see it: the lesson, or
    /// the lines that change when it stands in place of others.
    pub fn notes_shown(&self) -> String {
        match &self.kind {
            Kind::Notes {
                rework: Some(r), ..
            } => diff(&r.was, &r.now),
            _ => self.body.trim().to_string(),
        }
    }

    /// Whether accepting it takes out or rewords something the skill says
    /// (rather than only adding to it).
    pub fn rewrites(&self) -> bool {
        let out = |r: &Option<Rework>| r.as_ref().is_some_and(|r| takes_out(&r.was, &r.now));
        let text = match &self.kind {
            Kind::Patch { base_body } => takes_out(base_body, &self.body),
            Kind::Notes { rework, .. } => out(rework),
            Kind::Create => false,
        };
        text || self.files.iter().any(|f| out(&f.rework))
    }
}

/// Whether a line of `old` is gone or reworded in `new`.
fn takes_out(old: &str, new: &str) -> bool {
    let (old, new) = (split(old), split(new));
    lines::hunks(&old, &new)
        .iter()
        .any(|h| old[h.old.clone()].iter().any(|l| !l.trim().is_empty()))
}

/// What [`ProposalStore::offer`] did with a proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offered {
    /// It waits for the user, on its own.
    New,
    /// The proposal `id`, waiting for the same skill, already says all of
    /// it: nothing was kept.
    Already { id: String },
}

/// The section an update adds at the end of the text it was written
/// against: its text is that text, a line break or more, then the addition,
/// which goes on with no section there. `None` for any other change.
pub fn appended(proposal: &Proposal) -> Option<&str> {
    let (base, added) = at_end(proposal)?;
    oscar_skills::sections::stands_alone(base, added).then_some(added)
}

/// The text before and what an update puts after it, when it changes
/// nothing else.
fn at_end(proposal: &Proposal) -> Option<(&str, &str)> {
    let Kind::Patch { base_body } = &proposal.kind else {
        return None;
    };
    put_after(base_body, &proposal.body)
}

fn put_after<'a>(base: &'a str, text: &'a str) -> Option<(&'a str, &'a str)> {
    let base = base.trim_end();
    if base.is_empty() {
        return None;
    }
    let rest = text.trim_end().strip_prefix(base)?;
    if !rest.starts_with('\n') {
        return None;
    }
    let added = rest.trim();
    (!added.is_empty()).then_some((base, added))
}

/// `current` with the change that made `now` of `was`: a section added at
/// the end goes at the end of the text as it is now (or into the section it
/// has by that name meanwhile), any other change is made to the lines it was
/// written for. Nothing of what changed since is overwritten; `None` when
/// that was in the same place.
pub fn carried(was: &str, current: &str, now: &str) -> Option<String> {
    if current.trim() == was.trim() {
        return Some(now.to_string());
    }
    if current.trim() == now.trim() {
        return Some(current.to_string());
    }
    if let Some((base, added)) = put_after(was, now)
        && oscar_skills::sections::stands_alone(base, added)
    {
        return Some(if holds(current, added) {
            current.to_string()
        } else {
            oscar_skills::sections::add(current, added)
        });
    }
    lines::merge(was, current, now)
}

/// The title of the last section of `text`.
fn last_title(text: &str) -> Option<String> {
    oscar_skills::sections::sections(text)
        .pop()
        .map(|s| s.title.to_lowercase())
}

/// Whether each of `files` is among `held`, word for word.
fn files_held(held: &[ProposalFile], files: &[ProposalFile]) -> bool {
    files.iter().all(|f| held.contains(f))
}

/// The lines of a change for review: what the text gains, then each
/// supporting file with its size.
pub(crate) fn files_diff(mut diff: String, files: &[ProposalFile]) -> String {
    for file in files {
        match &file.rework {
            Some(r) => diff.push_str(&format!("@@ {}\n{}", file.path, self::diff(&r.was, &r.now))),
            None => diff.push_str(&format!(
                "+ {} ({} characters)\n",
                file.path,
                file.content.chars().count()
            )),
        }
    }
    diff
}

/// Whether `older`, waiting for the same skill, already says all that
/// `newer` would add. Only its own lesson counts, not the skill's text it
/// was written against: that may have changed since.
fn says_all(older: &Proposal, newer: &Proposal) -> bool {
    if older.name != newer.name || !files_held(&older.files, &newer.files) {
        return false;
    }
    match (&older.kind, &newer.kind) {
        (Kind::Patch { base_body: was }, Kind::Patch { base_body: is }) => {
            match (appended(older), appended(newer)) {
                (Some(had), Some(added)) => holds(had, added),
                // More of the last section: the same one.
                (None, None)
                    if let (Some((was, had)), Some((is, added))) =
                        (at_end(older), at_end(newer)) =>
                {
                    last_title(was) == last_title(is) && holds(had, added)
                }
                // A rework of what the skill says: only the very same one.
                _ => was.trim() == is.trim() && older.body.trim() == newer.body.trim(),
            }
        }
        (
            Kind::Notes {
                replaces: None,
                rework: had,
                ..
            },
            Kind::Notes {
                replaces: None,
                rework: has,
                ..
            },
        ) => (has.is_none() || had == has) && holds(&older.body, &newer.body),
        (Kind::Create, Kind::Create) => {
            older.description == newer.description && holds(&older.body, &newer.body)
        }
        _ => false,
    }
}

/// Whether both are comparisons of the same skill's notes after an update,
/// or both move parts of the same skill to files: the newer one takes the
/// older one's place, as that one is of a text that is no more.
fn newer_comparison(older: &Proposal, newer: &Proposal) -> bool {
    let compares = |p: &Proposal| {
        matches!(
            p.kind,
            Kind::Notes {
                replaces: Some(_),
                ..
            }
        )
    };
    older.name == newer.name
        && older.id != newer.id
        && ((compares(older) && compares(newer)) || (older.is_split() && newer.is_split()))
}

/// A proposal that does not wait on its own, kept in `combined/` with the
/// one waiting in its place.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SetAside {
    /// The proposal waiting in its place.
    into: String,
    /// `replaced` (`into` is a newer comparison of the same notes), `parted`
    /// (it held several lessons, which wait on their own again; `into` holds
    /// its own) or, from Oscar 0.1.76 and 0.1.77, `joined` (its lesson was
    /// added to `into`).
    how: String,
    proposal: Proposal,
}

/// One supporting file of a proposed skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalFile {
    /// Inside the skill's folder: `references/<name>.md`.
    pub path: String,
    /// The text for it: the whole of a new file; what a file the skill has
    /// already is to say more.
    pub content: String,
    /// `content` worked into the file there was, when it stands in place of
    /// something it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rework: Option<Rework>,
}

impl ProposalFile {
    pub fn new(path: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            content: content.into(),
            rework: None,
        }
    }

    /// As the person deciding is to see it: its text, or the lines that
    /// change.
    pub fn shown(&self) -> String {
        match &self.rework {
            Some(r) => diff(&r.was, &r.now),
            None => self.content.trim().to_string(),
        }
    }

    /// What the file reads once this is in it, `had` being its text now
    /// (`None`: there is none). `Err` when it changed since in the place
    /// this changes.
    pub fn settled(&self, had: Option<&str>) -> Result<String> {
        let text = match (had, &self.rework) {
            (None, _) => self.content.clone(),
            (Some(had), Some(r)) => carried(&r.was, had, &r.now).ok_or_else(|| {
                format!(
                    "{} changed since this proposal was written, in the same place; refusing to \
                     overwrite it. Reject this one, or ask Oscar to work it into the file as it \
                     is now",
                    self.path
                )
            })?,
            (Some(had), None) if holds(had, &self.content) => return Ok(had.to_string()),
            (Some(had), None) => oscar_skills::sections::add(had, &self.content),
        };
        Ok(format!("{}\n", text.trim_end()))
    }
}

/// Whether `path` is a supporting file a proposal may write: a Markdown
/// file under `references/`, plain names only.
pub fn valid_file_path(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("references/") else {
        return false;
    };
    !rest.is_empty()
        && rest.ends_with(".md")
        && rest.split('/').count() == 1
        && rest
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
        && !rest.starts_with('.')
}

pub type Result<T> = std::result::Result<T, String>;

pub struct ProposalStore {
    root: PathBuf,
}

impl ProposalStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn path(&self, id: &str) -> PathBuf {
        self.root.join(format!("{id}.json"))
    }

    pub fn save(&self, proposal: &Proposal) -> Result<PathBuf> {
        std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let path = self.path(&proposal.id);
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(proposal).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(path)
    }

    /// The proposals that wait, the newest first. Ones an earlier version
    /// joined wait on their own again first.
    pub fn list(&self) -> Result<Vec<Proposal>> {
        let waiting = self.read_all()?;
        if waiting.iter().all(|p| p.joined.is_empty()) {
            return Ok(waiting);
        }
        // One that cannot be parted now (a read-only folder) is still shown.
        let parted = self.lock().and_then(|_lock| self.part_locked());
        if parted.is_err() {
            return Ok(waiting);
        }
        self.read_all()
    }

    fn read_all(&self) -> Result<Vec<Proposal>> {
        let mut out = Vec::new();
        let entries = match std::fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(e.to_string()),
        };
        for entry in entries.flatten() {
            if entry.path().extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            if let Ok(text) = std::fs::read_to_string(entry.path())
                && let Ok(proposal) = serde_json::from_str::<Proposal>(&text)
            {
                out.push(proposal);
            }
        }
        out.sort_by_key(|p| std::cmp::Reverse(p.created_at));
        Ok(out)
    }

    /// The proposal `id`, waiting on its own (as [`ProposalStore::list`]).
    pub fn load(&self, id: &str) -> Result<Proposal> {
        self.list()?;
        self.read(id)
    }

    fn read(&self, id: &str) -> Result<Proposal> {
        // A plain name only: an id never reaches outside the folder (accept
        // and reject load first, then move the file).
        let plain = !id.is_empty()
            && !id.starts_with('.')
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        if !plain {
            return Err(format!("no proposal '{id}'"));
        }
        let Ok(text) = std::fs::read_to_string(self.path(id)) else {
            // One another took the place of says which.
            if let Some(aside) = self.read_aside(id) {
                // What held it may have a new id since.
                let into = match self.read_aside(&aside.into) {
                    Some(held) if held.how == "parted" => held.into,
                    _ => aside.into,
                };
                return Err(if aside.how == "replaced" {
                    format!("'{id}' was replaced by '{into}', a newer one on the same skill")
                } else if aside.how == "parted" {
                    format!(
                        "'{id}' held several lessons, and each waits on its own now: nothing \
                         was decided; list the proposals to see them ('{into}' is one)"
                    )
                } else if self.path(&into).exists() {
                    format!("'{id}' was added to '{into}', which holds it now")
                } else {
                    format!("'{id}' was added to '{into}' and decided with it")
                });
            }
            return Err(format!("no proposal '{id}'"));
        };
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    /// The description a proposal's skill gets, chosen by the person
    /// accepting it (one the review wrote may not pass the lint).
    pub fn set_description(&self, id: &str, text: &str) -> Result<()> {
        let _lock = self.lock()?;
        self.part_locked()?;
        let mut proposal = self.read(id)?;
        proposal.description = text.trim().to_string();
        self.save(&proposal).map(|_| ())
    }

    /// The proposals are changed by one process at a time (the gateway,
    /// a chat, the dashboard).
    fn lock(&self) -> Result<std::fs::File> {
        std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.root.join(".lock"))
            .map_err(|e| e.to_string())?;
        file.lock().map_err(|e| e.to_string())?;
        Ok(file)
    }

    fn set_aside_path(&self, id: &str) -> PathBuf {
        self.root.join("combined").join(format!("{id}.json"))
    }

    fn read_aside(&self, id: &str) -> Option<SetAside> {
        let text = std::fs::read_to_string(self.set_aside_path(id)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// `proposal` no longer waits on its own: kept in `combined/`, with the
    /// one waiting in its place, so its id still says where it went.
    fn set_aside(&self, proposal: &Proposal, into: &str, how: &str) -> Result<()> {
        let path = self.set_aside_path(&proposal.id);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let aside = SetAside {
            into: into.to_string(),
            how: how.to_string(),
            proposal: proposal.clone(),
        };
        let text = serde_json::to_string_pretty(&aside).map_err(|e| e.to_string())?;
        std::fs::write(&path, text).map_err(|e| e.to_string())?;
        match std::fs::remove_file(self.path(&proposal.id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }

    /// Keep `proposal` for the user. Each waits on its own, so a yes takes
    /// exactly what was shown for it, whatever was proposed since, and one
    /// can be refused without the others; accepting one never refuses
    /// another (see [`apply`]). One that a waiting proposal for the same
    /// skill already says is not kept again, and a newer comparison of a
    /// skill's notes after an update takes the place of a waiting one.
    pub fn offer(&self, proposal: &Proposal) -> Result<Offered> {
        let _lock = self.lock()?;
        self.part_locked()?;
        let mut waiting = self.read_all()?;
        waiting.sort_by_key(|p| p.created_at);
        if let Some(older) = waiting.iter().find(|older| says_all(older, proposal)) {
            return Ok(Offered::Already {
                id: older.id.clone(),
            });
        }
        self.save(proposal)?;
        for older in waiting.iter().filter(|p| newer_comparison(p, proposal)) {
            self.set_aside(older, &proposal.id, "replaced")?;
        }
        Ok(Offered::New)
    }

    /// Proposals Oscar 0.1.76 and 0.1.77 joined wait on their own again:
    /// each lesson added to another goes back to the proposal it came in
    /// (kept in `combined/`), and the other keeps its own, under a new id:
    /// a yes or no still given to the old one (a button on an earlier
    /// notice) was for all of them, or for one of the others, and decides
    /// nothing. One whose parts can no longer be told apart stays as it is.
    fn part_locked(&self) -> Result<()> {
        loop {
            let waiting = self.read_all()?;
            let Some((joined, own, parts)) = waiting
                .iter()
                .filter(|p| !p.joined.is_empty())
                .find_map(|p| self.parted(p).map(|(own, parts)| (p, own, parts)))
            else {
                return Ok(());
            };
            // The parts first: stopped halfway, this is done again, and
            // nothing is lost.
            for part in &parts {
                self.save(part)?;
            }
            self.save(&own)?;
            self.set_aside(joined, &own.id, "parted")?;
            for part in &parts {
                let _ = std::fs::remove_file(self.set_aside_path(&part.id));
            }
        }
    }

    /// `joined` as it was before other proposals were added to it, and
    /// those; `None` when that cannot be told.
    fn parted(&self, joined: &Proposal) -> Option<(Proposal, Vec<Proposal>)> {
        let mut own = joined.clone();
        let mut parts = Vec::new();
        // The last one added is at the end of the text.
        for id in joined.joined.iter().rev() {
            let aside = self.read_aside(id)?;
            if aside.into != joined.id {
                // It came inside another of them, and is parted from that.
                continue;
            }
            let part = aside.proposal;
            let added = match &part.kind {
                Kind::Patch { .. } => appended(&part)?,
                _ => part.body.trim(),
            };
            match own.body.trim_end().strip_suffix(added) {
                Some(rest) if rest.ends_with("\n\n") => own.body = rest.trim_end().to_string(),
                // Only its files were added: the text had it already.
                _ if holds(&own.body, added) => {}
                _ => return None,
            }
            let why = format!(" Added from {}: {}", part.id, part.rationale.trim());
            if let Some(rest) = own.rationale.strip_suffix(&why) {
                own.rationale = rest.to_string();
            }
            parts.push(part);
        }
        // A file it and another both brought was kept once: it stays here
        // too when its own lesson names it.
        let lesson = appended(&own).unwrap_or(&own.body).to_string();
        own.files.retain(|f| {
            lesson.contains(&f.path) || !parts.iter().any(|part: &Proposal| part.files.contains(f))
        });
        own.joined.clear();
        own.id = format!("{}-own", joined.id);
        match &own.kind {
            Kind::Patch { base_body } => {
                appended(&own)?;
                own.diff = files_diff(diff(base_body, &own.body), &own.files);
            }
            Kind::Create => own.diff = files_diff("+ (new skill)\n".to_string(), &own.files),
            Kind::Notes { .. } => {}
        }
        Some((own, parts))
    }

    /// Rejections are the tuning signal for the rubric; keep them.
    pub fn log_rejection(&self, scores: Scores, rationale: &str) -> Result<()> {
        std::fs::create_dir_all(&self.root).map_err(|e| e.to_string())?;
        let line = serde_json::json!({
            "ts": Utc::now().to_rfc3339(),
            "event": "rejected",
            "scores": scores,
            "rationale": rationale,
        });
        let path = self.root.join("rejected.jsonl");
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(|e| e.to_string())?;
        // One write for the whole line, so writers never splice lines.
        file.write_all(format!("{line}\n").as_bytes())
            .map_err(|e| e.to_string())
    }

    /// Rejection removes the proposal. It is a queue entry, not history.
    fn move_to(&self, id: &str, subdir: &str) -> Result<PathBuf> {
        let dir = self.root.join(subdir);
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let to = dir.join(format!("{id}.json"));
        std::fs::rename(self.path(id), &to).map_err(|_| format!("no proposal '{id}'"))?;
        Ok(to)
    }

    /// Rejection keeps the file under `rejected/` and appends a line to
    /// `rejected.jsonl`: the rejection log is how the rubric gets tuned.
    pub fn reject(&self, id: &str) -> Result<()> {
        let _lock = self.lock()?;
        self.part_locked()?;
        let proposal = self.read(id)?;
        self.log_rejection(proposal.scores, &proposal.rationale)?;
        self.move_to(id, "rejected")?;
        Ok(())
    }

    pub fn accept(&self, id: &str, library: &Library) -> Result<PathBuf> {
        let _lock = self.lock()?;
        self.part_locked()?;
        let proposal = self.read(id)?;
        let path = apply(&proposal, library)?;
        // Applied proposals are kept forever, not deleted.
        self.move_to(id, "applied")?;
        Ok(path)
    }
}

/// What the skill scan finds dangerous in `content` (a file named `path`),
/// in its words; `None` when it passes.
fn scan_refuses(path: &str, content: &str) -> Option<String> {
    let report = oscar_skills::hub::guard::scan([(path, content.as_bytes(), false)]);
    report.dangerous().then(|| {
        report
            .findings
            .iter()
            .map(|f| f.message.clone())
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// Apply a proposal: in the skill ledger, with a backup of the skill as it
/// was. A locked skill is refused.
pub fn apply(proposal: &Proposal, library: &Library) -> Result<PathBuf> {
    if library.is_locked(&proposal.name) {
        return Err(format!(
            "'{}' is locked; `oscar skills unlock {}` first if you want this change",
            proposal.name, proposal.name
        ));
    }
    // Notes go through their own path (and their own ledger entries).
    if matches!(proposal.kind, Kind::Notes { .. }) {
        return apply_notes(proposal, library);
    }
    if let Some(issue) = proposal.files_issue() {
        return Err(issue);
    }
    let action = match proposal.kind {
        Kind::Create => "create",
        Kind::Patch { .. } => "edit",
        Kind::Notes { .. } => "notes",
    };
    let ledger = oscar_skills::ledger::Ledger::of(library);
    let note = format!("proposal {}", proposal.id);
    // What every file will read, before anything is written: one that
    // cannot be changed leaves the skill as it was.
    let files = settled_files(proposal, library)?;
    ledger.track(library, &proposal.name, action, "accept", &note, || {
        apply_unlogged(proposal, &files, library)
    })
}

/// The supporting files of `proposal` as they read once it is accepted: a
/// file of that name the skill has keeps what it says.
pub fn settled_files(proposal: &Proposal, library: &Library) -> Result<Vec<(String, String)>> {
    let dir = library.skill_dir(&proposal.name);
    proposal
        .files
        .iter()
        .map(|file| {
            let had = file_text(&dir.join(&file.path))?;
            Ok((file.path.clone(), file.settled(had.as_deref())?))
        })
        .collect()
}

/// What a file of a skill reads; `None` when it is not there. One that is
/// there and cannot be read as text is never taken for a new one.
pub(crate) fn file_text(path: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!(
            "{} cannot be read as text, so it stays as it is: {e}",
            path.display()
        )),
    }
}

/// Each file is there whole or not at all.
fn write_files(files: &[(String, String)], dir: &Path) -> Result<()> {
    for (path, content) in files {
        let target = dir.join(path);
        let written = (|| {
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let new = target.with_extension("oscar-tmp");
            std::fs::write(&new, content)?;
            std::fs::rename(&new, &target)
        })();
        written.map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(())
}

fn apply_unlogged(
    proposal: &Proposal,
    files: &[(String, String)],
    library: &Library,
) -> Result<PathBuf> {
    match &proposal.kind {
        // `apply` takes notes before this; here for completeness.
        Kind::Notes { .. } => apply_notes(proposal, library),
        Kind::Create => {
            if library.is_bundled(&proposal.name) {
                return Err(format!(
                    "'{}' is a bundled skill; a proposal cannot create over it",
                    proposal.name
                ));
            }
            // A whole new skill is never put into one that exists: it was
            // shown as new, and two texts in one skill may say opposite
            // things (a draft and its correction).
            if library.get(&proposal.name).is_ok() {
                return Err(format!(
                    "'{0}' is already a skill, and this proposal is a whole new skill of that \
                     name, so it was not accepted and still waits; reject it, or ask Oscar to \
                     update '{0}' with what it lacks",
                    proposal.name
                ));
            }
            let skill = Skill {
                name: proposal.name.clone(),
                description: proposal.description.clone(),
                version: "0.1.0".into(),
                author: oscar_skills::AUTHOR.into(),
                platforms: vec![],
                origin: Origin::Agent,
                agent_managed: true,
                pinned: false,
                body: proposal.body.clone(),
                path: PathBuf::new(),
            };
            // What fails, by name, so the person accepting can fix it
            // (`--description` on the command line).
            let fails: Vec<String> = oscar_skills::lint(&skill)
                .into_iter()
                .filter(|l| l.severity == Severity::Fail)
                .map(|l| l.message)
                .collect();
            if !fails.is_empty() {
                return Err(format!("proposal does not pass lint: {}", fails.join("; ")));
            }
            let path = library.create(&skill).map_err(|e| e.to_string())?;
            let dir = library.skill_dir(&proposal.name);
            // Half of a new skill is taken back, so accepting it again finds
            // its name free. All of its folder is from just now: a skill is
            // only created where there was none.
            write_files(files, &dir).inspect_err(|_| {
                let _ = std::fs::remove_dir_all(&dir);
            })?;
            Ok(path)
        }
        Kind::Patch { base_body } => {
            let current = library.get(&proposal.name).map_err(|e| e.to_string())?;
            if current.origin.is_bundled() {
                return Err(format!(
                    "'{}' is a bundled skill and cannot be modified",
                    proposal.name
                ));
            }
            // Any skill of the user's folder (accepting is the user's
            // decision; a locked one was refused above).
            if !matches!(current.origin, Origin::Agent | Origin::User) {
                return Err(format!(
                    "'{}' is not in your skill folder (origin {:?}) and is not Oscar's to modify",
                    proposal.name, current.origin
                ));
            }
            // It may have changed since (another change accepted or written
            // at once, an edit by hand).
            let Some(text) = carried(base_body, &current.body, &proposal.body) else {
                return Err(format!(
                    "'{}' changed since this proposal was written, in the same place; \
                     refusing to overwrite it. Reject this one, or ask Oscar to work it into \
                     the skill as it is now",
                    proposal.name
                ));
            };
            // Nothing may refuse it once the files are there.
            if let Some(issue) = oscar_skills::privacy_issue(&text) {
                return Err(issue);
            }
            // The files first: what leaves the skill is in them by then.
            write_files(files, &library.skill_dir(&proposal.name))?;
            if text.trim() == current.body.trim() {
                return Ok(current.path);
            }
            library
                .rewrite(&proposal.name, &text)
                .map_err(|e| e.to_string())
        }
    }
}

impl Proposal {
    /// Notes on the skill `skill` (bundled or a plugin's): `text`, added to
    /// the notes kept beside it once accepted; `why` follows what they are.
    pub fn notes(
        skill: &oscar_skills::Skill,
        text: &str,
        why: &str,
        scores: Scores,
        source: &str,
    ) -> Self {
        let text = text.trim();
        Proposal {
            id: new_id(),
            kind: Kind::Notes {
                base: oscar_skills::notes::fingerprint(skill),
                replaces: None,
                rework: None,
            },
            name: skill.name.clone(),
            description: notes_summary(text),
            body: text.to_string(),
            diff: format!("+ notes kept beside the read-only skill {}\n", skill.name),
            scores,
            rationale: format!(
                "Notes on the read-only skill `{}` ({}): kept beside it, so it keeps its own \
                 updates; they wait for your yes. {why}",
                skill.name,
                skill.description.trim_end_matches('.')
            )
            .trim_end()
            .to_string(),
            created_at: Utc::now(),
            files: Vec::new(),
            source: Some(source.to_string()),
            overlaps: None,
            joined: Vec::new(),
        }
    }

    /// These notes as a change of the ones kept now: from `was` to `now`,
    /// with this text in place of some of it.
    pub fn in_place(mut self, was: &str, now: &str) -> Self {
        if let Kind::Notes { rework, .. } = &mut self.kind {
            self.diff = diff(was, now);
            *rework = Some(Rework {
                was: was.to_string(),
                now: now.to_string(),
            });
        }
        self
    }

    /// Why accepting this would be refused by the skill scan, if it would:
    /// notes added beside a read-only skill (they load with it) and the
    /// supporting files are scanned when they are accepted, so one the scan
    /// refuses is never offered, as no one could accept it. A new skill's
    /// or an update's own text is the person's to accept.
    pub fn scan_issue(&self) -> Option<String> {
        if let Kind::Notes { replaces: None, .. } = &self.kind
            && !self.body.trim().is_empty()
            && let Some(found) = scan_refuses(oscar_skills::notes::NOTES_FILE, &self.body)
        {
            return Some(format!("the skill scan refuses its notes ({found})"));
        }
        self.files_issue()
            .map(|issue| format!("the skill scan refuses it ({issue})"))
    }

    /// What is wrong with the supporting files, as accepting checks them:
    /// one outside `references/`, one holding private data, one the skill
    /// scan finds dangerous.
    fn files_issue(&self) -> Option<String> {
        if let Some(bad) = self.files.iter().find(|f| !valid_file_path(&f.path)) {
            return Some(format!(
                "the proposal names a file outside references/: {}",
                bad.path
            ));
        }
        self.files.iter().find_map(|file| {
            if let Some(issue) = oscar_skills::privacy_issue(&file.content) {
                return Some(format!("{}: {issue}", file.path));
            }
            // Scanned like an installed skill's files.
            scan_refuses(&file.path, &file.content)
                .map(|found| format!("{} was refused by the skill scan ({found})", file.path))
        })
    }

    /// Why writing or accepting this would be refused by the privacy check
    /// (this machine's hostname, a home path, a credential), if it would:
    /// such a proposal is never offered, as no one could accept it.
    pub fn privacy_issue(&self) -> Option<String> {
        let text = match &self.kind {
            Kind::Create => format!("{}\n{}", self.description, self.body),
            Kind::Patch { .. } | Kind::Notes { .. } => self.body.clone(),
        };
        if let Some(issue) = oscar_skills::privacy_issue(&text) {
            return Some(issue);
        }
        self.files.iter().find_map(|f| {
            oscar_skills::privacy_issue(&f.content).map(|issue| format!("{}: {issue}", f.path))
        })
    }

    /// What of the notes on `skill` its text still lacks after an update:
    /// accepted, `kept` replaces the notes that read `was` (they all go
    /// when it is empty), checked against the skill's text now. `diff`: the
    /// notes with the parts that go marked `-`; `dropped` of `total` parts
    /// go; `why`: the comparison's reason.
    pub fn notes_revision(
        skill: &oscar_skills::Skill,
        was: &str,
        kept: &str,
        diff: String,
        dropped: usize,
        total: usize,
        why: &str,
    ) -> Self {
        let all = kept.trim().is_empty();
        let version = &skill.version;
        let description = if all {
            format!("version {version} covers or changes all of them")
        } else {
            format!("version {version} covers or changes {dropped} of their {total} parts")
        };
        let why = why.trim().trim_end_matches('.');
        let said = if why.is_empty() {
            String::new()
        } else {
            format!(": {why}")
        };
        let what = if all {
            "they go"
        } else {
            "the parts marked - go and the rest stays, checked against this version"
        };
        Proposal {
            id: new_id(),
            kind: Kind::Notes {
                base: oscar_skills::notes::fingerprint(skill),
                replaces: Some(was.trim().to_string()),
                rework: None,
            },
            name: skill.name.clone(),
            description,
            body: kept.trim().to_string(),
            diff,
            scores: Scores::default(),
            rationale: format!(
                "The notes kept beside `{}` were written for an earlier version of it; compared \
                 with version {version}{said}. Accepted, {what}; `oscar skills rollback {}` \
                 brings them back.",
                skill.name, skill.name
            ),
            created_at: Utc::now(),
            files: Vec::new(),
            source: Some("review".to_string()),
            overlaps: None,
            joined: Vec::new(),
        }
    }
}

/// Accept notes on a read-only skill: screened like a skill's own text,
/// then added to its notes, or, after an update, put in their place (in
/// the ledger as a notes change).
fn apply_notes(proposal: &Proposal, library: &Library) -> Result<PathBuf> {
    let Kind::Notes {
        base,
        replaces,
        rework,
    } = &proposal.kind
    else {
        return Err("not notes".into());
    };
    let note = format!("proposal {}", proposal.id);
    // A trim only keeps part of what was accepted before: not screened again
    // (text kept since a hostname or a key list changed must not block
    // dropping the rest). `revise_notes` checks, under the notes' lock, that
    // they still read `was`.
    if let Some(was) = replaces {
        return library
            .revise_notes(&proposal.name, &proposal.body, base, was, "accept", &note)
            .map_err(|e| e.to_string());
    }
    if !proposal.body.trim().is_empty() {
        if let Some(issue) = oscar_skills::privacy_issue(&proposal.body) {
            return Err(format!("the notes: {issue}"));
        }
        if let Some(found) = scan_refuses(oscar_skills::notes::NOTES_FILE, &proposal.body) {
            return Err(format!(
                "the notes were refused by the skill scan ({found})"
            ));
        }
    }
    match rework {
        None => library.add_notes(&proposal.name, &proposal.body, base, "accept", &note),
        Some(r) => library.change_notes(&proposal.name, base, "accept", &note, |kept| {
            // Cleared since: the lesson alone.
            if kept.is_empty() {
                return Ok(proposal.body.clone());
            }
            carried(&r.was, kept, &r.now).ok_or_else(|| {
                format!(
                    "the notes on '{}' changed since this proposal was written, in the same \
                     place; refusing to overwrite them. Reject this one, or ask Oscar to work it \
                     into the notes as they are now",
                    proposal.name
                )
            })
        }),
    }
    .map_err(|e| e.to_string())
}

/// What notes are about, in a line: their first heading or line (a stock
/// heading, "When to Use" or "Notes", says nothing, and is passed over).
pub fn notes_summary(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| l.trim().trim_start_matches(['#', '-', '*', '>']).trim())
        .find(|l| {
            !l.is_empty()
                && !["when to use", "notes"]
                    .iter()
                    .any(|stock| l.eq_ignore_ascii_case(stock))
        })
        .unwrap_or("notes");
    let mut out: String = line.chars().take(100).collect();
    if line.chars().count() > 100 {
        out.push('…');
    }
    out
}

/// What a rework of a skill does, in a line: the sections it changes, and
/// whether it takes something out. `None` when nothing changed.
fn rework_summary(old: &str, new: &str) -> Option<String> {
    let (old_lines, new_lines) = (split(old), split(new));
    let mut titles: Vec<String> = Vec::new();
    let (mut out, mut put) = (0, 0);
    for hunk in lines::hunks(&old_lines, &new_lines) {
        let count = |l: &[&str]| l.iter().filter(|l| !l.trim().is_empty()).count();
        out += count(&old_lines[hunk.old.clone()]);
        put += count(&new_lines[hunk.new.clone()]);
        // Every section that something of goes, or the one added to.
        let gone = hunk
            .old
            .clone()
            .filter(|n| !old_lines[*n].is_empty())
            .map(|n| lines::Hunk {
                old: n..n + 1,
                new: 0..0,
            });
        for at in gone.chain(hunk.old.is_empty().then(|| hunk.clone())) {
            if let Some(title) = section_of(&old_lines, &at)
                && !titles.contains(&title)
            {
                titles.push(title);
            }
        }
    }
    if out + put == 0 {
        return None;
    }
    let mut names = titles
        .iter()
        .take(2)
        .map(|t| format!("“{t}”"))
        .collect::<Vec<_>>()
        .join(" and ");
    if titles.len() > 2 {
        names.push_str(&format!(" and {} more", titles.len() - 2));
    }
    let verb = match (out, put) {
        (0, _) => "adds to",
        (_, 0) => "shortens",
        _ => "reworks",
    };
    let names = if names.is_empty() {
        "its text".to_string()
    } else {
        names
    };
    let unit = if out == 1 { "line" } else { "lines" };
    Some(format!("{verb} {names} ({out} {unit} out, {put} in)"))
}

fn split(text: &str) -> Vec<&str> {
    text.trim_end().lines().map(str::trim_end).collect()
}

/// The title of the section of `old` a change is in: of the first line that
/// goes, or of the line before what is only added.
fn section_of(old: &[&str], hunk: &lines::Hunk) -> Option<String> {
    let at = hunk
        .old
        .clone()
        .find(|n| !old[*n].is_empty())
        .or(hunk.old.start.checked_sub(1))?;
    let upto = old[..=at].join("\n");
    oscar_skills::sections::sections(&upto)
        .pop()
        .map(|s| s.title)
}

/// The lines that change, to review by eye: `-` goes, `+` comes, each
/// change under the section it is in (`@@ Rollback`). A new section at the
/// end is shown without, or as that when another change stands before it.
pub fn diff(old: &str, new: &str) -> String {
    let (old_lines, new_lines) = (split(old), split(new));
    let mut out = String::new();
    let mut said = None;
    for hunk in lines::hunks(&old_lines, &new_lines) {
        let at_end = hunk.old.is_empty()
            && hunk.old.start == old_lines.len()
            && oscar_skills::sections::stands_alone(old, &new_lines[hunk.new.clone()].join("\n"));
        if at_end && !out.is_empty() {
            out.push_str("@@ (new section at the end)\n");
        }
        let place = section_of(&old_lines, &hunk);
        if !at_end && place.is_some() && place != said {
            out.push_str(&format!("@@ {}\n", place.clone().unwrap_or_default()));
            said = place;
        }
        for line in &old_lines[hunk.old] {
            out.push_str(&format!("- {line}\n"));
        }
        for line in &new_lines[hunk.new] {
            out.push_str(&format!("+ {line}\n"));
        }
    }
    if out.is_empty() {
        out.push_str("(no change)\n");
    }
    out
}

pub fn new_id() -> String {
    format!("p-{}", Utc::now().format("%Y%m%d-%H%M%S-%3f"))
}

pub fn exists(path: &Path) -> bool {
    path.exists()
}

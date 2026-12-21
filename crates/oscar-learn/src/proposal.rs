//! Proposals: durable, reviewable, never applied implicitly.

use chrono::{DateTime, Utc};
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
    },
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
    /// Later proposals for the same skill whose lessons were added to this
    /// one ([`ProposalStore::offer`]): one proposal waits per skill, so one
    /// yes takes them all, and none of them is refused for the others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub joined: Vec<String>,
}

impl Proposal {
    /// How many lessons it holds: its own and those added to it.
    pub fn lessons(&self) -> usize {
        1 + self.joined.len()
    }
}

/// For one that holds the lessons of several proposals: how many, and
/// that one yes takes them all; `None` for one of a single lesson.
pub fn lessons_line(proposal: &Proposal) -> Option<String> {
    (!proposal.joined.is_empty()).then(|| {
        format!(
            "It holds {} lessons (with {}, added to it as they waited for the same skill): one \
             yes takes them all.",
            proposal.lessons(),
            proposal.joined.join(", ")
        )
    })
}

/// What [`ProposalStore::offer`] did with a proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offered {
    /// Nothing waited for its skill: it waits on its own.
    New,
    /// Its lesson was added to the proposal `id`, which waited for the same
    /// skill and now holds `lessons` lessons.
    Joined { id: String, lessons: usize },
    /// The proposal `id`, waiting for the same skill, already says all of
    /// it: nothing was added.
    Already { id: String },
}

/// What a later proposal does to an earlier one waiting for the same
/// skill ([`join`]).
#[derive(Debug, Clone)]
enum Join {
    /// The earlier one already says all of it.
    Same,
    /// The earlier one with the later one's lesson added.
    Into(Box<Proposal>),
    /// The later one takes the earlier one's place: a newer comparison of
    /// the same notes after an update.
    Replaces,
}

/// What an update adds at the end of the text it was written against: its
/// text is that text, a line break or more, then the addition (how the
/// skill review and `/learn` write updates). `None` for any other change.
pub fn appended(proposal: &Proposal) -> Option<&str> {
    let Kind::Patch { base_body } = &proposal.kind else {
        return None;
    };
    let base = base_body.trim_end();
    if base.is_empty() {
        return None;
    }
    let rest = proposal.body.trim_end().strip_prefix(base)?;
    if !rest.starts_with('\n') {
        return None;
    }
    let added = rest.trim();
    (!added.is_empty()).then_some(added)
}

/// Whether `text` already holds `part` (both trimmed).
fn holds(text: &str, part: &str) -> bool {
    let part = part.trim();
    part.is_empty() || text.contains(part)
}

/// `a`'s supporting files with `b`'s added; `None` when both have a file of
/// the same name with different contents (neither may replace the other).
fn files_joined(a: &[ProposalFile], b: &[ProposalFile]) -> Option<Vec<ProposalFile>> {
    let mut out = a.to_vec();
    for file in b {
        match out.iter().find(|f| f.path == file.path) {
            Some(same) if same.content == file.content => {}
            Some(_) => return None,
            None => out.push(file.clone()),
        }
    }
    Some(out)
}

/// The lines of a change for review: what the text gains, then each
/// supporting file with its size.
fn files_diff(mut diff: String, files: &[ProposalFile]) -> String {
    for file in files {
        diff.push_str(&format!(
            "+ {} ({} characters)\n",
            file.path,
            file.content.chars().count()
        ));
    }
    diff
}

/// `older` with what is said about `newer` added: the higher of each
/// score, both reasons, and `newer` (with what it held) among the lessons.
fn joined_meta(older: &Proposal, newer: &Proposal) -> Proposal {
    let mut out = older.clone();
    out.scores = Scores {
        reusability: older.scores.reusability.max(newer.scores.reusability),
        generality: older.scores.generality.max(newer.scores.generality),
        verifiability: older.scores.verifiability.max(newer.scores.verifiability),
        novelty: older.scores.novelty.max(newer.scores.novelty),
    };
    out.rationale = format!(
        "{} Added from {}: {}",
        older.rationale.trim_end(),
        newer.id,
        newer.rationale.trim()
    );
    out.joined.push(newer.id.clone());
    out.joined.extend(newer.joined.iter().cloned());
    out.overlaps = older.overlaps.clone().or_else(|| newer.overlaps.clone());
    out
}

/// What the later proposal `newer` does to `older`, waiting for the same
/// skill; `None` when they are for different skills or cannot be one:
/// an update that is more than an addition at the end, supporting files
/// of the same name that differ, notes added next to notes trimmed after
/// an update (different changes, each accepted on its own).
fn join(older: &Proposal, newer: &Proposal) -> Option<Join> {
    if older.id == newer.id {
        return None;
    }
    match (&older.kind, &newer.kind) {
        (Kind::Patch { base_body }, Kind::Patch { .. }) if older.name == newer.name => {
            appended(older)?;
            let added = appended(newer)?;
            let files = files_joined(&older.files, &newer.files)?;
            let new_text = !holds(&older.body, added);
            if !new_text && files.len() == older.files.len() {
                return Some(Join::Same);
            }
            let mut out = joined_meta(older, newer);
            if new_text {
                out.body = format!("{}\n\n{added}", older.body.trim_end());
            }
            out.files = files;
            out.diff = files_diff(diff(base_body, &out.body), &out.files);
            Some(Join::Into(Box::new(out)))
        }
        (Kind::Notes { replaces: None, .. }, Kind::Notes { replaces: None, .. })
            if older.name == newer.name =>
        {
            if holds(&older.body, &newer.body) {
                return Some(Join::Same);
            }
            let mut out = joined_meta(older, newer);
            out.body = format!("{}\n\n{}", older.body.trim_end(), newer.body.trim());
            Some(Join::Into(Box::new(out)))
        }
        (
            Kind::Notes {
                replaces: Some(_), ..
            },
            Kind::Notes {
                replaces: Some(_), ..
            },
        ) if older.name == newer.name => Some(Join::Replaces),
        // A new skill is the same skill when it has the same name.
        (Kind::Create, Kind::Create) if older.name == newer.name => {
            let files = files_joined(&older.files, &newer.files)?;
            let new_text = !holds(&older.body, &newer.body);
            if !new_text && files.len() == older.files.len() {
                return Some(Join::Same);
            }
            let mut out = joined_meta(older, newer);
            if new_text {
                out.body = format!("{}\n\n{}", older.body.trim_end(), newer.body.trim());
            }
            out.files = files;
            out.diff = files_diff("+ (new skill)\n".to_string(), &out.files);
            Some(Join::Into(Box::new(out)))
        }
        _ => None,
    }
}

/// A proposal that no longer waits on its own, kept in `combined/` with
/// the one that holds it now.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct SetAside {
    /// The proposal waiting in its place.
    into: String,
    /// `joined` (its lesson was added to `into`) or `replaced` (`into` is
    /// a newer comparison of the same notes).
    how: String,
    proposal: Proposal,
}

/// One supporting file of a proposed skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProposalFile {
    /// Inside the skill's folder: `references/<name>.md`.
    pub path: String,
    pub content: String,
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

    pub fn list(&self) -> Result<Vec<Proposal>> {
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

    pub fn load(&self, id: &str) -> Result<Proposal> {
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
            // One that waits inside another now says where.
            if let Ok(text) = std::fs::read_to_string(self.set_aside_path(id))
                && let Ok(aside) = serde_json::from_str::<SetAside>(&text)
            {
                let into = &aside.into;
                return Err(if aside.how == "replaced" {
                    format!("'{id}' was replaced by '{into}', a newer comparison of the same notes")
                } else {
                    format!(
                        "'{id}' was added to '{into}', the proposal waiting for the same skill: \
                         '{into}' holds it now"
                    )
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
        let mut proposal = self.load(id)?;
        proposal.description = text.trim().to_string();
        self.save(&proposal).map(|_| ())
    }

    /// The proposals are changed by one process at a time (the gateway,
    /// a chat, the dashboard): an offer never adds to one being accepted.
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

    /// Keep `proposal` for the user: one proposal waits per skill, so when
    /// one already waits for its skill, its lesson is added to that one
    /// (what it already says is not added again) and it does not wait on
    /// its own. Updates join when each adds at the end of the skill's
    /// text, as the review and `/learn` write them; new skills when they
    /// have the same name; notes with notes. A newer comparison of the
    /// notes after an update takes the place of a waiting one. Proposals that waited side
    /// by side from before are joined first ([`ProposalStore::tidy`]).
    pub fn offer(&self, proposal: &Proposal) -> Result<Offered> {
        let _lock = self.lock()?;
        self.tidy_locked()?;
        let mut waiting = self.list()?;
        waiting.sort_by_key(|p| p.created_at);
        for older in &waiting {
            match join(older, proposal) {
                None => continue,
                Some(Join::Same) => {
                    return Ok(Offered::Already {
                        id: older.id.clone(),
                    });
                }
                Some(Join::Into(joined)) => {
                    self.save(&joined)?;
                    // Its id is among the lessons the joined one names: it
                    // says where it went.
                    self.set_aside(proposal, &joined.id, "joined")?;
                    return Ok(Offered::Joined {
                        lessons: joined.lessons(),
                        id: joined.id,
                    });
                }
                Some(Join::Replaces) => {
                    self.save(proposal)?;
                    self.set_aside(older, &proposal.id, "replaced")?;
                    return Ok(Offered::New);
                }
            }
        }
        self.save(proposal)?;
        Ok(Offered::New)
    }

    /// Join proposals that wait side by side for the same skill, the later
    /// into the earlier, as [`ProposalStore::offer`] would have (they were
    /// kept before it did). What was joined: `(id, into)`.
    pub fn tidy(&self) -> Result<Vec<(String, String)>> {
        let _lock = self.lock()?;
        self.tidy_locked()
    }

    fn tidy_locked(&self) -> Result<Vec<(String, String)>> {
        let mut waiting = self.list()?;
        waiting.sort_by_key(|p| p.created_at);
        let mut gone = vec![false; waiting.len()];
        let mut out = Vec::new();
        for i in 0..waiting.len() {
            for j in i + 1..waiting.len() {
                if gone[i] {
                    break;
                }
                if gone[j] {
                    continue;
                }
                match join(&waiting[i], &waiting[j]) {
                    None => {}
                    Some(Join::Same) => {
                        self.set_aside(&waiting[j], &waiting[i].id, "joined")?;
                        out.push((waiting[j].id.clone(), waiting[i].id.clone()));
                        gone[j] = true;
                    }
                    Some(Join::Into(joined)) => {
                        self.save(&joined)?;
                        self.set_aside(&waiting[j], &joined.id, "joined")?;
                        out.push((waiting[j].id.clone(), joined.id.clone()));
                        waiting[i] = *joined;
                        gone[j] = true;
                    }
                    Some(Join::Replaces) => {
                        self.set_aside(&waiting[i], &waiting[j].id, "replaced")?;
                        out.push((waiting[i].id.clone(), waiting[j].id.clone()));
                        gone[i] = true;
                    }
                }
            }
        }
        Ok(out)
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
        let proposal = self.load(id)?;
        self.log_rejection(proposal.scores, &proposal.rationale)?;
        self.move_to(id, "rejected")?;
        Ok(())
    }

    pub fn accept(&self, id: &str, library: &Library) -> Result<PathBuf> {
        let _lock = self.lock()?;
        let proposal = self.load(id)?;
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
    if let Kind::Notes { base, replaces } = &proposal.kind {
        return apply_notes(proposal, base, replaces.as_deref(), library);
    }
    if let Some(issue) = proposal.files_issue() {
        return Err(issue);
    }
    let action = match proposal.kind {
        // A skill took the name meanwhile: the new text is added to it.
        Kind::Create if library.get(&proposal.name).is_ok() => "edit",
        Kind::Create => "create",
        Kind::Patch { .. } => "edit",
        Kind::Notes { .. } => "notes",
    };
    let ledger = oscar_skills::ledger::Ledger::of(library);
    let note = format!("proposal {}", proposal.id);
    ledger.track(library, &proposal.name, action, "accept", &note, || {
        let path = apply_unlogged(proposal, library)?;
        let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
        for file in &proposal.files {
            let target = dir.join(&file.path);
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            // A file of that name the skill got meanwhile keeps what it
            // says: this one's text goes after it (unless it is there).
            let content = match std::fs::read_to_string(&target) {
                Ok(had) if holds(&had, &file.content) => continue,
                Ok(had) => format!("{}\n\n{}\n", had.trim_end(), file.content.trim()),
                Err(_) => file.content.clone(),
            };
            std::fs::write(&target, content).map_err(|e| e.to_string())?;
        }
        Ok(path)
    })
}

/// Add `added` at the end of the skill `name` of the user's folder as it is
/// now (nothing of it is overwritten; what it already says is not added
/// again): an update written against an earlier text of it, or a new skill
/// whose name a skill took meanwhile.
fn add_at_end(library: &Library, name: &str, added: &str) -> Result<PathBuf> {
    let current = library.get(name).map_err(|e| e.to_string())?;
    if holds(&current.body, added) {
        return Ok(current.path);
    }
    let body = format!("{}\n\n{}", current.body.trim_end(), added.trim());
    library.rewrite(name, &body).map_err(|e| e.to_string())
}

fn apply_unlogged(proposal: &Proposal, library: &Library) -> Result<PathBuf> {
    match &proposal.kind {
        // `apply` takes notes before this; here for completeness.
        Kind::Notes { base, replaces } => apply_notes(proposal, base, replaces.as_deref(), library),
        Kind::Create => {
            if library.is_bundled(&proposal.name) {
                return Err(format!(
                    "'{}' is a bundled skill; a proposal cannot create over it",
                    proposal.name
                ));
            }
            // A skill of the user's folder took the name meanwhile (written
            // at once, or by hand): the new text goes at its end, nothing of
            // it is overwritten. One from elsewhere is not Oscar's to change.
            if let Ok(current) = library.get(&proposal.name) {
                if !matches!(current.origin, Origin::Agent | Origin::User) {
                    return Err(format!(
                        "'{}' is taken by a skill that is not in your skill folder (origin {:?}); \
                         a proposal cannot add to it",
                        proposal.name, current.origin
                    ));
                }
                return add_at_end(library, &proposal.name, &proposal.body);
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
            library.create(&skill).map_err(|e| e.to_string())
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
            if current.body.trim() != base_body.trim() {
                // Changed since (another change accepted or written at once,
                // an edit by hand): an addition at the end goes at the end of
                // the text as it is now, which keeps every word of it; any
                // other change would overwrite it, and is refused.
                if let Some(added) = appended(proposal) {
                    return add_at_end(library, &proposal.name, added);
                }
                return Err(format!(
                    "'{}' changed since this proposal was written; refusing to overwrite",
                    proposal.name
                ));
            }
            library
                .rewrite(&proposal.name, &proposal.body)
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
}

impl Proposal {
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
fn apply_notes(
    proposal: &Proposal,
    base: &str,
    replaces: Option<&str>,
    library: &Library,
) -> Result<PathBuf> {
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
    library
        .add_notes(&proposal.name, &proposal.body, base, "accept", &note)
        .map_err(|e| e.to_string())
}

/// What notes are about, in a line: their first heading or line (a skill's
/// stock "When to Use" heading says nothing, and is passed over).
pub fn notes_summary(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| l.trim().trim_start_matches(['#', '-', '*', '>']).trim())
        .find(|l| !l.is_empty() && !l.eq_ignore_ascii_case("when to use"))
        .unwrap_or("notes");
    let mut out: String = line.chars().take(100).collect();
    if line.chars().count() > 100 {
        out.push('…');
    }
    out
}

/// Line diff, enough to review by eye.
pub fn diff(old: &str, new: &str) -> String {
    let old_lines: Vec<&str> = old.lines().collect();
    let new_lines: Vec<&str> = new.lines().collect();
    let mut out = String::new();
    let common = old_lines
        .iter()
        .zip(new_lines.iter())
        .take_while(|(a, b)| a == b)
        .count();
    for line in &old_lines[common..] {
        out.push_str(&format!("- {line}\n"));
    }
    for line in &new_lines[common..] {
        out.push_str(&format!("+ {line}\n"));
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

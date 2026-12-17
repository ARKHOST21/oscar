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
        let text =
            std::fs::read_to_string(self.path(id)).map_err(|_| format!("no proposal '{id}'"))?;
        serde_json::from_str(&text).map_err(|e| e.to_string())
    }

    /// The description a proposal's skill gets, chosen by the person
    /// accepting it (one the review wrote may not pass the lint).
    pub fn set_description(&self, id: &str, text: &str) -> Result<()> {
        let mut proposal = self.load(id)?;
        proposal.description = text.trim().to_string();
        self.save(&proposal).map(|_| ())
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
        let proposal = self.load(id)?;
        self.log_rejection(proposal.scores, &proposal.rationale)?;
        self.move_to(id, "rejected")?;
        Ok(())
    }

    pub fn accept(&self, id: &str, library: &Library) -> Result<PathBuf> {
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
            std::fs::write(&target, &file.content).map_err(|e| e.to_string())?;
        }
        Ok(path)
    })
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

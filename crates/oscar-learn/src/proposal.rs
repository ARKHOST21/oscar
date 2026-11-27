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
    Patch { base_body: String },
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
        writeln!(file, "{line}").map_err(|e| e.to_string())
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

/// Apply a proposal: in the skill ledger, with a backup of the skill as it
/// was. A locked skill is refused.
pub fn apply(proposal: &Proposal, library: &Library) -> Result<PathBuf> {
    if library.is_locked(&proposal.name) {
        return Err(format!(
            "'{}' is locked; `oscar skills unlock {}` first if you want this change",
            proposal.name, proposal.name
        ));
    }
    if let Some(bad) = proposal.files.iter().find(|f| !valid_file_path(&f.path)) {
        return Err(format!(
            "the proposal names a file outside references/: {}",
            bad.path
        ));
    }
    for file in &proposal.files {
        if let Some(issue) = oscar_skills::privacy_issue(&file.content) {
            return Err(format!("{}: {issue}", file.path));
        }
        // Scanned like an installed skill's files.
        let report =
            oscar_skills::hub::guard::scan([(file.path.as_str(), file.content.as_bytes(), false)]);
        if report.dangerous() {
            return Err(format!(
                "{} was refused by the skill scan ({})",
                file.path,
                report
                    .findings
                    .iter()
                    .map(|f| f.message.clone())
                    .collect::<Vec<_>>()
                    .join("; ")
            ));
        }
    }
    let action = match proposal.kind {
        Kind::Create => "create",
        Kind::Patch { .. } => "edit",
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

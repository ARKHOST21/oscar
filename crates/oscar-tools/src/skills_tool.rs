//! Tools that let the agent read and author skills.
//!
//! Creation goes through the same `lint` the CLI uses, so a skill the model
//! writes cannot bypass the description limit.

use async_trait::async_trait;
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use oscar_learn::proposal::{Kind, Offered, Proposal, ProposalStore, Scores, new_id};
use oscar_skills::Library;
use serde_json::json;
use std::sync::Arc;

pub struct SkillView {
    library: Arc<Library>,
}

impl SkillView {
    pub fn new(library: Arc<Library>) -> Self {
        Self { library }
    }
}

#[async_trait]
impl Tool for SkillView {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill_view".into(),
            description: "Read a skill's instructions by name (the name in the skill index). \
                          Pass `file` to read one of the skill's other files, e.g. \
                          `references/configuration.md`; the main page lists them. A long \
                          text comes in parts, and the reply lists the sections that \
                          follow: read those your task touches with `offset`."
                .into(),
            parameters: json!({
                "type":"object",
                "properties":{
                    "name":{"type":"string"},
                    "file":{"type":"string","description":"a file inside the skill, relative to its folder"},
                    "offset":{"type":"integer","description":"character to read on from, as a cut reply names it"}
                },
                "required":["name"],
                "additionalProperties":false
            }),
            needs_approval: false,
        }
    }

    /// Only reads: runs alongside other reads of the same reply.
    fn parallel_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let name =
            args.get("name")
                .and_then(|v| v.as_str())
                .ok_or_else(|| ToolError::InvalidArgs {
                    tool: "skill_view".into(),
                    message: "missing 'name'".into(),
                })?;
        // The skill's own text (its notes come after it, see below), so a
        // long skill never cuts its notes off.
        // Turned off (everywhere, or on this library's surface): the
        // refusal names the setting that does it.
        if self.library.is_disabled(name)
            && let Err(e) = self.library.get_enabled(name)
        {
            return Ok(ToolOutput::error(e.to_string()));
        }
        let skill = match self.library.get(name) {
            Ok(skill) => skill,
            Err(e) => return Ok(ToolOutput::error(e.to_string())),
        };
        let notes = self.library.notes_section(&skill);
        let Some(dir) = skill.path.parent().map(|p| p.to_path_buf()) else {
            return Ok(ToolOutput::error("skill has no folder".to_string()));
        };
        // A whole number however the model wrote it (`32000` or `32000.0`).
        let offset = args
            .get("offset")
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
            .unwrap_or(0) as usize;
        match args
            .get("file")
            .and_then(|v| v.as_str())
            .filter(|f| !f.trim().is_empty())
        {
            // A later part of a long skill: its text alone (the notes and
            // the list of files came with the first part).
            None if offset > 0 => Ok(part(&skill.body, offset, true)),
            None => {
                self.library.record_use(name, skill.agent_managed);
                let mut body = part(&skill.body, 0, true).content;
                if let Some(notes) = notes {
                    let count = notes.chars().count();
                    let shown: String = notes.chars().take(NOTES_CHARS).collect();
                    body = format!("{}\n\n{}", body.trim_end(), shown.trim_end());
                    if count > NOTES_CHARS {
                        body.push_str(&format!(
                            "\n… [the first {NOTES_CHARS} of {count} characters of the notes]"
                        ));
                    }
                }
                let related = self.library.related(name);
                if !related.is_empty() {
                    body.push_str(&format!(
                        "\n\nRelated skills: {}. If this task is about one of them too, read it \
                         before you act.",
                        related.join(", ")
                    ));
                }
                let files = skill_files(&dir);
                if !files.is_empty() {
                    body.push_str(&format!(
                        "\n\n---\nOther files in this skill (read with skill_view name={name:?} file=...): {}",
                        files.join(", ")
                    ));
                    // In host mode the folder is readable in place: scripts run
                    // from there (the workspace sandbox cannot see it).
                    if matches!(ctx.reach, oscar_core::Reach::Host { .. }) {
                        body.push_str(&format!(
                            "\nSkill folder: {} (host mode: run its scripts in place, e.g. \
                             `python3 {}/scripts/<name>.py`; do not edit files there)",
                            dir.display(),
                            dir.display()
                        ));
                    }
                }
                Ok(ToolOutput::ok(body))
            }
            Some(file) => match read_skill_file(&dir, file) {
                Ok(text) => Ok(part(&text, offset, file.ends_with(".md"))),
                Err(e) => Ok(ToolOutput::error(e)),
            },
        }
    }
}

/// How much of a skill's text one call returns, in characters. Room for
/// every skill that ships with Oscar in one part (a test holds that).
pub const VIEW_CHARS: usize = 32_000;

/// Characters of a skill's notes shown: more than notes get (see
/// [`oscar_skills::sections::ROOM`]), several accepted at once included.
const NOTES_CHARS: usize = oscar_skills::sections::ROOM * 2;

/// Headings of the unread rest named at most.
const HEADINGS: usize = 40;

/// The part of `text` from character `offset`: at most [`VIEW_CHARS`], cut
/// at a line end where one is near, and saying how to read on when more
/// follows, with the headings of what does and where each starts, so no
/// part of a long skill is out of reach or goes unnoticed. Only Markdown has
/// `headings`: a `#` in a script is a comment.
fn part(text: &str, offset: usize, headings: bool) -> ToolOutput {
    let total = text.chars().count();
    if offset >= total && offset > 0 {
        return ToolOutput::error(format!(
            "nothing from character {offset} on: the text has {total} characters"
        ));
    }
    let rest: String = text.chars().skip(offset).collect();
    if total - offset <= VIEW_CHARS {
        return ToolOutput::ok(rest);
    }
    let mut page: String = rest.chars().take(VIEW_CHARS).collect();
    // End on a whole line when that gives up less than half of the part.
    if let Some(line_end) = page.rfind('\n')
        && page[..line_end].chars().count() >= VIEW_CHARS / 2
    {
        page.truncate(line_end + 1);
    }
    let end = offset + page.chars().count();
    ToolOutput::ok(format!(
        "{page}\n… [characters {offset} to {end} of {total}; read on with offset={end}]{}",
        if headings {
            following(text, end)
        } else {
            String::new()
        }
    ))
}

/// The headings of `text` from character `from` on, each with the offset it
/// starts at: what a cut reply leaves unread. Empty when there is none.
fn following(text: &str, from: usize) -> String {
    let start = text
        .char_indices()
        .nth(from)
        .map_or(text.len(), |(at, _)| at);
    let mut found: Vec<_> = oscar_skills::sections::sections(text)
        .into_iter()
        .filter(|s| s.start >= start)
        .collect();
    // Too many to list: the higher ones.
    let mut deepest = 6;
    while found.len() > HEADINGS && deepest > 1 {
        deepest -= 1;
        if !found.iter().any(|s| s.level <= deepest) {
            break;
        }
        found.retain(|s| s.level <= deepest);
    }
    if found.is_empty() {
        return String::new();
    }
    let more = found.len().saturating_sub(HEADINGS);
    let mut out = String::from(
        "\nNot read yet; read what your task touches before you go on (offset: section):",
    );
    let (mut chars, mut at) = (from, start);
    for section in found.iter().take(HEADINGS) {
        chars += text[at..section.start].chars().count();
        at = section.start;
        let title: String = section.title.chars().take(100).collect();
        out.push_str(&format!("\n- {chars}: {title}"));
    }
    if more > 0 {
        out.push_str(&format!("\n- and {more} more"));
    }
    out
}

pub struct SkillCreate {
    proposals: ProposalStore,
    library: Arc<Library>,
}

impl SkillCreate {
    pub fn new(proposals: ProposalStore, library: Arc<Library>) -> Self {
        Self { proposals, library }
    }
}

#[async_trait]
impl Tool for SkillCreate {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill_create".into(),
            description: "Create a reusable skill. The description is limited to 60 characters \
                          because it is what appears in the always-loaded index."
                .into(),
            parameters: json!({
                "type":"object",
                "properties":{
                    "name":{"type":"string","description":"lowercase-hyphenated, <=64 chars"},
                    "description":{"type":"string","description":"one sentence, <=60 chars: for which tasks to read it"},
                    "body":{"type":"string","description":"markdown; include '## When to Use'"}
                },
                "required":["name","description","body"],
                "additionalProperties":false
            }),
            needs_approval: true,
        }
    }

    async fn run(
        &self,
        args: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let get = |k: &str| -> Result<String, ToolError> {
            args.get(k)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| ToolError::InvalidArgs {
                    tool: "skill_create".into(),
                    message: format!("missing '{k}'"),
                })
        };
        let body = get("body")?;
        let name = get("name")?;
        // Accepting it would be refused: not offered.
        if let Ok(taken) = self.library.get(&name) {
            return Ok(ToolOutput::error(format!(
                "not proposed: `{name}` ({}) is already a skill; change that one, or give a \
                 skill of its own another name",
                taken.description
            )));
        }
        if !oscar_skills::sections::fits("", &body) {
            return Ok(ToolOutput::error(format!(
                "not proposed: the skill is {} characters long, and all of it is read each time \
                 it is used (at most {}); keep what every such task needs, and add what is \
                 needed only sometimes as files of it with skill_manage once it is accepted",
                body.trim_end().chars().count(),
                oscar_skills::sections::ROOM
            )));
        }
        let proposal = Proposal {
            id: new_id(),
            kind: Kind::Create,
            name,
            description: get("description")?,
            body: body.clone(),
            diff: format!("+ {}\n", body.replace('\n', "\n+ ")),
            // Manual creation carries no rubric score; a human decides.
            scores: Scores::default(),
            rationale: "created by the model; requires review".into(),
            created_at: chrono::Utc::now(),
            files: Vec::new(),
            source: Some("agent".into()),
            overlaps: None,
            joined: Vec::new(),
        };
        // Accepting it would be refused: not offered.
        if let Some(issue) = proposal.privacy_issue() {
            return Ok(ToolOutput::error(format!(
                "not proposed: the skill {issue}; skills are shared and synced, so write it \
                 without this machine's names, paths or keys"
            )));
        }
        // Another draft of it that waits: the user picks one of them.
        let drafts: Vec<String> = self
            .proposals
            .list()
            .unwrap_or_default()
            .into_iter()
            .filter(|p| matches!(p.kind, Kind::Create) && p.name == proposal.name)
            .map(|p| p.id)
            .collect();
        let beside = if drafts.is_empty() {
            String::new()
        } else {
            format!(
                "; another draft of `{}` waits too ({}), and only one of them can be accepted: \
                 tell the user which one you mean",
                proposal.name,
                drafts.join(", ")
            )
        };
        match self.proposals.offer(&proposal) {
            Ok(Offered::New) => Ok(ToolOutput::ok(format!(
                "proposal {id} saved to {}; a human must accept it with `oscar proposals accept \
                 {id}`{beside}",
                self.proposals.path(&proposal.id).display(),
                id = proposal.id
            ))),
            Ok(Offered::Already { id }) => Ok(ToolOutput::ok(format!(
                "proposal {id}, waiting for a human's yes, already says this: nothing new was \
                 proposed"
            ))),
            Err(e) => Ok(ToolOutput::error(e)),
        }
    }
}

/// Files of a skill other than SKILL.md, relative to its folder, sorted.
fn skill_files(dir: &std::path::Path) -> Vec<String> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(rel) = path.strip_prefix(root) {
                let rel = rel.to_string_lossy().replace('\\', "/");
                if rel != "SKILL.md" {
                    out.push(rel);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// One file inside a skill's folder; never outside it (no absolute paths,
/// no `..`, and the real path must stay inside, so symlinks cannot escape).
fn read_skill_file(dir: &std::path::Path, file: &str) -> Result<String, String> {
    let rel = std::path::Path::new(file);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err(format!("'{file}' must be a path inside the skill folder"));
    }
    let root = dir
        .canonicalize()
        .map_err(|e| format!("skill folder: {e}"))?;
    let real = root
        .join(rel)
        .canonicalize()
        .map_err(|_| format!("no file '{file}' in this skill"))?;
    if !real.starts_with(&root) || !real.is_file() {
        return Err(format!("no file '{file}' in this skill"));
    }
    let bytes = std::fs::read(&real).map_err(|e| format!("{file}: {e}"))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

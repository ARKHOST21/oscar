//! `skill_manage` and `skills_list`: the agent edits the user's own skills
//! directly (each change asks, like a file write), and lists every skill
//! with where it comes from.
//!
//! Only the user's skill folder (`$OSCAR_HOME/skills`) is written. Bundled,
//! plugin, project and extra skills are never changed, and their names are
//! not taken. Every change is linted (the same rules as `oscar skills
//! lint`), checked for private details (home paths, keys) and scanned like
//! an installed skill (text that steers the model, reaches for credentials
//! or sends data away is refused). A deleted skill goes to the archive,
//! where `oscar skills restore` brings it back.
//!
//! A skill the user locked (`oscar skills lock`) is never changed, and a
//! pinned one never deleted. Every change is in the skill ledger with a
//! backup of the skill as it was (`oscar skills history`, `oscar skills
//! rollback`). New skills go to `skills_create_dir` when it is set.

use async_trait::async_trait;
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use oscar_skills::{Library, Origin, Severity};
use serde_json::json;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Largest file `skill_manage` writes.
const MAX_FILE_BYTES: usize = 1024 * 1024;

pub struct SkillManage {
    library: Arc<Library>,
    /// Who the ledger says made the change: `agent` (the model, default),
    /// `review` or `learn` (applied directly).
    actor: String,
    /// A note on each ledger entry (where the content came from); empty:
    /// none.
    note: String,
}

impl SkillManage {
    pub fn new(library: Arc<Library>) -> Self {
        Self {
            library,
            actor: "agent".into(),
            note: String::new(),
        }
    }

    /// Record changes in the ledger as made by `actor`.
    pub fn with_actor(mut self, actor: &str) -> Self {
        self.actor = actor.to_string();
        self
    }

    /// Put `note` on the ledger entries of the changes (e.g. the address
    /// `/learn` read the content from).
    pub fn with_note(mut self, note: &str) -> Self {
        self.note = note.to_string();
        self
    }
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgs {
        tool: "skill_manage".into(),
        message: message.into(),
    }
}

/// A skill name: lowercase letters, digits and hyphens.
fn check_name(name: &str) -> Result<(), ToolError> {
    let ok = !name.is_empty()
        && name.chars().count() <= oscar_skills::NAME_MAX
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if ok {
        Ok(())
    } else {
        Err(invalid(format!(
            "`{name}` is not a skill name: lowercase letters, digits and hyphens, at most {} \
             characters",
            oscar_skills::NAME_MAX
        )))
    }
}

/// A path inside a skill folder: relative, plain names only.
fn inside(file: &str) -> Result<PathBuf, ToolError> {
    let rel = Path::new(file.trim());
    if file.trim().is_empty()
        || rel.is_absolute()
        || rel.components().any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(invalid(format!(
            "`{file}` must be a path inside the skill folder, like references/notes.md"
        )));
    }
    if rel
        .components()
        .any(|c| matches!(c, Component::Normal(n) if n == ".git"))
    {
        return Err(invalid("skill files never go inside .git"));
    }
    Ok(rel.to_path_buf())
}

/// Lint failures and warnings of a SKILL.md text, and the parsed skill.
/// `before`: the text it replaces. A skill someone else wrote keeps its
/// author and is judged as an installed skill: the rules that Oscar signs
/// as `Oscar` and writes short descriptions are for what it writes.
fn lint_text(
    name: &str,
    text: &str,
    path: &Path,
    before: Option<&str>,
) -> Result<Vec<String>, ToolError> {
    let skill = oscar_skills::parse(text, path, Origin::User).map_err(|e| {
        ToolError::Failed(format!(
            "SKILL.md: {e}. It starts with frontmatter:\n---\nname: {name}\ndescription: One \
             short sentence, at most 60 characters.\nauthor: Oscar\n---\n# Title\n\n## When to \
             Use\n…"
        ))
    })?;
    if !skill.name.is_empty() && skill.name != name {
        return Err(ToolError::Failed(format!(
            "the frontmatter names `{}` but the skill is `{name}`; they must match",
            skill.name
        )));
    }
    let mut skill = skill;
    skill.name = name.to_string();
    // Someone else's skill, changed with its author kept: judged as an
    // installed skill is (the house rules on the author and the
    // description are for what Oscar writes).
    let theirs = skill.author != "Oscar"
        && before
            .and_then(|b| oscar_skills::parse(b, path, Origin::User).ok())
            .is_some_and(|b| b.author == skill.author);
    let lints = if theirs {
        oscar_skills::lint_installed(&skill)
    } else {
        oscar_skills::lint(&skill)
    };
    let fails: Vec<String> = lints
        .iter()
        .filter(|l| l.severity == Severity::Fail)
        .map(|l| format!("{}: {}", l.field, l.message))
        .collect();
    if !fails.is_empty() {
        return Err(ToolError::Failed(format!(
            "the skill does not pass the lint: {}",
            fails.join("; ")
        )));
    }
    Ok(lints
        .iter()
        .filter(|l| l.severity == Severity::Warn)
        .map(|l| format!("{}: {}", l.field, l.message))
        .collect())
}

/// Refuse a text of a skill that gets longer than one may be: SKILL.md (its
/// text without the frontmatter) and what is under `references/`. One that
/// is too long already may change as long as it does not grow.
fn fits(file: &str, before: Option<&str>, after: &str) -> Result<(), ToolError> {
    let main = file == "SKILL.md";
    let file = file.to_lowercase();
    if !main && !(file.starts_with("references/") && file.ends_with(".md")) {
        return Ok(());
    }
    let text = |t: &str| match main {
        true => oscar_skills::split_frontmatter(t)
            .map_or(t, |(_, body)| body)
            .to_string(),
        false => t.to_string(),
    };
    let (was, is) = (before.map(text).unwrap_or_default(), text(after));
    if oscar_skills::sections::fits(&was, &is) {
        return Ok(());
    }
    let room = oscar_skills::sections::ROOM;
    Err(ToolError::Failed(format!(
        "{file} would be {} characters long (it has {}; at most {room}, or no longer than it is): \
         {}",
        is.trim_end().chars().count(),
        was.trim_end().chars().count(),
        if main {
            "all of it is read each time the skill is used, so work the change into what is \
             there, and put what is needed only sometimes in references/<topic>.md with a line \
             that says when to read it"
        } else {
            "work the change into what is there, or use a file of its own topic"
        }
    )))
}

/// Refuse text a skill must not carry: private details, and what the
/// installed-skill scan calls dangerous.
fn screen(file: &str, text: &str) -> Result<(), ToolError> {
    if let Some(issue) = oscar_skills::privacy_issue(text) {
        return Err(ToolError::Failed(format!("{file}: {issue}")));
    }
    let report = oscar_skills::hub::guard::scan([(file, text.as_bytes(), false)]);
    let dangers: Vec<String> = report
        .findings
        .iter()
        .filter(|f| f.level == oscar_skills::hub::guard::Level::Danger)
        .map(|f| {
            if f.line > 0 {
                format!("line {}: {}", f.line, f.message)
            } else {
                f.message.clone()
            }
        })
        .collect();
    if !dangers.is_empty() {
        return Err(ToolError::Failed(format!(
            "{file} was refused by the skill scan: {}",
            dangers.join("; ")
        )));
    }
    if let Some(what) = oscar_approval::content::invisible(text) {
        return Err(ToolError::Failed(format!(
            "{file} contains an invisible or direction-changing character {what}"
        )));
    }
    Ok(())
}

/// Write a file, creating its folders, without an executable bit.
fn write(path: &Path, text: &str) -> Result<(), ToolError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| ToolError::Failed(format!("create {}: {e}", parent.display())))?;
    }
    let tmp = path.with_extension("oscar-tmp");
    std::fs::write(&tmp, text)
        .and_then(|_| std::fs::rename(&tmp, path))
        .map_err(|e| ToolError::Failed(format!("write {}: {e}", path.display())))
}

impl SkillManage {
    /// The folder of the user's skill `name`, which must exist and be
    /// Oscar's to change.
    fn owned(&self, name: &str) -> Result<PathBuf, ToolError> {
        let dir = self.library.skill_dir(name);
        let file = dir.join("SKILL.md");
        if !file.is_file() {
            return match self.library.get(name) {
                Ok(skill) => Err(ToolError::Failed(format!(
                    "`{name}` is a {} skill: skill_manage changes only your own skills in \
                     the skill folder",
                    origin_label(&self.library, &skill)
                ))),
                Err(_) => Err(ToolError::Failed(format!(
                    "no skill `{name}` in your skill folder (skills_list shows them; create it \
                     with action create)"
                ))),
            };
        }
        // The real folder must be inside a real skill folder of the user's
        // (no link leading elsewhere).
        let real = dir
            .canonicalize()
            .map_err(|e| ToolError::Failed(format!("{}: {e}", dir.display())))?;
        let inside = self.library.writable_roots().into_iter().any(|root| {
            root.canonicalize()
                .is_ok_and(|root| real.starts_with(&root) && real != root)
        });
        if !inside {
            return Err(ToolError::Failed(format!(
                "`{name}` leads outside your skill folder; refusing to change it"
            )));
        }
        Ok(real)
    }

    /// Refuse a change the user's flags forbid.
    fn allowed(&self, name: &str, action: &str) -> Result<(), ToolError> {
        let flags = self.library.flags_of(name);
        if flags.locked && action != "create" {
            return Err(ToolError::Failed(format!(
                "`{name}` is locked: nothing but the user changes it. Describe the change you \
                 wanted so they can decide (`oscar skills unlock {name}` lets it change again)"
            )));
        }
        if action == "delete" && (flags.pinned || self.library.get(name).is_ok_and(|s| s.pinned)) {
            return Err(ToolError::Failed(format!(
                "`{name}` is pinned and is not deleted (`oscar skills unpin {name}` first); \
                 edits still work"
            )));
        }
        Ok(())
    }

    fn create(&self, name: &str, content: &str) -> Result<String, ToolError> {
        if self.library.is_bundled(name) {
            return Err(ToolError::Failed(format!(
                "a bundled skill is named `{name}`; pick another name"
            )));
        }
        if let Ok(existing) = self.library.get(name) {
            return Err(ToolError::Failed(format!(
                "a {} skill is already named `{name}`{}",
                origin_label(&self.library, &existing),
                if existing.origin == Origin::User || existing.origin == Origin::Agent {
                    "; change it with action edit or patch"
                } else {
                    "; pick another name"
                }
            )));
        }
        let dir = self.library.skill_dir(name);
        if dir.exists() {
            return Err(ToolError::Failed(format!(
                "{} already exists; pick another name",
                dir.display()
            )));
        }
        let warnings = lint_text(name, content, &dir.join("SKILL.md"), None)?;
        self.no_near_duplicate(name, content, &dir)?;
        fits("SKILL.md", None, content)?;
        screen("SKILL.md", content)?;
        write(&dir.join("SKILL.md"), content)?;
        Ok(with_warnings(
            format!(
                "created skill `{name}` in {} (it is in the skill index from the next session; \
                 skill_view reads it now)",
                dir.display()
            ),
            &warnings,
        ))
    }

    /// Propose `content` as notes on the bundled or plugin skill `name`:
    /// screened like a skill's text, saved as a proposal for the user to
    /// accept.
    fn note(&self, name: &str, content: &str, old: Option<&str>) -> Result<String, ToolError> {
        let skill = self
            .library
            .get(name)
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        if matches!(
            skill.origin,
            oscar_skills::Origin::User | oscar_skills::Origin::Agent
        ) {
            return Err(ToolError::Failed(format!(
                "`{name}` is a skill of yours: change it with action edit or patch (notes are \
                 for skills that ship with Oscar or a plugin)"
            )));
        }
        if !oscar_skills::notes::takes_notes(&skill) {
            return Err(ToolError::Failed(format!(
                "`{name}` is a {} skill: notes are only kept on skills that ship with Oscar or a \
                 plugin",
                skill.origin.label()
            )));
        }
        if self.library.is_locked(name) {
            return Err(ToolError::Failed(format!(
                "`{name}` is locked: nothing is added to it; tell the user what you would add"
            )));
        }
        if self.library.is_disabled(name) {
            return Err(ToolError::Failed(format!(
                "`{name}` is turned off: notes on it would not load"
            )));
        }
        let content = content.trim();
        if content.is_empty() {
            return Err(invalid("the notes are empty"));
        }
        let kept = self.library.notes(name).map(|n| n.text).unwrap_or_default();
        let kept = kept.trim();
        let old = old.map(str::trim).filter(|o| !o.is_empty());
        if let Some(old) = old
            && kept.matches(old).count() != 1
        {
            return Err(ToolError::Failed(format!(
                "`old` must be in the notes kept beside `{name}` exactly once; read them with \
                 skill_view (the skill's own text stays as it is: note what holds instead)"
            )));
        }
        if old.is_none() && oscar_skills::notes::holds(kept, content) {
            return Err(ToolError::Failed(format!(
                "the notes kept beside `{name}` already say this, word for word: nothing to \
                 propose"
            )));
        }
        if let Some(issue) = oscar_skills::privacy_issue(content) {
            return Err(ToolError::Failed(format!("the notes: {issue}")));
        }
        screen(oscar_skills::notes::NOTES_FILE, content)?;
        let now = match old {
            Some(old) => kept.replacen(old, content, 1),
            None => oscar_skills::sections::add(kept, content),
        };
        if !oscar_skills::sections::fits(kept, &now) {
            return Err(ToolError::Failed(format!(
                "the notes on `{name}` would be {} characters long (at most {}): correct or \
                 shorten what they say with `old`",
                now.chars().count(),
                oscar_skills::sections::ROOM
            )));
        }
        let mut proposal = oscar_learn::Proposal::notes(
            &skill,
            content,
            "Proposed by the agent in a conversation.",
            Default::default(),
            "agent",
        );
        if old.is_some() {
            proposal = proposal.in_place(kept, &now);
        }
        let store = oscar_learn::ProposalStore::new(self.library.root().join(".proposals"));
        let id = match store.offer(&proposal).map_err(ToolError::Failed)? {
            oscar_learn::Offered::New => proposal.id,
            oscar_learn::Offered::Already { id } => {
                return Err(ToolError::Failed(format!(
                    "the notes waiting for the user's yes on `{name}` ({id}) already say this, \
                     word for word: nothing to propose"
                )));
            }
        };
        Ok(format!(
            "proposed notes on the read-only skill `{name}` as {id}: once the user accepts them \
             (`accept {id}` in the chats, `oscar proposals accept {id}` on a shell) they are \
             kept beside the skill and load with it"
        ))
    }

    /// Refuse a new skill on the subject of one that exists (the background
    /// review's check: the words of name and description, see
    /// `oscar_learn::dedupe`): the index would hold two skills the model
    /// cannot tell apart. The text goes to that skill, or the new one says
    /// how it differs.
    fn no_near_duplicate(&self, name: &str, content: &str, dir: &Path) -> Result<(), ToolError> {
        let Ok(new) = oscar_skills::parse(content, &dir.join("SKILL.md"), Origin::User) else {
            return Ok(());
        };
        // A skill the user turned off never loads: a new one may replace it.
        let Some((other, _)) =
            oscar_learn::dedupe::nearest_where(&self.library, name, &new.description, |s| {
                oscar_learn::dedupe::active(&self.library, s)
            })
        else {
            return Ok(());
        };
        let Ok(existing) = self.library.get(&other) else {
            return Ok(());
        };
        let differs = "If yours is a different task, give it a name and a description that say \
                       how it differs.";
        // Notes are offered only where they can be kept.
        let notes = if oscar_skills::notes::takes_notes(&existing) {
            "; what it lacks can be proposed as notes kept beside it (action note), which the \
             user accepts"
        } else {
            ""
        };
        Err(ToolError::Failed(
            if oscar_learn::dedupe::changeable(&self.library, &existing) {
                format!(
                    "`{other}` ({}) is already a skill on this subject: add to it with action \
                     patch or edit instead of creating `{name}`. {differs}",
                    existing.description
                )
            } else {
                format!(
                    "the {} skill `{other}` ({}) already covers this subject, and Oscar does not \
                     change it: read it with skill_view{notes}. {differs}",
                    if self.library.is_locked(&other) {
                        "locked"
                    } else {
                        origin_label(&self.library, &existing)
                    },
                    existing.description
                )
            },
        ))
    }

    fn edit(&self, name: &str, content: &str) -> Result<String, ToolError> {
        let dir = self.owned(name)?;
        let before = std::fs::read_to_string(dir.join("SKILL.md")).ok();
        let warnings = lint_text(name, content, &dir.join("SKILL.md"), before.as_deref())?;
        fits("SKILL.md", before.as_deref(), content)?;
        screen("SKILL.md", content)?;
        write(&dir.join("SKILL.md"), content)?;
        Ok(with_warnings(format!("rewrote skill `{name}`"), &warnings))
    }

    fn patch(
        &self,
        name: &str,
        file: Option<&str>,
        old: &str,
        new: &str,
    ) -> Result<String, ToolError> {
        let dir = self.owned(name)?;
        let rel = match file {
            Some(f) => inside(f)?,
            None => PathBuf::from("SKILL.md"),
        };
        let path = dir.join(&rel);
        let shown = rel.display().to_string();
        let text = std::fs::read_to_string(&path)
            .map_err(|e| ToolError::Failed(format!("{shown}: {e}")))?;
        if old.is_empty() {
            return Err(invalid("`old` must not be empty"));
        }
        let hits = text.matches(old).count();
        if hits == 0 {
            return Err(ToolError::Failed(format!("`old` not found in {shown}")));
        }
        if hits > 1 {
            return Err(ToolError::Failed(format!(
                "`old` is ambiguous ({hits} matches) in {shown}; include more context"
            )));
        }
        let updated = text.replacen(old, new, 1);
        let warnings = if shown == "SKILL.md" {
            lint_text(name, &updated, &path, Some(&text))?
        } else {
            Vec::new()
        };
        fits(&shown, Some(&text), &updated)?;
        screen(&shown, &updated)?;
        write(&path, &updated)?;
        let diff = crate::syntax::unified_diff(&shown, &text, &updated, 30);
        Ok(with_warnings(
            format!("patched {shown} of skill `{name}`\n{diff}"),
            &warnings,
        ))
    }

    fn delete(&self, name: &str) -> Result<String, ToolError> {
        self.owned(name)?;
        let archive = self.library.root().join(".archive");
        let target = archive.join(name);
        if target.exists() {
            // An older archived copy keeps a dated name.
            let stamp = chrono::Utc::now().format("%Y%m%d%H%M%S");
            let aside = archive.join(format!("{name}.{stamp}"));
            std::fs::rename(&target, &aside)
                .map_err(|e| ToolError::Failed(format!("archive: {e}")))?;
        }
        let to = self
            .library
            .archive(name)
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        Ok(format!(
            "deleted skill `{name}`: moved to {} (`oscar skills restore {name}` brings it back)",
            to.display()
        ))
    }

    fn write_file(&self, name: &str, file: &str, content: &str) -> Result<String, ToolError> {
        let dir = self.owned(name)?;
        let rel = inside(file)?;
        if rel == Path::new("SKILL.md") {
            return Err(invalid(
                "SKILL.md is changed with action edit or patch (they lint it)",
            ));
        }
        if content.len() > MAX_FILE_BYTES {
            return Err(ToolError::Failed(format!(
                "{file} is {} bytes; skill files are at most {MAX_FILE_BYTES}",
                content.len()
            )));
        }
        if content.contains("<redacted:") {
            return Err(ToolError::Failed(
                "the content contains a redaction marker; refusing to write a masked secret".into(),
            ));
        }
        screen(file, content)?;
        let path = dir.join(&rel);
        // Folders below the skill's own may exist as links: the real
        // parent must stay inside the skill.
        if let Some(parent) = path.parent()
            && let Ok(real) = parent.canonicalize()
            && !real.starts_with(&dir)
        {
            return Err(ToolError::Failed(format!(
                "{file} leads outside the skill folder"
            )));
        }
        if path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            return Err(ToolError::Failed(format!(
                "{file} is a link; refusing to write through it"
            )));
        }
        fits(
            &rel.display().to_string(),
            std::fs::read_to_string(&path).ok().as_deref(),
            content,
        )?;
        write(&path, content)?;
        let mut out = format!("wrote {} bytes to {file} in skill `{name}`", content.len());
        if let Some(warning) = crate::syntax::check(&path, content) {
            out.push('\n');
            out.push_str(&warning);
        }
        Ok(out)
    }

    fn remove_file(&self, name: &str, file: &str) -> Result<String, ToolError> {
        let dir = self.owned(name)?;
        let rel = inside(file)?;
        if rel == Path::new("SKILL.md") {
            return Err(invalid(
                "SKILL.md is the skill itself; delete the skill with action delete",
            ));
        }
        let path = dir.join(&rel);
        let meta = path
            .symlink_metadata()
            .map_err(|_| ToolError::Failed(format!("no file {file} in skill `{name}`")))?;
        if meta.is_dir() {
            return Err(ToolError::Failed(format!(
                "{file} is a folder; remove the files in it"
            )));
        }
        std::fs::remove_file(&path).map_err(|e| ToolError::Failed(format!("{file}: {e}")))?;
        // Empty folders left behind go too, up to the skill's own.
        let mut parent = path.parent().map(Path::to_path_buf);
        while let Some(p) = parent {
            if p == dir || std::fs::remove_dir(&p).is_err() {
                break;
            }
            parent = p.parent().map(Path::to_path_buf);
        }
        Ok(format!("removed {file} from skill `{name}`"))
    }
}

fn with_warnings(mut out: String, warnings: &[String]) -> String {
    if !warnings.is_empty() {
        out.push_str(&format!("\nlint warnings: {}", warnings.join("; ")));
    }
    out
}

/// Where a skill comes from, in words.
fn origin_label(library: &Library, skill: &oscar_skills::Skill) -> &'static str {
    match skill.origin {
        Origin::Bundled
            if library
                .plugin_roots()
                .iter()
                .any(|r| skill.path.starts_with(r)) =>
        {
            "plugin"
        }
        other => other.label(),
    }
}

#[async_trait]
impl Tool for SkillManage {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skill_manage".into(),
            description: "Create, change and delete your own skills (the user's skill folder; \
                          bundled, plugin and project skills are never changed). Actions: \
                          create (name, content: the whole SKILL.md with frontmatter: name, \
                          description of at most 60 characters ending in a period, author: \
                          Oscar; and a '## When to Use' section), edit (replace SKILL.md with \
                          content), patch (replace the exact text `old` with `new`, once; \
                          `file` for another file of the skill), delete (moves it to the \
                          archive), write_file (file, content: a supporting file such as \
                          references/notes.md), remove_file (file), note (name of a bundled \
                          or plugin skill, content: what it lacks; `old`: the text of its notes \
                          that content replaces, if any; proposed as notes kept beside it, which \
                          the user accepts). A lesson goes into the section it belongs to, in \
                          place of what it corrects, not at the end as one more. SKILL.md and \
                          each file in references/ hold 12000 characters at most: SKILL.md what \
                          every such task needs, a file what is needed only sometimes. Every \
                          change is linted and needs approval."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {"type": "string", "enum": ["create", "edit", "patch", "delete", "write_file", "remove_file", "note"]},
                    "name": {"type": "string", "description": "the skill's name (lowercase-hyphenated)"},
                    "content": {"type": "string", "description": "create/edit: the whole SKILL.md; write_file: the file's text; note: the notes"},
                    "old": {"type": "string", "description": "patch/note: the exact text to replace (must occur once)"},
                    "new": {"type": "string", "description": "patch: the replacement"},
                    "file": {"type": "string", "description": "write_file/remove_file/patch: a path inside the skill folder"}
                },
                "required": ["action", "name"],
                "additionalProperties": false
            }),
            needs_approval: true,
        }
    }

    /// What `run` refuses before it changes anything, on the same
    /// arguments (see [`Tool::refuses`]): a name or action it cannot take,
    /// a skill the user locked or pinned, or one that is not the user's
    /// own. Notes are left to `run` (they are proposed, never written).
    fn refuses(&self, args: &serde_json::Value, _ctx: &ToolContext) -> Option<String> {
        let action = args.get("action")?.as_str()?;
        let name = args.get("name")?.as_str()?.trim();
        if action == "note" {
            return None;
        }
        let refused = (|| {
            check_name(name)?;
            if !matches!(
                action,
                "create" | "edit" | "patch" | "delete" | "write_file" | "remove_file"
            ) {
                return Err(invalid(format!("unknown action '{action}'")));
            }
            self.allowed(name, action)?;
            if action != "create" {
                self.owned(name)?;
            }
            Ok(())
        })();
        refused.err().map(|e: ToolError| e.to_string())
    }

    async fn run(
        &self,
        args: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let text = |key: &str| args.get(key).and_then(|v| v.as_str());
        let need = |key: &str| text(key).ok_or_else(|| invalid(format!("missing '{key}'")));
        let action = need("action")?;
        let name = need("name")?.trim();
        check_name(name)?;
        // Notes on a read-only skill are proposed, never written: the user
        // accepts them (and nothing of the skill changes).
        if action == "note" {
            let old = args.get("old").and_then(|v| v.as_str());
            return self.note(name, need("content")?, old).map(ToolOutput::ok);
        }
        if !matches!(
            action,
            "create" | "edit" | "patch" | "delete" | "write_file" | "remove_file"
        ) {
            return Err(invalid(format!("unknown action '{action}'")));
        }
        self.allowed(name, action)?;
        // The skill as it is now goes into the ledger's backup first.
        let ledger = oscar_skills::ledger::Ledger::of(&self.library);
        let change = ledger
            .begin(&self.library, name, action, &self.actor, &self.note)
            .ok();
        let result = (|| match action {
            "create" => self.create(name, need("content")?),
            "edit" => self.edit(name, need("content")?),
            "patch" => self.patch(name, text("file"), need("old")?, need("new")?),
            "delete" => self.delete(name),
            "write_file" => self.write_file(name, need("file")?, need("content")?),
            _ => self.remove_file(name, need("file")?),
        })();
        if let Some(change) = change {
            match &result {
                Ok(_) => {
                    let _ = ledger.commit(&change);
                }
                Err(_) => ledger.abandon(&change),
            }
        }
        result.map(ToolOutput::ok)
    }
}

/// `skills_list`: every skill with its description and where it comes from.
pub struct SkillsList {
    library: Arc<Library>,
}

impl SkillsList {
    pub fn new(library: Arc<Library>) -> Self {
        Self { library }
    }
}

#[async_trait]
impl Tool for SkillsList {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "skills_list".into(),
            description: "List the skills you have: name, description and origin (user, agent, \
                          bundled, plugin, project, extra). Only user and agent skills can be \
                          changed with skill_manage. Read one with skill_view."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "origin": {"type": "string", "description": "only skills of this origin"}
                },
                "additionalProperties": false
            }),
            needs_approval: false,
        }
    }

    /// Listing only reads.
    fn parallel_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }

    async fn run(
        &self,
        args: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let only = args
            .get("origin")
            .and_then(|v| v.as_str())
            .map(|o| o.trim().to_ascii_lowercase())
            .filter(|o| !o.is_empty());
        let skills = self
            .library
            .list()
            .map_err(|e| ToolError::Failed(e.to_string()))?;
        let rows: Vec<serde_json::Value> = skills
            .iter()
            .map(|s| (s, origin_label(&self.library, s)))
            .filter(|(_, origin)| only.as_deref().is_none_or(|o| o == *origin))
            .map(|(s, origin)| {
                json!({
                    "name": s.name,
                    "description": s.description,
                    "origin": origin,
                    "editable": matches!(s.origin, Origin::User | Origin::Agent),
                })
            })
            .collect();
        Ok(ToolOutput::ok(
            json!({"count": rows.len(), "skills": rows}).to_string(),
        ))
    }
}

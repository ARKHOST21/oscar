//! Skills: the on-disk format, a lint that fails the build, and usage telemetry.
//!
//! A skill is a directory with a `SKILL.md`:
//!
//! ```markdown
//! ---
//! name: arxiv-search
//! description: Search arXiv papers by keyword or author.
//! version: 0.1.0
//! author: Oscar
//! metadata:
//!   created_by: agent
//! ---
//! # arXiv search
//! ...
//! ```
//!
//! The 60-character description limit is not cosmetic: the description is what
//! appears in the always-loaded index, so anything past that is silently cut
//! and never routes. `lint` counts characters and fails.
//!
//! A skill can say where it is offered (see [`Conditions`]): `platforms`
//! (operating systems and surfaces), `requires_tools` / `requires_toolsets`
//! (only while those are available) and `fallback_for_tools` /
//! `fallback_for_toolsets` (only while those are off). The index for a
//! [`View`] leaves out the skills it does not concern.

#![forbid(unsafe_code)]

pub mod bundled;
pub mod curator;
pub mod hub;
pub mod journey;
pub mod ledger;
pub mod notes;
pub mod sections;
pub mod trust;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use thiserror::Error;

pub const DESCRIPTION_MAX: usize = 60;
pub const NAME_MAX: usize = 64;
pub const AUTHOR: &str = "Oscar";

#[derive(Debug, Error)]
pub enum SkillError {
    #[error("{0}")]
    Parse(String),
    #[error("{0}")]
    Lint(String),
    #[error("io: {0}")]
    Io(String),
    #[error("skill '{0}' not found")]
    NotFound(String),
    #[error("skill '{0}' already exists")]
    Exists(String),
}

/// Where a skill lives. Provenance is a property of the directory, not of a
/// line the model can write: `created_by` is a management opt-in, not proof of
/// authorship.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Origin {
    /// Shipped with Oscar: read-only, never managed, never editable.
    Bundled,
    /// In the user's skill directory, no management marker.
    User,
    /// In the user's skill directory, opted in to agent maintenance.
    Agent,
    /// In the workspace's `.oscar/skills/`: repository content, used only
    /// once the user trusts the folder; read-only, never managed.
    Project,
    /// In a folder named in `skill_dirs`: used once trusted; read-only,
    /// never managed.
    Extra,
}

impl Origin {
    pub fn is_bundled(self) -> bool {
        self == Self::Bundled
    }
    /// From outside Oscar's home (a project or another folder): read-only
    /// here, and written by someone else.
    pub fn is_external(self) -> bool {
        matches!(self, Self::Project | Self::Extra)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Bundled => "bundled",
            Self::User => "user",
            Self::Agent => "agent",
            Self::Project => "project",
            Self::Extra => "extra",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    pub description: String,
    pub version: String,
    pub author: String,
    pub platforms: Vec<String>,
    pub origin: Origin,
    /// Curator opt-in marker. Never true for bundled skills.
    pub agent_managed: bool,
    pub pinned: bool,
    pub body: String,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Severity {
    Fail,
    Warn,
}

#[derive(Debug, Clone)]
pub struct Lint {
    pub severity: Severity,
    pub field: &'static str,
    pub message: String,
}

impl Lint {
    fn fail(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Fail,
            field,
            message: message.into(),
        }
    }
    fn warn(field: &'static str, message: impl Into<String>) -> Self {
        Self {
            severity: Severity::Warn,
            field,
            message: message.into(),
        }
    }
}

/// Split `---` frontmatter from the body.
pub fn split_frontmatter(text: &str) -> Result<(&str, &str), SkillError> {
    let text = text.trim_start_matches('\u{feff}');
    let rest = text
        .strip_prefix("---")
        .ok_or_else(|| SkillError::Parse("missing frontmatter (expected leading ---)".into()))?;
    let end = rest
        .find("\n---")
        .ok_or_else(|| SkillError::Parse("unterminated frontmatter".into()))?;
    let front = &rest[..end];
    let body = rest[end + 4..].trim_start_matches(['\r', '\n']);
    Ok((front, body))
}

fn scalar(front: &str, key: &str) -> Option<String> {
    for line in front.lines() {
        let line = line.trim_start();
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        let v = v.trim_matches('"').trim_matches('\'');
        return Some(v.to_string());
    }
    None
}

fn list(front: &str, key: &str) -> Vec<String> {
    let Some(raw) = scalar(front, key) else {
        return block_list(front, key);
    };
    raw.trim_start_matches('[')
        .trim_end_matches(']')
        .split(',')
        .map(|s| s.trim().trim_matches('"').trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

/// A list written as a block: `key:` alone on its line, then `- item`
/// lines indented further.
fn block_list(front: &str, key: &str) -> Vec<String> {
    let mut lines = front.lines();
    let indent = |l: &str| l.len() - l.trim_start().len();
    while let Some(line) = lines.next() {
        let Some((k, v)) = line.trim_start().split_once(':') else {
            continue;
        };
        if k.trim() != key || !v.trim().is_empty() {
            continue;
        }
        let depth = indent(line);
        let mut out = Vec::new();
        for item in lines.by_ref() {
            if item.trim().is_empty() {
                continue;
            }
            let Some(value) = item.trim_start().strip_prefix("- ") else {
                break;
            };
            if indent(item) < depth {
                break;
            }
            let value = value.trim().trim_matches('"').trim_matches('\'');
            if !value.is_empty() {
                out.push(value.to_string());
            }
        }
        return out;
    }
    Vec::new()
}

/// Operating systems a `platforms` entry may name, with their aliases.
const OS_NAMES: &[(&str, &[&str])] = &[
    ("linux", &["linux"]),
    ("macos", &["macos", "darwin", "mac", "osx"]),
    ("windows", &["windows", "win", "win32"]),
    ("freebsd", &["freebsd"]),
];

/// Surfaces a `platforms` entry may name, and the words for groups of them.
const SURFACE_NAMES: &[(&str, &[&str])] = &[
    ("cli", &["cli"]),
    ("tui", &["tui"]),
    ("matrix", &["matrix"]),
    ("telegram", &["telegram"]),
    ("discord", &["discord"]),
    ("slack", &["slack"]),
    ("api", &["api"]),
    ("acp", &["acp"]),
    ("cron", &["cron"]),
    ("terminal", &["cli", "tui"]),
    ("chat", &["matrix", "telegram", "discord", "slack"]),
    ("gateway", &["matrix", "telegram", "discord", "slack"]),
];

/// Toolset words other agents use for the groups Oscar calls otherwise.
fn toolset_alias(name: &str) -> &str {
    match name {
        "terminal" => "shell",
        "file" => "files",
        "search" => "web",
        other => other,
    }
}

/// Where a skill is offered, from its frontmatter (top level or under
/// `metadata`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conditions {
    /// Operating systems and surfaces (`linux`, `macos`, `cli`, `telegram`,
    /// `terminal`, `chat`); empty: everywhere.
    pub platforms: Vec<String>,
    /// Offered only while all these tools are available.
    pub requires_tools: Vec<String>,
    /// Offered only while all these toolsets (tool groups) are available.
    pub requires_toolsets: Vec<String>,
    /// Offered only while none of these tools is available.
    pub fallback_for_tools: Vec<String>,
    /// Offered only while none of these toolsets is available.
    pub fallback_for_toolsets: Vec<String>,
}

impl Conditions {
    /// Read from a SKILL.md text; no frontmatter means no conditions.
    pub fn of(text: &str) -> Self {
        let Ok((front, _)) = split_frontmatter(text) else {
            return Self::default();
        };
        let lower = |v: Vec<String>| v.into_iter().map(|s| s.to_ascii_lowercase()).collect();
        Self {
            platforms: lower(list(front, "platforms")),
            requires_tools: list(front, "requires_tools"),
            requires_toolsets: lower(list(front, "requires_toolsets")),
            fallback_for_tools: list(front, "fallback_for_tools"),
            fallback_for_toolsets: lower(list(front, "fallback_for_toolsets")),
        }
    }

    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// `platforms` entries that name neither an operating system nor a
    /// surface (they are ignored).
    pub fn unknown_platforms(&self) -> Vec<String> {
        self.platforms
            .iter()
            .filter(|p| {
                !OS_NAMES.iter().any(|(_, a)| a.contains(&p.as_str()))
                    && !SURFACE_NAMES.iter().any(|(n, _)| n == p)
            })
            .cloned()
            .collect()
    }

    /// `Ok` when the skill is offered in `view`, else why not.
    pub fn check(&self, view: &View) -> Result<(), String> {
        let oses: Vec<&str> = self
            .platforms
            .iter()
            .filter_map(|p| {
                OS_NAMES
                    .iter()
                    .find(|(_, aliases)| aliases.contains(&p.as_str()))
                    .map(|(os, _)| *os)
            })
            .collect();
        if !oses.is_empty() && !oses.contains(&view.os.as_str()) {
            return Err(format!("only on {}", oses.join(", ")));
        }
        let surfaces: Vec<&str> = self
            .platforms
            .iter()
            .filter_map(|p| SURFACE_NAMES.iter().find(|(n, _)| n == p))
            .flat_map(|(_, members)| members.iter().copied())
            .collect();
        if let Some(surface) = &view.surface
            && !surfaces.is_empty()
            && !surfaces.contains(&surface.as_str())
        {
            return Err(format!("only in {}", surfaces.join(", ")));
        }
        if let Some(tools) = &view.tools {
            if let Some(missing) = self.requires_tools.iter().find(|t| !tools.contains(*t)) {
                return Err(format!("needs the tool {missing}"));
            }
            if let Some(there) = self.fallback_for_tools.iter().find(|t| tools.contains(*t)) {
                return Err(format!("stands in for {there}, which is available"));
            }
        }
        if let Some(sets) = &view.toolsets {
            if let Some(missing) = self
                .requires_toolsets
                .iter()
                .find(|t| !sets.contains(toolset_alias(t)))
            {
                return Err(format!("needs the {missing} tools"));
            }
            if let Some(there) = self
                .fallback_for_toolsets
                .iter()
                .find(|t| sets.contains(toolset_alias(t)))
            {
                return Err(format!("stands in for the {there} tools, which are on"));
            }
        }
        Ok(())
    }
}

/// Where the skill index is shown: the operating system, the surface, and
/// the tools and toolsets that are on. `None` for what is not known (that
/// condition is then not applied).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct View {
    pub os: String,
    pub surface: Option<String>,
    pub tools: Option<BTreeSet<String>>,
    pub toolsets: Option<BTreeSet<String>>,
}

impl Default for View {
    fn default() -> Self {
        Self::here()
    }
}

impl View {
    /// This machine's operating system; surface and tools unknown.
    pub fn here() -> Self {
        Self {
            os: std::env::consts::OS.to_string(),
            surface: None,
            tools: None,
            toolsets: None,
        }
    }

    pub fn on(mut self, surface: &str) -> Self {
        self.surface = Some(surface.to_ascii_lowercase());
        self
    }

    /// The tools that are on, and the toolset each belongs to.
    pub fn with_tools(
        mut self,
        tools: impl IntoIterator<Item = String>,
        toolset_of: impl Fn(&str) -> String,
    ) -> Self {
        let tools: BTreeSet<String> = tools.into_iter().collect();
        self.toolsets = Some(tools.iter().map(|t| toolset_of(t)).collect());
        self.tools = Some(tools);
        self
    }
}

pub fn parse(text: &str, path: &Path, origin: Origin) -> Result<Skill, SkillError> {
    let (front, body) = split_frontmatter(text)?;
    let marker = front.contains("created_by: agent") || front.contains("created_by:agent");
    // A marker in the user's own root is what promotes a skill to Agent; a
    // bundled skill stays Bundled whatever the file says.
    let origin = match origin {
        Origin::User if marker => Origin::Agent,
        other => other,
    };
    Ok(Skill {
        name: scalar(front, "name").unwrap_or_default(),
        description: scalar(front, "description").unwrap_or_default(),
        version: scalar(front, "version").unwrap_or_else(|| "0.1.0".into()),
        author: scalar(front, "author").unwrap_or_default(),
        platforms: list(front, "platforms"),
        origin,
        // Only the user's own folder is ever maintained by the agent.
        agent_managed: marker && origin == Origin::Agent,
        pinned: front.contains("pinned: true") || front.contains("pinned:true"),
        body: body.to_string(),
        path: path.to_path_buf(),
    })
}

const MARKETING: [&str; 6] = [
    "powerful",
    "comprehensive",
    "seamless",
    "advanced",
    "robust",
    "revolutionary",
];

pub fn lint(skill: &Skill) -> Vec<Lint> {
    let mut out = Vec::new();

    if skill.name.is_empty() {
        out.push(Lint::fail("name", "name is required"));
    } else {
        if skill.name.chars().count() > NAME_MAX {
            out.push(Lint::fail("name", format!("name exceeds {NAME_MAX} chars")));
        }
        let valid = skill
            .name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid || skill.name.starts_with('-') || skill.name.ends_with('-') {
            out.push(Lint::fail(
                "name",
                "name must be lowercase letters, digits and hyphens, without leading/trailing '-'",
            ));
        }
    }

    if skill.description.is_empty() {
        out.push(Lint::fail("description", "description is required"));
    } else {
        let len = skill.description.chars().count();
        if len > DESCRIPTION_MAX {
            out.push(Lint::fail(
                "description",
                format!("description is {len} chars; the index shows {DESCRIPTION_MAX}"),
            ));
        }
        if !skill.description.ends_with('.') {
            out.push(Lint::fail("description", "description must end with '.'"));
        }
        let lower = skill.description.to_ascii_lowercase();
        for word in MARKETING {
            if lower.contains(word) {
                out.push(Lint::fail(
                    "description",
                    format!("description contains marketing word '{word}'"),
                ));
            }
        }
        if lower.contains(&skill.name.to_ascii_lowercase()) && !skill.name.is_empty() {
            out.push(Lint::fail(
                "description",
                "description repeats the skill name; it is shown next to it",
            ));
        }
    }

    if skill.author != AUTHOR {
        out.push(Lint::fail(
            "author",
            format!("author must be the literal '{AUTHOR}', not an environment-derived name"),
        ));
    }

    let unknown = Conditions {
        platforms: skill
            .platforms
            .iter()
            .map(|p| p.to_ascii_lowercase())
            .collect(),
        ..Conditions::default()
    }
    .unknown_platforms();
    if !unknown.is_empty() {
        out.push(Lint::warn(
            "platforms",
            format!(
                "platforms {} name neither an operating system (linux, macos, windows) nor a \
                 surface (cli, tui, matrix, telegram, discord, slack, api, acp, cron, terminal, chat); \
                 they are ignored",
                unknown.join(", ")
            ),
        ));
    }

    if skill.body.trim().is_empty() {
        out.push(Lint::fail("body", "body is empty"));
    } else if !skill.body.contains("## When to Use") {
        out.push(Lint::warn("body", "body has no '## When to Use' section"));
    }

    out
}

/// The lint for skills someone else wrote (installed from a hub or brought
/// over from another agent). What makes a skill unusable still fails: no
/// name or an invalid one (it becomes the directory), no description, an
/// empty body. Oscar's house style becomes a warning: the author is the
/// real author rather than `Oscar`, and a long description is cut to
/// [`DESCRIPTION_MAX`] in the index rather than refused.
pub fn lint_installed(skill: &Skill) -> Vec<Lint> {
    lint(skill)
        .into_iter()
        .filter(|l| l.field != "author")
        .map(|l| match (l.field, &l.severity) {
            ("description", Severity::Fail) if !l.message.contains("required") => Lint {
                severity: Severity::Warn,
                message: if l.message.contains("chars;") {
                    format!("{} (it is cut there)", l.message)
                } else {
                    l.message
                },
                ..l
            },
            _ => l,
        })
        .collect()
}

/// Words a shortened description must not end on ("… when the cache is
/// cold and.").
const DANGLING: [&str; 24] = [
    "a", "an", "the", "and", "or", "but", "of", "to", "for", "with", "without", "in", "on", "at",
    "by", "from", "via", "as", "when", "if", "that", "into", "its", "their",
];

/// `text` as a description the lint takes when only its form is off: one
/// line, ending with '.', at most [`DESCRIPTION_MAX`] characters (cut after
/// a whole word, never inside one or on a word like "and"). What the words
/// say (a marketing word, the skill's own name) is left for a person, and
/// an empty text stays empty.
pub fn fit_description(text: &str) -> String {
    let trim_end = |s: &str| {
        s.trim_end_matches(|c: char| {
            c.is_whitespace() || matches!(c, '.' | ',' | ';' | ':' | '!' | '?' | '-' | '–' | '—')
        })
        .to_string()
    };
    let mut body = trim_end(&text.split_whitespace().collect::<Vec<_>>().join(" "));
    if body.is_empty() {
        return body;
    }
    // Room for the words, with the full stop after them.
    let room = DESCRIPTION_MAX - 1;
    let chars: Vec<char> = body.chars().collect();
    if chars.len() > room {
        let kept: String = if chars[room] == ' ' {
            chars[..room].iter().collect()
        } else {
            match chars[..room].iter().rposition(|c| *c == ' ') {
                Some(space) => chars[..space].iter().collect(),
                // One word longer than the room: cut it there.
                None => chars[..room].iter().collect(),
            }
        };
        body = trim_end(&kept);
        while let Some((rest, last)) = body.rsplit_once(' ') {
            if !DANGLING.contains(&last.to_ascii_lowercase().as_str()) {
                break;
            }
            body = trim_end(rest);
        }
    }
    format!("{body}.")
}

pub fn fails(skills: &[Skill]) -> bool {
    skills
        .iter()
        .any(|s| lint(s).iter().any(|l| l.severity == Severity::Fail))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct UsageEntry {
    #[serde(default)]
    pub uses: u64,
    #[serde(default)]
    pub last_used: Option<DateTime<Utc>>,
    #[serde(default, alias = "created_by_agent")]
    pub agent_managed: bool,
    /// Set by the curator; cleared the next time the skill is used.
    #[serde(default)]
    pub stale: bool,
    /// How long it was when it was last looked at to move parts of it to
    /// files (see [`Library::mark_split`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub split: Option<usize>,
}

pub struct Library {
    /// Read-only, shipped with the binary or installed system-wide.
    bundled: Option<PathBuf>,
    /// The user's directory. All writes land here.
    root: PathBuf,
    /// Trusted project and extra folders, highest precedence first. They
    /// never shadow a bundled or user skill.
    external: Vec<(Origin, PathBuf)>,
    /// Skill folders of enabled plugins: read-only like the bundled ones
    /// (never edited, never managed by the curator), and below both the
    /// bundled skills and the user's in precedence.
    plugins: Vec<PathBuf>,
    /// Skills the owner turned off: left out of the index, never loaded
    /// ([`Library::get_enabled`]); still listed and kept on disk.
    disabled: Vec<String>,
    /// Skills turned off on one surface only (`skills_disabled_<surface>`):
    /// the surface's id and its names.
    disabled_on: Vec<(String, Vec<String>)>,
    /// The surface this library serves: its own list counts for loading a
    /// skill too (the index takes the surface from its [`View`]).
    surface: Option<String>,
    /// `skills_create_dir`: where new skills of the user's go. Read like the
    /// user's own folder, just below it; the curator's state, the archive
    /// and installed skills stay in `root`.
    create_root: Option<PathBuf>,
    /// `project_skills_override`: a trusted project skill replaces a user or
    /// bundled skill of the same name (in that project only).
    project_override: bool,
}

/// Flags the user sets on a skill (`oscar skills pin|lock`), kept beside
/// the skills in `.flags.json`, where tools cannot write.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct Flags {
    /// Never archived or marked stale by the curator, never deleted by
    /// `skill_manage`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Never changed by the curator, the background review or the agent's
    /// own skill tools (the user's edits always work).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub locked: bool,
}

/// File name of the flags, inside the user's skill directory.
pub const FLAGS_FILE: &str = ".flags.json";

/// An external skill left out because another skill has its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shadowed {
    pub name: String,
    pub origin: Origin,
    pub path: PathBuf,
    /// Where the skill that is used instead comes from.
    pub by: Origin,
}

/// The merged skills, the external ones left out because of a name clash,
/// and the external ones that could not be read.
pub type Survey = (Vec<Skill>, Vec<Shadowed>, Vec<Unreadable>);

/// [`Survey`] with each skill's [`Conditions`].
pub type ConditionedSurvey = (Vec<(Skill, Conditions)>, Vec<Shadowed>, Vec<Unreadable>);

/// The skills offered in a [`View`], and those left out with why.
pub type Offered = (Vec<Skill>, Vec<(String, String)>);

/// A skill in an external folder that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unreadable {
    pub path: PathBuf,
    pub reason: String,
}

/// Where a skill is turned off (see [`Library::disabled_where`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Off {
    /// In the list for every surface (`skills_disabled`).
    pub everywhere: bool,
    /// Surfaces whose own list has it (`skills_disabled_<surface>`).
    pub surfaces: Vec<String>,
}

impl Off {
    pub fn any(&self) -> bool {
        self.everywhere || !self.surfaces.is_empty()
    }
}

impl Library {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            bundled: None,
            root: root.into(),
            external: Vec::new(),
            plugins: Vec::new(),
            disabled: Vec::new(),
            disabled_on: Vec::new(),
            surface: None,
            create_root: None,
            project_override: false,
        }
    }

    pub fn with_bundled(bundled: impl Into<PathBuf>, root: impl Into<PathBuf>) -> Self {
        Self {
            bundled: Some(bundled.into()),
            ..Self::new(root)
        }
    }

    /// New skills go to `dir` (`skills_create_dir`); it is read like the
    /// user's own folder, ranked just below it. The same folder as the
    /// user's is the same as none.
    pub fn with_create_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        let dir = dir.into();
        self.create_root = (dir != self.root).then_some(dir);
        self
    }

    /// The folder new skills go to.
    pub fn create_root(&self) -> &Path {
        self.create_root.as_deref().unwrap_or(&self.root)
    }

    /// `project_skills_override`: a trusted project skill wins over a user
    /// or bundled skill of the same name.
    pub fn with_project_override(mut self, on: bool) -> Self {
        self.project_override = on;
        self
    }

    pub fn project_override(&self) -> bool {
        self.project_override
    }

    /// The folders Oscar writes skills into: the user's, and the create
    /// folder when it is another.
    pub fn writable_roots(&self) -> Vec<&Path> {
        let mut out = vec![self.root.as_path()];
        if let Some(dir) = &self.create_root {
            out.push(dir);
        }
        out
    }

    /// Also read skills from `root` (a trusted project or extra folder).
    /// Added folders rank below the bundled and user skills, and below
    /// folders added before them.
    pub fn with_external(mut self, origin: Origin, root: impl Into<PathBuf>) -> Self {
        let origin = if origin.is_external() {
            origin
        } else {
            Origin::Extra
        };
        self.external.push((origin, root.into()));
        self
    }

    /// Add the skill folders of plugins (each holds `<skill>/SKILL.md`).
    pub fn with_plugin_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.plugins = roots;
        self
    }

    /// The plugin skill folders, in order.
    pub fn plugin_roots(&self) -> &[PathBuf] {
        &self.plugins
    }

    /// Turn these skills off (see [`Library::get_enabled`]).
    pub fn with_disabled(mut self, names: Vec<String>) -> Self {
        self.disabled = names;
        self
    }

    /// Turn these skills off on `surface` only (`skills_disabled_<surface>`,
    /// a surface id such as `telegram` or `tui`).
    pub fn with_disabled_on(mut self, surface: &str, names: Vec<String>) -> Self {
        let surface = surface.to_ascii_lowercase();
        self.disabled_on.retain(|(on, _)| *on != surface);
        if !names.is_empty() {
            self.disabled_on.push((surface, names));
        }
        self
    }

    /// The library as `surface` sees it: that surface's list counts for
    /// [`Library::is_disabled`] and [`Library::get_enabled`] too.
    pub fn on_surface(mut self, surface: Option<&str>) -> Self {
        self.surface = surface.map(str::to_ascii_lowercase);
        self
    }

    /// Whether the owner turned `name` off: everywhere, or on this
    /// library's surface. Never for an essential skill (`oscar-agent`).
    pub fn is_disabled(&self, name: &str) -> bool {
        self.is_disabled_on(name, self.surface.as_deref())
    }

    /// Whether `name` is off on `surface` (`None`: only the list for
    /// everywhere counts). An essential skill is never off.
    pub fn is_disabled_on(&self, name: &str, surface: Option<&str>) -> bool {
        if bundled::ESSENTIAL.contains(&name) {
            return false;
        }
        self.disabled.iter().any(|d| d == name)
            || surface.is_some_and(|surface| {
                self.disabled_on
                    .iter()
                    .any(|(on, names)| on == surface && names.iter().any(|d| d == name))
            })
    }

    /// Where `name` is turned off: `everywhere` is true for the list for
    /// every surface; `surfaces` names the surfaces whose own list has it.
    pub fn disabled_where(&self, name: &str) -> Off {
        if bundled::ESSENTIAL.contains(&name) {
            return Off::default();
        }
        Off {
            everywhere: self.disabled.iter().any(|d| d == name),
            surfaces: self
                .disabled_on
                .iter()
                .filter(|(_, names)| names.iter().any(|d| d == name))
                .map(|(on, _)| on.clone())
                .collect(),
        }
    }

    /// `skills` without the ones turned off on `surface`.
    fn without_disabled_on(&self, skills: Vec<Skill>, surface: Option<&str>) -> Vec<Skill> {
        skills
            .into_iter()
            .filter(|s| !self.is_disabled_on(&s.name, surface))
            .collect()
    }

    /// The category a skill is listed under: `category` in its frontmatter
    /// (top level or under `metadata`), else the folder a bundled skill
    /// sits in in Oscar's repository (`productivity`, `research`, ...), else
    /// `other`.
    pub fn category(&self, skill: &Skill) -> String {
        let declared = std::fs::read_to_string(&skill.path)
            .ok()
            .and_then(|text| {
                split_frontmatter(&text)
                    .ok()
                    .and_then(|(front, _)| scalar(front, "category"))
            })
            .map(|c| c.trim().to_ascii_lowercase())
            .filter(|c| !c.is_empty());
        declared
            .or_else(|| {
                skill
                    .origin
                    .is_bundled()
                    .then(|| bundled::category(&skill.name))
                    .flatten()
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "other".into())
    }

    /// [`Library::get`], refusing a skill that is turned off (everywhere,
    /// or on this library's surface): what loads a skill into a
    /// conversation uses this.
    pub fn get_enabled(&self, name: &str) -> Result<Skill, SkillError> {
        if self.is_disabled(name) {
            let key = match self.surface.as_deref() {
                Some(surface) if !self.disabled.iter().any(|d| d == name) => {
                    format!("skills_disabled_{surface}")
                }
                _ => "skills_disabled".to_string(),
            };
            return Err(SkillError::Lint(format!(
                "skill '{name}' is turned off ({key}); the owner can turn it on again"
            )));
        }
        // With the local notes kept on it, under its own text.
        self.get(name).map(|skill| self.with_notes(skill))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Writable location for a named skill: where the user's skill of that
    /// name is, or where a new one goes (the create folder, else the user
    /// root).
    pub fn skill_dir(&self, name: &str) -> PathBuf {
        let own = self.root.join(name);
        match &self.create_root {
            Some(dir) if !own.join("SKILL.md").exists() => dir.join(name),
            _ => own,
        }
    }

    /// Every root, lowest precedence first: plugin skill folders, external
    /// folders (the last added first), the bundled skills, the create
    /// folder, the user's; with `project_skills_override`, the project
    /// folders last of all.
    fn roots(&self) -> Vec<(Origin, PathBuf)> {
        let mut roots: Vec<(Origin, PathBuf)> = Vec::new();
        // Plugins first (lowest): a bundled, user, project or extra skill of
        // the same name wins.
        for root in &self.plugins {
            roots.push((Origin::Bundled, root.clone()));
        }
        let overriding = |o: &Origin| self.project_override && *o == Origin::Project;
        roots.extend(
            self.external
                .iter()
                .rev()
                .filter(|(o, _)| !overriding(o))
                .cloned(),
        );
        if let Some(bundled) = &self.bundled {
            roots.push((Origin::Bundled, bundled.clone()));
        }
        if let Some(dir) = &self.create_root {
            roots.push((Origin::User, dir.clone()));
        }
        roots.push((Origin::User, self.root.clone()));
        roots.extend(
            self.external
                .iter()
                .rev()
                .filter(|(o, _)| overriding(o))
                .cloned(),
        );
        roots
    }

    /// The skills in one root. In an external folder a skill that cannot be
    /// read, or whose files lead out of the folder (a symlink), is left out
    /// and noted instead of failing the whole library.
    fn scan_noting(
        &self,
        origin: Origin,
        root: &Path,
        unreadable: &mut Vec<Unreadable>,
    ) -> Result<Vec<(Skill, Conditions)>, SkillError> {
        let mut out = Vec::new();
        let entries = match std::fs::read_dir(root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) if origin.is_external() => {
                unreadable.push(Unreadable {
                    path: root.to_path_buf(),
                    reason: e.to_string(),
                });
                return Ok(out);
            }
            Err(e) => return Err(SkillError::Io(e.to_string())),
        };
        let real_root = root.canonicalize().ok();
        for entry in entries.flatten() {
            let dir_name = entry.file_name().to_string_lossy().to_string();
            if dir_name.starts_with('.') {
                continue;
            }
            let file = entry.path().join("SKILL.md");
            if !file.exists() {
                continue;
            }
            let read = || -> Result<(Skill, Conditions), SkillError> {
                if origin.is_external() {
                    let real = file
                        .canonicalize()
                        .map_err(|e| SkillError::Io(e.to_string()))?;
                    if real_root.as_ref().is_none_or(|r| !real.starts_with(r)) {
                        return Err(SkillError::Lint(
                            "SKILL.md leads outside the folder (a symlink); left out".into(),
                        ));
                    }
                }
                let text =
                    std::fs::read_to_string(&file).map_err(|e| SkillError::Io(e.to_string()))?;
                Ok((parse(&text, &file, origin)?, Conditions::of(&text)))
            };
            let (parsed, conditions) = match read() {
                Ok(parsed) => parsed,
                Err(e) if origin.is_external() => {
                    unreadable.push(Unreadable {
                        path: file.clone(),
                        reason: e.to_string(),
                    });
                    continue;
                }
                Err(e) => return Err(e),
            };
            // The directory that contains SKILL.md is the skill's identity.
            let effective = if parsed.name.is_empty() {
                dir_name
            } else {
                parsed.name.clone()
            };
            let skill = if effective != parsed.name {
                with_name(parsed, effective)
            } else {
                parsed
            };
            out.push((skill, conditions));
        }
        Ok(out)
    }

    /// Merged view. A user skill wins over a bundled one with the same name
    /// (`create` prevents that situation from arising in the first place);
    /// both win over a project or extra skill, which is left out (see
    /// [`Library::shadowed`]).
    pub fn list(&self) -> Result<Vec<Skill>, SkillError> {
        Ok(self.survey()?.0)
    }

    /// The merged view, the external skills it leaves out because of a
    /// name clash, and the external skills that could not be read.
    pub fn survey(&self) -> Result<Survey, SkillError> {
        let (skills, shadowed, unreadable) = self.survey_with_conditions()?;
        Ok((
            skills.into_iter().map(|(s, _)| s).collect(),
            shadowed,
            unreadable,
        ))
    }

    /// [`Library::survey`], each skill with its [`Conditions`]. The flags
    /// (`pinned`) the user set are applied.
    pub fn survey_with_conditions(&self) -> Result<ConditionedSurvey, SkillError> {
        let mut merged: BTreeMap<String, (Skill, Conditions)> = BTreeMap::new();
        let mut shadowed = Vec::new();
        let mut unreadable = Vec::new();
        for (origin, root) in self.roots() {
            for (skill, conditions) in self.scan_noting(origin, &root, &mut unreadable)? {
                // A clash involving a project or extra skill is never
                // silent: the one left out is reported (with
                // `project_skills_override`, the user's or bundled one).
                if let Some((previous, _)) = merged.get(&skill.name)
                    && (previous.origin.is_external()
                        || (self.project_override && skill.origin == Origin::Project))
                {
                    shadowed.push(Shadowed {
                        name: previous.name.clone(),
                        origin: previous.origin,
                        path: previous.path.clone(),
                        by: skill.origin,
                    });
                }
                merged.insert(skill.name.clone(), (skill, conditions));
            }
        }
        let flags = self.flags();
        let skills = merged
            .into_values()
            .map(|(mut skill, conditions)| {
                if flags.get(&skill.name).is_some_and(|f| f.pinned) && !skill.origin.is_bundled() {
                    skill.pinned = true;
                }
                (skill, conditions)
            })
            .collect();
        Ok((skills, shadowed, unreadable))
    }

    /// The skills offered in `view`, and the ones left out with why.
    pub fn list_in(&self, view: &View) -> Result<Offered, SkillError> {
        let mut shown = Vec::new();
        let mut hidden = Vec::new();
        for (skill, conditions) in self.survey_with_conditions()?.0 {
            match conditions.check(view) {
                Ok(()) => shown.push(skill),
                Err(why) => hidden.push((skill.name, why)),
            }
        }
        Ok((shown, hidden))
    }

    /// External skills left out because a skill with the same name ranks
    /// higher.
    pub fn shadowed(&self) -> Vec<Shadowed> {
        self.survey().map(|s| s.1).unwrap_or_default()
    }

    pub fn get(&self, name: &str) -> Result<Skill, SkillError> {
        for (origin, root) in self.roots().into_iter().rev() {
            let file = root.join(name).join("SKILL.md");
            if file.exists() {
                if origin.is_external() {
                    // The same checks as the list: inside the folder only.
                    let inside = match (file.canonicalize(), root.canonicalize()) {
                        (Ok(real), Ok(real_root)) => real.starts_with(real_root),
                        _ => false,
                    };
                    if !inside {
                        continue;
                    }
                }
                let text =
                    std::fs::read_to_string(&file).map_err(|e| SkillError::Io(e.to_string()))?;
                let mut skill = parse(&text, &file, origin)?;
                if !skill.origin.is_bundled() && self.flags_of(name).pinned {
                    skill.pinned = true;
                }
                return Ok(skill);
            }
        }
        Err(SkillError::NotFound(name.into()))
    }

    /// The conditions of the skill `get` finds.
    pub fn conditions(&self, name: &str) -> Conditions {
        self.get(name)
            .ok()
            .and_then(|s| std::fs::read_to_string(&s.path).ok())
            .map(|text| Conditions::of(&text))
            .unwrap_or_default()
    }

    /// The user's flags on every skill (`.flags.json`).
    pub fn flags(&self) -> BTreeMap<String, Flags> {
        std::fs::read_to_string(self.root.join(FLAGS_FILE))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn flags_of(&self, name: &str) -> Flags {
        self.flags().get(name).copied().unwrap_or_default()
    }

    /// Whether the skill is locked: nothing automatic changes it.
    pub fn is_locked(&self, name: &str) -> bool {
        self.flags_of(name).locked
    }

    /// Set the user's flags on a skill (both off removes the entry).
    pub fn set_flags(&self, name: &str, flags: Flags) -> Result<(), SkillError> {
        let mut all = self.flags();
        if flags == Flags::default() {
            all.remove(name);
        } else {
            all.insert(name.to_string(), flags);
        }
        std::fs::create_dir_all(&self.root).map_err(|e| SkillError::Io(e.to_string()))?;
        let tmp = self
            .root
            .join(format!("{FLAGS_FILE}.tmp-{}", std::process::id()));
        let text =
            serde_json::to_string_pretty(&all).map_err(|e| SkillError::Parse(e.to_string()))?;
        std::fs::write(&tmp, text).map_err(|e| SkillError::Io(e.to_string()))?;
        std::fs::rename(&tmp, self.root.join(FLAGS_FILE)).map_err(|e| SkillError::Io(e.to_string()))
    }

    pub fn is_bundled(&self, name: &str) -> bool {
        self.bundled
            .as_ref()
            .map(|r| r.join(name).join("SKILL.md").exists())
            .unwrap_or(false)
    }

    /// The always-loaded index: one line per skill, description already
    /// truncated to the routing budget.
    pub fn index(&self) -> Result<String, SkillError> {
        let surface = self.surface.clone();
        Ok(render_index(
            &self.without_disabled_on(self.list()?, surface.as_deref()),
        ))
    }

    /// The index for `view`: the skills whose platforms and conditions
    /// leave them out there are not in it, nor the ones turned off
    /// everywhere or on the view's surface.
    pub fn index_in(&self, view: &View) -> Result<String, SkillError> {
        let surface = view.surface.clone().or_else(|| self.surface.clone());
        Ok(render_index(&self.without_disabled_on(
            self.list_in(view)?.0,
            surface.as_deref(),
        )))
    }

    pub fn create(&self, skill: &Skill) -> Result<PathBuf, SkillError> {
        if self.is_bundled(&skill.name) {
            return Err(SkillError::Exists(format!(
                "{} (a bundled skill already uses this name; pick another)",
                skill.name
            )));
        }
        let issues: Vec<Lint> = lint(skill)
            .into_iter()
            .filter(|l| l.severity == Severity::Fail)
            .collect();
        if !issues.is_empty() {
            return Err(SkillError::Lint(
                issues
                    .iter()
                    .map(|l| format!("{}: {}", l.field, l.message))
                    .collect::<Vec<_>>()
                    .join("; "),
            ));
        }
        if let Some(issue) = privacy_issue(&format!("{}\n{}", skill.description, skill.body)) {
            return Err(SkillError::Lint(issue));
        }
        let dir = self.skill_dir(&skill.name);
        if dir.exists() {
            return Err(SkillError::Exists(skill.name.clone()));
        }
        std::fs::create_dir_all(&dir).map_err(|e| SkillError::Io(e.to_string()))?;
        let file = dir.join("SKILL.md");
        if let Err(e) = std::fs::write(&file, render(skill)) {
            // Nothing of a half-written skill keeps its name taken.
            let _ = std::fs::remove_dir_all(&dir);
            return Err(SkillError::Io(e.to_string()));
        }
        Ok(file)
    }

    /// Replace a skill's body. Bundled skills refuse; the caller is responsible
    /// for having checked that the proposal is still current.
    pub fn rewrite(&self, name: &str, body: &str) -> Result<PathBuf, SkillError> {
        if self.is_bundled(name) && !self.skill_dir(name).exists() {
            return Err(SkillError::Lint(format!(
                "'{name}' is a bundled skill and cannot be modified"
            )));
        }
        let mut skill = self.get(name)?;
        if skill.origin.is_bundled() {
            return Err(SkillError::Lint(format!(
                "'{name}' is a bundled skill and cannot be modified"
            )));
        }
        if skill.origin.is_external() {
            return Err(SkillError::Lint(format!(
                "'{name}' comes from a {} folder and is not Oscar's to modify",
                skill.origin.label()
            )));
        }
        if let Some(issue) = privacy_issue(body) {
            return Err(SkillError::Lint(issue));
        }
        skill.body = body.to_string();
        let path = self.skill_dir(name).join("SKILL.md");
        // Only the text changes: what else its frontmatter says (tags,
        // related skills, conditions) stays as it was written.
        let text = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| {
                let (front, _) = split_frontmatter(&text).ok()?;
                Some(format!("---{front}\n---\n\n{}\n", body.trim()))
            })
            .unwrap_or_else(|| render(&skill));
        std::fs::write(&path, text).map_err(|e| SkillError::Io(e.to_string()))?;
        Ok(path)
    }

    /// Moves a user skill into `.archive`. Bundled skills are refused: they are
    /// not ours to move, and "unavailable" is better than "silently gone".
    pub fn archive(&self, name: &str) -> Result<PathBuf, SkillError> {
        if self.is_bundled(name) && !self.skill_dir(name).exists() {
            return Err(SkillError::Lint(format!(
                "'{name}' is a bundled skill and cannot be archived"
            )));
        }
        let from = self.skill_dir(name);
        if !from.exists() {
            return Err(SkillError::NotFound(name.into()));
        }
        let to = self.root.join(".archive").join(name);
        std::fs::create_dir_all(self.root.join(".archive"))
            .map_err(|e| SkillError::Io(e.to_string()))?;
        move_dir(&from, &to).map_err(|e| SkillError::Io(e.to_string()))?;
        Ok(to)
    }

    pub fn restore(&self, name: &str) -> Result<PathBuf, SkillError> {
        let from = self.root.join(".archive").join(name);
        if !from.exists() {
            return Err(SkillError::NotFound(name.into()));
        }
        let to = self.skill_dir(name);
        if to.exists() {
            return Err(SkillError::Exists(name.into()));
        }
        std::fs::rename(&from, &to).map_err(|e| SkillError::Io(e.to_string()))?;
        Ok(to)
    }

    pub fn archived(&self) -> Result<Vec<String>, SkillError> {
        let dir = self.root.join(".archive");
        let mut out = Vec::new();
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(e) => return Err(SkillError::Io(e.to_string())),
        };
        for entry in entries.flatten() {
            out.push(entry.file_name().to_string_lossy().to_string());
        }
        out.sort();
        Ok(out)
    }

    fn usage_path(&self) -> PathBuf {
        self.root.join(".usage.json")
    }

    pub fn usage(&self) -> Result<BTreeMap<String, UsageEntry>, SkillError> {
        match std::fs::read_to_string(self.usage_path()) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| SkillError::Parse(e.to_string())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(e) => Err(SkillError::Io(e.to_string())),
        }
    }

    /// Replace the usage records (`oscar skills adopt` clears a flag).
    pub fn write_usage_map(&self, usage: &BTreeMap<String, UsageEntry>) -> Result<(), SkillError> {
        self.write_usage(usage)
    }

    fn write_usage(&self, usage: &BTreeMap<String, UsageEntry>) -> Result<(), SkillError> {
        std::fs::create_dir_all(&self.root).map_err(|e| SkillError::Io(e.to_string()))?;
        let tmp = self.root.join(".usage.json.tmp");
        let text =
            serde_json::to_string_pretty(usage).map_err(|e| SkillError::Parse(e.to_string()))?;
        std::fs::write(&tmp, text).map_err(|e| SkillError::Io(e.to_string()))?;
        std::fs::rename(&tmp, self.usage_path()).map_err(|e| SkillError::Io(e.to_string()))?;
        Ok(())
    }

    /// Human intent signal: restoring a skill resets its clock so the next
    /// curator run does not immediately archive it again.
    pub fn touch(&self, name: &str) -> Result<(), SkillError> {
        let mut usage = self.usage()?;
        let entry = usage.entry(name.to_string()).or_default();
        entry.last_used = Some(Utc::now());
        entry.stale = false;
        self.write_usage(&usage)
    }

    pub fn set_stale(&self, name: &str, stale: bool) -> Result<(), SkillError> {
        let mut usage = self.usage()?;
        let entry = usage.entry(name.to_string()).or_default();
        entry.stale = stale;
        self.write_usage(&usage)
    }

    /// Whether `name` was installed from somewhere (`oscar skills install`):
    /// it takes its updates from there. An imported one is the user's.
    pub fn is_installed(&self, name: &str) -> bool {
        hub::Lock::load(self.root())
            .unwrap_or_default()
            .skills
            .get(name)
            .is_some_and(|from| from.kind != "import")
    }

    /// The skills `name` belongs with (`related_skills` in its frontmatter, or
    /// in that of a skill of the user's), as far as they are there and turned
    /// on. Someone else's skill does not attach itself to another.
    pub fn related(&self, name: &str) -> Vec<String> {
        let names = |skill: &Skill| {
            std::fs::read_to_string(&skill.path)
                .ok()
                .and_then(|text| Some(list(split_frontmatter(&text).ok()?.0, "related_skills")))
                .unwrap_or_default()
        };
        let all =
            self.without_disabled_on(self.list().unwrap_or_default(), self.surface.as_deref());
        let own = all
            .iter()
            .find(|s| s.name == name)
            .map(names)
            .unwrap_or_default();
        all.iter()
            .filter(|s| s.name != name)
            .filter(|s| {
                own.contains(&s.name)
                    || (matches!(s.origin, Origin::User | Origin::Agent)
                        && names(s).iter().any(|n| n == name)
                        && !self.is_installed(&s.name))
            })
            .map(|s| s.name.clone())
            .collect()
    }

    /// Whether `skill` was looked at to move parts of it to files, at about
    /// the length it has now: a lesson more or less does not bring it up
    /// again.
    pub fn split_seen(&self, skill: &Skill) -> bool {
        let now = skill.body.trim_end().chars().count();
        self.usage().is_ok_and(|u| {
            u.get(&skill.name)
                .and_then(|e| e.split)
                .is_some_and(|then| now.abs_diff(then) < then / 4)
        })
    }

    /// Note that it was.
    pub fn mark_split(&self, skill: &Skill) -> Result<(), SkillError> {
        let mut usage = self.usage()?;
        usage.entry(skill.name.clone()).or_default().split =
            Some(skill.body.trim_end().chars().count());
        self.write_usage(&usage)
    }

    /// Best effort: telemetry must never break a tool call. Bundled skills are
    /// never marked managed, whatever the caller passes.
    pub fn record_use(&self, name: &str, agent_managed: bool) {
        let Ok(mut usage) = self.usage() else {
            return;
        };
        let bundled = self.is_bundled(name);
        let entry = usage.entry(name.to_string()).or_default();
        entry.uses += 1;
        entry.last_used = Some(Utc::now());
        entry.agent_managed |= agent_managed && !bundled;
        if entry.agent_managed {
            entry.stale = false;
        }
        let _ = self.write_usage(&usage);
    }
}

fn with_name(mut skill: Skill, name: String) -> Skill {
    skill.name = name;
    skill
}

/// One line per skill, the description cut to the routing budget.
fn render_index(skills: &[Skill]) -> String {
    let mut out = String::new();
    for skill in skills {
        let description: String = skill.description.chars().take(DESCRIPTION_MAX).collect();
        // Skills from a project or another folder say so: someone else
        // wrote them.
        let from = if skill.origin.is_external() {
            format!(" [{}]", skill.origin.label())
        } else {
            String::new()
        };
        out.push_str(&format!("- {}: {}{from}\n", skill.name, description));
    }
    out.trim_end().to_string()
}

/// Move a folder, copying when it crosses file systems (a create folder
/// elsewhere).
pub fn move_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::CrossesDevices => {
            copy_dir(from, to)?;
            std::fs::remove_dir_all(from)
        }
        Err(e) => Err(e),
    }
}

/// Copy a folder's files and subfolders (links are not followed and not
/// copied).
pub fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Skills are shared, synced and pasted into prompts. Refuse the obvious
/// privacy leaks at write time rather than relying on the author to notice.
pub fn privacy_issue(text: &str) -> Option<String> {
    let host = std::fs::read_to_string("/etc/hostname").ok();
    privacy_issue_in(
        text,
        std::env::var("HOME").ok().as_deref(),
        host.as_deref().map(str::trim),
    )
}

/// [`privacy_issue`] for a machine whose home is `home` and whose hostname
/// is `host`.
pub fn privacy_issue_in(text: &str, home: Option<&str>, host: Option<&str>) -> Option<String> {
    if let Some(marker) = oscar_core::secret::looks_like_secret(text) {
        return Some(format!("contains what looks like a credential ({marker})"));
    }
    if let Some(home) = home.map(|h| h.trim_end_matches('/')) {
        // Not repeated: the reason may be shown in a chat.
        if !home.is_empty() && names_path(text, home) {
            return Some("contains the absolute home path".to_string());
        }
        // Skills are written on one machine and shared; the literal $HOME may
        // not appear even when a path does.
        if let Some(user) = std::path::Path::new(&home)
            .file_name()
            .and_then(|u| u.to_str())
        {
            for prefix in ["/home/", "/Users/"] {
                if names_path(text, &format!("{prefix}{user}")) {
                    return Some("contains an absolute path into a user's home".to_string());
                }
            }
        }
    }
    if let Some(host) = host {
        // Whole-word only: a host named "build" or "debian" must not reject
        // ordinary prose. A host named after Oscar must not reject the skills
        // that name its commands (`oscar skills list`) or its own skill.
        let oscars = ["oscar", "oscar-agent"];
        if host.len() >= 4
            && !oscars.iter().any(|o| host.eq_ignore_ascii_case(o))
            && word_contains(text, host)
        {
            return Some("contains the machine hostname".to_string());
        }
    }
    None
}

/// Whether `text` names the absolute path `path` as one of its own, alone or
/// with more below it: not the tail of a longer path or address
/// (`/proc/<pid>/root`, `~/root`, `https://example.com/root` name no
/// `/root`) and not the start of a longer name (`/rootfs`).
fn names_path(text: &str, path: &str) -> bool {
    let continues = |c: char| c.is_alphanumeric() || c == '_' || c == '-';
    text.match_indices(path).any(|(start, _)| {
        let mut after = text[start + path.len()..].chars();
        let ends = match after.next() {
            None => true,
            Some('.') => !after.next().is_some_and(continues),
            Some(c) => !continues(c),
        };
        // What the word holding it has before it; a URL's slashes alone
        // (`file:///root`) are no path before it.
        let lead = text[..start]
            .rsplit(|c: char| c.is_whitespace() || "`'\"([{=:,;|".contains(c))
            .next()
            .unwrap_or("")
            .trim_end_matches('/');
        // A path before it, or a name it goes on from (`~`, `$HOME`,
        // `${dir}`); a redirection (`2>`) or a tag (`<code>`) is neither.
        let tail = lead.contains('/')
            || lead
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || "_.~}$".contains(c));
        ends && !tail
    })
}

fn word_contains(haystack: &str, needle: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = haystack[from..].find(needle) {
        let start = from + pos;
        let before_ok = haystack[..start]
            .chars()
            .next_back()
            .map(|c| !c.is_alphanumeric() && c != '_' && c != '-')
            .unwrap_or(true);
        let end = start + needle.len();
        let after_ok = haystack[end..]
            .chars()
            .next()
            .map(|c| !c.is_alphanumeric() && c != '_' && c != '-')
            .unwrap_or(true);
        if before_ok && after_ok {
            return true;
        }
        from = end;
    }
    false
}

pub fn render(skill: &Skill) -> String {
    let mut front = String::from("---\n");
    front.push_str(&format!("name: {}\n", skill.name));
    if skill.description.contains(':') {
        front.push_str(&format!("description: \"{}\"\n", skill.description));
    } else {
        front.push_str(&format!("description: {}\n", skill.description));
    }
    front.push_str(&format!("version: {}\n", skill.version));
    if !skill.author.is_empty() {
        front.push_str(&format!("author: {}\n", skill.author));
    }
    if !skill.platforms.is_empty() {
        front.push_str(&format!("platforms: [{}]\n", skill.platforms.join(", ")));
    }
    if skill.agent_managed || skill.pinned {
        front.push_str("metadata:\n  oscar:\n");
    }
    if skill.agent_managed {
        front.push_str("    created_by: agent\n");
    }
    if skill.pinned {
        front.push_str("    pinned: true\n");
    }
    front.push_str("---\n\n");
    front.push_str(skill.body.trim_end());
    front.push('\n');
    front
}

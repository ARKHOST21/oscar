//! Skill folders from outside Oscar's home: the workspace's
//! `.oscar/skills/` and `.agents/skills/` (a project's skills; the second
//! is the folder other agents read too) and the folders named in
//! `skill_dirs`.
//!
//! Their content was written by someone else, so a folder is used only once
//! the user trusts it as it is (see `oscar_skills::trust`): a terminal chat
//! asks once when it starts, `oscar skills trust [path]` trusts outright,
//! and a chat gateway never asks and never trusts on its own. A folder that
//! changes is asked about again.
//!
//! Precedence: the user's own skills, then the bundled ones, then the
//! project's, then the extra folders in the order configured. A project or
//! extra skill never shadows a bundled or user skill (unless
//! `project_skills_override` is on: then a trusted project skill wins in
//! its project); a clash is shown in `oscar skills list` and `oscar
//! doctor`, never silent.

use crate::Cfg;
use crate::connectors::Lookup;
use oscar_skills::Origin;
use oscar_skills::trust::{State, TrustStore};
use std::path::{Path, PathBuf};

/// One folder and where it stands.
#[derive(Debug, Clone)]
pub struct Folder {
    pub origin: Origin,
    pub path: PathBuf,
    pub state: State,
    /// The skills in it (directory names with a SKILL.md).
    pub skills: Vec<String>,
}

/// `path` is Oscar's own home or inside it (the user's skills are already
/// loaded from there).
fn inside_home(cfg: &Cfg, path: &Path) -> bool {
    match (path.canonicalize(), cfg.home.canonicalize()) {
        (Ok(p), Ok(h)) => p.starts_with(h),
        _ => path.starts_with(&cfg.home),
    }
}

/// The workspace's project skill folders that exist: `.oscar/skills`,
/// then `.agents/skills`.
pub fn project_folders(cfg: &Cfg) -> Vec<PathBuf> {
    [
        cfg.workspace.join(".oscar").join("skills"),
        cfg.workspace.join(".agents").join("skills"),
    ]
    .into_iter()
    .filter(|path| path.is_dir() && !inside_home(cfg, path))
    .collect()
}

/// `project_skills_override`: a trusted project skill replaces a user or
/// bundled skill of the same name (off by default).
pub fn project_override(cfg: &Cfg) -> bool {
    Lookup::load(&cfg.home)
        .get("OSCAR_PROJECT_SKILLS_OVERRIDE")
        .is_some_and(|v| {
            matches!(
                v.trim().to_ascii_lowercase().as_str(),
                "on" | "true" | "yes" | "1"
            )
        })
}

/// The folders in `skill_dirs` (comma-separated; `~/` is the home
/// directory, relative paths are in the workspace), with the ones that
/// cannot be used and why.
pub fn extra_folders(cfg: &Cfg) -> (Vec<PathBuf>, Vec<String>) {
    let mut folders = Vec::new();
    let mut notes = Vec::new();
    let Some(raw) = Lookup::load(&cfg.home).get("OSCAR_SKILL_DIRS") else {
        return (folders, notes);
    };
    for entry in raw.split(',').map(str::trim).filter(|e| !e.is_empty()) {
        let path = match entry.strip_prefix("~/") {
            Some(rest) => match std::env::var_os("HOME") {
                Some(home) => PathBuf::from(home).join(rest),
                None => {
                    notes.push(format!("skill_dirs: {entry}: HOME is not set"));
                    continue;
                }
            },
            None if Path::new(entry).is_absolute() => PathBuf::from(entry),
            None => cfg.workspace.join(entry),
        };
        if !path.is_dir() {
            notes.push(format!("skill_dirs: {} is not a folder", path.display()));
        } else if inside_home(cfg, &path) {
            notes.push(format!(
                "skill_dirs: {} is inside Oscar's home; its skills are loaded already",
                path.display()
            ));
        } else if !folders.contains(&path) {
            folders.push(path);
        }
    }
    (folders, notes)
}

fn skill_names(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(path)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
                .filter(|e| e.path().join("SKILL.md").is_file())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

/// Every external folder, highest precedence first, with its state.
pub fn folders(cfg: &Cfg) -> Vec<Folder> {
    let store = TrustStore::new(&cfg.home);
    let mut out = Vec::new();
    let project = project_folders(cfg)
        .into_iter()
        .map(|p| (Origin::Project, p));
    let extras = extra_folders(cfg).0.into_iter().map(|p| (Origin::Extra, p));
    for (origin, path) in project.into_iter().chain(extras) {
        let skills = skill_names(&path);
        if skills.is_empty() {
            continue;
        }
        out.push(Folder {
            origin,
            state: store.state(&path),
            path,
            skills,
        });
    }
    out
}

/// The folders to read skills from: the trusted ones.
pub fn trusted(cfg: &Cfg) -> Vec<(Origin, PathBuf)> {
    // `--safe-mode`: only Oscar's own skill folders.
    if crate::overrides::safe_mode() {
        return Vec::new();
    }
    folders(cfg)
        .into_iter()
        .filter(|f| f.state == State::Trusted)
        .map(|f| (f.origin, f.path))
        .collect()
}

fn names_preview(skills: &[String]) -> String {
    let shown: Vec<&str> = skills.iter().take(6).map(String::as_str).collect();
    let mut text = shown.join(", ");
    if skills.len() > shown.len() {
        text.push_str(&format!(" and {} more", skills.len() - shown.len()));
    }
    text
}

fn describe(origin: Origin) -> &'static str {
    match origin {
        Origin::Project => "this workspace's project skills",
        _ => "the skill folder",
    }
}

/// On a terminal, before a chat starts: ask once about each folder that
/// was never decided or changed since. Declining is remembered too.
pub fn offer(cfg: &Cfg) {
    if crate::overrides::safe_mode() {
        return;
    }
    let store = TrustStore::new(&cfg.home);
    for folder in folders(cfg) {
        let changed = match folder.state {
            State::Unknown => false,
            State::Changed => true,
            _ => continue,
        };
        eprintln!(
            "\n{} {} ({} skill(s): {}){}.",
            if changed {
                "The files changed in"
            } else {
                "Found"
            },
            describe(folder.origin),
            folder.skills.len(),
            crate::visible_inline(&names_preview(&folder.skills)),
            format_args!(" in {}", folder.path.display()),
        );
        eprintln!(
            "Someone else wrote them, and Oscar would follow them like its own instructions. \
             Oscar asks again if the files change."
        );
        let trusted =
            crate::setup::confirm("Use the skills in this folder?", false).unwrap_or(false);
        match store.decide(&folder.path, trusted) {
            Ok(()) if trusted => eprintln!("Trusted; its skills are in the index from now on."),
            Ok(()) => eprintln!(
                "Not used. `oscar skills trust {}` trusts it later.",
                folder.path.display()
            ),
            Err(e) => eprintln!("could not record the decision: {e}"),
        }
    }
}

/// The folder a `trust`/`untrust` command means: the given path, or the
/// workspace's project folder (`.oscar/skills`, else `.agents/skills`).
fn target(cfg: &Cfg, path: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    let path = match path {
        Some(p) if p.is_absolute() => p,
        Some(p) => std::env::current_dir()?.join(p),
        None => project_folders(cfg)
            .into_iter()
            .next()
            .unwrap_or_else(|| cfg.workspace.join(".oscar").join("skills")),
    };
    if !path.is_dir() {
        anyhow::bail!("{} is not a folder", path.display());
    }
    if inside_home(cfg, &path) {
        anyhow::bail!(
            "{} is inside Oscar's home; its skills need no trust",
            path.display()
        );
    }
    Ok(path)
}

/// `oscar skills trust [path]`: without a path, every project folder of
/// the workspace that has skills.
pub fn trust_command(cfg: &Cfg, path: Option<PathBuf>) -> anyhow::Result<()> {
    if path.is_none() {
        let folders: Vec<PathBuf> = project_folders(cfg)
            .into_iter()
            .filter(|p| !skill_names(p).is_empty())
            .collect();
        if folders.len() > 1 {
            for folder in folders {
                trust_one(cfg, folder)?;
            }
            return Ok(());
        }
    }
    let path = target(cfg, path)?;
    trust_one(cfg, path)
}

fn trust_one(cfg: &Cfg, path: PathBuf) -> anyhow::Result<()> {
    let skills = skill_names(&path);
    if skills.is_empty() {
        anyhow::bail!("{} has no skills (folders with a SKILL.md)", path.display());
    }
    TrustStore::new(&cfg.home)
        .decide(&path, true)
        .map_err(|e| anyhow::anyhow!(e))?;
    println!(
        "trusted {} as it is now ({} skill(s): {}); Oscar asks again if its files change",
        path.display(),
        skills.len(),
        crate::visible_inline(&names_preview(&skills))
    );
    let configured = extra_folders(cfg).0.contains(&path);
    if !project_folders(cfg).contains(&path) && !configured {
        println!(
            "note: it is neither this workspace's .oscar/skills or .agents/skills nor in \
             skill_dirs, so nothing reads it yet; add it to skill_dirs in config.toml"
        );
    }
    Ok(())
}

/// `oscar skills untrust [path]`.
pub fn untrust_command(cfg: &Cfg, path: Option<PathBuf>) -> anyhow::Result<()> {
    let path = target(cfg, path)?;
    let known = TrustStore::new(&cfg.home)
        .forget(&path)
        .map_err(|e| anyhow::anyhow!(e))?;
    if known {
        println!(
            "{} is no longer trusted; its skills are not used",
            path.display()
        );
    } else {
        println!("{} was not trusted", path.display());
    }
    Ok(())
}

/// A folder's state in words.
pub fn state_words(state: &State) -> String {
    match state {
        State::Trusted => "trusted".into(),
        State::Unknown => "not trusted yet: not used".into(),
        State::Declined => "declined: not used".into(),
        State::Changed => "changed since it was trusted: not used until trusted again".into(),
        State::Unreadable(why) => format!("unreadable ({why}): not used"),
    }
}

/// The `doctor` lines: each folder, clashes and unusable entries.
pub fn report(cfg: &Cfg, library: &oscar_skills::Library) -> Vec<(&'static str, String)> {
    let mut lines = Vec::new();
    for folder in folders(cfg) {
        lines.push((
            "skills",
            format!(
                "{} {}: {} skill(s), {}",
                folder.origin.label(),
                folder.path.display(),
                folder.skills.len(),
                state_words(&folder.state)
            ),
        ));
        if matches!(folder.state, State::Unknown | State::Changed) {
            lines.push((
                "  hint",
                format!(
                    "`oscar skills trust {}` (or start a chat on a terminal)",
                    folder.path.display()
                ),
            ));
        }
    }
    for shadowed in library.shadowed() {
        lines.push((
            "  note",
            format!(
                "{} skill {} is not used: a {} skill has its name",
                shadowed.origin.label(),
                shadowed.name,
                shadowed.by.label()
            ),
        ));
    }
    for note in extra_folders(cfg).1 {
        lines.push(("  note", note));
    }
    lines
}

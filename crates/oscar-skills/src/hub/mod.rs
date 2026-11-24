//! Skills from elsewhere: a GitHub repository, a URL to a `SKILL.md` or an
//! archive, or a public skill hub (skills.sh, ClawHub, a site's
//! `/.well-known/skills/` index).
//!
//! Installing is fetch → prepare → install:
//! - [`fetch`] downloads the files (never runs anything);
//! - [`prepare`] checks them: size limits, safe paths, a parseable
//!   `SKILL.md`, the lint, and the [`guard`] scan (scripts, prompt
//!   injection, credential grabbing);
//! - [`install`] writes them into `$OSCAR_HOME/skills/<name>/` (files
//!   without the executable bit) and records where they came from in
//!   `$OSCAR_HOME/skills/.installed.json`: source, the commit or version,
//!   and a hash of the content, so `update` can tell what changed and
//!   whether the user edited the copy.
//!
//! The decisions that need a human (a skill that ships scripts, one the
//! scan calls dangerous) are the caller's: this module reports, the CLI
//! asks.

pub mod archive;
pub mod fetch;
pub mod guard;
pub mod taps;

use crate::{Library, Lint, Origin, Severity, Skill, SkillError};
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// File name of the provenance record, inside the user's skill directory.
pub const LOCK_FILE: &str = ".installed.json";

/// Limits for one skill.
pub const MAX_FILES: usize = 300;
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 10 * 1024 * 1024;
/// Largest download (an archive) accepted.
pub const MAX_DOWNLOAD_BYTES: u64 = 25 * 1024 * 1024;

/// Where a skill is fetched from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `owner/repo[/path][@ref]`: a directory of a GitHub repository.
    GitHub {
        owner: String,
        repo: String,
        path: String,
        reference: Option<String>,
    },
    /// A URL to a single `SKILL.md`.
    Url(String),
    /// A URL to a `.zip`, `.tar.gz`/`.tgz` or `.tar`, optionally
    /// `#sub/dir` naming the skill inside it.
    Archive { url: String, subdir: Option<String> },
    /// `skills-sh:owner/repo/skill`: a skill listed on skills.sh (its files
    /// live on GitHub).
    SkillsSh {
        owner: String,
        repo: String,
        skill: String,
    },
    /// `clawhub:slug` or `clawhub:@owner/slug`.
    ClawHub { owner: Option<String>, slug: String },
    /// `https://host/.well-known/skills/<name>`: a skill a site publishes.
    WellKnown { base: String, name: String },
}

fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

impl Source {
    /// Parse what the user typed. See the variants for the forms.
    pub fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("no source given".into());
        }
        if input.starts_with("http://") || input.starts_with("https://") {
            return Self::parse_url(input);
        }
        for prefix in ["skills-sh:", "skills.sh/", "skills-sh/", "skills.sh:"] {
            if let Some(rest) = input.strip_prefix(prefix) {
                let parts: Vec<&str> = rest.trim_matches('/').split('/').collect();
                return match parts.as_slice() {
                    [owner, repo, skill] if parts.iter().all(|p| valid_segment(p)) => {
                        Ok(Self::SkillsSh {
                            owner: owner.to_string(),
                            repo: repo.to_string(),
                            skill: skill.to_string(),
                        })
                    }
                    _ => Err(format!(
                        "write a skills.sh skill as skills-sh:owner/repo/skill (got `{input}`)"
                    )),
                };
            }
        }
        for prefix in ["clawhub:", "clawhub/"] {
            if let Some(rest) = input.strip_prefix(prefix) {
                let rest = rest.trim_matches('/');
                let (owner, slug) = match rest.strip_prefix('@').and_then(|r| r.split_once('/')) {
                    Some((owner, slug)) => (Some(owner.to_string()), slug.to_string()),
                    None => (None, rest.to_string()),
                };
                if !valid_segment(&slug) || owner.as_deref().is_some_and(|o| !valid_segment(o)) {
                    return Err(format!(
                        "write a ClawHub skill as clawhub:slug or clawhub:@owner/slug (got `{input}`)"
                    ));
                }
                return Ok(Self::ClawHub { owner, slug });
            }
        }
        let rest = input.strip_prefix("github:").unwrap_or(input);
        // The ref is everything after the last `@` (branches may hold `/`).
        let (spec, reference) = match rest.rsplit_once('@') {
            Some((spec, r)) => (spec, Some(r.to_string())),
            None => (rest, None),
        };
        let parts: Vec<&str> = spec.trim_matches('/').split('/').collect();
        if parts.len() >= 2 && parts.iter().all(|p| valid_segment(p)) {
            if reference.as_deref().is_some_and(|r| {
                r.is_empty()
                    || r.starts_with('/')
                    || r.contains("..")
                    || r.chars().any(|c| {
                        c.is_whitespace() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
                    })
            }) {
                return Err(format!(
                    "`{input}`: the ref after @ is not a branch, tag or commit"
                ));
            }
            return Ok(Self::GitHub {
                owner: parts[0].to_string(),
                repo: parts[1].to_string(),
                path: parts[2..].join("/"),
                reference,
            });
        }
        Err(format!(
            "`{input}` is not a skill source. Use owner/repo[/path][@ref] (GitHub), a URL to a \
             SKILL.md or an archive, skills-sh:owner/repo/skill or clawhub:slug; \
             `oscar skills search <words>` finds skills on the hubs"
        ))
    }

    fn parse_url(input: &str) -> Result<Self, String> {
        let (without_fragment, fragment) = match input.split_once('#') {
            Some((u, f)) => (
                u,
                Some(f.trim_matches('/').to_string()).filter(|f| !f.is_empty()),
            ),
            None => (input, None),
        };
        let url = reqwest::Url::parse(without_fragment).map_err(|e| format!("`{input}`: {e}"))?;
        let host = url.host_str().unwrap_or_default().to_ascii_lowercase();
        let segments: Vec<&str> = url
            .path_segments()
            .map(|s| s.filter(|p| !p.is_empty()).collect())
            .unwrap_or_default();
        if host == "github.com" || host == "www.github.com" {
            // github.com/owner/repo[/tree|blob/ref/path[/SKILL.md]]
            if let [owner, repo, rest @ ..] = segments.as_slice() {
                let (reference, mut path) = match rest {
                    [kind, reference, path @ ..] if *kind == "tree" || *kind == "blob" => {
                        (Some(reference.to_string()), path.join("/"))
                    }
                    [] => (None, String::new()),
                    _ => return Err(format!("`{input}`: link a repository, a tree or a blob")),
                };
                if path.ends_with("SKILL.md") {
                    path = path
                        .trim_end_matches("SKILL.md")
                        .trim_end_matches('/')
                        .to_string();
                }
                return Ok(Self::GitHub {
                    owner: owner.to_string(),
                    repo: repo.trim_end_matches(".git").to_string(),
                    path,
                    reference,
                });
            }
        }
        if host == "skills.sh" || host == "www.skills.sh" {
            if let [owner, repo, skill] = segments.as_slice() {
                return Ok(Self::SkillsSh {
                    owner: owner.to_string(),
                    repo: repo.to_string(),
                    skill: skill.to_string(),
                });
            }
            return Err(format!(
                "`{input}`: link a skill page, skills.sh/owner/repo/skill"
            ));
        }
        if let Some(at) = segments
            .windows(2)
            .position(|w| w[0] == ".well-known" && w[1] == "skills")
            && let Some(name) = segments.get(at + 2)
            && *name != "index.json"
        {
            let mut base = url.clone();
            base.set_path(&segments[..at].join("/"));
            base.set_query(None);
            return Ok(Self::WellKnown {
                base: base.as_str().trim_end_matches('/').to_string(),
                name: name.to_string(),
            });
        }
        if archive::Kind::of(without_fragment).is_some() {
            return Ok(Self::Archive {
                url: without_fragment.to_string(),
                subdir: fragment,
            });
        }
        Ok(Self::Url(without_fragment.to_string()))
    }

    /// The form recorded in the lock file; [`Source::parse`] reads it back.
    pub fn canonical(&self) -> String {
        match self {
            Self::GitHub {
                owner,
                repo,
                path,
                reference,
            } => {
                let mut out = format!("{owner}/{repo}");
                if !path.is_empty() {
                    out.push('/');
                    out.push_str(path);
                }
                if let Some(r) = reference {
                    out.push('@');
                    out.push_str(r);
                }
                out
            }
            Self::Url(url) => url.clone(),
            Self::Archive { url, subdir } => match subdir {
                Some(dir) => format!("{url}#{dir}"),
                None => url.clone(),
            },
            Self::SkillsSh { owner, repo, skill } => format!("skills-sh:{owner}/{repo}/{skill}"),
            Self::ClawHub { owner, slug } => match owner {
                Some(owner) => format!("clawhub:@{owner}/{slug}"),
                None => format!("clawhub:{slug}"),
            },
            Self::WellKnown { base, name } => format!("{base}/.well-known/skills/{name}"),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::GitHub { .. } => "github",
            Self::Url(_) => "url",
            Self::Archive { .. } => "archive",
            Self::SkillsSh { .. } => "skills-sh",
            Self::ClawHub { .. } => "clawhub",
            Self::WellKnown { .. } => "well-known",
        }
    }
}

/// One file of a skill, relative to the skill's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub bytes: Vec<u8>,
    pub executable: bool,
}

/// What a fetch brought back: the skill's files and where they came from.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub files: Vec<File>,
    /// The source in canonical form.
    pub source: String,
    pub kind: String,
    /// The commit or version that was fetched, when the source has one.
    pub revision: Option<String>,
    /// A link a human can open.
    pub url: Option<String>,
    /// A name to use when the skill does not name itself usably.
    pub suggested_name: String,
}

/// A fetched skill, checked and ready to install.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub name: String,
    pub skill: Skill,
    pub files: Vec<File>,
    pub lint: Vec<Lint>,
    pub report: guard::Report,
    pub hash: String,
    pub fetched: Fetched,
}

impl Prepared {
    /// Lint failures that make the skill unusable.
    pub fn failures(&self) -> Vec<&Lint> {
        self.lint
            .iter()
            .filter(|l| l.severity == Severity::Fail)
            .collect()
    }

    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes.len() as u64).sum()
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= crate::NAME_MAX
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-')
}

/// Make a usable skill name out of anything (`My_Skill.v2` → `my-skill-v2`).
pub fn slug(raw: &str) -> String {
    let mut out = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out.trim_matches('-')
        .chars()
        .take(crate::NAME_MAX)
        .collect()
}

/// sha256 over the files in path order: each contributes its path, a NUL,
/// its length and its bytes.
pub fn content_hash<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut sorted: Vec<(&str, &[u8])> = files.into_iter().collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut hasher = sha2::Sha256::new();
    for (path, bytes) in sorted {
        hasher.update(path.as_bytes());
        hasher.update([0u8]);
        hasher.update((bytes.len() as u64).to_le_bytes());
        hasher.update(bytes);
    }
    let digest = hasher.finalize();
    format!(
        "sha256:{}",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    )
}

/// Check fetched files and work out the skill's name. `name` overrides the
/// one the skill gives itself.
pub fn prepare(fetched: Fetched, name: Option<&str>) -> Result<Prepared, String> {
    let mut files = Vec::new();
    let mut total = 0u64;
    for file in &fetched.files {
        let path = archive::clean_path(&file.path)?;
        if files.iter().any(|f: &File| f.path == path) {
            return Err(format!("{path} appears twice"));
        }
        if file.bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!(
                "{path} is larger than {} KiB",
                MAX_FILE_BYTES / 1024
            ));
        }
        total += file.bytes.len() as u64;
        files.push(File {
            path,
            bytes: file.bytes.clone(),
            executable: file.executable,
        });
    }
    if files.len() > MAX_FILES {
        return Err(format!("the skill has more than {MAX_FILES} files"));
    }
    if total > MAX_TOTAL_BYTES {
        return Err(format!(
            "the skill is larger than {} MiB",
            MAX_TOTAL_BYTES / (1024 * 1024)
        ));
    }
    let main = files
        .iter()
        .find(|f| f.path == "SKILL.md")
        .ok_or("there is no SKILL.md at the top of the skill")?;
    let text = std::str::from_utf8(&main.bytes).map_err(|_| "SKILL.md is not UTF-8 text")?;
    let parsed = crate::parse(text, Path::new("SKILL.md"), Origin::User)
        .map_err(|e| format!("SKILL.md: {e}"))?;
    let chosen = match name {
        Some(n) if valid_name(n) => n.to_string(),
        Some(n) => {
            return Err(format!(
                "`{n}` is not a skill name: lowercase letters, digits and hyphens"
            ));
        }
        None if valid_name(&parsed.name) => parsed.name.clone(),
        None => slug(if parsed.name.is_empty() {
            &fetched.suggested_name
        } else {
            &parsed.name
        }),
    };
    if !valid_name(&chosen) {
        return Err("the skill has no usable name; pass --name".into());
    }
    let mut skill = parsed;
    skill.name = chosen.clone();
    let lint = crate::lint_installed(&skill);
    let report = guard::scan(
        files
            .iter()
            .map(|f| (f.path.as_str(), f.bytes.as_slice(), f.executable)),
    );
    let hash = content_hash(files.iter().map(|f| (f.path.as_str(), f.bytes.as_slice())));
    Ok(Prepared {
        name: chosen,
        skill,
        files,
        lint,
        report,
        hash,
        fetched,
    })
}

/// The record of one installed skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    /// The source in canonical form (see [`Source::canonical`]).
    pub source: String,
    pub kind: String,
    /// The commit or version installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// [`content_hash`] of the files as installed.
    pub hash: String,
    pub files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scripts: Vec<String>,
    pub installed_at: String,
    pub updated_at: String,
}

/// `$OSCAR_HOME/skills/.installed.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lock {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub skills: BTreeMap<String, Installed>,
}

impl Lock {
    pub fn path(root: &Path) -> PathBuf {
        root.join(LOCK_FILE)
    }

    pub fn load(root: &Path) -> Result<Self, String> {
        let path = Self::path(root);
        match std::fs::read(&path) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self {
                version: 1,
                ..Self::default()
            }),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    pub fn save(&self, root: &Path) -> Result<(), String> {
        std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let path = Self::path(root);
        let tmp = root.join(format!("{LOCK_FILE}.tmp-{}", std::process::id()));
        let mut out = self.clone();
        out.version = 1;
        let text = serde_json::to_string_pretty(&out).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

/// The hash of an installed skill as it is on disk now, to notice edits.
pub fn disk_hash(dir: &Path, files: &[String]) -> Result<String, String> {
    let mut read = Vec::new();
    for rel in files {
        let path = dir.join(rel);
        let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        read.push((rel.clone(), bytes));
    }
    Ok(content_hash(
        read.iter().map(|(p, b)| (p.as_str(), b.as_slice())),
    ))
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn io(e: impl std::fmt::Display, path: &Path) -> String {
    format!("{}: {e}", path.display())
}

/// Write a prepared skill into the user's directory and record it. A skill
/// of the same name is replaced only with `replace` and only when it was
/// installed this way (a hand-written skill is never overwritten), and a
/// bundled skill's name is never taken. Files are written without the
/// executable bit; nothing is run.
pub fn install(lib: &Library, prepared: &Prepared, replace: bool) -> Result<PathBuf, String> {
    let root = lib.root().to_path_buf();
    let name = &prepared.name;
    if lib.is_bundled(name) || crate::bundled::ships(name) {
        return Err(format!(
            "`{name}` is the name of a bundled skill; install it under another name with --name"
        ));
    }
    let mut lock = Lock::load(&root)?;
    let dest = root.join(name);
    let exists = std::fs::symlink_metadata(&dest).is_ok();
    if exists {
        if !lock.skills.contains_key(name) {
            return Err(format!(
                "a skill named `{name}` already exists in {} and was not installed by \
                 `oscar skills install`; pick another name with --name",
                root.display()
            ));
        }
        if !replace {
            return Err(format!(
                "`{name}` is already installed; `oscar skills update {name}` updates it, \
                 --force replaces it"
            ));
        }
    }
    std::fs::create_dir_all(&root).map_err(|e| io(e, &root))?;
    let staging = root.join(format!(".staging-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let written = (|| -> Result<(), String> {
        for file in &prepared.files {
            let path = staging.join(&file.path);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).map_err(|e| io(e, parent))?;
            }
            std::fs::write(&path, &file.bytes).map_err(|e| io(e, &path))?;
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644))
                .map_err(|e| io(e, &path))?;
        }
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_dir_all(&staging);
        return Err(e);
    }
    if exists {
        let old = root.join(format!(".replaced-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&old);
        std::fs::rename(&dest, &old).map_err(|e| io(e, &dest))?;
        if let Err(e) = std::fs::rename(&staging, &dest) {
            let _ = std::fs::rename(&old, &dest);
            return Err(io(e, &dest));
        }
        let _ = std::fs::remove_dir_all(&old);
    } else {
        std::fs::rename(&staging, &dest).map_err(|e| io(e, &dest))?;
    }
    let installed_at = lock
        .skills
        .get(name)
        .map(|e| e.installed_at.clone())
        .unwrap_or_else(now);
    lock.skills.insert(
        name.clone(),
        Installed {
            source: prepared.fetched.source.clone(),
            kind: prepared.fetched.kind.clone(),
            revision: prepared.fetched.revision.clone(),
            url: prepared.fetched.url.clone(),
            hash: prepared.hash.clone(),
            files: prepared.files.iter().map(|f| f.path.clone()).collect(),
            scripts: prepared.report.scripts.clone(),
            installed_at,
            updated_at: now(),
        },
    );
    lock.save(&root)?;
    Ok(dest)
}

/// Remove an installed skill and its record. Only skills recorded in the
/// lock file are removed this way.
pub fn uninstall(lib: &Library, name: &str) -> Result<PathBuf, String> {
    let root = lib.root().to_path_buf();
    let mut lock = Lock::load(&root)?;
    if !lock.skills.contains_key(name) {
        return Err(if root.join(name).exists() {
            format!(
                "`{name}` was not installed by `oscar skills install`; `oscar skills archive \
                 {name}` puts it aside instead"
            )
        } else {
            SkillError::NotFound(name.into()).to_string()
        });
    }
    if name.contains('/') || name.starts_with('.') || name.is_empty() {
        return Err(format!("`{name}` is not a skill name"));
    }
    let dir = root.join(name);
    match std::fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(format!("{} is a symlink; remove it by hand", dir.display()));
        }
        Ok(_) => std::fs::remove_dir_all(&dir).map_err(|e| io(e, &dir))?,
        Err(_) => {}
    }
    lock.skills.remove(name);
    lock.save(&root)?;
    Ok(dir)
}

/// One skill scanned again as it is on disk (`oscar skills audit`).
#[derive(Debug, Clone)]
pub struct Audit {
    pub name: String,
    /// Where it was installed from (`None`: written here).
    pub source: Option<String>,
    /// Its files differ from what was installed.
    pub edited: bool,
    /// The folder is gone though the lock file still names it.
    pub missing: bool,
    pub report: guard::Report,
}

/// The files of a skill folder (links are not followed), relative paths
/// and bytes, at most [`MAX_FILES`].
fn read_tree(dir: &Path) -> Vec<(String, Vec<u8>, bool)> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                stack.push(path);
            } else if kind.is_file()
                && out.len() < MAX_FILES
                && let Ok(bytes) = std::fs::read(&path)
            {
                use std::os::unix::fs::PermissionsExt;
                let executable = entry
                    .metadata()
                    .map(|m| m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false);
                let rel = path
                    .strip_prefix(dir)
                    .map(|p| p.to_string_lossy().to_string())
                    .unwrap_or_default();
                out.push((rel, bytes, executable));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Scan the installed skills again (with `all`, every skill in the user's
/// folders), as they are on disk now: a skill edited since it was
/// installed, or a scan rule added since, shows here.
pub fn audit(lib: &Library, all: bool) -> Vec<Audit> {
    let lock = Lock::load(lib.root()).unwrap_or_default();
    let mut names: Vec<String> = lock.skills.keys().cloned().collect();
    if all {
        for skill in lib.list().unwrap_or_default() {
            if matches!(skill.origin, Origin::User | Origin::Agent) && !names.contains(&skill.name)
            {
                names.push(skill.name);
            }
        }
        names.sort();
    }
    let mut out = Vec::new();
    for name in names {
        let entry = lock.skills.get(&name);
        let dir = match entry {
            Some(_) => lib.root().join(&name),
            None => lib.skill_dir(&name),
        };
        if !dir.join("SKILL.md").is_file() {
            out.push(Audit {
                name,
                source: entry.map(|e| e.source.clone()),
                edited: false,
                missing: true,
                report: guard::Report::default(),
            });
            continue;
        }
        let files = read_tree(&dir);
        let report = guard::scan(files.iter().map(|(p, b, x)| (p.as_str(), b.as_slice(), *x)));
        let edited = entry.is_some_and(|e| disk_hash(&dir, &e.files).is_ok_and(|h| h != e.hash));
        out.push(Audit {
            name,
            source: entry.map(|e| e.source.clone()),
            edited,
            missing: false,
            report,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gh(owner: &str, repo: &str, path: &str, r: Option<&str>) -> Source {
        Source::GitHub {
            owner: owner.into(),
            repo: repo.into(),
            path: path.into(),
            reference: r.map(str::to_string),
        }
    }

    #[test]
    fn sources_parse_and_round_trip() {
        let cases = [
            ("anthropics/skills", gh("anthropics", "skills", "", None)),
            (
                "anthropics/skills/skills/pdf@v1.2",
                gh("anthropics", "skills", "skills/pdf", Some("v1.2")),
            ),
            ("github:o/r/a/b", gh("o", "r", "a/b", None)),
            (
                "https://github.com/o/r/tree/main/skills/x",
                gh("o", "r", "skills/x", Some("main")),
            ),
            (
                "https://github.com/o/r/blob/abc123/skills/x/SKILL.md",
                gh("o", "r", "skills/x", Some("abc123")),
            ),
            (
                "skills-sh:vercel-labs/agent-skills/web-design",
                Source::SkillsSh {
                    owner: "vercel-labs".into(),
                    repo: "agent-skills".into(),
                    skill: "web-design".into(),
                },
            ),
            (
                "https://skills.sh/o/r/s",
                Source::SkillsSh {
                    owner: "o".into(),
                    repo: "r".into(),
                    skill: "s".into(),
                },
            ),
            (
                "clawhub:weather",
                Source::ClawHub {
                    owner: None,
                    slug: "weather".into(),
                },
            ),
            (
                "clawhub:@steipete/weather",
                Source::ClawHub {
                    owner: Some("steipete".into()),
                    slug: "weather".into(),
                },
            ),
            (
                "https://example.com/skills/x/SKILL.md",
                Source::Url("https://example.com/skills/x/SKILL.md".into()),
            ),
            (
                "https://example.com/pack.tar.gz#skills/x",
                Source::Archive {
                    url: "https://example.com/pack.tar.gz".into(),
                    subdir: Some("skills/x".into()),
                },
            ),
            (
                "https://docs.example.com/.well-known/skills/deploy/SKILL.md",
                Source::WellKnown {
                    base: "https://docs.example.com".into(),
                    name: "deploy".into(),
                },
            ),
        ];
        for (input, expected) in cases {
            let parsed = Source::parse(input).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(parsed, expected, "{input}");
            assert_eq!(
                Source::parse(&parsed.canonical()).unwrap(),
                parsed,
                "{input}"
            );
        }
        for bad in [
            "",
            "justaname",
            "skills-sh:o/r",
            "clawhub:",
            "../x/y",
            "o/r@bad ref",
        ] {
            assert!(Source::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_shipped_name_is_never_taken_even_before_bundled_skills_are_synced() {
        assert!(crate::bundled::ships("oscar-agent"));
        assert!(!crate::bundled::ships("no-such-skill-here"));
        let dir = oscar_testkit::TempDir::new("hub-ships");
        let lib = Library::new(dir.join("skills"));
        let fetched = Fetched {
            files: vec![File {
                path: "SKILL.md".into(),
                bytes: b"---\nname: oscar-agent\ndescription: Mine.\n---\nbody\n".to_vec(),
                executable: false,
            }],
            source: "o/r".into(),
            kind: "github".into(),
            revision: None,
            url: None,
            suggested_name: "x".into(),
        };
        let prepared = prepare(fetched, None).unwrap();
        assert!(
            install(&lib, &prepared, true)
                .unwrap_err()
                .contains("bundled")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn slugs_and_hashes() {
        assert_eq!(slug("My_Skill.v2"), "my-skill-v2");
        assert_eq!(slug("--x--"), "x");
        let a = content_hash([("a", b"1".as_slice()), ("b", b"2".as_slice())]);
        let b = content_hash([("b", b"2".as_slice()), ("a", b"1".as_slice())]);
        assert_eq!(a, b, "order does not matter");
        let c = content_hash([("a", b"1".as_slice()), ("b", b"3".as_slice())]);
        assert_ne!(a, c);
        assert!(a.starts_with("sha256:"));
    }
}

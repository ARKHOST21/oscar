//! Bundled skills: shipped inside the binary, installed into
//! `$OSCAR_HOME/skills-bundled/`, and kept up to date without ever
//! overwriting the user's own changes.
//!
//! `.bundled_manifest` records, per skill, the fingerprint of the copy Oscar
//! last installed (`name:fingerprint` lines). On each start:
//! - a skill that is new is copied and recorded;
//! - an installed copy that still matches its recorded fingerprint is
//!   replaced when the shipped version changed (an update);
//! - a copy the user edited no longer matches, so it is left alone;
//! - a recorded skill whose copy is gone was deleted by the user and is not
//!   added back — except `oscar-agent`, which is essential;
//! - a skill no longer shipped keeps its manifest line only while a copy
//!   remains (the line is that copy's record of where it came from).
//!
//! The agent and the curator never write here (see `Origin::Bundled`): these
//! skills do not change after tasks; only releases and the user change them.

use std::collections::BTreeMap;
use std::path::Path;

include!(concat!(env!("OUT_DIR"), "/bundled_files.rs"));

/// Restored even after the user deletes it: it is how Oscar knows itself.
pub const ESSENTIAL: &[&str] = &["oscar-agent"];

pub const MANIFEST: &str = ".bundled_manifest";
/// Held while a process syncs the folder.
const LOCK: &str = ".bundled_manifest.lock";

/// One shipped skill: its name and files relative to the skill directory.
#[derive(Debug, Clone)]
pub struct Shipped<'a> {
    pub name: String,
    pub files: Vec<(String, &'a [u8])>,
}

/// Group embedded files by skill. A skill is the directory holding a
/// `SKILL.md` (categories above it only organise the repository).
pub fn shipped() -> Vec<Shipped<'static>> {
    group(FILES)
}

/// The folder a shipped skill sits in in Oscar's repository
/// (`productivity` for `productivity/pdf`): its category. `None` for a
/// skill this binary does not ship, or one at the top of the tree.
pub fn category(name: &str) -> Option<&'static str> {
    category_in(FILES, name)
}

pub fn category_in<'a>(files: &[(&'a str, &[u8])], name: &str) -> Option<&'a str> {
    files
        .iter()
        .filter_map(|(path, _)| path.strip_suffix("/SKILL.md"))
        .find(|root| root.rsplit('/').next() == Some(name))
        .and_then(|root| root.rsplit_once('/'))
        .map(|(parent, _)| parent.rsplit('/').next().unwrap_or(parent))
}

/// Whether this binary ships a skill of this name (whether or not it has
/// been installed into a home yet).
pub fn ships(name: &str) -> bool {
    FILES
        .iter()
        .filter_map(|(path, _)| path.strip_suffix("/SKILL.md"))
        .any(|root| root.rsplit('/').next() == Some(name))
}

pub fn group<'a>(files: &[(&str, &'a [u8])]) -> Vec<Shipped<'a>> {
    let roots: Vec<&str> = files
        .iter()
        .filter_map(|(path, _)| path.strip_suffix("/SKILL.md"))
        .collect();
    let mut skills: BTreeMap<String, Shipped<'a>> = BTreeMap::new();
    for root in &roots {
        let name = root.rsplit('/').next().unwrap_or(root).to_string();
        let prefix = format!("{root}/");
        let files = files
            .iter()
            .filter_map(|(path, bytes)| {
                path.strip_prefix(&prefix)
                    .map(|rel| (rel.to_string(), *bytes))
            })
            .collect();
        skills.insert(name.clone(), Shipped { name, files });
    }
    skills.into_values().collect()
}

/// What `sync` did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub installed: Vec<String>,
    pub updated: Vec<String>,
    pub kept_user_changes: Vec<String>,
    pub left_deleted: Vec<String>,
}

pub fn sync(dest: &Path) -> std::io::Result<Report> {
    sync_from(&shipped(), dest)
}

pub fn sync_from(skills: &[Shipped<'_>], dest: &Path) -> std::io::Result<Report> {
    std::fs::create_dir_all(dest)?;
    // One process at a time (several start at once after an update): the
    // manifest is read, the folders changed and the manifest written under
    // the lock, released when this returns, or when the process dies.
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dest.join(LOCK))?;
    lock.lock()?;
    let mut manifest = read_manifest(dest);
    let mut report = Report::default();
    for skill in skills {
        let shipped = fingerprint_files(skill.files.iter().map(|(p, b)| (p.as_str(), *b)));
        let dir = dest.join(&skill.name);
        let recorded = manifest.get(&skill.name).cloned();
        let essential = ESSENTIAL.contains(&skill.name.as_str());
        match (dir.exists(), recorded) {
            (false, None) => {
                install(skill, &dir)?;
                manifest.insert(skill.name.clone(), shipped);
                report.installed.push(skill.name.clone());
            }
            (false, Some(_)) if essential => {
                install(skill, &dir)?;
                manifest.insert(skill.name.clone(), shipped);
                report.installed.push(skill.name.clone());
            }
            (false, Some(_)) => report.left_deleted.push(skill.name.clone()),
            (true, Some(recorded)) => {
                let current = fingerprint_dir(&dir)?;
                if current == shipped {
                    // Already what ships (a record left behind): not an edit.
                    manifest.insert(skill.name.clone(), shipped);
                } else if current != recorded {
                    report.kept_user_changes.push(skill.name.clone());
                } else if recorded != shipped {
                    std::fs::remove_dir_all(&dir)?;
                    install(skill, &dir)?;
                    manifest.insert(skill.name.clone(), shipped);
                    report.updated.push(skill.name.clone());
                }
            }
            // Exactly what ships, with no record of it (a first sync that
            // stopped before it wrote the manifest): Oscar's own copy.
            (true, None) if fingerprint_dir(&dir)? == shipped => {
                manifest.insert(skill.name.clone(), shipped);
            }
            // A directory Oscar never installed: someone else's; leave it.
            (true, None) => report.kept_user_changes.push(skill.name.clone()),
        }
    }
    // Skills no longer shipped: forget them once no copy remains.
    let shipped_names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
    manifest.retain(|name, _| shipped_names.contains(&name.as_str()) || dest.join(name).exists());
    write_manifest(dest, &manifest)?;
    Ok(report)
}

fn install(skill: &Shipped<'_>, dir: &Path) -> std::io::Result<()> {
    for (rel, bytes) in &skill.files {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, bytes)?;
    }
    Ok(())
}

fn read_manifest(dest: &Path) -> BTreeMap<String, String> {
    std::fs::read_to_string(dest.join(MANIFEST))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.split_once(':'))
        .map(|(n, h)| (n.trim().to_string(), h.trim().to_string()))
        .collect()
}

fn write_manifest(dest: &Path, manifest: &BTreeMap<String, String>) -> std::io::Result<()> {
    let text: String = manifest.iter().map(|(n, h)| format!("{n}:{h}\n")).collect();
    let tmp = dest.join(format!("{MANIFEST}.tmp"));
    std::fs::write(&tmp, text)?;
    std::fs::rename(tmp, dest.join(MANIFEST))
}

/// Order-independent fingerprint of (relative path, bytes) pairs.
fn fingerprint_files<'a>(files: impl Iterator<Item = (&'a str, &'a [u8])>) -> String {
    let mut sorted: Vec<(&str, &[u8])> = files.collect();
    sorted.sort_by(|a, b| a.0.cmp(b.0));
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for (path, bytes) in sorted {
        for byte in path
            .bytes()
            .chain([0u8])
            .chain(bytes.iter().copied())
            .chain([0u8])
        {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

fn fingerprint_dir(dir: &Path) -> std::io::Result<String> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    walk(dir, dir, &mut files)?;
    Ok(fingerprint_files(
        files.iter().map(|(p, b)| (p.as_str(), b.as_slice())),
    ))
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>)>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let path = entry?.path();
        // Byte-code caches appear when a skill's scripts run in place; they
        // are not an edit and must not freeze the skill's updates.
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name == "__pycache__" || name.ends_with(".pyc") {
            continue;
        }
        if path.is_dir() {
            walk(root, &path, out)?;
        } else if path.is_file() {
            let rel = path
                .strip_prefix(root)
                .map(|p| p.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            // Usage telemetry is Oscar's own sidecar, not part of the skill.
            if rel.starts_with('.') {
                continue;
            }
            out.push((rel, std::fs::read(&path)?));
        }
    }
    Ok(())
}

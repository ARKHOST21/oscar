//! Taps: skill sources the user adds beside the built-in hubs, browsed
//! with `oscar skills browse` and installed from like any other source.
//!
//! A tap is a GitHub repository (`owner/repo[/path][@ref]`, or its URL) or
//! an index URL (JSON listing skills, such as a site's
//! `/.well-known/skills/index.json`). They are kept in
//! `$OSCAR_HOME/skills/.taps.json`. Adding a tap trusts nothing: every
//! skill from it is fetched, scanned and confirmed like any install.

use super::Source;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const TAPS_FILE: &str = ".taps.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tap {
    /// Short name (`oscar skills browse --source <name>`).
    pub name: String,
    /// `github` or `index`.
    pub kind: String,
    /// `owner/repo[/path][@ref]` for GitHub, the URL for an index.
    pub target: String,
    pub added_at: String,
}

/// Names the built-in sources use.
pub const RESERVED: [&str; 3] = ["clawhub", "skills-sh", "all"];

impl Tap {
    /// A tap from what the user typed: a GitHub repository or an index URL.
    pub fn parse(input: &str, name: Option<&str>) -> Result<Self, String> {
        let input = input.trim();
        let (kind, target) = match Source::parse(input) {
            Ok(Source::GitHub {
                owner,
                repo,
                path,
                reference,
            }) => {
                let mut target = format!("{owner}/{repo}");
                if !path.is_empty() {
                    target.push('/');
                    target.push_str(&path);
                }
                if let Some(r) = reference {
                    target.push('@');
                    target.push_str(&r);
                }
                ("github", target)
            }
            _ if input.starts_with("https://") || input.starts_with("http://") => {
                ("index", input.to_string())
            }
            _ => {
                return Err(format!(
                    "`{input}` is neither a GitHub repository (owner/repo[/path][@ref]) nor an \
                     index URL (https://…/index.json)"
                ));
            }
        };
        let name = match name {
            Some(n) => n.to_string(),
            None => default_name(kind, &target),
        };
        let valid = !name.is_empty()
            && name.len() <= 64
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if !valid {
            return Err(format!(
                "`{name}` is not a tap name: lowercase letters, digits and hyphens (--name)"
            ));
        }
        Ok(Self {
            name,
            kind: kind.into(),
            target,
            added_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        })
    }

    /// The repository parts of a GitHub tap: owner, repo, path, ref.
    pub fn repository(&self) -> Option<(String, String, String, Option<String>)> {
        match Source::parse(&self.target).ok()? {
            Source::GitHub {
                owner,
                repo,
                path,
                reference,
            } if self.kind == "github" => Some((owner, repo, path, reference)),
            _ => None,
        }
    }
}

fn default_name(kind: &str, target: &str) -> String {
    let raw = if kind == "github" {
        let spec = target.split('@').next().unwrap_or(target);
        let mut parts = spec.split('/');
        let owner = parts.next().unwrap_or("");
        let repo = parts.next().unwrap_or("");
        format!("{owner}-{repo}")
    } else {
        reqwest::Url::parse(target)
            .ok()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "index".into())
    };
    super::slug(&raw)
}

/// The taps file of a skill library root.
pub fn path(root: &Path) -> PathBuf {
    root.join(TAPS_FILE)
}

pub fn load(root: &Path) -> Vec<Tap> {
    std::fs::read_to_string(path(root))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save(root: &Path, taps: &[Tap]) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    let tmp = root.join(format!("{TAPS_FILE}.tmp-{}", std::process::id()));
    let text = serde_json::to_string_pretty(taps).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path(root)).map_err(|e| e.to_string())
}

/// Add a tap; a name or target already there is refused.
pub fn add(root: &Path, tap: Tap) -> Result<(), String> {
    let mut taps = load(root);
    if let Some(same) = taps
        .iter()
        .find(|t| t.name == tap.name || t.target == tap.target)
    {
        return Err(format!(
            "a tap is already there: {} ({})",
            same.name, same.target
        ));
    }
    if RESERVED.contains(&tap.name.as_str()) {
        return Err(format!("`{}` is reserved; pick another --name", tap.name));
    }
    taps.push(tap);
    save(root, &taps)
}

/// Remove a tap by name or target; false when there was none.
pub fn remove(root: &Path, which: &str) -> Result<bool, String> {
    let mut taps = load(root);
    let before = taps.len();
    taps.retain(|t| t.name != which && t.target != which);
    if taps.len() == before {
        return Ok(false);
    }
    save(root, &taps)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taps_parse_add_and_remove() {
        let tap = Tap::parse("https://github.com/acme/skills/tree/main/team", None).unwrap();
        assert_eq!(tap.kind, "github");
        assert_eq!(tap.target, "acme/skills/team@main");
        assert_eq!(tap.name, "acme-skills");
        assert_eq!(
            tap.repository(),
            Some((
                "acme".into(),
                "skills".into(),
                "team".into(),
                Some("main".into())
            ))
        );
        let index = Tap::parse(
            "https://docs.example.com/.well-known/skills/index.json",
            None,
        )
        .unwrap();
        assert_eq!(index.kind, "index");
        assert_eq!(index.name, "docs-example-com");
        assert!(Tap::parse("not a source", None).is_err());
        assert!(Tap::parse("acme/skills", Some("Bad Name")).is_err());

        let root = oscar_testkit::TempDir::new("taps");
        add(&root, tap.clone()).unwrap();
        assert!(add(&root, tap).is_err(), "twice");
        add(&root, index).unwrap();
        assert_eq!(load(&root).len(), 2);
        assert!(remove(&root, "acme-skills").unwrap());
        assert!(!remove(&root, "acme-skills").unwrap());
        assert_eq!(load(&root).len(), 1);
        let _ = std::fs::remove_dir_all(&root);
    }
}

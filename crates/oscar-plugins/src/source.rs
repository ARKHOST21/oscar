//! Where a plugin comes from, and fetching it. Fetching only reads: nothing
//! fetched is run, and nothing lands in the plugins folder until the
//! installer has checked it.
//!
//! - a folder or an archive file on this machine;
//! - an archive URL (`https://…/plugin.tar.gz`, `.tgz`, `.tar`, `.zip`),
//!   size-capped while it downloads, with `User-Agent: Oscar-Agent/<v>`;
//! - a git repository (`https://host/repo.git`, `ssh://…`, `git@host:…`,
//!   `git+https://…`, `file://…/repo.git`), cloned with the system's `git`
//!   with hooks, templates, symlinks and unexpected transports turned off.
//!   `#ref` picks a branch, tag or commit.

use crate::{File, MAX_DOWNLOAD_BYTES, MAX_FILE_BYTES, MAX_FILES, MAX_TOTAL_BYTES};
use oscar_skills::hub::archive::{self, Kind, Limits};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const USER_AGENT: &str = concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION"));
/// Longest a clone may take.
const GIT_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A folder or an archive file on this machine.
    Path(PathBuf),
    /// An archive to download; `subdir` names the plugin inside it.
    Archive { url: String, subdir: Option<String> },
    /// A git repository and an optional branch, tag or commit.
    Git {
        url: String,
        reference: Option<String>,
    },
}

/// What a fetch brought back.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub files: Vec<File>,
    /// The source in canonical form ([`Source::parse`] reads it back).
    pub source: String,
    pub kind: String,
    /// The commit fetched, for git sources.
    pub revision: Option<String>,
    pub url: Option<String>,
}

fn valid_reference(r: &str) -> bool {
    !r.is_empty()
        && !r.starts_with('-')
        && !r.starts_with('/')
        && !r.contains("..")
        && r.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | '+'))
}

fn is_git_url(url: &str) -> bool {
    let base = url.split('#').next().unwrap_or(url);
    base.ends_with(".git")
        || base.ends_with(".git/")
        || base.starts_with("ssh://")
        || base.starts_with("git://")
        || (base.starts_with("git@") && base.contains(':'))
}

impl Source {
    /// Parse what the user typed. `base` resolves relative paths.
    pub fn parse(input: &str, base: &Path) -> Result<Self, String> {
        let input = input.trim();
        if input.is_empty() {
            return Err("no source given".into());
        }
        let git = |url: &str| -> Result<Source, String> {
            let (url, reference) = match url.split_once('#') {
                Some((u, r)) => (u, Some(r.to_string())),
                None => (url, None),
            };
            if let Some(r) = &reference
                && !valid_reference(r)
            {
                return Err(format!("`{r}` is not a branch, tag or commit"));
            }
            if url.starts_with("http://") {
                return Err(format!(
                    "`{url}`: plain http is not accepted for git; use https:// or ssh"
                ));
            }
            if url.starts_with('-') {
                return Err(format!("`{url}` is not a repository URL"));
            }
            Ok(Source::Git {
                url: url.to_string(),
                reference,
            })
        };
        if let Some(rest) = input.strip_prefix("git+") {
            return git(rest);
        }
        if is_git_url(input) {
            return git(input);
        }
        if input.starts_with("https://") || input.starts_with("http://") {
            let (url, fragment) = match input.split_once('#') {
                Some((u, f)) => (u, Some(f.trim_matches('/').to_string())),
                None => (input, None),
            };
            if Kind::of(url).is_none() {
                return Err(format!(
                    "`{input}` is neither an archive (.tar.gz, .tgz, .tar, .zip) nor a git \
                     repository (end it with .git, or write git+{input})"
                ));
            }
            return Ok(Source::Archive {
                url: url.to_string(),
                subdir: fragment.filter(|f| !f.is_empty()),
            });
        }
        let raw = input.strip_prefix("file://").unwrap_or(input);
        let path = if let Some(rest) = raw.strip_prefix("~/") {
            std::env::var_os("HOME")
                .map(|h| PathBuf::from(h).join(rest))
                .ok_or("HOME is not set")?
        } else if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            base.join(raw)
        };
        let path = path
            .canonicalize()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Source::Path(path))
    }

    pub fn canonical(&self) -> String {
        match self {
            Self::Path(p) => p.display().to_string(),
            Self::Archive { url, subdir } => match subdir {
                Some(d) => format!("{url}#{d}"),
                None => url.clone(),
            },
            Self::Git { url, reference } => {
                let url = if is_git_url(url) {
                    url.clone()
                } else {
                    format!("git+{url}")
                };
                match reference {
                    Some(r) => format!("{url}#{r}"),
                    None => url,
                }
            }
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Path(_) => "path",
            Self::Archive { .. } => "archive",
            Self::Git { .. } => "git",
        }
    }

    /// Fetch the plugin's files. `scratch` is an empty folder for a clone
    /// (removed afterwards by the caller).
    pub async fn fetch(&self, scratch: &Path) -> Result<Fetched, String> {
        match self {
            Self::Path(path) if path.is_dir() => Ok(Fetched {
                files: read_dir_files(path)?,
                source: self.canonical(),
                kind: self.kind().into(),
                revision: None,
                url: None,
            }),
            Self::Path(path) => {
                let meta =
                    std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
                if meta.len() > MAX_DOWNLOAD_BYTES {
                    return Err(format!("{} is too large for a plugin", path.display()));
                }
                let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
                let kind = Kind::sniff(&bytes)
                    .or_else(|| Kind::of(&path.display().to_string()))
                    .ok_or_else(|| {
                        format!("{} is neither a folder nor an archive", path.display())
                    })?;
                Ok(Fetched {
                    files: unpack(kind, &bytes, None)?,
                    source: self.canonical(),
                    kind: self.kind().into(),
                    revision: None,
                    url: None,
                })
            }
            Self::Archive { url, subdir } => {
                let bytes = download(url).await?;
                let kind = Kind::sniff(&bytes)
                    .or_else(|| Kind::of(url))
                    .ok_or_else(|| format!("{url}: not a zip or tar archive"))?;
                Ok(Fetched {
                    files: unpack(kind, &bytes, subdir.as_deref())?,
                    source: self.canonical(),
                    kind: self.kind().into(),
                    revision: None,
                    url: Some(url.clone()),
                })
            }
            Self::Git { url, reference } => {
                let dir = scratch.join("clone");
                let revision = clone(url, reference.as_deref(), &dir).await?;
                Ok(Fetched {
                    files: read_dir_files(&dir)?,
                    source: self.canonical(),
                    kind: self.kind().into(),
                    revision: Some(revision),
                    url: Some(url.clone()),
                })
            }
        }
    }
}

/// Every regular file under `root`, relative, skipping hidden names (`.git`,
/// `.github`). Symlinks are refused: a plugin is plain files.
pub fn read_dir_files(root: &Path) -> Result<Vec<File>, String> {
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        let mut entries: Vec<_> = std::fs::read_dir(&dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .flatten()
            .collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let path = entry.path();
            let rel_path = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            let meta =
                std::fs::symlink_metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            if meta.file_type().is_symlink() {
                return Err(format!("{rel_path}: symlinks are not allowed in a plugin"));
            }
            if meta.is_dir() {
                stack.push((path, rel_path));
                continue;
            }
            if !meta.is_file() {
                continue;
            }
            if meta.len() > MAX_FILE_BYTES {
                return Err(format!(
                    "{rel_path} is larger than {} KiB",
                    MAX_FILE_BYTES / 1024
                ));
            }
            total += meta.len();
            if total > MAX_TOTAL_BYTES || out.len() >= MAX_FILES {
                return Err(format!(
                    "the plugin is larger than {} files or {} MiB",
                    MAX_FILES,
                    MAX_TOTAL_BYTES / (1024 * 1024)
                ));
            }
            use std::os::unix::fs::PermissionsExt;
            out.push(File {
                path: rel_path,
                bytes: std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?,
                executable: meta.permissions().mode() & 0o111 != 0,
            });
        }
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(out)
}

/// An archive's files, rooted at the folder holding `plugin.toml`: the top,
/// the one folder everything is in, or `subdir`.
fn unpack(kind: Kind, bytes: &[u8], subdir: Option<&str>) -> Result<Vec<File>, String> {
    let limits = Limits {
        max_entries: MAX_FILES * 2,
        max_file: MAX_FILE_BYTES,
        max_total: MAX_TOTAL_BYTES,
    };
    let entries = archive::read(kind, bytes, limits)?;
    let manifest = crate::manifest::MANIFEST;
    let root = match subdir {
        Some(dir) => archive::clean_path(dir)?,
        None if entries.iter().any(|e| e.path == manifest) => String::new(),
        None => {
            let tops: std::collections::BTreeSet<&str> = entries
                .iter()
                .filter_map(|e| e.path.split_once('/').map(|(top, _)| top))
                .collect();
            match tops.into_iter().collect::<Vec<_>>().as_slice() {
                [only]
                    if entries
                        .iter()
                        .any(|e| e.path == format!("{only}/{manifest}")) =>
                {
                    only.to_string()
                }
                _ => {
                    return Err(format!(
                        "the archive has no {manifest} at its top or in its one folder; name the \
                         plugin's folder with #sub/dir"
                    ));
                }
            }
        }
    };
    let prefix = if root.is_empty() {
        String::new()
    } else {
        format!("{root}/")
    };
    let files: Vec<File> = entries
        .into_iter()
        .filter_map(|e| {
            let rel = e.path.strip_prefix(&prefix)?.to_string();
            (!rel
                .split('/')
                .any(|p| p.starts_with('.') || p == "__MACOSX"))
            .then_some(File {
                path: rel,
                bytes: e.bytes,
                executable: e.executable,
            })
        })
        .collect();
    if !files.iter().any(|f| f.path == manifest) {
        return Err(format!(
            "no {manifest} in {}",
            if root.is_empty() {
                "the archive"
            } else {
                &root
            }
        ));
    }
    Ok(files)
}

async fn download(url: &str) -> Result<Vec<u8>, String> {
    let client = oscar_net::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120))
        .redirect(reqwest::redirect::Policy::limited(5))
        .build()
        .map_err(|e| e.to_string())?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("{url}: {}", e.without_url()))?;
    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(format!("{url}: HTTP {status}"));
    }
    if response
        .content_length()
        .is_some_and(|n| n > MAX_DOWNLOAD_BYTES)
    {
        return Err(format!(
            "{url}: larger than {} MiB",
            MAX_DOWNLOAD_BYTES / (1024 * 1024)
        ));
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| format!("{url}: {}", e.without_url()))?
    {
        out.extend_from_slice(&chunk);
        if out.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(format!(
                "{url}: larger than {} MiB",
                MAX_DOWNLOAD_BYTES / (1024 * 1024)
            ));
        }
    }
    Ok(out)
}

/// `git` with what a clone of someone else's repository must not do turned
/// off: hooks, templates, symlinks, filesystem monitors, credential
/// prompts, and transports other than https, ssh, git and (for `file://`
/// sources only) file.
fn git(dir: Option<&Path>, url: &str) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new("git");
    cmd.env_clear();
    for name in [
        "PATH",
        "HOME",
        "LANG",
        "LC_ALL",
        "SSH_AUTH_SOCK",
        "TMPDIR",
        "USER",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let file = url.starts_with("file://") || url.starts_with('/');
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_ALLOW_PROTOCOL",
            if file {
                "https:ssh:git:file"
            } else {
                "https:ssh:git"
            },
        )
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.symlinks=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "init.templateDir=",
            "-c",
            "submodule.recurse=false",
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.ssh.allow=always",
            "-c",
            "protocol.git.allow=always",
        ]);
    if file {
        cmd.args(["-c", "protocol.file.allow=always"]);
    }
    if let Some(dir) = dir {
        cmd.arg("-C").arg(dir);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    cmd
}

async fn run_git(mut cmd: tokio::process::Command, what: &str) -> Result<String, String> {
    let out = match tokio::time::timeout(GIT_TIMEOUT, cmd.output()).await {
        Err(_) => return Err(format!("{what}: timed out")),
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(
                "git is not installed; install it, or install the plugin from an archive URL or \
                 a folder"
                    .into(),
            );
        }
        Ok(Err(e)) => return Err(format!("{what}: {e}")),
        Ok(Ok(out)) => out,
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("failed");
        return Err(format!("{what}: {}", oscar_core::redact(line.trim())));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Clone `url` into `dir` (which must not exist) and return the commit.
async fn clone(url: &str, reference: Option<&str>, dir: &Path) -> Result<String, String> {
    let commit = reference.filter(|r| r.len() >= 7 && r.chars().all(|c| c.is_ascii_hexdigit()));
    let mut cmd = git(None, url);
    cmd.args(["clone", "--quiet", "--no-tags"]);
    match (reference, commit) {
        (Some(_), Some(_)) => {
            cmd.arg("--no-checkout");
        }
        (Some(r), None) => {
            cmd.args(["--depth", "1", "--single-branch", "--branch", r]);
        }
        (None, _) => {
            cmd.args(["--depth", "1", "--single-branch"]);
        }
    }
    cmd.arg("--").arg(url).arg(dir);
    run_git(cmd, "git clone").await?;
    if let Some(commit) = commit {
        let mut checkout = git(Some(dir), url);
        checkout.args(["checkout", "--quiet", "--detach", commit, "--"]);
        run_git(checkout, "git checkout").await?;
    }
    let mut head = git(Some(dir), url);
    head.args(["rev-parse", "HEAD"]);
    let revision = run_git(head, "git rev-parse").await?;
    if revision.len() < 7 || !revision.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err("git did not report a commit".into());
    }
    Ok(revision)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_parse_and_round_trip() {
        let base = std::env::temp_dir();
        let cases = [
            (
                "https://example.org/p.git",
                Source::Git {
                    url: "https://example.org/p.git".into(),
                    reference: None,
                },
            ),
            (
                "https://example.org/p.git#v1.0",
                Source::Git {
                    url: "https://example.org/p.git".into(),
                    reference: Some("v1.0".into()),
                },
            ),
            (
                "git+https://example.org/p",
                Source::Git {
                    url: "https://example.org/p".into(),
                    reference: None,
                },
            ),
            (
                "git@example.org:me/p.git",
                Source::Git {
                    url: "git@example.org:me/p.git".into(),
                    reference: None,
                },
            ),
            (
                "https://example.org/p.tar.gz#plugins/p",
                Source::Archive {
                    url: "https://example.org/p.tar.gz".into(),
                    subdir: Some("plugins/p".into()),
                },
            ),
        ];
        for (input, expected) in cases {
            let parsed = Source::parse(input, &base).unwrap_or_else(|e| panic!("{input}: {e}"));
            assert_eq!(parsed, expected, "{input}");
            assert_eq!(Source::parse(&parsed.canonical(), &base).unwrap(), parsed);
        }
        assert!(Source::parse("https://example.org/page", &base).is_err());
        assert!(Source::parse("http://example.org/p.git", &base).is_err());
        assert!(Source::parse("https://example.org/p.git#--upload-pack=x", &base).is_err());
        assert!(Source::parse("/no/such/folder/here", &base).is_err());
        assert_eq!(
            Source::parse(".", &base).unwrap(),
            Source::Path(base.canonicalize().unwrap())
        );
    }
}

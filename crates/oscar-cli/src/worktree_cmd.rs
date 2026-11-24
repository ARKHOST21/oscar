//! `oscar worktree list | prune | restore`: the git worktrees Oscar made
//! for helpers and `oscar run --worktree` (in the workspace's
//! `.oscar/worktrees`, or `helper_worktree_dir`), each on an `oscar/…`
//! branch. A worktree with changes is never removed here; `prune` takes
//! only the ones without changes, and records whose folder is gone.

use crate::helpers::{git, repo_root, worktrees_dir};
use crate::{Cfg, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use std::path::{Path, PathBuf};

#[derive(Subcommand, Debug)]
pub(crate) enum WorktreeCmd {
    /// Oscar's worktrees for this repository: branch, folder, and whether
    /// each holds changes (the default).
    #[command(visible_alias = "ls")]
    List,
    /// Remove the worktrees without changes (and their branches), and
    /// forget the ones whose folder is gone.
    Prune {
        /// Show what would be removed; change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Bring back the folder of a worktree whose branch was kept (by its
    /// name or its `oscar/…` branch).
    Restore { name: String },
}

/// One worktree git knows about.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Entry {
    pub path: PathBuf,
    /// Without `refs/heads/`.
    pub branch: Option<String>,
    /// git says its folder is gone.
    pub prunable: bool,
}

/// `git worktree list --porcelain`, parsed.
pub(crate) fn parse_list(text: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut current: Option<Entry> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            out.extend(current.take());
            current = Some(Entry {
                path: PathBuf::from(path),
                ..Default::default()
            });
        } else if let Some(entry) = current.as_mut() {
            if let Some(branch) = line.strip_prefix("branch ") {
                entry.branch = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_string(),
                );
            } else if line.starts_with("prunable") {
                entry.prunable = true;
            }
        }
    }
    out.extend(current);
    out
}

/// What a worktree holds, beyond where it started.
struct Changes {
    /// Lines of `git status --porcelain`.
    files: usize,
    /// Commits on its branch that the checkout's HEAD does not have.
    commits: usize,
}

fn changes(repo: &Path, entry: &Entry) -> Option<Changes> {
    if entry.prunable || !entry.path.is_dir() {
        return None;
    }
    let files = git(
        &entry.path,
        &["status", "--porcelain", "--untracked-files=all"],
    )
    .ok()?
    .lines()
    .filter(|l| !l.trim().is_empty())
    .count();
    let commits = entry
        .branch
        .as_deref()
        .and_then(|b| git(repo, &["rev-list", "--count", &format!("HEAD..{b}")]).ok())
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0);
    Some(Changes { files, commits })
}

/// The repository, where Oscar's worktrees go, and the ones git lists
/// there (or on an `oscar/` branch).
fn ours(cfg: &Cfg) -> Result<(PathBuf, PathBuf, Vec<Entry>)> {
    let repo = repo_root(&cfg.workspace).map_err(|e| anyhow!(e))?;
    let dir = worktrees_dir(cfg, &cfg.workspace).map_err(|e| anyhow!(e))?;
    let dir_real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
    let listed = git(&repo, &["worktree", "list", "--porcelain"]).map_err(|e| anyhow!(e))?;
    let entries = parse_list(&listed)
        .into_iter()
        .filter(|e| {
            e.path.starts_with(&dir)
                || e.path.starts_with(&dir_real)
                || e.branch.as_deref().is_some_and(|b| b.starts_with("oscar/"))
        })
        .filter(|e| e.path != repo)
        .collect();
    Ok((repo, dir, entries))
}

/// `oscar/…` branches no worktree has checked out.
fn loose_branches(repo: &Path, entries: &[Entry]) -> Vec<String> {
    git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname:short)",
            "refs/heads/oscar/",
        ],
    )
    .unwrap_or_default()
    .lines()
    .map(str::trim)
    .filter(|b| !b.is_empty())
    .filter(|b| !entries.iter().any(|e| e.branch.as_deref() == Some(*b)))
    .map(str::to_string)
    .collect()
}

/// Oscar's worktrees for the repository of `cfg`'s workspace, one per
/// line, the one at `current` (a chat's workspace) marked with `*`.
pub(crate) fn listing(cfg: &Cfg, current: Option<&Path>) -> Result<String> {
    let (repo, dir, entries) = ours(cfg)?;
    let loose = loose_branches(&repo, &entries);
    if entries.is_empty() && loose.is_empty() {
        return Ok(format!(
            "no Oscar worktrees for {} (they go in {})",
            repo.display(),
            dir.display()
        ));
    }
    let mut lines = Vec::new();
    for e in &entries {
        let branch = e.branch.as_deref().unwrap_or("(detached)");
        let state = match changes(&repo, e) {
            None => "folder gone — `oscar worktree prune` forgets it".to_string(),
            Some(Changes {
                files: 0,
                commits: 0,
            }) => "no changes".to_string(),
            Some(c) => format!(
                "{} changed file(s), {} commit(s) not in the checkout",
                c.files, c.commits
            ),
        };
        let here = current.is_some_and(|c| c.starts_with(&e.path));
        lines.push(format!(
            "{}{}  {}  {state}",
            if here { "* " } else { "" },
            visible_inline(branch),
            e.path.display()
        ));
    }
    for branch in loose {
        lines.push(format!(
            "{}  (no folder)  `oscar worktree restore {}` brings it back",
            visible_inline(&branch),
            visible_inline(branch.trim_start_matches("oscar/"))
        ));
    }
    Ok(lines.join("\n"))
}

/// The worktree of Oscar's that `name` means: its folder name, its
/// `oscar/…` branch, or a unique start of either.
pub(crate) fn find(cfg: &Cfg, name: &str) -> Result<PathBuf> {
    let (_, _, entries) = ours(cfg)?;
    let name = name.trim().trim_start_matches("oscar/");
    let named = |e: &Entry| -> Vec<String> {
        let mut names = Vec::new();
        if let Some(dir) = e.path.file_name().and_then(|n| n.to_str()) {
            names.push(dir.to_string());
        }
        if let Some(b) = &e.branch {
            names.push(b.trim_start_matches("oscar/").to_string());
        }
        names
    };
    let live: Vec<&Entry> = entries
        .iter()
        .filter(|e| !e.prunable && e.path.is_dir())
        .collect();
    if let Some(exact) = live.iter().find(|e| named(e).iter().any(|n| n == name)) {
        return Ok(exact.path.clone());
    }
    let matches: Vec<&&Entry> = live
        .iter()
        .filter(|e| named(e).iter().any(|n| n.starts_with(name)))
        .collect();
    match matches.as_slice() {
        [one] => Ok(one.path.clone()),
        [] => bail!(
            "no worktree `{}` (/worktree list shows them)",
            visible_inline(name)
        ),
        _ => bail!(
            "`{}` matches several worktrees; give more of the name",
            visible_inline(name)
        ),
    }
}

pub(crate) fn run(cfg: &Cfg, cmd: Option<WorktreeCmd>) -> Result<()> {
    match cmd.unwrap_or(WorktreeCmd::List) {
        WorktreeCmd::List => {
            println!("{}", listing(cfg, None)?);
            Ok(())
        }
        WorktreeCmd::Prune { dry_run } => {
            let (repo, _, entries) = ours(cfg)?;
            let mut removed = 0usize;
            let mut kept = 0usize;
            for e in &entries {
                match changes(&repo, e) {
                    None => {}
                    Some(Changes {
                        files: 0,
                        commits: 0,
                    }) => {
                        removed += 1;
                        let path = e.path.to_string_lossy().to_string();
                        if dry_run {
                            println!("would remove {path}");
                            continue;
                        }
                        git(&repo, &["worktree", "remove", &path]).map_err(|e| anyhow!(e))?;
                        if let Some(branch) = &e.branch {
                            // Nothing on it that HEAD lacks, so -d suffices;
                            // a branch git still refuses is left alone.
                            let _ = git(&repo, &["branch", "-d", branch]);
                        }
                        println!("removed {path}");
                    }
                    Some(_) => kept += 1,
                }
            }
            let stale = entries
                .iter()
                .filter(|e| e.prunable || !e.path.is_dir())
                .count();
            if stale > 0 {
                if dry_run {
                    println!("would forget {stale} worktree record(s) whose folder is gone");
                } else {
                    git(&repo, &["worktree", "prune"]).map_err(|e| anyhow!(e))?;
                    println!("forgot {stale} worktree record(s) whose folder is gone");
                }
            }
            println!(
                "{} {removed} worktree(s) without changes; kept {kept} with changes",
                if dry_run { "would remove" } else { "removed" }
            );
            Ok(())
        }
        WorktreeCmd::Restore { name } => {
            let (repo, dir, entries) = ours(cfg)?;
            let short = name.trim().trim_start_matches("oscar/").to_string();
            if short.is_empty()
                || short.contains(['/', '\\'])
                || short.starts_with('.')
                || short.chars().any(char::is_control)
            {
                bail!("`{}` is not a worktree name", visible_inline(&name));
            }
            let branch = format!("oscar/{short}");
            if git(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .is_err()
            {
                bail!("there is no branch {branch} (`oscar worktree list` shows them)");
            }
            if let Some(e) = entries
                .iter()
                .find(|e| e.branch.as_deref() == Some(branch.as_str()))
            {
                if e.path.is_dir() && !e.prunable {
                    bail!("{branch} is already checked out in {}", e.path.display());
                }
                // Its record outlived the folder: forget it first.
                git(&repo, &["worktree", "prune"]).map_err(|e| anyhow!(e))?;
            }
            let path = dir.join(&short);
            if path.exists() {
                bail!("{} already exists", path.display());
            }
            std::fs::create_dir_all(&dir).map_err(|e| anyhow!("{}: {e}", dir.display()))?;
            let text = path.to_string_lossy().to_string();
            git(&repo, &["worktree", "add", "--quiet", &text, &branch]).map_err(|e| anyhow!(e))?;
            println!("restored {branch} in {text}");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_porcelain_list_is_read() {
        let text = "worktree /repo\nHEAD abc\nbranch refs/heads/main\n\nworktree /repo/.oscar/worktrees/fix-1\nHEAD def\nbranch refs/heads/oscar/fix-1\n\nworktree /gone\nHEAD 123\ndetached\nprunable gitdir file points to non-existent location\n";
        let list = parse_list(text);
        assert_eq!(list.len(), 3);
        assert_eq!(list[1].branch.as_deref(), Some("oscar/fix-1"));
        assert!(!list[1].prunable);
        assert!(list[2].prunable);
        assert_eq!(list[2].branch, None);
    }
}

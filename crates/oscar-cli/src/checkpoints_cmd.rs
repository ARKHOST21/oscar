//! `oscar checkpoints status | list | prune | clear`: the checkpoint store in
//! `$OSCAR_HOME/checkpoints` (what `/rollback` and `oscar rollback`
//! restore). Restoring stays with `oscar rollback`, which asks like any
//! write; these only look and tidy up.

use crate::{Cfg, connectors, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_tools::auto_checkpoint::{AUTO_KEEP, CheckpointInfo};
use std::path::Path;

#[derive(Subcommand, Debug)]
pub(crate) enum CheckpointsCmd {
    /// How many there are, the room they take, the oldest and the newest
    /// (the default).
    Status,
    /// Recent checkpoints, newest first, with the files each holds.
    #[command(visible_alias = "ls")]
    List {
        /// How many to show.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Delete checkpoints older than --older-than DAYS; without it, the
    /// automatic ones beyond `checkpoint_keep` (default 50).
    Prune {
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
        /// Show what would be deleted; change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Delete every checkpoint (asks first; --yes without a terminal).
    Clear {
        #[arg(long, short)]
        yes: bool,
    },
}

/// Bytes under `dir`, symlinks not followed.
fn size_of(dir: &Path) -> u64 {
    let mut total = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(meta) = entry.path().symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(entry.path());
            } else {
                total += meta.len();
            }
        }
    }
    total
}

fn human(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MB", n as f64 / 1_048_576.0),
        _ => format!("{:.1} GB", n as f64 / 1_073_741_824.0),
    }
}

/// Automatic checkpoints kept (`checkpoint_keep`).
fn keep(cfg: &Cfg) -> usize {
    connectors::Lookup::load(&cfg.home)
        .get("OSCAR_CHECKPOINT_KEEP")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(AUTO_KEEP)
}

/// Every checkpoint, newest first.
fn all(cfg: &Cfg) -> Result<Vec<CheckpointInfo>> {
    crate::rollback::store(cfg)
        .recent(usize::MAX)
        .map_err(|e| anyhow!("cannot read checkpoints: {e}"))
}

/// Remove checkpoint `id` (a valid id, so a plain folder name).
fn remove(cfg: &Cfg, id: &str) -> Result<()> {
    let dir = crate::rollback::store(cfg).dir(id);
    std::fs::remove_dir_all(&dir).map_err(|e| anyhow!("{}: {e}", dir.display()))
}

/// The checkpoints `prune` deletes: older than `days`, or the automatic
/// ones beyond the newest `keep`.
pub(crate) fn to_prune(
    found: &[CheckpointInfo],
    older_than: Option<u64>,
    keep: usize,
    now: chrono::DateTime<chrono::Utc>,
) -> Vec<CheckpointInfo> {
    match older_than {
        Some(days) => {
            let cutoff = now - chrono::Duration::days(days as i64);
            found
                .iter()
                .filter(|c| {
                    chrono::DateTime::parse_from_rfc3339(&c.created_at)
                        .is_ok_and(|at| at.with_timezone(&chrono::Utc) < cutoff)
                })
                .cloned()
                .collect()
        }
        None => found
            .iter()
            .filter(|c| c.auto)
            .skip(keep)
            .cloned()
            .collect(),
    }
}

pub(crate) fn run(cfg: &Cfg, cmd: Option<CheckpointsCmd>) -> Result<()> {
    let root = cfg.home.join("checkpoints");
    match cmd.unwrap_or(CheckpointsCmd::Status) {
        CheckpointsCmd::Status => {
            let found = all(cfg)?;
            println!("checkpoints {}", root.display());
            if found.is_empty() {
                println!(
                    "none yet (Oscar saves one automatically before it first changes a file in a \
                     turn)"
                );
                return Ok(());
            }
            let auto = found.iter().filter(|c| c.auto).count();
            println!(
                "{} checkpoint(s): {auto} automatic, {} manual; {}",
                found.len(),
                found.len() - auto,
                human(size_of(&root))
            );
            println!("automatic ones kept: the newest {}", keep(cfg));
            if let Some(newest) = found.first() {
                println!("newest      {}", newest.line(&cfg.workspace));
            }
            if let Some(oldest) = found.last() {
                println!("oldest      {}", oldest.line(&cfg.workspace));
            }
            println!("`oscar rollback <n|id>` restores one (it asks first, like any write)");
            Ok(())
        }
        CheckpointsCmd::List { limit } => {
            let found = all(cfg)?;
            if found.is_empty() {
                println!("no checkpoints yet");
                return Ok(());
            }
            for (i, info) in found.iter().take(limit.max(1)).enumerate() {
                println!(
                    "{:>3}. {}",
                    i + 1,
                    visible_inline(&info.line(&cfg.workspace))
                );
            }
            if found.len() > limit {
                println!("… and {} older", found.len() - limit);
            }
            Ok(())
        }
        CheckpointsCmd::Prune {
            older_than,
            dry_run,
        } => {
            let found = all(cfg)?;
            let doomed = to_prune(&found, older_than, keep(cfg), chrono::Utc::now());
            if doomed.is_empty() {
                println!("nothing to prune ({} checkpoint(s) kept)", found.len());
                return Ok(());
            }
            for info in &doomed {
                if !dry_run {
                    remove(cfg, &info.id)?;
                }
            }
            println!(
                "{} {} checkpoint(s); {} kept",
                if dry_run { "would delete" } else { "deleted" },
                doomed.len(),
                found.len() - doomed.len()
            );
            Ok(())
        }
        CheckpointsCmd::Clear { yes } => {
            let found = all(cfg)?;
            if found.is_empty() {
                println!("no checkpoints to delete");
                return Ok(());
            }
            if !yes {
                if !crate::setup::terminal() {
                    bail!(
                        "deleting {} checkpoint(s) needs --yes when there is no terminal to ask",
                        found.len()
                    );
                }
                if !crate::setup::confirm(
                    &format!(
                        "Delete all {} checkpoint(s)? Nothing can be rolled back afterwards.",
                        found.len()
                    ),
                    false,
                )? {
                    println!("kept");
                    return Ok(());
                }
            }
            for info in &found {
                remove(cfg, &info.id)?;
            }
            println!("deleted {} checkpoint(s)", found.len());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(id: &str, at: &str, auto: bool) -> CheckpointInfo {
        CheckpointInfo {
            id: id.into(),
            created_at: at.into(),
            auto,
            files: Vec::new(),
            skipped: Vec::new(),
        }
    }

    #[test]
    fn prune_takes_old_ones_or_automatic_ones_beyond_the_keep() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-11-23T12:00:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        // Newest first, as the store lists them.
        let found = vec![
            info("auto-3", "2026-11-23T11:00:00Z", true),
            info("manual-1", "2026-11-20T11:00:00Z", false),
            info("auto-2", "2026-11-10T11:00:00Z", true),
            info("auto-1", "2026-11-01T11:00:00Z", true),
        ];
        let old: Vec<String> = to_prune(&found, Some(7), 50, now)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(old, ["auto-2", "auto-1"]);
        let beyond: Vec<String> = to_prune(&found, None, 1, now)
            .into_iter()
            .map(|c| c.id)
            .collect();
        assert_eq!(
            beyond,
            ["auto-2", "auto-1"],
            "manual ones are never counted"
        );
        assert!(to_prune(&found, None, 50, now).is_empty());
    }
}

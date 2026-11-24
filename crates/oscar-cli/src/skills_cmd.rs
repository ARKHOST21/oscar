//! `oscar skills pin | unpin | lock | unlock | history | rollback | adopt |
//! bundle`: the user's say over what happens to skills automatically.
//!
//! - pin: the curator never marks the skill stale or archives it, and
//!   `skill_manage` never deletes it (edits still work);
//! - lock: nothing automatic changes it at all: not the curator, not the
//!   background review or `/learn`, not the agent's skill tools;
//! - history / rollback: the skill ledger, every automatic change with a
//!   backup, undone one change at a time;
//! - adopt: an agent-managed skill becomes the user's (the curator leaves
//!   it alone from then on; lock it to keep the review off it too);
//! - bundle: skills loaded together (`/bundle`, see `skill_bundles`).
//!
//! These need only Oscar's home.

use crate::visible_inline;
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_skills::{Flags, Library};
use std::path::Path;

#[derive(Subcommand)]
pub enum MoreCmd {
    /// Keep a skill: never marked stale or archived by the curator, never
    /// deleted by the agent.
    Pin {
        name: String,
    },
    Unpin {
        name: String,
    },
    /// Freeze a skill: nothing automatic changes it (the curator, the
    /// background review, the agent's skill tools); your edits still work.
    Lock {
        name: String,
    },
    Unlock {
        name: String,
    },
    /// The recorded automatic changes of a skill (all skills without a
    /// name), newest last.
    History {
        name: Option<String>,
        #[arg(long, default_value_t = 30)]
        limit: usize,
    },
    /// Undo one change of a skill: the one given (`oscar skills history`
    /// lists them), else the newest not undone yet.
    Rollback {
        name: String,
        change: Option<String>,
    },
    /// Make an agent-managed skill yours: the curator leaves it alone from
    /// now on (lock it to keep the background review off it too).
    Adopt {
        name: String,
    },
    /// Skill bundles: several skills loaded together with `/bundle <name>`.
    Bundle {
        #[command(subcommand)]
        cmd: BundleCmd,
    },
}

#[derive(Subcommand)]
pub enum BundleCmd {
    /// Every bundle and its skills.
    List,
    /// One bundle: its skills (and which are missing) and instruction.
    Show { name: String },
}

/// A skill the user's flags apply to: one of the user's own (or agent-
/// managed) skills.
fn flaggable(lib: &Library, name: &str) -> Result<()> {
    let skill = lib.get(name).map_err(|e| anyhow!(e))?;
    if skill.origin.is_bundled() || skill.origin.is_external() {
        bail!(
            "`{name}` is a {} skill: nothing automatic changes it anyway",
            skill.origin.label()
        );
    }
    Ok(())
}

pub fn run(home: &Path, cmd: MoreCmd) -> Result<()> {
    let lib = crate::skills_hub::library_at(home);
    let set = |name: &str, change: &dyn Fn(&mut Flags)| -> Result<Flags> {
        flaggable(&lib, name)?;
        let mut flags = lib.flags_of(name);
        change(&mut flags);
        lib.set_flags(name, flags).map_err(|e| anyhow!(e))?;
        Ok(flags)
    };
    match cmd {
        MoreCmd::Pin { name } => {
            set(&name, &|f| f.pinned = true)?;
            println!(
                "pinned {name}: the curator never marks it stale or archives it, and the agent \
                 does not delete it"
            );
        }
        MoreCmd::Unpin { name } => {
            set(&name, &|f| f.pinned = false)?;
            if lib.get(&name).is_ok_and(|s| s.pinned) {
                println!(
                    "unpinned {name} here; its SKILL.md still says `pinned: true` (remove that \
                     line to unpin it fully)"
                );
            } else {
                println!("unpinned {name}");
            }
        }
        MoreCmd::Lock { name } => {
            set(&name, &|f| f.locked = true)?;
            println!(
                "locked {name}: the curator, the background review and the agent's skill tools \
                 leave it as it is; your own edits still work"
            );
        }
        MoreCmd::Unlock { name } => {
            set(&name, &|f| f.locked = false)?;
            println!("unlocked {name}");
        }
        MoreCmd::History { name, limit } => {
            let ledger = oscar_skills::ledger::Ledger::of(&lib);
            let all = ledger.history(name.as_deref());
            if all.is_empty() {
                println!(
                    "no recorded changes{}",
                    name.map(|n| format!(" of {n}")).unwrap_or_default()
                );
                return Ok(());
            }
            let undone: Vec<String> = ledger
                .history(None)
                .into_iter()
                .filter_map(|c| c.undoes)
                .collect();
            let skip = all.len().saturating_sub(limit.max(1));
            for change in all.into_iter().skip(skip) {
                let mut extra = Vec::new();
                if !change.note.is_empty() {
                    extra.push(visible_inline(&change.note));
                }
                if change.backup.is_some() {
                    extra.push("backed up".into());
                }
                if undone.contains(&change.id) {
                    extra.push("rolled back".into());
                }
                println!(
                    "{}  {}  {:<11} {:<8} {}{}",
                    change.id,
                    change.at.format("%Y-%m-%d %H:%M"),
                    change.action,
                    change.actor,
                    visible_inline(&change.skill),
                    if extra.is_empty() {
                        String::new()
                    } else {
                        format!("  ({})", extra.join("; "))
                    }
                );
            }
            println!("`oscar skills rollback <skill> [change]` undoes one.");
        }
        MoreCmd::Rollback { name, change } => {
            let ledger = oscar_skills::ledger::Ledger::of(&lib);
            let said = ledger
                .rollback(&lib, &name, change.as_deref())
                .map_err(|e| anyhow!(e))?;
            println!("{}", visible_inline(&said));
        }
        MoreCmd::Adopt { name } => {
            let said = oscar_skills::curator::adopt(&lib, &name).map_err(|e| anyhow!(e))?;
            println!("{said}");
        }
        MoreCmd::Bundle { cmd } => match cmd {
            BundleCmd::List => println!("{}", crate::skill_bundles::listing(home, '/')),
            BundleCmd::Show { name } => println!(
                "{}",
                crate::visible(
                    &crate::skill_bundles::show(home, &lib, &name).map_err(|e| anyhow!(e))?
                )
            ),
        },
    }
    Ok(())
}

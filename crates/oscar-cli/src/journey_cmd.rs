//! `oscar journey [list | show | delete | edit]`: what Oscar has learned,
//! and where it is pruned and corrected.
//!
//! The nodes are skills (in use, stale or archived; by name) and memory
//! entries (`memory:<n>` in MEMORY.md, `user:<n>` in USER.md, numbered as
//! `oscar memory list` shows them). Deleting a skill archives it (in the
//! ledger, restorable); deleting a memory entry removes it. Editing opens
//! the skill's SKILL.md or the entry in `$VISUAL` / `$EDITOR`; a skill is
//! backed up to the ledger first.

use crate::{Cfg, visible, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_tools::memory::Scope;

#[derive(Subcommand)]
pub enum JourneyCmd {
    /// Every node: skills by name, memory entries as memory:<n> / user:<n>.
    List,
    /// One node in full: a skill's text, use and recorded changes, or a
    /// memory entry.
    Show { node: String },
    /// Archive a skill (restorable), or remove a memory entry.
    Delete {
        node: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Open a skill's SKILL.md or a memory entry in your editor.
    Edit { node: String },
}

/// A node by its id.
enum Node {
    Skill(String),
    Memory(Scope, usize),
}

fn parse(node: &str) -> Node {
    let memory =
        |scope: Scope, rest: &str| rest.parse::<usize>().ok().map(|n| Node::Memory(scope, n));
    if let Some(rest) = node.strip_prefix("memory:")
        && let Some(found) = memory(Scope::Memory, rest)
    {
        return found;
    }
    if let Some(rest) = node.strip_prefix("user:")
        && let Some(found) = memory(Scope::User, rest)
    {
        return found;
    }
    Node::Skill(node.to_string())
}

fn scope_label(scope: Scope) -> &'static str {
    match scope {
        Scope::User => "user",
        _ => "memory",
    }
}

pub fn run(cfg: &Cfg, cmd: Option<JourneyCmd>) -> Result<()> {
    let lib = crate::library(cfg);
    let store = crate::memory_cmd::store(&cfg.home);
    match cmd {
        None => {
            let journey = oscar_skills::journey::build(&lib);
            print!("{}", visible(&oscar_skills::journey::render(&journey)));
            let entries: usize = [Scope::Memory, Scope::User]
                .into_iter()
                .map(|s| store.load(s).map(|e| e.len()).unwrap_or(0))
                .sum();
            if entries > 0 {
                println!("\nmemory ({entries} entries; `oscar journey list` names them)");
            }
        }
        Some(JourneyCmd::List) => {
            let journey = oscar_skills::journey::build(&lib);
            for node in &journey.nodes {
                let state = match node.state {
                    oscar_skills::journey::State::Active => "active",
                    oscar_skills::journey::State::Stale => "stale",
                    oscar_skills::journey::State::Archived => "archived",
                };
                println!(
                    "{:<32} skill  {state:<8} {}",
                    visible_inline(&node.name),
                    node.origin.label()
                );
            }
            for scope in [Scope::Memory, Scope::User] {
                for (i, entry) in store.load(scope).unwrap_or_default().iter().enumerate() {
                    let short: String = entry.chars().take(70).collect();
                    println!(
                        "{:<32} {:<6} {}",
                        format!("{}:{i}", scope_label(scope)),
                        scope_label(scope),
                        visible_inline(&short)
                    );
                }
            }
        }
        Some(JourneyCmd::Show { node }) => match parse(&node) {
            Node::Memory(scope, n) => {
                let entries = store.load(scope).map_err(|e| anyhow!(e.to_string()))?;
                let entry = entries
                    .get(n)
                    .ok_or_else(|| anyhow!("no entry {node} (`oscar journey list`)"))?;
                println!("{}", visible(entry));
            }
            Node::Skill(name) => {
                let (path, archived) = match lib.get(&name) {
                    Ok(skill) => (skill.path, false),
                    Err(_) => {
                        let path = lib.root().join(".archive").join(&name).join("SKILL.md");
                        if !path.is_file() {
                            bail!("no skill or memory entry `{node}` (`oscar journey list`)");
                        }
                        (path, true)
                    }
                };
                let text = std::fs::read_to_string(&path)?;
                println!(
                    "{}{}",
                    path.display(),
                    if archived { " (archived)" } else { "" }
                );
                if let Some(u) = lib.usage().unwrap_or_default().get(&name) {
                    println!(
                        "used {} time(s), last {}{}",
                        u.uses,
                        u.last_used
                            .map(|t| t.format("%Y-%m-%d").to_string())
                            .unwrap_or_else(|| "never".into()),
                        if u.stale { ", stale" } else { "" }
                    );
                }
                let history = oscar_skills::ledger::Ledger::of(&lib).history(Some(&name));
                for change in history.iter().rev().take(5) {
                    println!(
                        "change {} {} by {} ({})",
                        change.id,
                        change.action,
                        change.actor,
                        change.at.format("%Y-%m-%d %H:%M")
                    );
                }
                println!("\n{}", visible(&text));
            }
        },
        Some(JourneyCmd::Delete { node, yes }) => {
            if !yes
                && crate::setup::terminal()
                && !crate::setup::confirm(&format!("Delete {node}?"), false)?
            {
                bail!("not deleted");
            }
            match parse(&node) {
                Node::Memory(scope, n) => {
                    let removed = store.remove(scope, n).map_err(|e| anyhow!(e.to_string()))?;
                    println!("removed {node}: {}", visible_inline(&removed));
                }
                Node::Skill(name) => {
                    let skill = lib.get(&name).map_err(|e| anyhow!(e))?;
                    if skill.origin.is_bundled() || skill.origin.is_external() {
                        bail!(
                            "`{name}` is a {} skill; it is not Oscar's to archive",
                            skill.origin.label()
                        );
                    }
                    let ledger = oscar_skills::ledger::Ledger::of(&lib);
                    ledger
                        .track(&lib, &name, "archive", "user", "journey delete", || {
                            lib.archive(&name).map(|_| ()).map_err(|e| e.to_string())
                        })
                        .map_err(|e| anyhow!(e))?;
                    println!(
                        "archived {name}; `oscar skills restore {name}` or `oscar skills \
                         rollback {name}` brings it back"
                    );
                }
            }
        }
        Some(JourneyCmd::Edit { node }) => match parse(&node) {
            Node::Memory(scope, n) => {
                let entries = store.load(scope).map_err(|e| anyhow!(e.to_string()))?;
                let entry = entries
                    .get(n)
                    .ok_or_else(|| anyhow!("no entry {node} (`oscar journey list`)"))?;
                let dir =
                    std::env::temp_dir().join(format!("oscar-journey-{}", std::process::id()));
                std::fs::create_dir_all(&dir)?;
                let file = dir.join("entry.md");
                std::fs::write(&file, entry)?;
                let edited = editor(&file).and_then(|_| Ok(std::fs::read_to_string(&file)?));
                let _ = std::fs::remove_dir_all(&dir);
                let edited = edited?;
                let edited = edited.trim();
                if edited == entry.trim() {
                    println!("unchanged");
                } else if edited.is_empty() {
                    bail!("the entry is empty; `oscar journey delete {node}` removes it");
                } else {
                    store
                        .replace(scope, n, edited)
                        .map_err(|e| anyhow!(e.to_string()))?;
                    println!("updated {node}");
                }
            }
            Node::Skill(name) => {
                let skill = lib.get(&name).map_err(|e| anyhow!(e))?;
                if skill.origin.is_bundled() || skill.origin.is_external() {
                    bail!(
                        "`{name}` is a {} skill; edit it where it comes from",
                        skill.origin.label()
                    );
                }
                let before = std::fs::read_to_string(&skill.path)?;
                let ledger = oscar_skills::ledger::Ledger::of(&lib);
                let change = ledger
                    .begin(&lib, &name, "edit", "user", "journey edit")
                    .map_err(|e| anyhow!(e))?;
                editor(&skill.path)?;
                let after = std::fs::read_to_string(&skill.path)?;
                if after == before {
                    ledger.abandon(&change);
                    println!("unchanged");
                    return Ok(());
                }
                ledger.commit(&change).map_err(|e| anyhow!(e))?;
                let mut problems = Vec::new();
                match oscar_skills::parse(&after, &skill.path, oscar_skills::Origin::User) {
                    Ok(parsed) => {
                        for lint in oscar_skills::lint(&parsed) {
                            if lint.severity == oscar_skills::Severity::Fail {
                                problems.push(format!("{}: {}", lint.field, lint.message));
                            }
                        }
                    }
                    Err(e) => problems.push(e.to_string()),
                }
                println!(
                    "saved {name} (backed up first; `oscar skills rollback {name}` undoes it)"
                );
                for p in problems {
                    println!("lint: {}", visible_inline(&p));
                }
            }
        },
    }
    Ok(())
}

/// Open `file` in `$VISUAL` / `$EDITOR` (default `vi`) and wait for it.
fn editor(file: &std::path::Path) -> Result<()> {
    let command = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .unwrap_or_else(|_| "vi".into());
    let mut parts = command.split_whitespace();
    let program = parts.next().unwrap_or("vi");
    let status = std::process::Command::new(program)
        .args(parts)
        .arg(file)
        .status()
        .map_err(|e| anyhow!("could not start the editor `{program}`: {e}"))?;
    if !status.success() {
        bail!("the editor `{program}` failed ({status})");
    }
    Ok(())
}

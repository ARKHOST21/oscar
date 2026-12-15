//! `oscar curator`, `/curator` and `!curator`: the skill lifecycle.
//!
//! The thresholds come from config.toml (`curator_*`); pinned and locked
//! skills, and the skills a scheduled job names in its prompt, are never
//! moved. Every change goes into the skill ledger with a backup, so
//! `oscar skills rollback` undoes any one of them.

use crate::Cfg;
use crate::connectors::Lookup;
use anyhow::{Result, anyhow};
use clap::Subcommand;
use oscar_skills::Library;
use oscar_skills::curator::{self, Config, Protect};
use std::collections::BTreeSet;

#[derive(Subcommand)]
pub enum CuratorCmd {
    /// Apply lifecycle transitions.
    Run {
        #[arg(long)]
        dry_run: bool,
        /// Pretend the agent has been idle this many hours (for testing).
        #[arg(long, default_value_t = 3)]
        idle_hours: i64,
        /// Run now, whether or not a run is due.
        #[arg(long)]
        now: bool,
    },
    State,
    /// What the curator manages and protects, its thresholds, and when it
    /// runs next.
    Status,
    /// Merge overlapping agent skills (opt-in; never automatic).
    Consolidate {
        #[arg(long)]
        dry_run: bool,
        #[arg(long, default_value_t = oscar_learn::MERGE_THRESHOLD)]
        threshold: f64,
    },
    /// Delete archived skills older than `curator_purge_after_days` (or
    /// --days); each is backed up to the ledger first.
    Purge {
        #[arg(long)]
        days: Option<i64>,
        #[arg(long)]
        dry_run: bool,
    },
}

/// The configured thresholds, and notes about values not used.
pub fn config(cfg: &Cfg) -> (Config, Vec<String>) {
    let lookup = Lookup::load(&cfg.home);
    Config::from_settings(|key| {
        let var = format!("OSCAR_{}", key.to_ascii_uppercase());
        lookup.get(&var)
    })
}

fn word_in(text: &str, word: &str) -> bool {
    let mut from = 0;
    while let Some(pos) = text[from..].find(word) {
        let start = from + pos;
        let end = start + word.len();
        let ok = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric() && c != '-' && c != '_');
        if ok(text[..start].chars().next_back()) && ok(text[end..].chars().next()) {
            return true;
        }
        from = end;
    }
    false
}

/// The skills scheduled jobs load (their `skills` list) or name in their
/// prompts (paused jobs too; finished ones not): archiving one would break
/// its job.
pub fn job_skills(cfg: &Cfg, library: &Library) -> BTreeSet<String> {
    let Ok(store) = oscar_state::Store::open(&cfg.db) else {
        return BTreeSet::new();
    };
    let jobs = store.jobs().unwrap_or_default();
    let names: Vec<String> = library
        .list()
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.name)
        .collect();
    let mut out = BTreeSet::new();
    for job in jobs.iter().filter(|j| j.state() != "finished") {
        // The skills a job loads for its runs, and the ones its prompt names.
        for name in &job.settings.skills {
            out.insert(name.clone());
        }
        for name in &names {
            if word_in(&job.prompt, name) {
                out.insert(name.clone());
            }
        }
    }
    out
}

/// What protects which skills now.
pub fn protections(cfg: &Cfg, library: &Library) -> Protect {
    Protect::of(library, job_skills(cfg, library))
}

/// Run the curator: when due (or `now`), plan with the protections, apply
/// unless `dry_run`, record the run. Says what it did.
pub fn run_once(cfg: &Cfg, dry_run: bool, idle_hours: i64, now: bool) -> Result<String> {
    let lib = crate::library(cfg);
    let (config, notes) = config(cfg);
    let at = chrono::Utc::now();
    let idle = at - chrono::Duration::hours(idle_hours);
    let state = curator::State::load(&lib);
    let mut out: Vec<String> = notes;
    if !now && !config.enabled {
        out.push("the curator is off (curator = \"off\"); `--now` runs it anyway".into());
        return Ok(out.join("\n"));
    }
    if !now && !curator::should_run(&state, &config, at, Some(idle)) {
        out.push(format!("not due yet (last run {:?})", state.last_run_at));
        return Ok(out.join("\n"));
    }
    let skills = lib.list()?;
    let usage = lib.usage()?;
    let protect = protections(cfg, &lib);
    let (report, protected) = curator::plan_protected(&skills, &usage, &config, at, &protect);
    for t in &report.transitions {
        out.push(format!("would {t:?}"));
    }
    if dry_run {
        return Ok(out.join("\n"));
    }
    let applied = curator::apply(&lib, &report).map_err(|e| anyhow!(e))?;
    let mut state = curator::State::load(&lib);
    state.last_run_at = Some(at);
    state.run_count += 1;
    state.last_summary = Some(applied.join("; "));
    state.save(&lib).map_err(|e| anyhow!(e))?;
    out.push(format!("applied {} transition(s)", applied.len()));
    for line in &applied {
        out.push(format!("  {line}"));
    }
    let mut kept = Vec::new();
    if !report.skipped_pinned.is_empty() {
        kept.push(format!("pinned: {}", report.skipped_pinned.join(", ")));
    }
    if !protected.locked.is_empty() {
        kept.push(format!("locked: {}", protected.locked.join(", ")));
    }
    if !protected.jobs.is_empty() {
        kept.push(format!(
            "used by scheduled jobs: {}",
            protected.jobs.join(", ")
        ));
    }
    if !kept.is_empty() {
        out.push(format!("left alone ({})", kept.join("; ")));
    }
    Ok(out.join("\n"))
}

/// Inside `oscar gateway serve`: an hourly check that runs the curator when
/// it is due (`curator_interval_hours` since the last run, and nothing
/// said for `curator_min_idle_hours`). The first check of a curator that
/// never ran only starts the clock, so nothing moves on the day it is
/// switched on. `None` when `curator = "off"`.
pub(crate) fn service(cfg: &Cfg) -> Option<crate::gateway_cmd::Service> {
    if !config(cfg).0.enabled {
        return None;
    }
    let cfg = cfg.clone();
    Some(Box::new(
        move |_outbox: oscar_gateway::outbox::Outbox,
              shared: std::sync::Arc<crate::chat_gateway::Shared>| {
            Box::pin(async move {
                tokio::time::sleep(std::time::Duration::from_secs(90)).await;
                loop {
                    let lib = crate::library(&cfg);
                    let mut state = curator::State::load(&lib);
                    if state.last_run_at.is_none() {
                        state.last_run_at = Some(chrono::Utc::now());
                        state.last_summary = Some("clock started".into());
                        let _ = state.save(&lib);
                    } else {
                        let idle_hours = shared
                            .store
                            .lock()
                            .ok()
                            .and_then(|store| {
                                store
                                    .find_sessions(&oscar_state::SessionQuery {
                                        limit: 1,
                                        ..Default::default()
                                    })
                                    .ok()
                            })
                            .and_then(|found| found.into_iter().next())
                            .and_then(|s| chrono::DateTime::parse_from_rfc3339(&s.updated_at).ok())
                            .map(|at| {
                                (chrono::Utc::now() - at.with_timezone(&chrono::Utc)).num_hours()
                            })
                            .unwrap_or(24 * 365);
                        match run_once(&cfg, false, idle_hours, false) {
                            Ok(text) if text.contains("applied") => {
                                eprintln!("curator: {}", text.replace('\n', "; "))
                            }
                            Ok(_) => {}
                            Err(e) => eprintln!("curator: {e}"),
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }
            })
        },
    ))
}

/// The curator's state in words.
pub fn status(cfg: &Cfg) -> String {
    let lib = crate::library(cfg);
    let (config, notes) = config(cfg);
    let state = curator::State::load(&lib);
    let skills = lib.list().unwrap_or_default();
    let usage = lib.usage().unwrap_or_default();
    let protect = protections(cfg, &lib);
    let managed: Vec<&oscar_skills::Skill> = skills
        .iter()
        .filter(|s| s.agent_managed && !s.origin.is_bundled())
        .collect();
    let stale = managed
        .iter()
        .filter(|s| usage.get(&s.name).is_some_and(|u| u.stale))
        .count();
    let pinned: Vec<&str> = skills
        .iter()
        .filter(|s| s.pinned)
        .map(|s| s.name.as_str())
        .collect();
    let now = chrono::Utc::now();
    let archived = curator::archived_ages(&lib, now);
    let mut out = format!(
        "Curator: {} · runs every {}h after {}h idle · stale after {} days unused, archived \
         after {}\n",
        if config.enabled { "on" } else { "off" },
        config.interval_hours,
        config.min_idle_hours,
        config.stale_after_days,
        config.archive_after_days
    );
    out.push_str(&format!(
        "Manages {} agent skill(s) ({stale} stale) of {} · {} archived\n",
        managed.len(),
        skills.len(),
        archived.len()
    ));
    match state.last_run_at {
        Some(at) => {
            let next = at + chrono::Duration::hours(config.interval_hours);
            out.push_str(&format!(
                "Last run {} ({} run(s)): {}\nNext run due {}\n",
                at.format("%Y-%m-%d %H:%M UTC"),
                state.run_count,
                state
                    .last_summary
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("nothing to do"),
                if next <= now {
                    "now (when idle)".to_string()
                } else {
                    next.format("%Y-%m-%d %H:%M UTC").to_string()
                }
            ));
        }
        None => out.push_str("Never run yet\n"),
    }
    let list = |items: Vec<&str>| {
        if items.is_empty() {
            "none".to_string()
        } else {
            items.join(", ")
        }
    };
    out.push_str(&format!("Pinned: {}\n", list(pinned)));
    out.push_str(&format!(
        "Locked: {}\n",
        list(protect.locked.iter().map(String::as_str).collect())
    ));
    out.push_str(&format!(
        "Used by scheduled jobs: {}\n",
        list(protect.jobs.iter().map(String::as_str).collect())
    ));
    if config.purge_after_days > 0 {
        let due = archived
            .iter()
            .filter(|a| a.days >= config.purge_after_days)
            .count();
        out.push_str(&format!(
            "Archived skills are purged after {} days ({due} due; `oscar curator purge`)\n",
            config.purge_after_days
        ));
    }
    for note in notes {
        out.push_str(&format!("note: {note}\n"));
    }
    out.trim_end().to_string()
}

/// `/curator [status|run]` and `!curator`: the status, or a run now.
pub fn chat(cfg: &Cfg, args: &str, prefix: &str) -> String {
    match args.trim() {
        "" | "status" => format!(
            "{}\n{prefix}curator run runs it now; `oscar skills history` lists its changes.",
            status(cfg)
        ),
        "run" | "now" => match run_once(cfg, false, 0, true) {
            Ok(text) => format!("Curator run:\n{text}"),
            Err(e) => format!("The curator could not run: {e}"),
        },
        other => format!("usage: {prefix}curator [status|run] (not `{other}`)"),
    }
}

pub fn run(cfg: &Cfg, cmd: CuratorCmd) -> Result<()> {
    let lib = crate::library(cfg);
    match cmd {
        CuratorCmd::Consolidate { dry_run, threshold } => {
            let clusters = oscar_learn::plan_consolidation(&lib, threshold);
            if clusters.is_empty() {
                println!("no overlapping agent skills at threshold {threshold}");
                return Ok(());
            }
            for cluster in &clusters {
                println!("{} <- {}", cluster.target, cluster.absorbed.join(", "));
            }
            if dry_run {
                return Ok(());
            }
            let reports = oscar_skills::journey::report_dir(&lib);
            for cluster in &clusters {
                let path = oscar_learn::consolidate::apply(&lib, cluster, &reports)
                    .map_err(|e| anyhow!(e))?;
                println!("report {}", path.display());
            }
        }
        CuratorCmd::State => {
            let state = curator::State::load(&lib);
            println!("{}", serde_json::to_string_pretty(&state)?);
        }
        CuratorCmd::Status => println!("{}", crate::visible(&status(cfg))),
        CuratorCmd::Run {
            dry_run,
            idle_hours,
            now,
        } => println!(
            "{}",
            crate::visible(&run_once(cfg, dry_run, idle_hours, now)?)
        ),
        CuratorCmd::Purge { days, dry_run } => {
            let (config, _) = config(cfg);
            let days = days.unwrap_or(config.purge_after_days);
            if days <= 0 {
                println!(
                    "archived skills are kept forever (curator_purge_after_days is 0); --days N \
                     purges those archived N days or more"
                );
                return Ok(());
            }
            let gone =
                curator::purge(&lib, days, chrono::Utc::now(), dry_run).map_err(|e| anyhow!(e))?;
            if gone.is_empty() {
                println!("no skill has been archived {days} days or more");
            }
            for a in &gone {
                println!(
                    "{} {} (archived {} days){}",
                    if dry_run { "would purge" } else { "purged" },
                    a.name,
                    a.days,
                    if dry_run {
                        ""
                    } else {
                        "; `oscar skills rollback` brings it back while its backup is kept"
                    }
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skill_names_match_whole_words_only() {
        assert!(word_in("run /daily-digest now", "daily-digest"));
        assert!(word_in("use daily-digest.", "daily-digest"));
        assert!(!word_in("use daily-digest-v2", "daily-digest"));
        assert!(!word_in("notesy", "notes"));
    }
}

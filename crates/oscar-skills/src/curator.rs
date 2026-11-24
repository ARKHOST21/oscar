//! Curator: the skill lifecycle.
//!
//! Invariants, in the order they matter:
//!   * never delete — archiving is a move, and `restore` is the inverse;
//!   * only curator-managed skills are touched (an explicit `created_by: agent`
//!     marker or a usage record that says so — never inferred from location);
//!   * `pinned` skills never transition, in either direction;
//!   * locked skills and the skills scheduled jobs use never transition
//!     either (see [`Protect`]);
//!   * every change is in the ledger, with a backup (see [`crate::ledger`]);
//!   * the decision function is pure, so the thresholds are testable without a
//!     clock.

use crate::ledger::Ledger;
use crate::{Library, Skill, UsageEntry};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    pub interval_hours: i64,
    pub min_idle_hours: i64,
    pub stale_after_days: i64,
    pub archive_after_days: i64,
    /// Off: the curator never runs by itself (`/curator run` still does).
    #[serde(default = "yes")]
    pub enabled: bool,
    /// Archived skills older than this many days are deleted by `purge`;
    /// 0 keeps them forever (the default).
    #[serde(default)]
    pub purge_after_days: i64,
}

fn yes() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self {
            interval_hours: 24 * 7,
            min_idle_hours: 2,
            stale_after_days: 14,
            archive_after_days: 30,
            enabled: true,
            purge_after_days: 0,
        }
    }
}

impl Config {
    /// The thresholds from settings by name (`curator_*` keys); a value
    /// that is not a sensible number is left at its default and named in
    /// the notes.
    pub fn from_settings(get: impl Fn(&str) -> Option<String>) -> (Self, Vec<String>) {
        let mut config = Self::default();
        let mut notes = Vec::new();
        let mut number = |key: &str, slot: &mut i64, min: i64, max: i64| {
            if let Some(raw) = get(key) {
                match raw.trim().parse::<i64>() {
                    Ok(n) if (min..=max).contains(&n) => *slot = n,
                    _ => notes.push(format!(
                        "{key} `{raw}` is not a number from {min} to {max}; using {}",
                        *slot
                    )),
                }
            }
        };
        number(
            "curator_interval_hours",
            &mut config.interval_hours,
            1,
            24 * 365,
        );
        number(
            "curator_min_idle_hours",
            &mut config.min_idle_hours,
            0,
            24 * 30,
        );
        number(
            "curator_stale_after_days",
            &mut config.stale_after_days,
            1,
            3650,
        );
        number(
            "curator_archive_after_days",
            &mut config.archive_after_days,
            1,
            3650,
        );
        number(
            "curator_purge_after_days",
            &mut config.purge_after_days,
            0,
            36500,
        );
        if config.archive_after_days < config.stale_after_days {
            notes.push(format!(
                "curator_archive_after_days ({}) is below curator_stale_after_days ({}); skills \
                 are archived without being marked stale first",
                config.archive_after_days, config.stale_after_days
            ));
        }
        if let Some(raw) = get("curator") {
            match raw.trim().to_ascii_lowercase().as_str() {
                "on" | "true" | "yes" | "1" => config.enabled = true,
                "off" | "false" | "no" | "0" => config.enabled = false,
                _ => notes.push(format!("curator `{raw}` is not on or off; using on")),
            }
        }
        (config, notes)
    }
}

/// Skills the curator never moves, beyond the pinned ones.
#[derive(Debug, Clone, Default)]
pub struct Protect {
    /// `oscar skills lock`: never changed by anything automatic.
    pub locked: BTreeSet<String>,
    /// Named by a scheduled job (paused ones too): archiving them would
    /// break the job.
    pub jobs: BTreeSet<String>,
}

impl Protect {
    /// The locked skills of `library`, and the skills `jobs` name.
    pub fn of(library: &Library, jobs: impl IntoIterator<Item = String>) -> Self {
        Self {
            locked: library
                .flags()
                .into_iter()
                .filter(|(_, f)| f.locked)
                .map(|(n, _)| n)
                .collect(),
            jobs: jobs.into_iter().collect(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transition {
    Stale { name: String },
    Archive { name: String },
}

impl Transition {
    pub fn name(&self) -> &str {
        match self {
            Self::Stale { name } | Self::Archive { name } => name,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub transitions: Vec<Transition>,
    pub skipped_pinned: Vec<String>,
    pub skipped_unmanaged: Vec<String>,
}

/// The managed skills [`plan_protected`] left alone, and why.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Kept {
    /// Locked (`oscar skills lock`).
    pub locked: Vec<String>,
    /// Named by a scheduled job.
    pub jobs: Vec<String>,
}

/// Pure decision function.
pub fn plan(
    skills: &[Skill],
    usage: &BTreeMap<String, UsageEntry>,
    config: &Config,
    now: DateTime<Utc>,
) -> Report {
    plan_protected(skills, usage, config, now, &Protect::default()).0
}

/// [`plan`], leaving the locked skills and those scheduled jobs use alone.
pub fn plan_protected(
    skills: &[Skill],
    usage: &BTreeMap<String, UsageEntry>,
    config: &Config,
    now: DateTime<Utc>,
    protect: &Protect,
) -> (Report, Kept) {
    let mut report = Report::default();
    let mut kept = Kept::default();

    for skill in skills {
        let entry = usage.get(&skill.name);
        // Bundled skills are never managed, and the sidecar flag does not count:
        // removing `created_by` must hand ownership back to the user.
        let managed = !skill.origin.is_bundled() && skill.agent_managed;
        if !managed {
            report.skipped_unmanaged.push(skill.name.clone());
            continue;
        }
        if skill.pinned {
            report.skipped_pinned.push(skill.name.clone());
            continue;
        }
        if protect.locked.contains(&skill.name) {
            kept.locked.push(skill.name.clone());
            continue;
        }
        if protect.jobs.contains(&skill.name) {
            kept.jobs.push(skill.name.clone());
            continue;
        }
        let Some(last) = entry.and_then(|e| e.last_used) else {
            // Never used: not evidence of staleness, just of absence of data.
            continue;
        };

        let age_days = (now - last).num_days();
        if age_days >= config.archive_after_days {
            report.transitions.push(Transition::Archive {
                name: skill.name.clone(),
            });
        } else if age_days >= config.stale_after_days {
            report.transitions.push(Transition::Stale {
                name: skill.name.clone(),
            });
        }
    }

    (report, kept)
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct State {
    pub last_run_at: Option<DateTime<Utc>>,
    pub run_count: u64,
    pub last_summary: Option<String>,
}

impl State {
    pub fn load(library: &Library) -> Self {
        std::fs::read_to_string(library.root().join(".curator_state"))
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, library: &Library) -> Result<(), String> {
        let path = library.root().join(".curator_state");
        let tmp = library.root().join(".curator_state.tmp");
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
        Ok(())
    }
}

/// Inactivity-triggered, not scheduler-triggered: no daemon, no cron.
pub fn should_run(
    state: &State,
    config: &Config,
    now: DateTime<Utc>,
    idle_since: Option<DateTime<Utc>>,
) -> bool {
    let Some(idle) = idle_since else {
        return false;
    };
    if (now - idle).num_hours() < config.min_idle_hours {
        return false;
    }
    match state.last_run_at {
        None => true,
        Some(last) => (now - last).num_hours() >= config.interval_hours,
    }
}

/// Apply transitions. Archiving moves the directory; it never removes files.
/// Each change is in the ledger, an archived skill with a backup.
pub fn apply(library: &Library, report: &Report) -> Result<Vec<String>, String> {
    let ledger = Ledger::of(library);
    let mut applied = Vec::new();
    for transition in &report.transitions {
        let name = transition.name();
        match transition {
            Transition::Archive { .. } => {
                ledger.track(library, name, "archive", "curator", "unused", || {
                    library
                        .archive(name)
                        .map(|_| ())
                        .map_err(|e| format!("archive {name}: {e}"))
                })?;
                applied.push(format!("archived {name}"));
            }
            Transition::Stale { .. } => {
                // Stale is a marker, not a move: the skill stays loadable and
                // visible, it just stops being offered.
                ledger.track(library, name, "stale", "curator", "unused", || {
                    library
                        .set_stale(name, true)
                        .map_err(|e| format!("mark stale {name}: {e}"))
                })?;
                applied.push(format!("marked stale {name}"));
            }
        }
    }
    Ok(applied)
}

/// An archived skill and how many days it has been there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Archived {
    pub name: String,
    pub days: i64,
}

/// The archived skills and their age: from the ledger's last archive or
/// delete of the skill, else the folder's modification time.
pub fn archived_ages(library: &Library, now: DateTime<Utc>) -> Vec<Archived> {
    let history = Ledger::of(library).history(None);
    let mut out = Vec::new();
    for name in library.archived().unwrap_or_default() {
        let base = name.split('.').next().unwrap_or(&name).to_string();
        let recorded = history
            .iter()
            .rev()
            .find(|c| c.skill == base && matches!(c.action.as_str(), "archive" | "delete"))
            .map(|c| c.at);
        let since = recorded.or_else(|| {
            std::fs::metadata(library.root().join(".archive").join(&name))
                .and_then(|m| m.modified())
                .ok()
                .map(DateTime::<Utc>::from)
        });
        let days = since.map(|t| (now - t).num_days()).unwrap_or(0);
        out.push(Archived { name, days });
    }
    out
}

/// Delete archived skills older than `days` (each backed up to the ledger
/// first, so a purge can be rolled back while the backup is kept). With
/// `dry_run`, only says which. `days` 0 purges nothing.
pub fn purge(
    library: &Library,
    days: i64,
    now: DateTime<Utc>,
    dry_run: bool,
) -> Result<Vec<Archived>, String> {
    if days <= 0 {
        return Ok(Vec::new());
    }
    let ledger = Ledger::of(library);
    let due: Vec<Archived> = archived_ages(library, now)
        .into_iter()
        .filter(|a| a.days >= days)
        .collect();
    if dry_run {
        return Ok(due);
    }
    for archived in &due {
        let dir = library.root().join(".archive").join(&archived.name);
        // The archived folder itself is backed up (a live skill of the same
        // name is not what goes).
        let change = ledger
            .begin_at(
                &dir,
                "archive",
                &archived.name,
                "purge",
                "curator",
                &format!("archived {} days", archived.days),
            )
            .map_err(|e| e.to_string())?;
        std::fs::remove_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        ledger.commit(&change).map_err(|e| e.to_string())?;
    }
    Ok(due)
}

/// Hand an agent-managed skill to the user: the `created_by: agent` marker
/// goes, so the curator leaves it alone (the background review may still
/// improve it unless it is locked). Backed up and in the ledger.
pub fn adopt(library: &Library, name: &str) -> Result<String, String> {
    let skill = library.get(name).map_err(|e| e.to_string())?;
    if skill.origin.is_bundled() || skill.origin.is_external() {
        return Err(format!(
            "`{name}` is a {} skill; it is not Oscar's to hand over",
            skill.origin.label()
        ));
    }
    let text = std::fs::read_to_string(&skill.path).map_err(|e| e.to_string())?;
    let marked = text.contains("created_by: agent") || text.contains("created_by:agent");
    if !marked {
        return Ok(format!("`{name}` is yours already (not agent-managed)"));
    }
    let adopted: String = text
        .lines()
        .filter(|l| {
            let t = l.trim();
            t != "created_by: agent" && t != "created_by:agent"
        })
        .map(|l| format!("{l}\n"))
        .collect();
    let ledger = Ledger::of(library);
    ledger.track(library, name, "adopt", "user", "", || {
        std::fs::write(&skill.path, &adopted).map_err(|e| e.to_string())
    })?;
    // The usage record's flag must not keep it managed either.
    if let Ok(mut usage) = library.usage()
        && let Some(entry) = usage.get_mut(name)
        && (entry.agent_managed || entry.stale)
    {
        entry.agent_managed = false;
        entry.stale = false;
        let _ = library.write_usage_map(&usage);
    }
    Ok(format!(
        "`{name}` is your skill now: the curator leaves it alone (`oscar skills lock {name}` \
         keeps the background review off it too)"
    ))
}

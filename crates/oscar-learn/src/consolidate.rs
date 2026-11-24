//! Consolidation: merge overlapping agent skills into one.
//!
//! Opt-in by construction — nothing calls this automatically. It keeps the
//! first (alphabetically) member as the survivor so usage history and any
//! references keep pointing at a skill that still exists, absorbs the rest into
//! it, and writes a report mapping every absorbed name to its target.
//!
//! Never touches bundled or user-authored skills.

use crate::dedupe::similarity;
use oscar_skills::{Library, Origin};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const MERGE_THRESHOLD: f64 = 0.6;

#[derive(Debug, Clone)]
pub struct Cluster {
    /// Surviving skill: the alphabetically first member.
    pub target: String,
    /// Absorbed skills, in order.
    pub absorbed: Vec<String>,
}

impl Cluster {
    pub fn is_empty(&self) -> bool {
        self.absorbed.is_empty()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub target: String,
    pub absorbed_into: std::collections::BTreeMap<String, String>,
    pub created_at: String,
}

/// Group agent-authored skills whose name+description are similar enough to be
/// the same thing written twice.
pub fn plan(library: &Library, threshold: f64) -> Vec<Cluster> {
    let Ok(skills) = library.list() else {
        return Vec::new();
    };
    let mut agent: Vec<_> = skills
        .into_iter()
        .filter(|s| s.origin == Origin::Agent && !s.pinned)
        .collect();
    agent.sort_by(|a, b| a.name.cmp(&b.name));

    let mut used = vec![false; agent.len()];
    let mut clusters = Vec::new();

    for i in 0..agent.len() {
        if used[i] {
            continue;
        }
        let mut absorbed = Vec::new();
        for j in (i + 1)..agent.len() {
            if used[j] {
                continue;
            }
            let a = format!("{} {}", agent[i].name, agent[i].description);
            let b = format!("{} {}", agent[j].name, agent[j].description);
            if similarity(&a, &b) >= threshold {
                used[j] = true;
                absorbed.push(agent[j].name.clone());
            }
        }
        if !absorbed.is_empty() {
            used[i] = true;
            clusters.push(Cluster {
                target: agent[i].name.clone(),
                absorbed,
            });
        }
    }
    clusters
}

/// Merge one cluster: append each absorbed body to the target, archive the
/// originals, and write the mapping report.
pub fn apply(library: &Library, cluster: &Cluster, report_dir: &Path) -> Result<PathBuf, String> {
    let target = library.get(&cluster.target).map_err(|e| e.to_string())?;
    if target.origin != Origin::Agent {
        return Err(format!(
            "'{}' is not agent-managed; consolidation only touches agent skills",
            cluster.target
        ));
    }

    let mut body = target.body.trim_end().to_string();
    let mut mapping = std::collections::BTreeMap::new();
    for name in &cluster.absorbed {
        let skill = library.get(name).map_err(|e| e.to_string())?;
        if skill.origin != Origin::Agent {
            return Err(format!("'{name}' is not agent-managed; refusing to absorb"));
        }
        body.push_str(&format!(
            "\n\n## Absorbed from {}\n\n{}",
            name,
            skill.body.trim()
        ));
        mapping.insert(name.clone(), cluster.target.clone());
    }

    // Check the rewritten skill still lints before touching anything.
    let mut candidate = target.clone();
    candidate.body = body.clone();
    let errors: Vec<_> = oscar_skills::lint(&candidate)
        .into_iter()
        .filter(|l| l.severity == oscar_skills::Severity::Fail)
        .collect();
    if !errors.is_empty() {
        return Err(format!("merged skill fails lint: {}", errors[0].message));
    }

    library
        .rewrite(&cluster.target, &body)
        .map_err(|e| e.to_string())?;
    for name in &cluster.absorbed {
        library.archive(name).map_err(|e| e.to_string())?;
    }

    std::fs::create_dir_all(report_dir).map_err(|e| e.to_string())?;
    let path = report_dir.join(format!(
        "consolidate-{}-{}.json",
        cluster.target,
        chrono::Utc::now().format("%Y%m%d-%H%M%S-%3f")
    ));
    let report = Report {
        target: cluster.target.clone(),
        absorbed_into: mapping,
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    let text = serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path)
}

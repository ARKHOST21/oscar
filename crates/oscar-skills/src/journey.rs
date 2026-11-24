//! The journey: what the agent has learned, in one view.
//!
//! Nodes are skills; edges are "absorbed into", read back from the
//! consolidation reports. Archived skills stay visible — the point of the view
//! is that nothing silently disappears.

use crate::{Library, Origin};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Active,
    Stale,
    Archived,
}

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub origin: Origin,
    pub state: State,
    pub uses: u64,
    pub last_used: Option<String>,
}

#[derive(Debug, Default)]
pub struct Journey {
    pub nodes: Vec<Node>,
    /// absorbed name -> survivor
    pub edges: Vec<(String, String)>,
}

pub fn build(library: &Library) -> Journey {
    let usage = library.usage().unwrap_or_default();
    let mut nodes = Vec::new();

    if let Ok(skills) = library.list() {
        for skill in skills {
            let entry = usage.get(&skill.name);
            nodes.push(Node {
                name: skill.name.clone(),
                origin: skill.origin,
                state: if entry.map(|e| e.stale).unwrap_or(false) {
                    State::Stale
                } else {
                    State::Active
                },
                uses: entry.map(|e| e.uses).unwrap_or(0),
                last_used: entry
                    .and_then(|e| e.last_used)
                    .map(|t| t.format("%Y-%m-%d").to_string()),
            });
        }
    }

    if let Ok(archived) = library.archived() {
        for name in archived {
            let entry = usage.get(&name);
            nodes.push(Node {
                name,
                origin: Origin::Agent,
                state: State::Archived,
                uses: entry.map(|e| e.uses).unwrap_or(0),
                last_used: entry
                    .and_then(|e| e.last_used)
                    .map(|t| t.format("%Y-%m-%d").to_string()),
            });
        }
    }

    let mut edges = Vec::new();
    let reports = library.root().join(".curator_reports");
    if let Ok(entries) = std::fs::read_dir(&reports) {
        for entry in entries.flatten() {
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
                continue;
            };
            if let Some(map) = value.get("absorbed_into").and_then(|v| v.as_object()) {
                for (from, to) in map {
                    if let Some(to) = to.as_str() {
                        edges.push((from.clone(), to.to_string()));
                    }
                }
            }
        }
    }
    edges.sort();
    nodes.sort_by(|a, b| a.name.cmp(&b.name));
    Journey { nodes, edges }
}

pub fn render(journey: &Journey) -> String {
    let mut out = format!("skills ({})\n", journey.nodes.len());
    for (i, node) in journey.nodes.iter().enumerate() {
        let branch = if i + 1 == journey.nodes.len() {
            "└─"
        } else {
            "├─"
        };
        let origin = match node.origin {
            Origin::Bundled => "bundled",
            Origin::User => "user",
            Origin::Agent => "agent",
            Origin::Project => "project",
            Origin::Extra => "extra",
        };
        let state = match node.state {
            State::Active => "active",
            State::Stale => "stale",
            State::Archived => "archived",
        };
        let last = node.last_used.as_deref().unwrap_or("never");
        out.push_str(&format!(
            "{branch} {:<28} {:<8} {:<9} uses={:<3} last={last}\n",
            node.name, origin, state, node.uses
        ));
    }
    if !journey.edges.is_empty() {
        out.push_str("\nabsorbed\n");
        for (from, to) in &journey.edges {
            out.push_str(&format!("  {from} → {to}\n"));
        }
    }
    out
}

pub fn report_dir(library: &Library) -> std::path::PathBuf {
    Path::new(library.root()).join(".curator_reports")
}

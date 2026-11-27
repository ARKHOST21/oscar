//! Near-duplicate detection.
//!
//! Deliberately lexical: token Jaccard over words longer than three characters,
//! plus the skill name. No embeddings, no vector store, no dependency. It is
//! enough to catch the failure that matters — the same skill created five times
//! with slightly different wording.

use oscar_skills::{Library, Origin, Skill};

pub const SIMILARITY_THRESHOLD: f64 = 0.6;

fn tokens(text: &str) -> std::collections::BTreeSet<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() > 3)
        .map(|w| w.to_ascii_lowercase())
        .collect()
}

pub fn similarity(a: &str, b: &str) -> f64 {
    let (a, b) = (tokens(a), tokens(b));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(&b).count() as f64;
    let union = a.union(&b).count() as f64;
    inter / union
}

/// Best existing match for a proposed skill, if it is close enough to patch
/// instead of creating a near-duplicate.
pub fn nearest(library: &Library, name: &str, description: &str) -> Option<(String, f64)> {
    nearest_where(library, name, description, |_| true)
}

/// [`nearest`] among the skills `keep` takes (e.g. those Oscar may change:
/// see [`changeable`]).
pub fn nearest_where(
    library: &Library,
    name: &str,
    description: &str,
    keep: impl Fn(&Skill) -> bool,
) -> Option<(String, f64)> {
    let candidate = format!("{name} {description}");
    let mut best: Option<(String, f64)> = None;
    for skill in library.list().ok()?.into_iter().filter(|s| keep(s)) {
        let score = similarity(&candidate, &format!("{} {}", skill.name, skill.description));
        if best.as_ref().map(|(_, s)| score > *s).unwrap_or(true) {
            best = Some((skill.name, score));
        }
    }
    best.filter(|(_, score)| *score >= SIMILARITY_THRESHOLD)
}

/// Whether Oscar may change `skill`: one in the user's folder (the user's
/// own or the agent's) that is not locked. Bundled, plugin, project and
/// extra skills are read-only.
pub fn changeable(library: &Library, skill: &Skill) -> bool {
    matches!(skill.origin, Origin::Agent | Origin::User) && !library.is_locked(&skill.name)
}

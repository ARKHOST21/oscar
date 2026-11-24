//! Which tools each request lists: all of them, or the core tools and
//! `tool_search` when there are many (`tool_search` = auto/on/off, with
//! the thresholds `tool_search_max_tools` and `tool_search_max_chars`).
//! See `oscar_core::tool_search`; approval is unchanged for tools found
//! this way.

use crate::connectors::Lookup;
use oscar_core::Toolbox;
use oscar_core::tool_search::{CORE_TOOLS, Mode, Threshold, ToolSearch, definitions_size, wanted};
use std::path::Path;
use std::sync::Arc;

/// The configured mode and thresholds, and notes on values not used.
pub struct Offer {
    pub mode: Mode,
    pub threshold: Threshold,
    pub notes: Vec<String>,
}

impl Offer {
    pub fn load(home: &Path) -> Self {
        let lookup = Lookup::load(home);
        let mut notes = Vec::new();
        let mode = match lookup.get("OSCAR_TOOL_SEARCH") {
            None => Mode::Auto,
            Some(raw) => Mode::parse(&raw).unwrap_or_else(|| {
                notes.push(format!(
                    "tool_search `{raw}` is not auto, on or off; using auto"
                ));
                Mode::Auto
            }),
        };
        let mut threshold = Threshold::default();
        let mut number = |var: &str, key: &str, default: usize| match lookup.get(var) {
            None => default,
            Some(raw) => match raw.trim().replace('_', "").parse::<usize>() {
                Ok(n) if n >= 1 => n,
                _ => {
                    notes.push(format!(
                        "{key} `{raw}` is not a positive number; using {default}"
                    ));
                    default
                }
            },
        };
        threshold.max_tools = number(
            "OSCAR_TOOL_SEARCH_MAX_TOOLS",
            "tool_search_max_tools",
            threshold.max_tools,
        );
        threshold.max_chars = number(
            "OSCAR_TOOL_SEARCH_MAX_CHARS",
            "tool_search_max_chars",
            threshold.max_chars,
        );
        Self {
            mode,
            threshold,
            notes,
        }
    }
}

/// The tools always listed: the core set, and the configured memory
/// provider's tools (`hindsight_recall`, `mnemosyne_remember`, …), which
/// are the memory the user chose.
fn core_names(home: &Path, toolbox: &dyn Toolbox) -> Vec<String> {
    let mut core: Vec<String> = CORE_TOOLS.iter().map(|s| s.to_string()).collect();
    if let Some(provider) = Lookup::load(home).get("OSCAR_MEMORY_PROVIDER") {
        let prefix = format!("{}_", provider.trim().to_ascii_lowercase());
        core.extend(
            toolbox
                .specs()
                .into_iter()
                .map(|s| s.name)
                .filter(|name| name.starts_with(&prefix)),
        );
    }
    core
}

/// `toolbox` as the model sees it: behind tool search when the settings
/// call for it.
pub fn wrap(home: &Path, toolbox: Arc<dyn Toolbox>) -> Arc<dyn Toolbox> {
    let offer = Offer::load(home);
    let core = core_names(home, toolbox.as_ref());
    let core: Vec<&str> = core.iter().map(String::as_str).collect();
    ToolSearch::wrap(toolbox, offer.mode, offer.threshold, &core)
}

/// The `doctor` line for a set of tools (the built-in, MCP and Lua ones;
/// a chat adds a few of its own).
pub fn report(home: &Path, toolbox: &dyn Toolbox) -> Vec<(&'static str, String)> {
    let offer = Offer::load(home);
    let specs = toolbox.specs();
    let size = definitions_size(&specs);
    let core = core_names(home, toolbox);
    let core: Vec<&str> = core.iter().map(String::as_str).collect();
    let on = wanted(offer.mode, &specs, &core, offer.threshold);
    let state = if on {
        let listed = specs
            .iter()
            .filter(|s| core.contains(&s.name.as_str()))
            .count();
        format!(
            "on ({}): {listed} core tools listed, {} found through tool_search",
            offer.mode.as_str(),
            specs.len() - listed
        )
    } else {
        format!("off ({}): every tool is listed", offer.mode.as_str())
    };
    let mut lines = vec![(
        "tool search",
        format!(
            "{state} — about {} tools, {size} characters of definitions; auto turns it on past {} \
             tools or {} characters",
            specs.len(),
            offer.threshold.max_tools,
            offer.threshold.max_chars
        ),
    )];
    for note in offer.notes {
        lines.push(("  note", note));
    }
    lines
}

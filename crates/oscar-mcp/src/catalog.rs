//! The catalog of known remote MCP servers, shipped in the binary.
//!
//! `catalog.json` is Oscar's own data file. Every entry is a vendor-hosted
//! (or, for Unreal Engine, local) Streamable HTTP endpoint; `oscar mcp add
//! <name>` turns one into an mcp.json entry.

#![forbid(unsafe_code)]

use crate::config::{AuthKind, OAuthSettings, ServerConfig, ToolFilter};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::sync::OnceLock;

const DATA: &str = include_str!("../catalog.json");

#[derive(Debug, Clone, Deserialize)]
pub struct Entry {
    pub name: String,
    pub description: String,
    pub url: String,
    pub auth: AuthKind,
    /// Vendor documentation for the server.
    pub docs: String,
    /// Variables the entry needs (in its url or OAuth client settings).
    #[serde(default)]
    pub vars: Vec<String>,
    /// Headers added only when every variable they reference is set.
    #[serde(default)]
    pub optional_headers: BTreeMap<String, String>,
    #[serde(default)]
    pub oauth: Option<OAuthSettings>,
    #[serde(default)]
    pub tools: ToolFilter,
    /// A setup hint shown by `oscar mcp add`.
    #[serde(default)]
    pub note: Option<String>,
}

impl Entry {
    /// The mcp.json entry for this server. `available` tells which variables
    /// are set, to decide on optional headers.
    pub fn server_config(&self, available: &dyn Fn(&str) -> bool) -> ServerConfig {
        let mut config = ServerConfig::http(self.url.clone());
        if self.auth == AuthKind::Oauth {
            config.auth = Some(AuthKind::Oauth);
            config.oauth = self.oauth.clone().filter(|o| !o.is_empty());
        }
        for (name, template) in &self.optional_headers {
            if crate::config::references(template)
                .iter()
                .all(|var| available(var))
            {
                config.headers.insert(name.clone(), template.clone());
            }
        }
        config.tools = self.tools.clone();
        config
    }

    fn matches(&self, needle: &str) -> bool {
        let needle = needle.to_lowercase();
        [&self.name, &self.description, &self.url]
            .iter()
            .any(|field| field.to_lowercase().contains(&needle))
    }
}

#[derive(Deserialize)]
struct Data {
    servers: Vec<Entry>,
}

/// Every catalog entry, sorted by name.
pub fn entries() -> &'static [Entry] {
    static ENTRIES: OnceLock<Vec<Entry>> = OnceLock::new();
    ENTRIES.get_or_init(|| {
        let mut data: Data = serde_json::from_str(DATA).expect("catalog.json is valid");
        data.servers.sort_by(|a, b| a.name.cmp(&b.name));
        data.servers
    })
}

pub fn get(name: &str) -> Option<&'static Entry> {
    entries().iter().find(|e| e.name == name)
}

/// Entries whose name, description or url contains `query` (any case).
pub fn search(query: &str) -> Vec<&'static Entry> {
    entries().iter().filter(|e| e.matches(query)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn has_every_entry_with_valid_fields() {
        let all = entries();
        assert_eq!(all.len(), 66);
        assert_eq!(all.iter().filter(|e| e.auth == AuthKind::Oauth).count(), 56);
        assert_eq!(all.iter().filter(|e| e.auth == AuthKind::None).count(), 10);
        let mut names = std::collections::BTreeSet::new();
        for e in all {
            assert!(names.insert(e.name.clone()), "duplicate {}", e.name);
            crate::config::check_name(&e.name).unwrap();
            assert!(
                !e.description.is_empty() && e.description.len() <= 100,
                "{}",
                e.name
            );
            assert!(e.docs.starts_with("https://"), "{}", e.name);
            assert!(
                e.url.starts_with("https://")
                    || e.url.starts_with("http://127.0.0.1")
                    || e.url.starts_with("${"),
                "{}",
                e.name
            );
            // Every referenced variable is declared (or optional).
            let cfg = e.server_config(&|_| true);
            for var in cfg.variables() {
                let optional = e.optional_headers.values().any(|h| h.contains(&var));
                assert!(e.vars.contains(&var) || optional, "{}: {var}", e.name);
            }
            assert!(!e.description.to_lowercase().contains("hermes"));
            assert!(
                !e.note
                    .clone()
                    .unwrap_or_default()
                    .to_lowercase()
                    .contains("hermes")
            );
        }
    }

    #[test]
    fn search_and_config() {
        assert!(search("LINEAR").iter().any(|e| e.name == "linear"));
        assert!(search("no-such-thing").is_empty());
        let context7 = get("context7").unwrap();
        assert!(context7.server_config(&|_| false).headers.is_empty());
        assert!(
            context7.server_config(&|_| true).headers["Authorization"].contains("CONTEXT7_API_KEY")
        );
        let linear = get("linear").unwrap().server_config(&|_| false);
        assert!(linear.is_oauth());
        assert!(linear.oauth.is_none());
        let asana = get("asana").unwrap().server_config(&|_| false);
        assert_eq!(
            asana.oauth.unwrap().redirect_uri.as_deref(),
            Some("http://localhost:27890/callback")
        );
    }
}

//! Tool schema cache: `$OSCAR_HOME/mcp/cache/<server>.json`.
//!
//! Startup registers MCP tools from here so it never waits on the network.
//! An entry is written after every successful connect (and by
//! `oscar mcp refresh`) and is trusted only while the server's connection
//! fingerprint (command, args, url) is unchanged. It holds the server's full
//! tool list; include/exclude filters apply when tools are registered.

#![forbid(unsafe_code)]

use crate::config::{ServerConfig, file_stem};
use crate::{McpTool, ServerCaps, fsutil};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheEntry {
    pub version: u32,
    pub server: String,
    pub fingerprint: String,
    /// RFC 3339 time of the write.
    pub written_at: String,
    pub tools: Vec<McpTool>,
    /// Resources and prompts the server offers (absent in entries written
    /// before Oscar read them: `oscar mcp refresh` fills them in).
    #[serde(default)]
    pub capabilities: ServerCaps,
}

/// What the cache holds for one server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CacheState {
    /// Tools for the current configuration.
    Fresh(usize),
    /// Written for an earlier url/command: ignored until refreshed.
    Stale,
    Missing,
}

pub fn dir(home: &Path) -> PathBuf {
    home.join("mcp").join("cache")
}

pub fn path(home: &Path, server: &str) -> PathBuf {
    dir(home).join(format!("{}.json", file_stem(server)))
}

fn read_entry(home: &Path, server: &str) -> Option<CacheEntry> {
    let text = std::fs::read_to_string(path(home, server)).ok()?;
    let entry: CacheEntry = serde_json::from_str(&text).ok()?;
    (entry.version == VERSION && entry.server == server).then_some(entry)
}

/// The cached tools for `server`, if the entry matches its configuration.
pub fn read(home: &Path, server: &str, config: &ServerConfig) -> Option<Vec<McpTool>> {
    read_entry(home, server)
        .filter(|e| e.fingerprint == config.fingerprint())
        .map(|e| e.tools)
}

/// What the server offers besides tools, from a current entry.
pub fn read_caps(home: &Path, server: &str, config: &ServerConfig) -> ServerCaps {
    read_entry(home, server)
        .filter(|e| e.fingerprint == config.fingerprint())
        .map(|e| e.capabilities)
        .unwrap_or_default()
}

pub fn state(home: &Path, server: &str, config: &ServerConfig) -> CacheState {
    match read_entry(home, server) {
        Some(e) if e.fingerprint == config.fingerprint() => CacheState::Fresh(e.tools.len()),
        Some(_) => CacheState::Stale,
        None => CacheState::Missing,
    }
}

pub fn write(
    home: &Path,
    server: &str,
    config: &ServerConfig,
    tools: &[McpTool],
) -> std::io::Result<()> {
    write_with(home, server, config, tools, ServerCaps::default())
}

/// [`write`], with what the server offers besides tools.
pub fn write_with(
    home: &Path,
    server: &str,
    config: &ServerConfig,
    tools: &[McpTool],
    capabilities: ServerCaps,
) -> std::io::Result<()> {
    let entry = CacheEntry {
        version: VERSION,
        server: server.to_string(),
        fingerprint: config.fingerprint(),
        written_at: chrono::Utc::now().to_rfc3339(),
        tools: tools.to_vec(),
        capabilities,
    };
    let mut text = serde_json::to_string_pretty(&entry).map_err(std::io::Error::other)?;
    text.push('\n');
    fsutil::private_dir(&home.join("mcp"))?;
    fsutil::private_dir(&dir(home))?;
    fsutil::write_private(&path(home, server), text.as_bytes())
}

pub fn remove(home: &Path, server: &str) -> std::io::Result<bool> {
    match std::fs::remove_file(path(home, server)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

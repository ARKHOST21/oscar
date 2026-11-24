//! Plugins: folders under `$OSCAR_HOME/plugins/<name>/` that bundle Lua
//! tools, skills, hooks, MCP server definitions, slash-command aliases and
//! settings, described by a `plugin.toml` ([`manifest`]).
//!
//! The boundary:
//! - Code in a plugin is Lua, run in the same sandbox as the user's Lua
//!   tools, or programs the manifest lists, run like hooks and MCP stdio
//!   servers. Nothing is ever loaded into Oscar's process.
//! - The manifest declares permissions; Oscar enforces what it can: the
//!   Lua capabilities a tool gets, the hook events and programs, the
//!   secrets an MCP server receives, the hosts a remote server may be,
//!   and tool names (`plugin_<name>_…` or the declared namespace), so a
//!   plugin never shadows a built-in.
//! - A plugin contributes nothing until it is enabled, and enabling
//!   accepts its permissions exactly: when they change (an update, a hand
//!   edit) it stops until enabled again.
//! - Installing runs the skills hub's checks (paths, sizes, the safety
//!   scan) and records where it came from (source, commit, content hash).
//!
//! Tools from plugins pass through the approval gate like the user's own.

#![forbid(unsafe_code)]

pub mod catalog;
pub mod manifest;
pub mod source;

pub use manifest::{
    CommandDef, CommandKind, FileReach, HookDef, Manifest, McpDef, Network, PageDef, Permissions,
};
pub use source::{Fetched, Source};

use oscar_skills::hub::guard;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Limits for one plugin.
pub const MAX_FILES: usize = 500;
pub const MAX_FILE_BYTES: u64 = 1024 * 1024;
pub const MAX_TOTAL_BYTES: u64 = 16 * 1024 * 1024;
pub const MAX_DOWNLOAD_BYTES: u64 = 25 * 1024 * 1024;
/// Enabled state and settings, inside the plugins folder.
pub const STATE_FILE: &str = ".state.json";
/// Provenance of installed plugins, inside the plugins folder.
pub const LOCK_FILE: &str = ".installed.json";

/// One file of a plugin, relative to its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct File {
    pub path: String,
    pub bytes: Vec<u8>,
    pub executable: bool,
}

/// Something about a plugin that keeps a part of it from loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub plugin: String,
    pub message: String,
}

impl Problem {
    fn new(plugin: &str, message: impl Into<String>) -> Self {
        Self {
            plugin: plugin.to_string(),
            message: message.into(),
        }
    }
}

/// Where a plugin stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Enabled,
    Disabled,
    /// Found but never enabled (placed by hand, or installed without a yes).
    NotEnabled,
    /// Its permissions differ from those accepted when it was enabled.
    PermissionsChanged,
    /// It needs this Oscar version or newer.
    NeedsNewer(String),
    /// Its manifest is missing or wrong.
    Invalid(String),
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Self::Enabled => "enabled".into(),
            Self::Disabled => "disabled".into(),
            Self::NotEnabled => "not enabled".into(),
            Self::PermissionsChanged => "stopped: permissions changed".into(),
            Self::NeedsNewer(v) => format!("needs Oscar {v} or newer"),
            Self::Invalid(why) => format!("invalid: {why}"),
        }
    }
}

/// A plugin folder and what is known about it.
#[derive(Debug, Clone)]
pub struct Found {
    pub name: String,
    pub dir: PathBuf,
    pub manifest: Option<Manifest>,
    pub status: Status,
    /// Defaults from the manifest, overridden by the user's settings.
    pub settings: BTreeMap<String, String>,
}

impl Found {
    pub fn enabled(&self) -> bool {
        self.status == Status::Enabled
    }
}

/// `.state.json`: which plugins are enabled (and with what permissions),
/// and the user's settings for each.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub plugins: BTreeMap<String, StateEntry>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StateEntry {
    #[serde(default)]
    pub enabled: bool,
    /// [`Permissions::digest`] of what was accepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub settings: BTreeMap<String, String>,
}

/// The provenance of one installed plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    pub source: String,
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    pub version: String,
    /// sha256 over the files as installed (the skills hub's hash).
    pub hash: String,
    pub files: Vec<String>,
    pub installed_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Lock {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub plugins: BTreeMap<String, Installed>,
}

/// A fetched plugin, checked and ready to install.
#[derive(Debug, Clone)]
pub struct Prepared {
    pub manifest: Manifest,
    pub files: Vec<File>,
    pub report: guard::Report,
    pub hash: String,
    pub fetched: Fetched,
    /// Lua tools it brings (name, capabilities), or why one cannot load.
    pub tools: Vec<Result<(String, Vec<String>), String>>,
    /// Skills it brings (folder names).
    pub skills: Vec<String>,
}

impl Prepared {
    pub fn total_bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes.len() as u64).sum()
    }

    /// Problems that make the plugin unusable as shipped.
    pub fn errors(&self) -> Vec<String> {
        let mut out: Vec<String> = self.tools.iter().filter_map(|t| t.clone().err()).collect();
        for command in &self.manifest.permissions.commands {
            if command.contains('/')
                && !command.starts_with('/')
                && !self.files.iter().any(|f| &f.path == command)
            {
                out.push(format!(
                    "permissions.commands lists {command}, which the plugin does not ship"
                ));
            }
        }
        for page in &self.manifest.pages {
            let path = format!("{}/{}", manifest::DASHBOARD_DIR, page.file);
            if !self.files.iter().any(|f| f.path == path) {
                out.push(format!(
                    "[[pages]] names {path}, which the plugin does not ship"
                ));
            }
        }
        out
    }
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn io(e: impl std::fmt::Display, path: &Path) -> String {
    format!("{}: {e}", path.display())
}

/// Write `text` via a temp file and a rename, with `mode`.
fn write_atomic(path: &Path, text: &str, mode: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let dir = path.parent().ok_or("no parent folder")?;
    std::fs::create_dir_all(dir).map_err(|e| io(e, dir))?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("x"),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .map_err(|e| io(e, &tmp))?;
    file.write_all(text.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| io(e, &tmp))?;
    std::fs::rename(&tmp, path).map_err(|e| io(e, path))
}

/// Check fetched files and read the manifest.
pub fn prepare(fetched: Fetched) -> Result<Prepared, String> {
    let mut files: Vec<File> = Vec::new();
    let mut total = 0u64;
    for file in &fetched.files {
        let path = oscar_skills::hub::archive::clean_path(&file.path)?;
        if files.iter().any(|f| f.path == path) {
            return Err(format!("{path} appears twice"));
        }
        if file.bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(format!(
                "{path} is larger than {} KiB",
                MAX_FILE_BYTES / 1024
            ));
        }
        total += file.bytes.len() as u64;
        files.push(File {
            path,
            bytes: file.bytes.clone(),
            executable: file.executable,
        });
    }
    if files.len() > MAX_FILES || total > MAX_TOTAL_BYTES {
        return Err(format!(
            "the plugin is larger than {MAX_FILES} files or {} MiB",
            MAX_TOTAL_BYTES / (1024 * 1024)
        ));
    }
    let manifest_file = files
        .iter()
        .find(|f| f.path == manifest::MANIFEST)
        .ok_or_else(|| {
            format!(
                "there is no {} at the top of the plugin",
                manifest::MANIFEST
            )
        })?;
    let text = std::str::from_utf8(&manifest_file.bytes)
        .map_err(|_| format!("{} is not UTF-8 text", manifest::MANIFEST))?;
    let manifest = Manifest::parse(text)?;
    let report = guard::scan(
        files
            .iter()
            .map(|f| (f.path.as_str(), f.bytes.as_slice(), f.executable)),
    );
    let hash = oscar_skills::hub::content_hash(
        files.iter().map(|f| (f.path.as_str(), f.bytes.as_slice())),
    );
    let mut tools = Vec::new();
    for file in files.iter().filter(|f| {
        f.path.starts_with("tools/") && f.path.ends_with(".lua") && f.path.matches('/').count() == 1
    }) {
        let source = String::from_utf8_lossy(&file.bytes);
        tools.push(
            oscar_lua::LuaTool::parse(Path::new(&file.path), &source)
                .map_err(|e| format!("{}: {e}", file.path))
                .and_then(|tool| {
                    check_tool(&manifest, &tool).map_err(|e| format!("{}: {e}", file.path))
                }),
        );
    }
    let mut skills = Vec::new();
    for file in files.iter().filter(|f| {
        f.path.starts_with("skills/")
            && f.path.ends_with("/SKILL.md")
            && f.path.matches('/').count() == 2
    }) {
        let text = String::from_utf8_lossy(&file.bytes);
        oscar_skills::parse(&text, Path::new(&file.path), oscar_skills::Origin::Bundled)
            .map_err(|e| format!("{}: {e}", file.path))?;
        skills.push(file.path.split('/').nth(1).unwrap_or_default().to_string());
    }
    Ok(Prepared {
        manifest,
        files,
        report,
        hash,
        fetched,
        tools,
        skills,
    })
}

/// A Lua tool against its plugin's manifest: the name and the capabilities.
fn check_tool(
    manifest: &Manifest,
    tool: &oscar_lua::LuaTool,
) -> Result<(String, Vec<String>), String> {
    let name = oscar_core::Tool::spec(tool).name;
    if !manifest.allows_tool_name(&name) {
        return Err(format!(
            "tool `{name}` must be named {}…",
            manifest.tool_prefixes().join("… or ")
        ));
    }
    let mut caps = Vec::new();
    for cap in tool.capabilities() {
        let (label, needs) = match cap {
            oscar_lua::Capability::FsRead => ("fs.read", FileReach::Read),
            oscar_lua::Capability::FsWrite => ("fs.write", FileReach::Write),
        };
        if manifest.permissions.files < needs {
            return Err(format!(
                "tool `{name}` asks for {label}, but permissions.files is {}",
                manifest.permissions.files.as_str()
            ));
        }
        caps.push(label.to_string());
    }
    Ok((name, caps))
}

/// The plugins folder of one Oscar home.
#[derive(Debug, Clone)]
pub struct Plugins {
    root: PathBuf,
}

impl Plugins {
    pub fn new(home: &Path) -> Self {
        Self {
            root: home.join("plugins"),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn state(&self) -> Result<State, String> {
        let path = self.root.join(STATE_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io(e, &path)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(State::default()),
            Err(e) => Err(io(e, &path)),
        }
    }

    pub fn save_state(&self, state: &State) -> Result<(), String> {
        let mut state = state.clone();
        state.version = 1;
        let text = serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?;
        write_atomic(&self.root.join(STATE_FILE), &text, 0o600)
    }

    pub fn lock(&self) -> Result<Lock, String> {
        let path = self.root.join(LOCK_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| io(e, &path)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Lock::default()),
            Err(e) => Err(io(e, &path)),
        }
    }

    fn save_lock(&self, lock: &Lock) -> Result<(), String> {
        let mut lock = lock.clone();
        lock.version = 1;
        let text = serde_json::to_string_pretty(&lock).map_err(|e| e.to_string())?;
        write_atomic(&self.root.join(LOCK_FILE), &text, 0o644)
    }

    /// Every plugin folder, sorted by name, with its status. `running` is
    /// this Oscar's version.
    pub fn discover(&self, running: &str) -> Vec<Found> {
        let state = self.state().unwrap_or_default();
        let mut found = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return found;
        };
        let mut dirs: Vec<(String, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().to_string();
                let is_dir = e.file_type().map(|t| t.is_dir()).unwrap_or(false);
                (!name.starts_with('.') && is_dir).then(|| (name, e.path()))
            })
            .collect();
        dirs.sort();
        for (name, dir) in dirs {
            let entry = state.plugins.get(&name).cloned().unwrap_or_default();
            let manifest = Manifest::load(&dir).and_then(|m| {
                if m.name == name {
                    Ok(m)
                } else {
                    Err(format!(
                        "the folder is `{name}` but plugin.toml names `{}`",
                        m.name
                    ))
                }
            });
            let (manifest, status) = match manifest {
                Err(why) => (None, Status::Invalid(why)),
                Ok(m) => {
                    let status = if let Some(v) = m.needs_newer(running) {
                        Status::NeedsNewer(v)
                    } else if !entry.enabled {
                        if entry.accepted.is_some() {
                            Status::Disabled
                        } else {
                            Status::NotEnabled
                        }
                    } else if entry.accepted.as_deref() != Some(m.permissions.digest().as_str()) {
                        Status::PermissionsChanged
                    } else {
                        Status::Enabled
                    };
                    (Some(m), status)
                }
            };
            let mut settings = manifest
                .as_ref()
                .map(|m| m.config.clone())
                .unwrap_or_default();
            for (k, v) in entry.settings {
                if settings.contains_key(&k) {
                    settings.insert(k, v);
                }
            }
            found.push(Found {
                name,
                dir,
                manifest,
                status,
                settings,
            });
        }
        found
    }

    /// The enabled plugins.
    pub fn enabled(&self, running: &str) -> Vec<Found> {
        self.discover(running)
            .into_iter()
            .filter(Found::enabled)
            .collect()
    }

    /// Enable `name`, accepting its current permissions.
    pub fn enable(&self, name: &str, manifest: &Manifest) -> Result<(), String> {
        let mut state = self.state()?;
        let entry = state.plugins.entry(name.to_string()).or_default();
        entry.enabled = true;
        entry.accepted = Some(manifest.permissions.digest());
        self.save_state(&state)
    }

    /// Disable `name` (its settings are kept).
    pub fn disable(&self, name: &str) -> Result<(), String> {
        let mut state = self.state()?;
        let entry = state.plugins.entry(name.to_string()).or_default();
        entry.enabled = false;
        if entry.accepted.is_none() {
            entry.accepted = Some(String::new());
        }
        self.save_state(&state)
    }

    /// Set (or with `None`, reset) one of a plugin's settings. Only keys
    /// its manifest declares.
    pub fn set_setting(
        &self,
        manifest: &Manifest,
        key: &str,
        value: Option<&str>,
    ) -> Result<(), String> {
        if !manifest.config.contains_key(key) {
            let known: Vec<&str> = manifest.config.keys().map(String::as_str).collect();
            return Err(format!(
                "{} has no setting `{key}` (it has: {})",
                manifest.name,
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            ));
        }
        let mut state = self.state()?;
        let entry = state.plugins.entry(manifest.name.clone()).or_default();
        match value {
            Some(v) => {
                manifest::check_setting(key, v)?;
                entry.settings.insert(key.to_string(), v.to_string());
            }
            None => {
                entry.settings.remove(key);
            }
        }
        self.save_state(&state)
    }

    /// Write a prepared plugin into its folder and record where it came
    /// from. An existing folder is replaced only with `replace` and only
    /// when it was installed this way. Files are 0644, except the programs
    /// the manifest lists (0755); nothing is run.
    pub fn install(&self, prepared: &Prepared, replace: bool) -> Result<PathBuf, String> {
        let name = &prepared.manifest.name;
        let mut lock = self.lock()?;
        let dest = self.dir(name);
        let exists = std::fs::symlink_metadata(&dest).is_ok();
        if exists {
            if !lock.plugins.contains_key(name) {
                return Err(format!(
                    "{} exists and was not installed by `oscar plugins install`; remove or rename \
                     it first",
                    dest.display()
                ));
            }
            if !replace {
                return Err(format!(
                    "`{name}` is already installed; `oscar plugins update {name}` updates it"
                ));
            }
        }
        std::fs::create_dir_all(&self.root).map_err(|e| io(e, &self.root))?;
        let staging = self
            .root
            .join(format!(".staging-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&staging);
        let programs: Vec<&str> = prepared
            .manifest
            .permissions
            .commands
            .iter()
            .filter(|c| c.contains('/') && !c.starts_with('/'))
            .map(String::as_str)
            .collect();
        let written = (|| -> Result<(), String> {
            use std::os::unix::fs::PermissionsExt;
            for file in &prepared.files {
                let path = staging.join(&file.path);
                if let Some(parent) = path.parent() {
                    std::fs::create_dir_all(parent).map_err(|e| io(e, parent))?;
                }
                std::fs::write(&path, &file.bytes).map_err(|e| io(e, &path))?;
                let mode = if programs.contains(&file.path.as_str()) {
                    0o755
                } else {
                    0o644
                };
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
                    .map_err(|e| io(e, &path))?;
            }
            Ok(())
        })();
        if let Err(e) = written {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
        if exists {
            let old = self
                .root
                .join(format!(".replaced-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&old);
            std::fs::rename(&dest, &old).map_err(|e| io(e, &dest))?;
            if let Err(e) = std::fs::rename(&staging, &dest) {
                let _ = std::fs::rename(&old, &dest);
                return Err(io(e, &dest));
            }
            let _ = std::fs::remove_dir_all(&old);
        } else {
            std::fs::rename(&staging, &dest).map_err(|e| io(e, &dest))?;
        }
        let installed_at = lock
            .plugins
            .get(name)
            .map(|e| e.installed_at.clone())
            .unwrap_or_else(now);
        lock.plugins.insert(
            name.clone(),
            Installed {
                source: prepared.fetched.source.clone(),
                kind: prepared.fetched.kind.clone(),
                revision: prepared.fetched.revision.clone(),
                url: prepared.fetched.url.clone(),
                version: prepared.manifest.version.clone(),
                hash: prepared.hash.clone(),
                files: prepared.files.iter().map(|f| f.path.clone()).collect(),
                installed_at,
                updated_at: now(),
            },
        );
        self.save_lock(&lock)?;
        Ok(dest)
    }

    /// Remove a plugin folder, its record and its state.
    pub fn remove(&self, name: &str) -> Result<PathBuf, String> {
        if !manifest::valid_name(name, manifest::NAME_MAX) {
            return Err(format!("`{name}` is not a plugin name"));
        }
        let dir = self.dir(name);
        match std::fs::symlink_metadata(&dir) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(format!("{} is a symlink; remove it by hand", dir.display()));
            }
            Ok(_) => std::fs::remove_dir_all(&dir).map_err(|e| io(e, &dir))?,
            Err(_) => return Err(format!("no plugin `{name}` in {}", self.root.display())),
        }
        let mut lock = self.lock()?;
        if lock.plugins.remove(name).is_some() {
            self.save_lock(&lock)?;
        }
        let mut state = self.state()?;
        if state.plugins.remove(name).is_some() {
            self.save_state(&state)?;
        }
        Ok(dir)
    }

    /// Whether an installed plugin's files changed since install.
    pub fn edited(&self, name: &str) -> Option<bool> {
        let lock = self.lock().ok()?;
        let entry = lock.plugins.get(name)?;
        Some(
            match oscar_skills::hub::disk_hash(&self.dir(name), &entry.files) {
                Ok(hash) => hash != entry.hash,
                Err(_) => true,
            },
        )
    }
}

/// The Lua tools of the enabled plugins. Names in `reserved` (built-ins,
/// the user's own Lua tools) and names another plugin took first are
/// refused, never shadowed; so are names outside the plugin's prefixes and
/// capabilities beyond its `files` permission.
pub fn lua_tools(
    enabled: &[Found],
    reserved: &[String],
) -> (Vec<oscar_lua::LuaTool>, Vec<Problem>) {
    let mut tools: Vec<oscar_lua::LuaTool> = Vec::new();
    let mut problems = Vec::new();
    let mut namespaces: BTreeMap<String, String> = BTreeMap::new();
    for plugin in enabled {
        let Some(manifest) = &plugin.manifest else {
            continue;
        };
        if let Some(ns) = &manifest.namespace {
            if let Some(owner) = namespaces.get(ns) {
                problems.push(Problem::new(
                    &plugin.name,
                    format!(
                        "namespace `{ns}` is already used by plugin {owner}; its tools are skipped"
                    ),
                ));
                continue;
            }
            if let Some(clash) = reserved
                .iter()
                .find(|r| *r == ns || r.starts_with(&format!("{ns}_")))
            {
                problems.push(Problem::new(
                    &plugin.name,
                    format!(
                        "namespace `{ns}` would sit beside the tool {clash}; its tools are skipped"
                    ),
                ));
                continue;
            }
            namespaces.insert(ns.clone(), plugin.name.clone());
        }
        let dir = plugin.dir.join("tools");
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "lua") && p.is_file())
            .collect();
        files.sort();
        for file in files {
            let label = format!(
                "tools/{}",
                file.file_name()
                    .map(|n| n.to_string_lossy())
                    .unwrap_or_default()
            );
            let tool = match oscar_lua::LuaTool::load(&file) {
                Ok(t) => t,
                Err(e) => {
                    problems.push(Problem::new(&plugin.name, format!("{label}: {e}")));
                    continue;
                }
            };
            let name = match check_tool(manifest, &tool) {
                Ok((name, _)) => name,
                Err(e) => {
                    problems.push(Problem::new(&plugin.name, format!("{label}: {e}")));
                    continue;
                }
            };
            if reserved.contains(&name) {
                problems.push(Problem::new(
                    &plugin.name,
                    format!("{label}: `{name}` is already a tool"),
                ));
                continue;
            }
            if tools.iter().any(|t| oscar_core::Tool::spec(t).name == name) {
                problems.push(Problem::new(
                    &plugin.name,
                    format!("{label}: `{name}` is already defined"),
                ));
                continue;
            }
            tools.push(tool.for_plugin(&plugin.name, plugin.settings.clone()));
        }
    }
    (tools, problems)
}

/// The `skills/` folders of the enabled plugins whose skills all parse
/// (one broken skill would make the whole library unreadable).
pub fn skill_roots(enabled: &[Found]) -> (Vec<PathBuf>, Vec<Problem>) {
    let mut roots = Vec::new();
    let mut problems = Vec::new();
    for plugin in enabled {
        let root = plugin.dir.join("skills");
        let Ok(entries) = std::fs::read_dir(&root) else {
            continue;
        };
        let mut ok = true;
        for entry in entries.flatten() {
            let file = entry.path().join("SKILL.md");
            if entry.file_name().to_string_lossy().starts_with('.') || !file.is_file() {
                continue;
            }
            let parsed = std::fs::read_to_string(&file)
                .map_err(|e| e.to_string())
                .and_then(|text| {
                    oscar_skills::parse(&text, &file, oscar_skills::Origin::Bundled)
                        .map_err(|e| e.to_string())
                });
            if let Err(e) = parsed {
                ok = false;
                problems.push(Problem::new(
                    &plugin.name,
                    format!(
                        "skills/{}: {e}; its skills are skipped",
                        entry.file_name().to_string_lossy()
                    ),
                ));
            }
        }
        if ok {
            roots.push(root);
        }
    }
    (roots, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, text: &str) -> File {
        File {
            path: path.into(),
            bytes: text.as_bytes().to_vec(),
            executable: false,
        }
    }

    fn fetched(files: Vec<File>) -> Fetched {
        Fetched {
            files,
            source: "/src/p".into(),
            kind: "path".into(),
            revision: None,
            url: None,
        }
    }

    const MANIFEST: &str = "name = \"p\"\nversion = \"1.0.0\"\ndescription = \"d\"\n[permissions]\nfiles = \"read\"\n[config]\nunit = \"words\"\n";
    const TOOL: &str = "return { name = \"plugin_p_count\", description = \"Count.\", capabilities = { \"fs.read\" }, run = function(args) return oscar.config.unit end }";

    #[test]
    fn prepare_checks_tools_against_the_manifest() {
        let ok = prepare(fetched(vec![
            file("plugin.toml", MANIFEST),
            file("tools/count.lua", TOOL),
        ]))
        .unwrap();
        assert!(ok.errors().is_empty(), "{:?}", ok.errors());
        assert_eq!(ok.tools[0].clone().unwrap().0, "plugin_p_count");
        let writer = TOOL.replace("fs.read", "fs.write");
        let bad = prepare(fetched(vec![
            file("plugin.toml", MANIFEST),
            file("tools/count.lua", &writer),
        ]))
        .unwrap();
        assert!(
            bad.errors()[0].contains("permissions.files is read"),
            "{:?}",
            bad.errors()
        );
        let shadow = TOOL.replace("plugin_p_count", "bash");
        let bad = prepare(fetched(vec![
            file("plugin.toml", MANIFEST),
            file("tools/count.lua", &shadow),
        ]))
        .unwrap();
        assert!(
            bad.errors()[0].contains("must be named plugin_p_"),
            "{:?}",
            bad.errors()
        );
        assert!(
            prepare(fetched(vec![file("tools/x.lua", TOOL)])).is_err(),
            "no manifest"
        );
        assert!(
            prepare(fetched(vec![
                file("plugin.toml", MANIFEST),
                file("../x", "")
            ]))
            .is_err()
        );
    }

    #[test]
    fn install_enable_permissions_and_remove() {
        let home = oscar_testkit::TempDir::new("plugins-unit");
        let plugins = Plugins::new(&home);
        let prepared = prepare(fetched(vec![
            file("plugin.toml", MANIFEST),
            file("tools/count.lua", TOOL),
        ]))
        .unwrap();
        plugins.install(&prepared, false).unwrap();
        assert!(
            plugins.install(&prepared, false).is_err(),
            "already installed"
        );
        let found = plugins.discover("0.0.1");
        assert_eq!(found[0].status, Status::NotEnabled);
        assert!(
            lua_tools(&plugins.enabled("0.0.1"), &[]).0.is_empty(),
            "contributes nothing"
        );

        plugins
            .enable("p", found[0].manifest.as_ref().unwrap())
            .unwrap();
        let enabled = plugins.enabled("0.0.1");
        let (tools, problems) = lua_tools(&enabled, &[]);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(tools.len(), 1);
        let out = tools[0].call(&serde_json::json!({}), &home).unwrap();
        assert_eq!(out, "words", "oscar.config carries the settings");
        plugins
            .set_setting(enabled[0].manifest.as_ref().unwrap(), "unit", Some("lines"))
            .unwrap();
        let (tools, _) = lua_tools(&plugins.enabled("0.0.1"), &[]);
        assert_eq!(
            tools[0].call(&serde_json::json!({}), &home).unwrap(),
            "lines"
        );
        assert!(
            plugins
                .set_setting(enabled[0].manifest.as_ref().unwrap(), "other", Some("x"))
                .is_err()
        );
        let (_, problems) = lua_tools(&plugins.enabled("0.0.1"), &["plugin_p_count".into()]);
        assert!(problems[0].message.contains("already a tool"));

        // A hand edit that widens the permissions stops the plugin.
        let path = plugins.dir("p").join("plugin.toml");
        std::fs::write(&path, MANIFEST.replace("\"read\"", "\"write\"")).unwrap();
        assert_eq!(
            plugins.discover("0.0.1")[0].status,
            Status::PermissionsChanged
        );
        assert!(plugins.enabled("0.0.1").is_empty());
        assert_eq!(plugins.edited("p"), Some(true));

        plugins.disable("p").unwrap();
        assert_eq!(plugins.discover("0.0.1")[0].status, Status::Disabled);
        plugins.remove("p").unwrap();
        assert!(plugins.discover("0.0.1").is_empty());
        assert!(plugins.state().unwrap().plugins.is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }
}

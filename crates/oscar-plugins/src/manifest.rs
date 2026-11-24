//! `plugin.toml`: what a plugin is, what it brings and what it may do.
//!
//! Everything is checked when the manifest is read, so a plugin that asks
//! for one thing and uses another is refused before any of it is loaded:
//! a hook on an event the plugin did not declare, a program it did not
//! list, a secret it did not name, a remote server on a host it did not
//! name, a dashboard page without `permissions.dashboard`. Unknown keys are
//! errors (a typo must not silently drop a limit).

use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

/// The manifest's file name, at the top of the plugin folder.
pub const MANIFEST: &str = "plugin.toml";
/// Longest plugin name (it becomes part of tool and server names).
pub const NAME_MAX: usize = 32;
/// Longest name of a plugin's MCP server.
pub const SERVER_NAME_MAX: usize = 16;
/// Longest alias prompt.
pub const PROMPT_MAX: usize = 4000;
/// Hook events a plugin may declare (the same as `[[hooks]]`).
pub const HOOK_EVENTS: &[&str] = &[
    "session_start",
    "session_end",
    "turn_start",
    "turn_end",
    "before_tool",
    "after_tool",
    "pre_llm_call",
    "post_llm_call",
    "transform_tool_result",
    "approval_requested",
    "approval_decided",
    "message_received",
    "message_sent",
    "gateway_start",
    "gateway_stop",
    "job_start",
    "job_end",
    "transform_llm_output",
    "subagent_start",
    "subagent_stop",
    "post_compaction",
    "pre_command",
    "clarify",
];
/// Events whose hooks a `tools` list narrows.
const TOOL_EVENTS: [&str; 3] = ["before_tool", "after_tool", "transform_tool_result"];
/// Events whose hooks may block (and take `on_error = "block"`).
const BLOCKING_EVENTS: [&str; 2] = ["before_tool", "pre_llm_call"];
/// Longest a plugin hook may run, in seconds.
pub const HOOK_MAX_TIMEOUT: u64 = 600;
/// How long a plugin's `exec` command runs when it does not say.
pub const EXEC_DEFAULT_TIMEOUT: u64 = 60;
/// The folder (inside the plugin) dashboard pages are served from.
pub const DASHBOARD_DIR: &str = "dashboard";
/// Most dashboard pages one plugin may add.
pub const MAX_PAGES: usize = 8;

/// Namespaces no plugin may take: they would read like Oscar's own tools.
const RESERVED_NAMESPACES: &[&str] = &[
    "mcp",
    "plugin",
    "oscar",
    "browser",
    "memory",
    "skill",
    "skills",
    "web",
    "kanban",
    "cron",
    "cronjob",
    "session",
    "todo",
    "process",
    "task",
    "execute",
    "send",
    "read",
    "write",
    "edit",
    "search",
    "bash",
    "shell",
    "checkpoint",
    "clarify",
    "image",
    "vision",
    "source",
    "sources",
    "lua",
    "file",
    "files",
    "patch",
    "voice",
    "tts",
    "stt",
    "vault",
    "system",
];

/// How far a plugin's Lua tools may reach in the workspace. Oscar enforces
/// it: the sandbox only gets the matching capabilities.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum FileReach {
    None,
    Read,
    Write,
}

impl FileReach {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

/// Network use the plugin declares. Lua tools have no network at all; this
/// covers the programs it runs and its remote MCP servers (whose hosts
/// Oscar checks against the list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Network {
    None,
    Any,
    Hosts(Vec<String>),
}

impl Network {
    pub fn allows_host(&self, host: &str) -> bool {
        match self {
            Self::None => false,
            Self::Any => true,
            Self::Hosts(hosts) => hosts.iter().any(|h| h.eq_ignore_ascii_case(host)),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Self::None => "none".into(),
            Self::Any => "any host".into(),
            Self::Hosts(hosts) => hosts.join(", "),
        }
    }
}

/// What the plugin may do, as declared and shown before install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Permissions {
    pub files: FileReach,
    pub network: Network,
    /// Programs the plugin runs (hooks, MCP servers): paths inside the
    /// plugin folder, or program names on PATH.
    pub commands: Vec<String>,
    /// Hook events the plugin watches or guards.
    pub hooks: Vec<String>,
    /// Names from credentials.env / the environment its MCP servers get.
    pub secrets: Vec<String>,
    /// Static pages in the dashboard (served from the plugin's
    /// `dashboard/` folder, sandboxed: they never act as the signed-in
    /// owner).
    pub dashboard: bool,
}

impl Permissions {
    /// A stable digest: enabling a plugin accepts exactly these; a change
    /// (an update, a hand edit) needs a new yes.
    pub fn digest(&self) -> String {
        use sha2::Digest;
        let sorted = |v: &[String]| {
            let mut v = v.to_vec();
            v.sort();
            v.dedup();
            v.join("\u{1f}")
        };
        let network = match &self.network {
            Network::None => "none".to_string(),
            Network::Any => "any".to_string(),
            Network::Hosts(h) => format!("hosts:{}", sorted(h).to_ascii_lowercase()),
        };
        let mut text = format!(
            "files={}\nnetwork={network}\ncommands={}\nhooks={}\nsecrets={}",
            self.files.as_str(),
            sorted(&self.commands),
            sorted(&self.hooks),
            sorted(&self.secrets),
        );
        // Only when asked for, so the digests plugins were enabled with
        // before this permission existed stay the same.
        if self.dashboard {
            text.push_str("\ndashboard=yes");
        }
        let digest = sha2::Sha256::digest(text.as_bytes());
        format!(
            "sha256:{}",
            digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        )
    }

    /// One line per permission, for the install prompt and `info`.
    pub fn lines(&self) -> Vec<String> {
        let mut out = vec![format!(
            "files     {}",
            match self.files {
                FileReach::None => "none (its Lua tools cannot touch files)",
                FileReach::Read => "read the workspace (Lua tools, fs.read)",
                FileReach::Write => "read and write the workspace (Lua tools; each call asks)",
            }
        )];
        out.push(format!("network   {}", self.network.describe()));
        out.push(format!(
            "commands  {}",
            if self.commands.is_empty() {
                "none".to_string()
            } else {
                format!(
                    "{} (run on this machine as you, outside the sandbox)",
                    self.commands.join(", ")
                )
            }
        ));
        out.push(format!(
            "hooks     {}",
            if self.hooks.is_empty() {
                "none".to_string()
            } else {
                self.hooks.join(", ")
            }
        ));
        out.push(format!(
            "secrets   {}",
            if self.secrets.is_empty() {
                "none".to_string()
            } else {
                format!("{} (given to its MCP servers)", self.secrets.join(", "))
            }
        ));
        if self.dashboard {
            out.push(
                "dashboard pages in the web dashboard (static files, sandboxed: they cannot act \
                 as you)"
                    .to_string(),
            );
        }
        out
    }

    /// What `self` allows that `old` did not, one line each.
    pub fn added_since(&self, old: &Permissions) -> Vec<String> {
        let mut out = Vec::new();
        if self.files > old.files {
            out.push(format!(
                "files: {} → {}",
                old.files.as_str(),
                self.files.as_str()
            ));
        }
        let wider_net = match (&old.network, &self.network) {
            (_, Network::None) | (Network::Any, _) => false,
            (Network::None, _) | (Network::Hosts(_), Network::Any) => true,
            (Network::Hosts(a), Network::Hosts(b)) => b
                .iter()
                .any(|h| !a.iter().any(|o| o.eq_ignore_ascii_case(h))),
        };
        if wider_net {
            out.push(format!(
                "network: {} → {}",
                old.network.describe(),
                self.network.describe()
            ));
        }
        for (label, new, before) in [
            ("command", &self.commands, &old.commands),
            ("hook", &self.hooks, &old.hooks),
            ("secret", &self.secrets, &old.secrets),
        ] {
            for item in new.iter().filter(|i| !before.contains(i)) {
                out.push(format!("new {label}: {item}"));
            }
        }
        if self.dashboard && !old.dashboard {
            out.push("new: dashboard pages".into());
        }
        out
    }
}

/// A hook the plugin brings, run like `[[hooks]]` (see docs/hooks.md).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookDef {
    pub event: String,
    /// One of `permissions.commands`.
    pub command: String,
    pub args: Vec<String>,
    pub tools: Vec<String>,
    pub timeout: Option<u64>,
    pub block_on_error: bool,
}

/// An MCP server the plugin brings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpDef {
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    /// Literal values, or `${NAME}` for a name in `permissions.secrets`.
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub timeout: Option<u64>,
}

/// What a plugin's slash command does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommandKind {
    /// Sends its prompt as the message (an alias).
    Prompt,
    /// Runs a program the plugin declared, after the approval gate allows
    /// it, and shows what it printed.
    Exec,
}

/// A plugin's slash command: `/<name> words` either sends `prompt` (with
/// `{args}` replaced by the words) as the message, or (`type = "exec"`)
/// runs `command` with `args` (`{args}` there is the words, as one
/// argument; never through a shell).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandDef {
    pub name: String,
    pub description: String,
    pub kind: CommandKind,
    /// `Prompt`: the message. Empty for `Exec`.
    pub prompt: String,
    /// `Exec`: one of `permissions.commands`.
    pub command: Option<String>,
    pub args: Vec<String>,
    /// `Exec`: seconds before it is stopped.
    pub timeout: Option<u64>,
}

/// A static page the plugin adds to the dashboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageDef {
    /// What the dashboard's menu calls it.
    pub title: String,
    /// The HTML file, relative to the plugin's `dashboard/` folder.
    pub file: String,
}

impl CommandDef {
    /// The arguments for `/<name> <words>`: each declared argument, with
    /// `{args}` standing for the words (one argument, never split or
    /// interpreted by a shell).
    pub fn exec_args(&self, words: &str) -> Vec<String> {
        let words = words.trim();
        self.args
            .iter()
            .filter_map(|a| {
                if a == "{args}" {
                    (!words.is_empty()).then(|| words.to_string())
                } else {
                    Some(a.replace("{args}", words))
                }
            })
            .collect()
    }

    /// The message for `/<name> <args>`.
    pub fn expand(&self, args: &str) -> String {
        let args = args.trim();
        if self.prompt.contains("{args}") {
            self.prompt.replace("{args}", args)
        } else if args.is_empty() {
            self.prompt.clone()
        } else {
            format!("{}\n\n{args}", self.prompt)
        }
    }
}

/// A checked `plugin.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Manifest {
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: Option<String>,
    pub license: Option<String>,
    pub homepage: Option<String>,
    pub min_oscar: Option<String>,
    pub namespace: Option<String>,
    pub permissions: Permissions,
    pub hooks: Vec<HookDef>,
    pub mcp: Vec<McpDef>,
    pub commands: Vec<CommandDef>,
    /// Static dashboard pages (`[[pages]]`).
    pub pages: Vec<PageDef>,
    /// The plugin's own settings and their defaults (the user overrides
    /// them with `oscar plugins config`). Never secrets.
    pub config: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    name: String,
    version: String,
    description: String,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    license: Option<String>,
    #[serde(default)]
    homepage: Option<String>,
    #[serde(default)]
    min_oscar: Option<String>,
    #[serde(default)]
    namespace: Option<String>,
    #[serde(default)]
    permissions: RawPermissions,
    #[serde(default)]
    hooks: Vec<RawHook>,
    #[serde(default)]
    mcp: Vec<RawMcp>,
    #[serde(default)]
    commands: Vec<RawCommand>,
    #[serde(default)]
    pages: Vec<RawPage>,
    #[serde(default)]
    config: BTreeMap<String, toml::Value>,
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPermissions {
    #[serde(default)]
    files: Option<String>,
    #[serde(default)]
    network: Option<toml::Value>,
    #[serde(default)]
    commands: Vec<String>,
    #[serde(default)]
    hooks: Vec<String>,
    #[serde(default)]
    secrets: Vec<String>,
    #[serde(default)]
    dashboard: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHook {
    event: String,
    command: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    tools: Vec<String>,
    #[serde(default)]
    timeout: Option<u64>,
    #[serde(default)]
    on_error: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMcp {
    name: String,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCommand {
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    timeout: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPage {
    title: String,
    file: String,
}

/// `[a-z][a-z0-9-]*`, no trailing or doubled `-`, at most `max`.
pub fn valid_name(name: &str, max: usize) -> bool {
    let mut chars = name.chars();
    !name.is_empty()
        && name.len() <= max
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.ends_with('-')
        && !name.contains("--")
}

/// `1.2.3` (a `-pre` or `+build` suffix is ignored) as numbers.
pub fn parse_version(text: &str) -> Option<(u64, u64, u64)> {
    let core = text
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Whether a key or variable name is a secret's (`api_key`, `TOKEN`, ...).
pub fn secret_name(name: &str) -> bool {
    name.to_ascii_uppercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .any(|w| {
            matches!(
                w,
                "KEY" | "APIKEY" | "TOKEN" | "SECRET" | "PASSWORD" | "PASSPHRASE" | "CREDENTIAL"
            ) || (w.ends_with("KEY") && w.len() > 3 && w != "MONKEY")
                || w.ends_with("TOKEN")
                || w.ends_with("SECRET")
                || w.ends_with("PASSWORD")
        })
}

/// `${NAME}` references in a value.
pub fn references(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        out.push(after[..end].to_string());
        rest = &after[end + 1..];
    }
    out
}

/// A command as declared: a clean relative path inside the plugin, an
/// absolute path, or a bare program name.
fn check_command(command: &str) -> Result<(), String> {
    let c = command.trim();
    if c.is_empty() || c != command {
        return Err(format!(
            "command `{command}` is empty or has surrounding spaces"
        ));
    }
    if c.chars().any(|ch| ch.is_control() || ch.is_whitespace()) {
        return Err(format!(
            "command `{command}` must be one program (arguments go in `args`)"
        ));
    }
    if c.starts_with('/') {
        return Ok(());
    }
    if c.contains('/') {
        let clean = oscar_skills::hub::archive::clean_path(c)?;
        if clean.split('/').any(|p| p.starts_with('.')) {
            return Err(format!("command `{command}` is inside a hidden folder"));
        }
        return Ok(());
    }
    if c.starts_with('-') || c.starts_with('.') {
        return Err(format!("command `{command}` is not a program name"));
    }
    Ok(())
}

impl Manifest {
    /// Read `dir/plugin.toml`.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let path = dir.join(MANIFEST);
        let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if meta.len() > 64 * 1024 {
            return Err(format!("{} is larger than 64 KiB", path.display()));
        }
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::parse(&text)
    }

    /// Parse and check a manifest's text.
    pub fn parse(text: &str) -> Result<Self, String> {
        let raw: Raw = toml::from_str(text).map_err(|e| {
            let message = e.message().to_string();
            if message.contains("unknown field") {
                format!("{MANIFEST}: {message} (a newer Oscar may know it)")
            } else {
                format!("{MANIFEST}: {message}")
            }
        })?;
        let name = raw.name.trim().to_string();
        if !valid_name(&name, NAME_MAX) {
            return Err(format!(
                "plugin name `{name}`: 1 to {NAME_MAX} of a-z, 0-9 and single '-', starting with a \
                 letter"
            ));
        }
        if parse_version(&raw.version).is_none() {
            return Err(format!("version `{}` is not like 1.2.3", raw.version));
        }
        let description = raw.description.trim().to_string();
        if description.is_empty() || description.chars().count() > 300 {
            return Err("description: 1 to 300 characters".into());
        }
        if let Some(min) = &raw.min_oscar
            && parse_version(min).is_none()
        {
            return Err(format!("min_oscar `{min}` is not like 1.2.3"));
        }
        if let Some(home) = &raw.homepage
            && !(home.starts_with("https://") || home.starts_with("http://"))
        {
            return Err(format!("homepage `{home}` is not an http(s) URL"));
        }
        let namespace = match raw.namespace.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(ns) => {
                let ok = ns.len() >= 2
                    && ns.len() <= 16
                    && ns.starts_with(|c: char| c.is_ascii_lowercase())
                    && ns
                        .chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
                if !ok {
                    return Err(format!(
                        "namespace `{ns}`: 2 to 16 of a-z and 0-9, starting with a letter"
                    ));
                }
                if RESERVED_NAMESPACES.contains(&ns) {
                    return Err(format!(
                        "namespace `{ns}` is reserved for Oscar's own tools; tools are named \
                         plugin_{}_… without one",
                        name.replace('-', "_")
                    ));
                }
                Some(ns.to_string())
            }
        };

        let permissions = Self::permissions(raw.permissions)?;
        let hooks = raw
            .hooks
            .into_iter()
            .map(|h| Self::hook(h, &permissions))
            .collect::<Result<Vec<_>, _>>()?;
        let mut mcp = Vec::new();
        for server in raw.mcp {
            let def = Self::server(server, &permissions)?;
            if mcp.iter().any(|m: &McpDef| m.name == def.name) {
                return Err(format!("[[mcp]] `{}` is declared twice", def.name));
            }
            mcp.push(def);
        }
        let mut commands = Vec::new();
        for c in raw.commands {
            let name = c.name.trim().trim_start_matches('/').to_string();
            if !valid_name(&name, 32) {
                return Err(format!(
                    "[[commands]] name `{}`: 1 to 32 of a-z, 0-9 and '-'",
                    c.name
                ));
            }
            if commands.iter().any(|x: &CommandDef| x.name == name) {
                return Err(format!("[[commands]] `/{name}` is declared twice"));
            }
            let def = match c.kind.as_deref().map(str::trim) {
                None | Some("prompt") => {
                    let prompt = c.prompt.unwrap_or_default();
                    if prompt.trim().is_empty() || prompt.chars().count() > PROMPT_MAX {
                        return Err(format!(
                            "[[commands]] `/{name}`: prompt must be 1 to {PROMPT_MAX} characters"
                        ));
                    }
                    if c.command.is_some() || !c.args.is_empty() || c.timeout.is_some() {
                        return Err(format!(
                            "[[commands]] `/{name}`: command, args and timeout belong to type = \
                             \"exec\""
                        ));
                    }
                    CommandDef {
                        name,
                        description: c.description.trim().to_string(),
                        kind: CommandKind::Prompt,
                        prompt,
                        command: None,
                        args: Vec::new(),
                        timeout: None,
                    }
                }
                Some("exec") => {
                    let command = c.command.ok_or_else(|| {
                        format!("[[commands]] `/{name}`: type = \"exec\" needs a `command`")
                    })?;
                    if !permissions.commands.contains(&command) {
                        return Err(format!(
                            "[[commands]] `/{name}` runs `{command}`, which permissions.commands \
                             does not list"
                        ));
                    }
                    if c.prompt.is_some() {
                        return Err(format!(
                            "[[commands]] `/{name}`: an exec command has no prompt"
                        ));
                    }
                    if c.args.iter().any(|a| a.contains('\0') || a.len() > 1000)
                        || c.args.len() > 32
                    {
                        return Err(format!(
                            "[[commands]] `/{name}`: at most 32 args of plain text"
                        ));
                    }
                    if let Some(t) = c.timeout
                        && !(1..=HOOK_MAX_TIMEOUT).contains(&t)
                    {
                        return Err(format!(
                            "[[commands]] `/{name}`: timeout must be 1 to {HOOK_MAX_TIMEOUT} seconds"
                        ));
                    }
                    CommandDef {
                        name,
                        description: c.description.trim().to_string(),
                        kind: CommandKind::Exec,
                        prompt: String::new(),
                        command: Some(command),
                        args: c.args,
                        timeout: c.timeout,
                    }
                }
                Some(other) => {
                    return Err(format!(
                        "[[commands]] `/{name}`: type must be prompt or exec (got `{other}`)"
                    ));
                }
            };
            commands.push(def);
        }
        let mut pages: Vec<PageDef> = Vec::new();
        for page in raw.pages {
            if !permissions.dashboard {
                return Err(
                    "[[pages]] needs permissions.dashboard = true (shown before install)".into(),
                );
            }
            let title = page.title.trim().to_string();
            if title.is_empty() || title.chars().count() > 40 || title.chars().any(char::is_control)
            {
                return Err("[[pages]] title: 1 to 40 characters".into());
            }
            let file = oscar_skills::hub::archive::clean_path(page.file.trim())
                .map_err(|e| format!("[[pages]] file: {e}"))?;
            if file.split('/').any(|p| p.starts_with('.')) || !file.ends_with(".html") {
                return Err(format!(
                    "[[pages]] file `{file}` must be an .html file inside {DASHBOARD_DIR}/ (not \
                     hidden)"
                ));
            }
            if pages.iter().any(|p| p.file == file) {
                return Err(format!("[[pages]] `{file}` is declared twice"));
            }
            pages.push(PageDef { title, file });
        }
        if pages.len() > MAX_PAGES {
            return Err(format!("at most {MAX_PAGES} [[pages]]"));
        }
        let mut config = BTreeMap::new();
        for (key, value) in raw.config {
            let ok_key = key.len() <= 40
                && key.starts_with(|c: char| c.is_ascii_lowercase())
                && key
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !ok_key {
                return Err(format!(
                    "[config] key `{key}`: a-z, 0-9 and '_', starting with a letter"
                ));
            }
            if secret_name(&key) {
                return Err(format!(
                    "[config] `{key}` names a secret; secrets live in credentials.env and reach \
                     a plugin's MCP servers through permissions.secrets"
                ));
            }
            let value = match value {
                toml::Value::String(s) => s,
                toml::Value::Integer(i) => i.to_string(),
                toml::Value::Float(f) => f.to_string(),
                toml::Value::Boolean(b) => b.to_string(),
                _ => {
                    return Err(format!(
                        "[config] `{key}` must be a string, a number or true/false"
                    ));
                }
            };
            check_setting(&key, &value)?;
            config.insert(key, value);
        }
        Ok(Self {
            name,
            version: raw.version.trim().to_string(),
            description,
            author: raw.author.map(|a| a.trim().to_string()),
            license: raw.license.map(|l| l.trim().to_string()),
            homepage: raw.homepage,
            min_oscar: raw.min_oscar,
            namespace,
            permissions,
            hooks,
            mcp,
            commands,
            pages,
            config,
        })
    }

    fn permissions(raw: RawPermissions) -> Result<Permissions, String> {
        let files = match raw.files.as_deref().map(str::trim) {
            None | Some("none") | Some("") => FileReach::None,
            Some("read") => FileReach::Read,
            Some("write") => FileReach::Write,
            Some(other) => {
                return Err(format!(
                    "permissions.files must be none, read or write (got `{other}`)"
                ));
            }
        };
        let network = match raw.network {
            None | Some(toml::Value::Boolean(false)) => Network::None,
            Some(toml::Value::Boolean(true)) => Network::Any,
            Some(toml::Value::Array(items)) => {
                let mut hosts = Vec::new();
                for item in items {
                    let Some(host) = item.as_str().map(|h| h.trim().to_ascii_lowercase()) else {
                        return Err("permissions.network hosts must be strings".into());
                    };
                    let ok = !host.is_empty()
                        && host
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'));
                    if !ok {
                        return Err(format!(
                            "permissions.network: `{host}` is not a host name (no scheme or path)"
                        ));
                    }
                    hosts.push(host);
                }
                if hosts.is_empty() {
                    Network::None
                } else {
                    Network::Hosts(hosts)
                }
            }
            Some(_) => {
                return Err(
                    "permissions.network must be true, false or a list of host names".into(),
                );
            }
        };
        for command in &raw.commands {
            check_command(command).map_err(|e| format!("permissions.commands: {e}"))?;
        }
        for event in &raw.hooks {
            if !HOOK_EVENTS.contains(&event.as_str()) {
                return Err(format!(
                    "permissions.hooks: `{event}` is not one of {}",
                    HOOK_EVENTS.join(", ")
                ));
            }
        }
        for name in &raw.secrets {
            let ok = !name.is_empty()
                && name.starts_with(|c: char| c.is_ascii_uppercase())
                && name
                    .chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
            if !ok {
                return Err(format!(
                    "permissions.secrets: `{name}` is not a variable name (A-Z, 0-9, _)"
                ));
            }
            if name.starts_with("OSCAR_") {
                return Err(format!(
                    "permissions.secrets: `{name}` is one of Oscar's own settings"
                ));
            }
        }
        Ok(Permissions {
            files,
            network,
            commands: raw.commands,
            hooks: raw.hooks,
            secrets: raw.secrets,
            dashboard: raw.dashboard,
        })
    }

    fn hook(raw: RawHook, permissions: &Permissions) -> Result<HookDef, String> {
        let event = raw.event.trim().to_string();
        if !HOOK_EVENTS.contains(&event.as_str()) {
            return Err(format!(
                "[[hooks]] event `{event}` is not one of {}",
                HOOK_EVENTS.join(", ")
            ));
        }
        if !permissions.hooks.contains(&event) {
            return Err(format!(
                "[[hooks]] on {event}, but permissions.hooks does not list {event}"
            ));
        }
        if !permissions.commands.contains(&raw.command) {
            return Err(format!(
                "[[hooks]] runs `{}`, which permissions.commands does not list",
                raw.command
            ));
        }
        let tool_event = TOOL_EVENTS.contains(&event.as_str());
        if !raw.tools.is_empty() && !tool_event {
            return Err(format!(
                "[[hooks]] `tools` applies to before_tool, after_tool and transform_tool_result, \
                 not {event}"
            ));
        }
        if let Some(t) = raw.timeout
            && !(1..=HOOK_MAX_TIMEOUT).contains(&t)
        {
            return Err(format!(
                "[[hooks]] timeout must be 1 to {HOOK_MAX_TIMEOUT} seconds"
            ));
        }
        let block_on_error = match raw.on_error.as_deref() {
            None | Some("continue") => false,
            Some("block") if BLOCKING_EVENTS.contains(&event.as_str()) => true,
            Some("block") => {
                return Err(format!(
                    "[[hooks]] on_error = \"block\" applies to before_tool and pre_llm_call, not \
                     {event}"
                ));
            }
            Some(other) => {
                return Err(format!(
                    "[[hooks]] on_error must be continue or block (got `{other}`)"
                ));
            }
        };
        if raw.args.iter().any(|a| a.contains('\0')) {
            return Err("[[hooks]] args must be text".into());
        }
        Ok(HookDef {
            event,
            command: raw.command,
            args: raw.args,
            tools: raw.tools,
            timeout: raw.timeout,
            block_on_error,
        })
    }

    fn server(raw: RawMcp, permissions: &Permissions) -> Result<McpDef, String> {
        let name = raw.name.trim().to_string();
        if !valid_name(&name, SERVER_NAME_MAX) {
            return Err(format!(
                "[[mcp]] name `{name}`: 1 to {SERVER_NAME_MAX} of a-z, 0-9 and '-'"
            ));
        }
        match (&raw.command, &raw.url) {
            (Some(command), None) => {
                if !permissions.commands.contains(command) {
                    return Err(format!(
                        "[[mcp]] `{name}` runs `{command}`, which permissions.commands does not \
                         list"
                    ));
                }
                if !raw.headers.is_empty() {
                    return Err(format!(
                        "[[mcp]] `{name}`: headers belong to remote servers (url)"
                    ));
                }
            }
            (None, Some(url)) => {
                let rest = url.strip_prefix("https://").ok_or_else(|| {
                    format!("[[mcp]] `{name}`: a remote server's url must be https://")
                })?;
                let host = rest
                    .split(['/', '?', '#'])
                    .next()
                    .unwrap_or("")
                    .rsplit('@')
                    .next()
                    .unwrap_or("")
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if host.is_empty() || !permissions.network.allows_host(&host) {
                    return Err(format!(
                        "[[mcp]] `{name}` connects to {host}, which permissions.network does not \
                         allow"
                    ));
                }
                if !raw.env.is_empty() || !raw.args.is_empty() {
                    return Err(format!(
                        "[[mcp]] `{name}`: env and args belong to local servers (command)"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "[[mcp]] `{name}` needs exactly one of `command` (a local server) or `url`"
                ));
            }
        }
        for value in raw
            .env
            .values()
            .chain(raw.headers.values())
            .chain(raw.args.iter())
            .chain(raw.url.iter())
        {
            for reference in references(value) {
                if !permissions.secrets.contains(&reference) {
                    return Err(format!(
                        "[[mcp]] `{name}` uses ${{{reference}}}, which permissions.secrets does \
                         not list"
                    ));
                }
            }
            if let Some(kind) = oscar_core::secret::looks_like_secret(value) {
                return Err(format!(
                    "[[mcp]] `{name}` holds what looks like a secret ({kind}); reference it as \
                     ${{NAME}} and list NAME in permissions.secrets"
                ));
            }
        }
        if let Some(t) = raw.timeout
            && !(1..=3600).contains(&t)
        {
            return Err(format!("[[mcp]] `{name}`: timeout must be 1 to 3600"));
        }
        Ok(McpDef {
            name,
            command: raw.command,
            args: raw.args,
            env: raw.env,
            url: raw.url,
            headers: raw.headers,
            timeout: raw.timeout,
        })
    }

    /// `word-tools` → `word_tools`.
    pub fn snake(&self) -> String {
        self.name.replace('-', "_")
    }

    /// The prefixes the plugin's tool names must start with.
    pub fn tool_prefixes(&self) -> Vec<String> {
        let mut out = vec![format!("plugin_{}_", self.snake())];
        if let Some(ns) = &self.namespace {
            out.push(format!("{ns}_"));
        }
        out
    }

    /// Whether a tool may be called `tool`: one of the prefixes and a
    /// non-empty rest.
    pub fn allows_tool_name(&self, tool: &str) -> bool {
        self.tool_prefixes()
            .iter()
            .any(|p| tool.len() > p.len() && tool.starts_with(p.as_str()))
    }

    /// The name Oscar gives the plugin's MCP server `server`.
    pub fn server_name(&self, server: &str) -> String {
        format!("plugin-{}-{server}", self.name)
    }

    /// Whether this Oscar is new enough, or the version it needs.
    pub fn needs_newer(&self, running: &str) -> Option<String> {
        let min = self.min_oscar.as_deref()?;
        match (parse_version(min), parse_version(running)) {
            (Some(need), Some(have)) if have < need => Some(min.to_string()),
            _ => None,
        }
    }
}

/// A plugin setting's value: one line of text, never a secret.
pub fn check_setting(key: &str, value: &str) -> Result<(), String> {
    if value.chars().count() > 2000 || value.chars().any(|c| c.is_control() && c != '\t') {
        return Err(format!(
            "`{key}`: a setting is one line of at most 2000 characters"
        ));
    }
    if let Some(kind) = oscar_core::secret::looks_like_secret(value) {
        return Err(format!(
            "`{key}` looks like a secret ({kind}); secrets never go in plugin settings"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
name = "word-tools"
version = "1.2.0"
description = "Count words."
author = "A. Author"
license = "MIT"
homepage = "https://example.org/word-tools"
min_oscar = "0.0.1"
namespace = "words"

[permissions]
files = "read"
network = ["api.example.org"]
commands = ["hooks/log.sh", "bin/server"]
hooks = ["turn_end"]
secrets = ["EXAMPLE_TOKEN"]

[[hooks]]
event = "turn_end"
command = "hooks/log.sh"

[[mcp]]
name = "notes"
command = "bin/server"
env = { NOTES_TOKEN = "${EXAMPLE_TOKEN}", MODE = "plain" }

[[mcp]]
name = "remote"
url = "https://api.example.org/mcp"
headers = { Authorization = "Bearer ${EXAMPLE_TOKEN}" }

[[commands]]
name = "wc"
description = "Count the words of a file"
prompt = "Count the words in {args}."

[config]
unit = "words"
limit = 10
"#;

    #[test]
    fn a_full_manifest_parses() {
        let m = Manifest::parse(FULL).unwrap();
        assert_eq!(m.name, "word-tools");
        assert_eq!(m.permissions.files, FileReach::Read);
        assert_eq!(
            m.permissions.network,
            Network::Hosts(vec!["api.example.org".into()])
        );
        assert_eq!(m.hooks.len(), 1);
        assert_eq!(m.mcp.len(), 2);
        assert_eq!(m.server_name("notes"), "plugin-word-tools-notes");
        assert_eq!(m.commands[0].expand(" a.txt "), "Count the words in a.txt.");
        assert_eq!(m.config["limit"], "10");
        assert!(m.allows_tool_name("plugin_word_tools_count"));
        assert!(m.allows_tool_name("words_count"));
        assert!(!m.allows_tool_name("bash"));
        assert!(!m.allows_tool_name("words_"));
        assert!(!m.allows_tool_name("plugin_other_count"));
        assert_eq!(m.needs_newer("0.0.1"), None);
        assert_eq!(m.needs_newer("0.0.0"), Some("0.0.1".into()));
    }

    fn with(extra: &str) -> Result<Manifest, String> {
        Manifest::parse(&format!(
            "name = \"p\"\nversion = \"1.0.0\"\ndescription = \"d\"\n{extra}"
        ))
    }

    #[test]
    fn undeclared_use_is_refused() {
        let hook_event = with(
            "[permissions]\ncommands = [\"x.sh\"]\n[[hooks]]\nevent = \"turn_end\"\ncommand = \"x.sh\"",
        );
        assert!(hook_event.unwrap_err().contains("permissions.hooks"));
        let program = with(
            "[permissions]\nhooks = [\"turn_end\"]\n[[hooks]]\nevent = \"turn_end\"\ncommand = \"x.sh\"",
        );
        assert!(program.unwrap_err().contains("permissions.commands"));
        let secret = with(
            "[permissions]\ncommands = [\"s\"]\n[[mcp]]\nname = \"a\"\ncommand = \"s\"\nenv = { T = \"${GITHUB_TOKEN}\" }",
        );
        assert!(secret.unwrap_err().contains("permissions.secrets"));
        let host = with(
            "[permissions]\nnetwork = [\"a.org\"]\n[[mcp]]\nname = \"a\"\nurl = \"https://b.org/mcp\"",
        );
        assert!(host.unwrap_err().contains("permissions.network"));
        let plain_http = with(
            "[permissions]\nnetwork = true\n[[mcp]]\nname = \"a\"\nurl = \"http://b.org/mcp\"",
        );
        assert!(plain_http.unwrap_err().contains("https"));
        let literal_key = with(
            "[permissions]\ncommands = [\"s\"]\n[[mcp]]\nname = \"a\"\ncommand = \"s\"\nenv = { T = \"sk-abcdefghijklmnopqrstuvwxyz123456\" }",
        );
        assert!(literal_key.unwrap_err().contains("secret"));
    }

    #[test]
    fn names_namespaces_and_typos() {
        assert!(
            with("namespace = \"bash\"")
                .unwrap_err()
                .contains("reserved")
        );
        assert!(
            with("namespace = \"mcp\"")
                .unwrap_err()
                .contains("reserved")
        );
        assert!(with("namespace = \"Bad\"").is_err());
        assert!(
            with("permisions = {}")
                .unwrap_err()
                .contains("unknown field")
        );
        assert!(
            Manifest::parse("name = \"Bad_Name\"\nversion = \"1.0.0\"\ndescription = \"d\"")
                .is_err()
        );
        assert!(Manifest::parse("name = \"p\"\nversion = \"one\"\ndescription = \"d\"").is_err());
        assert!(
            with("[config]\napi_key = \"x\"")
                .unwrap_err()
                .contains("secret")
        );
        assert!(with("[[commands]]\nname = \"x\"\nprompt = \"\"").is_err());
        assert!(
            with("[permissions]\ncommands = [\"../escape.sh\"]")
                .unwrap_err()
                .contains("escapes")
        );
        assert!(with("[permissions]\ncommands = [\"rm -rf\"]").is_err());
    }

    #[test]
    fn permission_digests_and_additions() {
        let a = Manifest::parse(FULL).unwrap().permissions;
        let mut b = a.clone();
        assert_eq!(a.digest(), b.digest());
        b.commands.reverse();
        assert_eq!(a.digest(), b.digest(), "order does not matter");
        b.files = FileReach::Write;
        b.hooks.push("before_tool".into());
        assert_ne!(a.digest(), b.digest());
        let added = b.added_since(&a);
        assert!(
            added.iter().any(|l| l.contains("read → write")),
            "{added:?}"
        );
        assert!(added.iter().any(|l| l.contains("before_tool")), "{added:?}");
        assert!(a.added_since(&b).is_empty(), "narrower is not an addition");
    }

    #[test]
    fn exec_commands_and_dashboard_pages_are_declared() {
        let m = with(
            "[permissions]\ncommands = [\"bin/report\"]\ndashboard = true\n\
             [[commands]]\nname = \"report\"\ntype = \"exec\"\ncommand = \"bin/report\"\n\
             args = [\"--for\", \"{args}\"]\ntimeout = 30\n\
             [[pages]]\ntitle = \"Report\"\nfile = \"index.html\"",
        )
        .unwrap();
        let c = &m.commands[0];
        assert_eq!(c.kind, CommandKind::Exec);
        assert_eq!(c.exec_args(" a b; rm x "), vec!["--for", "a b; rm x"]);
        assert_eq!(c.exec_args(""), vec!["--for"]);
        assert_eq!(m.pages[0].file, "index.html");
        assert!(m.permissions.dashboard);
        assert!(
            m.permissions
                .lines()
                .iter()
                .any(|l| l.contains("dashboard"))
        );
        // Undeclared programs and pages without the permission are refused.
        assert!(
            with("[[commands]]\nname = \"x\"\ntype = \"exec\"\ncommand = \"rm\"")
                .unwrap_err()
                .contains("permissions.commands")
        );
        assert!(
            with("[[pages]]\ntitle = \"P\"\nfile = \"p.html\"")
                .unwrap_err()
                .contains("permissions.dashboard")
        );
        assert!(
            with("[permissions]\ndashboard = true\n[[pages]]\ntitle = \"P\"\nfile = \"../x.html\"")
                .is_err()
        );
        assert!(
            with("[permissions]\ndashboard = true\n[[pages]]\ntitle = \"P\"\nfile = \"x.js\"")
                .is_err()
        );
        assert!(with("[[commands]]\nname = \"x\"\ntype = \"shell\"\nprompt = \"p\"").is_err());
        assert!(with("[[commands]]\nname = \"x\"\nprompt = \"p\"\ncommand = \"y\"").is_err());
    }

    #[test]
    fn the_dashboard_permission_leaves_older_digests_alone() {
        let a = Manifest::parse(FULL).unwrap().permissions;
        assert!(!a.dashboard);
        let mut b = a.clone();
        b.dashboard = true;
        assert_ne!(a.digest(), b.digest());
        assert!(b.added_since(&a).iter().any(|l| l.contains("dashboard")));
        // The digest of a plugin without dashboard pages is what it was
        // before the permission existed.
        let text = "files=read\nnetwork=hosts:api.example.org\ncommands=bin/server\u{1f}hooks/log.sh\nhooks=turn_end\nsecrets=EXAMPLE_TOKEN";
        use sha2::Digest;
        let expected: String = sha2::Sha256::digest(text.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(a.digest(), format!("sha256:{expected}"));
    }

    #[test]
    fn versions_and_secret_names() {
        assert_eq!(parse_version("1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("v0.4"), Some((0, 4, 0)));
        assert_eq!(parse_version("1.2.3-beta.1"), Some((1, 2, 3)));
        assert_eq!(parse_version("x"), None);
        assert!(secret_name("api_key") && secret_name("GITHUB_TOKEN"));
        assert!(!secret_name("unit") && !secret_name("keyboard"));
    }
}

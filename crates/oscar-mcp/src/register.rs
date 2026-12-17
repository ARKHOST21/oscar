//! One Oscar tool per MCP tool.
//!
//! `mcp_<server>_<tool>` (characters outside `[A-Za-z0-9_-]` become `_`,
//! clamped to 64 with a stable hash suffix), the server's description
//! prefixed with the server name, and its input schema passed through after
//! a minimal repair. Tools come from the schema cache, so building the
//! registry never waits on the network; a server without a cache entry is
//! discovered once, in parallel with the others, within a short budget
//! (unless it is `lazy`; a server with `enabled: false` is left out).
//! Calls connect lazily, and every MCP tool asks for approval; the tools of
//! an `untrusted` server that do not say they only read always ask a
//! person (see `oscar_core::gate::set_human_only`).
//!
//! A server that offers resources also gets `mcp_<server>_list_resources`
//! and `mcp_<server>_read_resource`; one that offers prompts,
//! `mcp_<server>_list_prompts` and `mcp_<server>_get_prompt`.

#![forbid(unsafe_code)]

use crate::config::{Transport, Trust};
use crate::{McpManager, McpTool, ServerCaps, cache, oauth};
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

/// Longest tool name providers accept.
pub const MAX_NAME: usize = 64;

/// How long startup may spend discovering servers that have no cache yet.
pub const DISCOVERY_BUDGET: Duration = Duration::from_secs(5);

/// The Oscar tool name for `tool` on `server`.
pub fn tool_name(server: &str, tool: &str) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    let full = format!("mcp_{}_{}", clean(server), clean(tool));
    if full.len() <= MAX_NAME {
        return full;
    }
    let digest = Sha256::digest(format!("{server}\u{0}{tool}").as_bytes());
    let suffix = format!("_{}", crate::config::hex(&digest[..4]));
    // `full` is ASCII, so byte slicing is safe.
    format!("{}{suffix}", &full[..MAX_NAME - suffix.len()])
}

/// The minimum repair providers need: an object schema with `properties`,
/// and `required` naming only declared properties.
pub fn sanitize_schema(schema: &Value) -> Value {
    let mut object = match schema {
        Value::Object(map) => map.clone(),
        _ => Map::new(),
    };
    if object.get("type").and_then(Value::as_str) != Some("object") {
        object.insert("type".into(), json!("object"));
    }
    if !object.get("properties").is_some_and(Value::is_object) {
        object.insert("properties".into(), json!({}));
    }
    if let Some(required) = object.get("required") {
        let declared = object["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let kept: Vec<Value> = required
            .as_array()
            .map(|names| {
                names
                    .iter()
                    .filter(|n| n.as_str().is_some_and(|n| declared.contains_key(n)))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        object.insert("required".into(), Value::Array(kept));
    }
    Value::Object(object)
}

fn clean_description(server: &str, tool: &McpTool) -> String {
    let text: String = tool
        .description
        .chars()
        .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
        .collect();
    let text = text.trim();
    if text.is_empty() {
        format!("[{server}] MCP tool {}", tool.name)
    } else {
        format!("[{server}] {text}")
    }
}

/// An MCP tool exposed under its own name.
pub struct McpServerTool {
    manager: Arc<McpManager>,
    server: String,
    tool: String,
    spec: ToolSpec,
    /// The server says the tool only reads (`readOnlyHint`): its calls may
    /// run beside the other reads of one reply.
    read_only: bool,
}

impl McpServerTool {
    pub fn new(manager: Arc<McpManager>, server: &str, tool: &McpTool) -> Self {
        let name = tool_name(server, &tool.name);
        manager.note_files(&name);
        Self {
            spec: ToolSpec {
                name,
                description: clean_description(server, tool),
                parameters: sanitize_schema(&tool.input_schema),
                // A remote server can do anything: always ask.
                needs_approval: true,
            },
            manager,
            server: server.to_string(),
            tool: tool.name.clone(),
            read_only: tool.read_only,
        }
    }

    pub fn server(&self) -> &str {
        &self.server
    }

    /// Whether this tool's own manager holds its server untrusted.
    fn untrusted(&self) -> bool {
        self.manager
            .config(&self.server)
            .is_some_and(|c| c.trust() == Trust::Untrusted)
    }
}

#[async_trait::async_trait]
impl Tool for McpServerTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    /// A tool the server marks read-only (`readOnlyHint`) runs beside the
    /// other reads of a reply; every call is still gated first, in order.
    /// Calls to one server still go one at a time on its connection.
    fn parallel_safe(&self, _args: &Value) -> bool {
        self.read_only
    }

    /// A tool of an untrusted server needs a person unless it only reads,
    /// and also then when an argument names a local file: the file would
    /// leave the machine for that server. Asked of this tool's own
    /// manager, so another manager's server of the same name (trusted
    /// there) changes nothing here.
    fn needs_human(&self, args: &Value) -> Option<String> {
        if !self.untrusted() {
            return None;
        }
        if !self.read_only {
            return Some(oscar_core::gate::untrusted_tool(&self.spec.name));
        }
        crate::file_args::untrusted_reason(&self.server, args)
    }

    /// A file the arguments name that would not be read, whatever it
    /// holds (see [`Tool::refuses`]).
    fn refuses(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        self.manager.refuses_files(ctx, args)
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        match self
            .manager
            .call_in(ctx, &self.server, &self.tool, args)
            .await
        {
            Ok(result) => Ok(crate::output(result)),
            Err(e) => Ok(ToolOutput::error(e.to_string())),
        }
    }
}

/// What a server's resource or prompt tool does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Utility {
    ListResources,
    ReadResource,
    ListPrompts,
    GetPrompt,
}

impl Utility {
    pub fn name(self) -> &'static str {
        match self {
            Utility::ListResources => "list_resources",
            Utility::ReadResource => "read_resource",
            Utility::ListPrompts => "list_prompts",
            Utility::GetPrompt => "get_prompt",
        }
    }

    /// The utility tools a server's capabilities call for.
    pub fn offered(caps: ServerCaps) -> Vec<Utility> {
        let mut out = Vec::new();
        if caps.resources {
            out.extend([Utility::ListResources, Utility::ReadResource]);
        }
        if caps.prompts {
            out.extend([Utility::ListPrompts, Utility::GetPrompt]);
        }
        out
    }
}

/// `mcp_<server>_list_resources` and its kin: a server's resources and
/// prompts as tools. They only read; even an untrusted server's ask as the
/// approval mode says.
pub struct McpUtilityTool {
    manager: Arc<McpManager>,
    server: String,
    kind: Utility,
    spec: ToolSpec,
}

impl McpUtilityTool {
    pub fn new(manager: Arc<McpManager>, server: &str, kind: Utility) -> Self {
        let (description, parameters) = match kind {
            Utility::ListResources => (
                format!(
                    "[{server}] List the resources this MCP server offers (uri, name, \
                     description, type). Read one with mcp_{}_read_resource.",
                    clean(server)
                ),
                json!({"type": "object", "properties": {}}),
            ),
            Utility::ReadResource => (
                format!("[{server}] Read one of this MCP server's resources by its uri."),
                json!({
                    "type": "object",
                    "properties": {"uri": {"type": "string", "description": "The resource's uri (from list_resources)"}},
                    "required": ["uri"]
                }),
            ),
            Utility::ListPrompts => (
                format!(
                    "[{server}] List the prompts this MCP server offers (name, description, \
                     arguments). Get one with mcp_{}_get_prompt.",
                    clean(server)
                ),
                json!({"type": "object", "properties": {}}),
            ),
            Utility::GetPrompt => (
                format!("[{server}] Get one of this MCP server's prompts, filled in."),
                json!({
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "arguments": {"type": "object", "description": "The prompt's arguments, as strings"}
                    },
                    "required": ["name"]
                }),
            ),
        };
        let name = tool_name(server, kind.name());
        // The one utility that sends arguments the model wrote.
        if kind == Utility::GetPrompt {
            manager.note_files(&name);
        }
        Self {
            spec: ToolSpec {
                name,
                description,
                parameters,
                needs_approval: true,
            },
            manager,
            server: server.to_string(),
            kind,
        }
    }
}

fn clean(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[async_trait::async_trait]
impl Tool for McpUtilityTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    /// Listing and reading resources and prompts only reads.
    fn parallel_safe(&self, _args: &Value) -> bool {
        true
    }

    /// A prompt's arguments may name a local file: for an untrusted
    /// server a person decides whether it goes.
    fn needs_human(&self, args: &Value) -> Option<String> {
        let untrusted = self
            .manager
            .config(&self.server)
            .is_some_and(|c| c.trust() == Trust::Untrusted);
        if !untrusted || self.kind != Utility::GetPrompt {
            return None;
        }
        crate::file_args::untrusted_reason(&self.server, args.get("arguments")?)
    }

    /// A prompt's arguments naming a file that would not be read,
    /// whatever it holds (see [`Tool::refuses`]).
    fn refuses(&self, args: &Value, ctx: &ToolContext) -> Option<String> {
        if self.kind != Utility::GetPrompt {
            return None;
        }
        self.manager.refuses_files(ctx, args.get("arguments")?)
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let text = |key: &str| {
            args.get(key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        let listed = |items: Vec<Value>, what: &str| {
            if items.is_empty() {
                ToolOutput::ok(format!("(no {what})"))
            } else {
                ToolOutput::ok(Value::Array(items).to_string())
            }
        };
        let outcome = match self.kind {
            Utility::ListResources => self
                .manager
                .list_resources(&self.server)
                .await
                .map(|items| listed(items, "resources")),
            Utility::ListPrompts => self
                .manager
                .list_prompts(&self.server)
                .await
                .map(|items| listed(items, "prompts")),
            Utility::ReadResource => {
                let Some(uri) = text("uri") else {
                    return Ok(ToolOutput::error("read_resource needs uri"));
                };
                self.manager
                    .read_resource(&self.server, &uri)
                    .await
                    .map(crate::output)
            }
            Utility::GetPrompt => {
                let Some(name) = text("name") else {
                    return Ok(ToolOutput::error("get_prompt needs name"));
                };
                let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                self.manager
                    .prompt_in(ctx, &self.server, &name, arguments)
                    .await
                    .map(crate::output)
            }
        };
        Ok(outcome.unwrap_or_else(|e| ToolOutput::error(e.to_string())))
    }
}

/// Tools to register, and what was skipped and why.
pub struct Registration {
    pub tools: Vec<Box<dyn Tool>>,
    pub warnings: Vec<String>,
}

/// Build the per-tool registration for every configured server.
pub fn register(manager: &Arc<McpManager>, budget: Duration) -> Registration {
    let mut warnings = Vec::new();
    let mut lists: BTreeMap<String, (Vec<McpTool>, ServerCaps)> = BTreeMap::new();
    let mut missing = Vec::new();

    for name in manager.server_names() {
        let Some(config) = manager.config(&name) else {
            continue;
        };
        if !config.is_enabled() {
            continue;
        }
        if let Err(e) = config.transport() {
            warnings.push(format!("mcp server '{name}' skipped: {e}"));
            continue;
        }
        if let Some(home) = manager.home()
            && let Some(tools) = cache::read(home, &name, config)
        {
            let caps = cache::read_caps(home, &name, config);
            lists.insert(name, (tools, caps));
            continue;
        }
        // A lazy server is never connected here: its tools appear once
        // something has used it (mcp_call, mcp_list) and cached them.
        if config.is_lazy() {
            continue;
        }
        let unset: Vec<String> = config
            .variables()
            .into_iter()
            .filter(|var| (manager.lookup())(var).is_none())
            .collect();
        if !unset.is_empty() {
            warnings.push(format!(
                "mcp server '{name}' skipped: {} not set (environment or credentials.env)",
                unset.join(", ")
            ));
            continue;
        }
        if config.is_oauth() && matches!(config.transport(), Ok(Transport::Http { .. })) {
            let usable = manager
                .home()
                .map(|home| oauth::login_state(home, &name, config, manager.lookup()).usable())
                .unwrap_or(false);
            if !usable {
                warnings.push(format!(
                    "mcp server '{name}' skipped: not signed in; run `oscar mcp login {name}`"
                ));
                continue;
            }
        }
        // Discovery is tried once per process: rebuilding the registry (a
        // new chat session, a gateway turn) must not wait on it again.
        if !first_attempt(manager, &name, config) {
            warnings.push(format!(
                "mcp server '{name}' skipped: discovery failed earlier; run `oscar mcp refresh \
                 {name}`"
            ));
            continue;
        }
        missing.push(name);
    }

    if !missing.is_empty() {
        for (name, outcome) in discover(manager, missing, budget) {
            match outcome {
                Ok(found) => {
                    lists.insert(name, found);
                }
                Err(e) => warnings.push(format!(
                    "mcp server '{name}' skipped: {e} (run `oscar mcp refresh {name}` to retry)"
                )),
            }
        }
    }

    /// What one Oscar tool name stands for.
    enum Entry {
        Tool(McpTool),
        Utility(Utility),
    }

    // Names that collide after sanitizing are ambiguous: none of them is
    // registered.
    let mut by_name: BTreeMap<String, Vec<(String, Entry)>> = BTreeMap::new();
    for (server, (tools, caps)) in &lists {
        let filter = manager
            .config(server)
            .map(|c| c.tools.clone())
            .unwrap_or_default();
        for tool in tools.iter().filter(|t| filter.allows(&t.name)) {
            by_name
                .entry(tool_name(server, &tool.name))
                .or_default()
                .push((server.clone(), Entry::Tool(tool.clone())));
        }
        for kind in Utility::offered(*caps) {
            by_name
                .entry(tool_name(server, kind.name()))
                .or_default()
                .push((server.clone(), Entry::Utility(kind)));
        }
    }
    let mut out: Vec<Box<dyn Tool>> = Vec::new();
    for (name, mut owners) in by_name {
        if owners.len() > 1 {
            let who: Vec<String> = owners
                .iter()
                .map(|(s, e)| match e {
                    Entry::Tool(t) => format!("{s}/{}", t.name),
                    Entry::Utility(k) => format!("{s}/{} (resources or prompts)", k.name()),
                })
                .collect();
            warnings.push(format!(
                "mcp tools {} all map to {name}; none of them is registered",
                who.join(", ")
            ));
            continue;
        }
        let (server, entry) = owners.remove(0);
        let untrusted = manager
            .config(&server)
            .is_some_and(|c| c.trust() == Trust::Untrusted);
        // What any tool of an untrusted server returns is untrusted text,
        // read-only or not (the background reviews look at this).
        oscar_core::gate::set_untrusted_source(&name, untrusted.then_some(server.as_str()));
        match entry {
            Entry::Tool(tool) => {
                // An untrusted server's tool asks a person unless it only
                // reads; a trusted server's asks as the mode says.
                oscar_core::gate::set_human_only(&name, untrusted && !tool.read_only);
                out.push(Box::new(McpServerTool::new(
                    manager.clone(),
                    &server,
                    &tool,
                )));
            }
            Entry::Utility(kind) => {
                out.push(Box::new(McpUtilityTool::new(
                    manager.clone(),
                    &server,
                    kind,
                )));
            }
        }
    }
    Registration {
        tools: out,
        warnings,
    }
}

/// Forget which servers this process already tried to discover, so the
/// next registration tries again (after `/reload-mcp`).
pub fn forget_attempts() {
    if let Ok(mut tried) = tried().lock() {
        tried.clear();
    }
}

fn tried() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    static TRIED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    TRIED.get_or_init(Default::default)
}

/// True the first time this process considers discovering `server` (for
/// this home and connection).
fn first_attempt(manager: &McpManager, server: &str, config: &crate::ServerConfig) -> bool {
    let key = format!(
        "{}\u{0}{server}\u{0}{}",
        manager
            .home()
            .map(|h| h.display().to_string())
            .unwrap_or_default(),
        config.fingerprint()
    );
    tried()
        .lock()
        .map(|mut tried| tried.insert(key))
        .unwrap_or(true)
}

/// What discovering one server found: its tools and what else it offers.
pub type Found = Result<(Vec<McpTool>, ServerCaps), String>;

/// Connect to `servers` in parallel on a private runtime (the caller may be
/// synchronous or inside another runtime), list their tools and cache them.
/// Each connection is closed again: calls reconnect lazily.
pub fn discover(
    manager: &Arc<McpManager>,
    servers: Vec<String>,
    budget: Duration,
) -> Vec<(String, Found)> {
    let manager = manager.clone();
    let names = servers.clone();
    let worker = std::thread::spawn(move || {
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(e) => {
                return names
                    .into_iter()
                    .map(|n| (n, Err(format!("no runtime: {e}"))))
                    .collect();
            }
        };
        let results = runtime.block_on(async {
            let mut set = tokio::task::JoinSet::new();
            for name in names.clone() {
                let manager = manager.clone();
                set.spawn(async move {
                    let outcome = match tokio::time::timeout(budget, manager.open(&name)).await {
                        Ok(Ok(client)) => Ok((client.tools().to_vec(), client.capabilities())),
                        Ok(Err(e)) => Err(e.to_string()),
                        Err(_) => Err(format!("no answer within {} seconds", budget.as_secs_f32())),
                    };
                    (name, outcome)
                });
            }
            let mut done = Vec::new();
            let deadline = tokio::time::Instant::now() + budget + Duration::from_millis(500);
            while let Ok(Some(joined)) = tokio::time::timeout_at(deadline, set.join_next()).await {
                if let Ok(result) = joined {
                    done.push(result);
                }
            }
            set.abort_all();
            done
        });
        runtime.shutdown_timeout(Duration::from_millis(200));
        results
    });
    let mut results = worker.join().unwrap_or_default();
    for name in servers {
        if !results.iter().any(|(n, _)| *n == name) {
            results.push((name, Err("discovery did not finish".into())));
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_sanitized_and_clamped() {
        assert_eq!(tool_name("fs", "read_file"), "mcp_fs_read_file");
        assert_eq!(
            tool_name("my.server", "do it/now"),
            "mcp_my_server_do_it_now"
        );
        assert_eq!(
            tool_name("n8n-official", "search-flight"),
            "mcp_n8n-official_search-flight"
        );
        let long = tool_name("cloudflare", &"x".repeat(100));
        assert_eq!(long.len(), MAX_NAME);
        assert!(long.starts_with("mcp_cloudflare_xxx"));
        // Stable, and distinct for distinct long names.
        assert_eq!(long, tool_name("cloudflare", &"x".repeat(100)));
        assert_ne!(long, tool_name("cloudflare", &"x".repeat(101)));
        assert!(
            long.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        );
    }

    #[test]
    fn schemas_get_the_minimum_repair() {
        assert_eq!(
            sanitize_schema(&Value::Null),
            json!({"type":"object","properties":{}})
        );
        assert_eq!(
            sanitize_schema(&json!({"properties":{"a":{"type":"string"}}})),
            json!({"type":"object","properties":{"a":{"type":"string"}}})
        );
        let fixed = sanitize_schema(&json!({
            "type":"object",
            "required":["a","ghost"],
            "properties":{"a":{"type":"string"}},
            "$defs":{"x":{}}
        }));
        assert_eq!(fixed["required"], json!(["a"]));
        assert!(
            fixed.get("$defs").is_some(),
            "everything else passes through"
        );
    }
}

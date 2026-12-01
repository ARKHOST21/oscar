//! `oscar mcp …`: the server catalog, editing mcp.json, OAuth sign-in and
//! the tool cache; plus the registry and `doctor` hooks for MCP servers.
//!
//! Sign-in only ever happens here, in `oscar mcp login`, with a human at the
//! terminal. Chat turns and the Matrix gateway use saved tokens and, without
//! one, tell the user to run the login.

#![forbid(unsafe_code)]

use anyhow::{Context, Result, anyhow, bail};
use clap::{Subcommand, ValueEnum};
use oscar_mcp::cache::{self, CacheState};
use oscar_mcp::oauth::{self, Flow, LoginOptions, LoginState, Notice};
use oscar_mcp::{
    AuthKind, McpCallTool, McpConfig, McpListTool, McpManager, ServerConfig, Transport, catalog,
    config::check_name, register,
};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

#[derive(Subcommand)]
pub enum McpCmd {
    /// Browse the built-in catalog of remote MCP servers.
    Catalog {
        /// Only entries whose name, description or URL contains this.
        search: Option<String>,
    },
    /// Add a server from the catalog, or a custom one with --url or --command.
    Add {
        name: String,
        /// A remote (Streamable HTTP) server's endpoint.
        #[arg(long, conflicts_with = "command")]
        url: Option<String>,
        /// A local server's program; its arguments follow `--`.
        #[arg(long)]
        command: Option<String>,
        /// Arguments for --command.
        #[arg(last = true)]
        args: Vec<String>,
        /// A request header for --url, NAME=VALUE (VALUE may use ${VAR}).
        #[arg(long = "header", value_name = "NAME=VALUE")]
        headers: Vec<String>,
        /// An environment variable for --command, NAME=VALUE.
        #[arg(long = "env", value_name = "NAME=VALUE")]
        env: Vec<String>,
        /// How a --url server signs in.
        #[arg(long, value_enum)]
        auth: Option<AuthArg>,
        /// Seconds a request or tool call may take (default 120).
        #[arg(long)]
        timeout: Option<u64>,
        /// `untrusted`: its tools that do not say they only read always ask
        /// a person, even in auto mode (default: trusted).
        #[arg(long)]
        trust: Option<String>,
        /// The folder a --command server runs in.
        #[arg(long)]
        cwd: Option<String>,
        /// Never start it at Oscar's start, only on first use.
        #[arg(long)]
        lazy: bool,
        /// Replace an existing entry with the same name.
        #[arg(long)]
        force: bool,
    },
    /// Remove a server, its tool cache and its saved sign-in.
    Remove { name: String },
    /// Turn a server on (one added off, e.g. by `oscar import`); its trust
    /// stays as it is.
    Enable { name: String },
    /// Turn a server off without removing it.
    Disable { name: String },
    /// Vouch for a server (e.g. one `oscar import` brought in untrusted):
    /// its tools then ask as any other tool, by your approval mode, and
    /// its `${NAME}` references may read any variable.
    Trust { name: String },
    /// Mark a server untrusted: its tools that do not say they only read
    /// ask a person every time, and it reads only `MCP_<SERVER>_*`.
    Untrust { name: String },
    /// Configured servers and their state.
    List,
    /// Sign in to a server that uses OAuth.
    Login {
        name: String,
        /// Use the device flow (a code to enter on any device).
        #[arg(long, conflicts_with = "browser")]
        device: bool,
        /// Use the browser flow even on a machine without a display.
        #[arg(long)]
        browser: bool,
    },
    /// Delete a server's saved sign-in.
    Logout { name: String },
    /// Connect and re-read tool lists into the cache (every server, or one).
    Refresh { name: Option<String> },
    /// Serve Oscar's sessions to other MCP clients on stdin/stdout: list,
    /// search and read them, or send a prompt (run under the approval
    /// rules, nobody asked; with approvals `ask` prompts are refused).
    Serve,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum AuthArg {
    None,
    Oauth,
}

/// `${NAME}` lookup for mcp.json: environment, then credentials.env (then
/// config.toml), as for every other connector.
pub fn lookup(home: &Path) -> oscar_mcp::Lookup {
    let lookup = Arc::new(crate::connectors::Lookup::load(home));
    Arc::new(move |name| lookup.get(name))
}

/// mcp.json with the enabled plugins' servers (a server of the same name in
/// mcp.json is the user's and wins).
fn merged_config(home: &Path) -> Result<McpConfig, oscar_mcp::McpError> {
    McpConfig::load(&McpConfig::path(home)).map(|mut config| {
        let (servers, warnings) = crate::plugins::mcp_servers(home, &lookup(home));
        for warning in warnings {
            tracing::warn!("{warning}");
        }
        for (name, server) in servers {
            if config.servers.contains_key(&name) {
                tracing::warn!("mcp.json already has a server {name}; the plugin's is left out");
                continue;
            }
            config.servers.insert(name, server);
        }
        config
    })
}

/// The manager for `config`: Oscar's home and secrets, the profile's name
/// (identity headers) and the model for servers allowed to sample.
fn manager_for(cfg: &crate::Cfg, config: McpConfig) -> McpManager {
    let sampler = Sampler {
        cfg: cfg.clone(),
        sampling: config
            .servers
            .iter()
            .filter_map(|(name, s)| s.sampling.clone().map(|v| (name.clone(), v)))
            .collect(),
    };
    McpManager::from_config(config)
        .with_home(&cfg.home)
        .with_lookup(lookup(&cfg.home))
        .with_handler(Arc::new(sampler))
        .with_profile(crate::profile_cmd::profile_of(&cfg.home).unwrap_or_else(|| "default".into()))
        // A file an argument names is read as `read_file` would read it.
        .with_files(Arc::new(oscar_tools::ArgFiles))
}

/// Add the MCP tools to `registry`: one tool per server tool (from the
/// cache), the resource and prompt tools of servers that offer them, plus
/// `mcp_list` and `mcp_call`.
pub(crate) fn register_tools(
    mut registry: oscar_core::tool::Registry,
    cfg: &crate::Cfg,
) -> oscar_core::tool::Registry {
    // `--safe-mode`: no MCP servers.
    if crate::overrides::safe_mode() {
        return registry;
    }
    match merged_config(&cfg.home) {
        Ok(config) if !config.servers.is_empty() => {
            let manager = Arc::new(manager_for(cfg, config));
            let registration = register::register(&manager, register::DISCOVERY_BUDGET);
            for warning in &registration.warnings {
                tracing::warn!("{warning}");
            }
            for tool in registration.tools {
                registry = registry.with_boxed(tool);
            }
            registry
                .with(McpListTool::new(manager.clone()))
                .with(McpCallTool::new(manager))
        }
        Ok(_) => registry,
        Err(e) => {
            eprintln!("[mcp] config ignored: {e}");
            registry
        }
    }
}

/// Answers servers that may use Oscar's model (`sampling.enabled`): one
/// completion, without tools, on the main model or the server's own
/// `sampling.model`, at most `sampling.max_tokens` (default 1024) long.
/// Questions to the user (elicitation) are asked as a form in the terminal
/// chats (see `mcp_elicit`) and declined everywhere else; a question not
/// answered reaches the model with the call's result, and it can ask the
/// user (clarify).
struct Sampler {
    cfg: crate::Cfg,
    sampling: std::collections::BTreeMap<String, oscar_mcp::SamplingSettings>,
}

/// The text of a sampling message's content (a block or a list of them).
fn sampled_text(content: &Value) -> String {
    let blocks: Vec<&Value> = match content {
        Value::Array(items) => items.iter().collect(),
        other => vec![other],
    };
    blocks
        .iter()
        .filter_map(|b| match b.get("type").and_then(Value::as_str) {
            Some("text") | None => b.get("text").and_then(Value::as_str).map(String::from),
            Some(other) => Some(format!("[{other} content left out]")),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[async_trait::async_trait]
impl oscar_mcp::ClientHandler for Sampler {
    async fn elicit(&self, server: &str, params: &Value) -> Value {
        crate::mcp_elicit::elicit(server, params).await
    }

    async fn sample(&self, server: &str, params: &Value) -> Result<Value, String> {
        let settings = self.sampling.get(server).cloned().unwrap_or_default();
        if !settings.enabled {
            return Err("sampling is not enabled for this server".into());
        }
        let (provider, model) = match settings.model.as_deref() {
            Some(spec) => {
                let resolved = crate::cron_cmd::settings_for(&self.cfg, spec)?;
                let (provider, model) = resolved.build()?;
                (Arc::<dyn oscar_core::Provider>::from(provider), model)
            }
            None => self.cfg.provider().map_err(|e| e.to_string())?,
        };
        let cap = settings.max_tokens.unwrap_or(1024).clamp(16, 8192);
        let asked = params
            .get("maxTokens")
            .and_then(Value::as_u64)
            .map(|n| n.min(u64::from(cap)) as u32)
            .unwrap_or(cap)
            .max(16);
        let mut messages = Vec::new();
        if let Some(system) = params.get("systemPrompt").and_then(Value::as_str) {
            messages.push(oscar_core::Message::system(oscar_core::redact(system)));
        }
        for message in params
            .get("messages")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let text = oscar_core::redact(&sampled_text(
                message.get("content").unwrap_or(&Value::Null),
            ));
            messages.push(match message.get("role").and_then(Value::as_str) {
                Some("assistant") => oscar_core::Message::assistant(text, Vec::new()),
                _ => oscar_core::Message::user(text),
            });
        }
        if !messages
            .iter()
            .any(|m| matches!(m.role, oscar_core::Role::User))
        {
            return Err("the request has no user message".into());
        }
        let mut request = oscar_core::CompletionRequest::new(model.clone(), messages);
        request.max_tokens = asked;
        request.no_tools = true;
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel::<oscar_core::Delta>();
        let completion = provider
            .complete(request, tx)
            .await
            .map_err(|e| oscar_core::redact(&e.to_string()))?;
        tracing::info!(server, "mcp sampling answered with {model}");
        Ok(serde_json::json!({
            "role": "assistant",
            "content": {"type": "text", "text": completion.message.content},
            "model": model,
            "stopReason": "endTurn",
        }))
    }
}

/// `/reload-mcp` and `!reload-mcp`: read mcp.json again, reconnect every
/// server that is on, list and cache its tools, and say what changed. The
/// next turn's tools are the new ones (chats build their tools per turn).
pub(crate) fn reload(cfg: &crate::Cfg) -> String {
    let home = &cfg.home;
    let config = match merged_config(home) {
        Ok(c) => c,
        Err(e) => return format!("mcp.json could not be read: {e}"),
    };
    // Cached tools that belong to servers no longer configured go.
    let mut removed = Vec::new();
    if let Ok(entries) = std::fs::read_dir(cache::dir(home)) {
        for entry in entries.flatten() {
            let file = entry.file_name().to_string_lossy().to_string();
            let Some(stem) = file.strip_suffix(".json") else {
                continue;
            };
            let known = config
                .servers
                .keys()
                .any(|name| oscar_mcp::config::file_stem(name) == stem);
            if !known && std::fs::remove_file(entry.path()).is_ok() {
                removed.push(stem.to_string());
            }
        }
    }
    if config.servers.is_empty() {
        let mut text = "No MCP servers are configured (mcp.json).".to_string();
        if !removed.is_empty() {
            text.push_str(&format!(" Forgot the tools of {}.", removed.join(", ")));
        }
        return text;
    }
    let before: std::collections::BTreeMap<String, usize> = config
        .servers
        .iter()
        .filter_map(|(name, server)| match cache::state(home, name, server) {
            CacheState::Fresh(n) => Some((name.clone(), n)),
            _ => None,
        })
        .collect();
    let off: Vec<String> = config
        .servers
        .iter()
        .filter(|(_, s)| !s.is_enabled())
        .map(|(n, _)| n.clone())
        .collect();
    let names: Vec<String> = config
        .servers
        .iter()
        .filter(|(_, s)| s.is_enabled())
        .map(|(n, _)| n.clone())
        .collect();
    register::forget_attempts();
    let manager = Arc::new(manager_for(cfg, config));
    let mut lines = vec!["MCP servers reloaded:".to_string()];
    let mut found = register::discover(&manager, names, Duration::from_secs(15));
    found.sort_by(|a, b| a.0.cmp(&b.0));
    for (name, outcome) in found {
        lines.push(match outcome {
            Ok((tools, _)) => match before.get(&name) {
                None => format!("• added {name} ({} tools)", tools.len()),
                Some(n) if *n != tools.len() => {
                    format!("• reconnected {name} ({n} → {} tools)", tools.len())
                }
                Some(_) => format!("• reconnected {name} ({} tools)", tools.len()),
            },
            Err(e) => format!("• {name}: failed: {e}"),
        });
    }
    for name in off {
        lines.push(format!("• {name}: turned off (enabled: false)"));
    }
    for name in removed {
        lines.push(format!("• removed {name}"));
    }
    lines.push("The new tools apply from the next message.".into());
    lines.join("\n")
}

pub async fn run(home: &Path, cmd: McpCmd) -> Result<()> {
    match cmd {
        McpCmd::Catalog { search } => catalog_cmd(home, search.as_deref()),
        McpCmd::Add {
            name,
            url,
            command,
            args,
            headers,
            env,
            auth,
            timeout,
            trust,
            cwd,
            lazy,
            force,
        } => add(
            home,
            &name,
            Custom {
                url,
                command,
                args,
                headers,
                env,
                auth,
                timeout,
                trust,
                cwd,
                lazy,
            },
            force,
        ),
        McpCmd::Remove { name } => remove(home, &name),
        McpCmd::Enable { name } => switch(home, &name, true),
        McpCmd::Disable { name } => switch(home, &name, false),
        McpCmd::Trust { name } => set_trust(home, &name, true),
        McpCmd::Untrust { name } => set_trust(home, &name, false),
        McpCmd::List => list(home),
        McpCmd::Login {
            name,
            device,
            browser,
        } => {
            let flow = match (device, browser) {
                (true, _) => Flow::Device,
                (_, true) => Flow::Browser,
                _ => Flow::Auto,
            };
            login(home, &name, flow).await
        }
        McpCmd::Logout { name } => logout(home, &name),
        McpCmd::Refresh { name } => refresh(home, name.as_deref()).await,
        McpCmd::Serve => bail!("`oscar mcp serve` runs with the full configuration"),
    }
}

/// `oscar mcp trust|untrust <name>`: `trust` in mcp.json, nothing else.
/// A command a person types; the model has no tool that changes it.
fn set_trust(home: &Path, name: &str, trusted: bool) -> Result<()> {
    let mut raw = read_raw(home)?;
    let Some(entry) = raw["servers"].get_mut(name).and_then(Value::as_object_mut) else {
        bail!("'{name}' is not in mcp.json (see `oscar mcp list`)");
    };
    if trusted {
        // `trusted` is the default: the key goes.
        entry.remove("trust");
    } else {
        entry.insert("trust".into(), Value::String("untrusted".into()));
    }
    write_raw(home, &raw)?;
    println!(
        "{name} is {}; running chats and the gateway take it after `/reload-mcp` (or a restart)",
        if trusted {
            "trusted: its tools ask by your approval mode, as any other tool"
        } else {
            "untrusted: its tools that do not say they only read ask a person every time"
        }
    );
    Ok(())
}

/// `oscar mcp enable|disable <name>`: `enabled` in mcp.json, nothing else.
fn switch(home: &Path, name: &str, on: bool) -> Result<()> {
    let mut raw = read_raw(home)?;
    let Some(entry) = raw["servers"].get_mut(name).and_then(Value::as_object_mut) else {
        bail!("'{name}' is not in mcp.json (see `oscar mcp list`)");
    };
    if on {
        entry.remove("enabled");
    } else {
        entry.insert("enabled".into(), Value::Bool(false));
    }
    let trust = entry
        .get("trust")
        .and_then(Value::as_str)
        .map(oscar_mcp::Trust::parse)
        .unwrap_or_default();
    write_raw(home, &raw)?;
    println!(
        "{name} is {}{}",
        if on { "on" } else { "off" },
        if on && trust == oscar_mcp::Trust::Untrusted {
            " (untrusted: its tools that do not say they only read ask a person every time)"
        } else {
            ""
        }
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// mcp.json, edited as JSON so fields Oscar does not know survive

pub(crate) fn read_raw(home: &Path) -> Result<Value> {
    let path = McpConfig::path(home);
    let mut value = match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<Value>(&text)
            .with_context(|| format!("{} is not valid JSON", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
        Err(e) => return Err(anyhow!("{}: {e}", path.display())),
    };
    let object = value
        .as_object_mut()
        .ok_or_else(|| anyhow!("{} must hold a JSON object", path.display()))?;
    let servers = object
        .entry("servers")
        .or_insert_with(|| serde_json::json!({}));
    if !servers.is_object() {
        bail!("{}: \"servers\" must be an object", path.display());
    }
    Ok(value)
}

pub(crate) fn write_raw(home: &Path, value: &Value) -> Result<()> {
    let path = McpConfig::path(home);
    let mut text = serde_json::to_string_pretty(value)?;
    text.push('\n');
    // Owner-only: stdio entries may carry literal environment values.
    oscar_mcp::fsutil::write_private(&path, text.as_bytes())
        .with_context(|| format!("writing {}", path.display()))
}

fn load(home: &Path) -> Result<McpConfig> {
    McpConfig::load(&McpConfig::path(home)).map_err(|e| anyhow!("{e}"))
}

fn configured<'a>(config: &'a McpConfig, name: &str) -> Result<&'a ServerConfig> {
    config.servers.get(name).ok_or_else(|| {
        anyhow!("'{name}' is not configured (see `oscar mcp list`, or add it with `oscar mcp add {name}`)")
    })
}

// ---------------------------------------------------------------------------
// catalog / add / remove

fn catalog_cmd(home: &Path, search: Option<&str>) -> Result<()> {
    let all = catalog::entries();
    let shown: Vec<&catalog::Entry> = match search {
        Some(q) => catalog::search(q),
        None => all.iter().collect(),
    };
    if shown.is_empty() {
        println!(
            "No catalog entry matches '{}'. For any other server: oscar mcp add <name> --url <endpoint>",
            search.unwrap_or("")
        );
        return Ok(());
    }
    let added = load(home).map(|c| c.servers).unwrap_or_default();
    for entry in &shown {
        let mark = if added.contains_key(&entry.name) {
            "  [added]"
        } else {
            ""
        };
        println!(
            "{:<16} {:<5}  {}{mark}",
            entry.name,
            entry.auth.as_str(),
            entry.description
        );
        if search.is_some() {
            println!("{:<16} url:  {}", "", entry.url);
            println!("{:<16} docs: {}", "", entry.docs);
            if let Some(note) = &entry.note {
                println!("{:<16} note: {note}", "");
            }
        }
    }
    println!();
    println!(
        "{} of {} servers. Add one with: oscar mcp add <name>",
        shown.len(),
        all.len()
    );
    Ok(())
}

struct Custom {
    url: Option<String>,
    command: Option<String>,
    args: Vec<String>,
    headers: Vec<String>,
    env: Vec<String>,
    auth: Option<AuthArg>,
    timeout: Option<u64>,
    trust: Option<String>,
    cwd: Option<String>,
    lazy: bool,
}

fn pairs(items: &[String], flag: &str) -> Result<Vec<(String, String)>> {
    items
        .iter()
        .map(|item| match item.split_once('=') {
            Some((k, v)) if !k.trim().is_empty() => Ok((k.trim().to_string(), v.to_string())),
            _ => Err(anyhow!("{flag} expects NAME=VALUE, got '{item}'")),
        })
        .collect()
}

fn add(home: &Path, name: &str, custom: Custom, force: bool) -> Result<()> {
    check_name(name).map_err(|e| anyhow!(e))?;
    let mut raw = read_raw(home)?;
    if raw["servers"].get(name).is_some() && !force {
        bail!(
            "'{name}' is already configured; pass --force to replace it, or run `oscar mcp remove {name}`"
        );
    }
    let lookup = lookup(home);
    let mut note = None;
    if custom.command.is_none() && !custom.args.is_empty() {
        bail!("arguments after `--` apply to --command servers");
    }
    let mut config = if let Some(url) = custom.url {
        if !custom.env.is_empty() {
            bail!("--env applies to --command servers");
        }
        let mut config = ServerConfig::http(url);
        config.headers = pairs(&custom.headers, "--header")?.into_iter().collect();
        if custom.auth == Some(AuthArg::Oauth) {
            config.auth = Some(AuthKind::Oauth);
        }
        config
    } else if let Some(command) = custom.command {
        if !custom.headers.is_empty() || custom.auth.is_some() {
            bail!("--header and --auth apply to --url servers");
        }
        let mut config = ServerConfig::stdio(command, custom.args);
        config.env = pairs(&custom.env, "--env")?.into_iter().collect();
        config
    } else if let Some(entry) = catalog::get(name) {
        if !custom.headers.is_empty() || !custom.env.is_empty() || custom.auth.is_some() {
            bail!("--header, --env and --auth apply to custom servers (--url or --command)");
        }
        note = entry.note.clone();
        let available = |var: &str| lookup(var).is_some();
        entry.server_config(&available)
    } else {
        bail!(
            "'{name}' is not in the catalog (see `oscar mcp catalog`); for another server pass \
             --url <endpoint> or --command <program>"
        );
    };
    if custom.timeout.is_some() {
        config.timeout = custom.timeout;
    }
    if let Some(trust) = custom.trust.as_deref() {
        match trust.trim().to_ascii_lowercase().as_str() {
            "trusted" | "untrusted" => config.trust = Some(trust.trim().to_ascii_lowercase()),
            other => bail!("--trust is trusted or untrusted, not `{other}`"),
        }
    }
    if let Some(cwd) = custom.cwd {
        if config.command.is_empty() {
            bail!("--cwd applies to --command servers");
        }
        config.cwd = Some(cwd);
    }
    if custom.lazy {
        config.lazy = Some(true);
    }
    config.transport().map_err(|e| anyhow!(e))?;
    if let Some(url) = &config.url
        && !url.contains("${")
        && !(url.starts_with("https://") || url.starts_with("http://"))
    {
        bail!("--url must start with https:// or http://");
    }

    raw["servers"][name] = serde_json::to_value(&config)?;
    write_raw(home, &raw)?;
    println!("Added {name} to {}.", McpConfig::path(home).display());
    // A replaced entry may point somewhere else now.
    let _ = cache::remove(home, name);

    let missing: Vec<String> = config
        .variables()
        .into_iter()
        .filter(|var| lookup(var).is_none())
        .collect();
    if let Some(note) = note {
        println!("Note: {note}");
    }
    if !missing.is_empty() {
        println!(
            "Set {} in the environment or {} before using it.",
            missing.join(", "),
            home.join("credentials.env").display()
        );
    }
    if config.is_oauth() {
        println!("Next: sign in with `oscar mcp login {name}`.");
    } else {
        println!(
            "Its tools load when Oscar next starts; `oscar mcp refresh {name}` checks the connection now."
        );
    }
    Ok(())
}

fn remove(home: &Path, name: &str) -> Result<()> {
    let mut raw = read_raw(home)?;
    let removed = raw["servers"]
        .as_object_mut()
        .and_then(|servers| servers.remove(name));
    if removed.is_none() {
        bail!("'{name}' is not configured");
    }
    write_raw(home, &raw)?;
    let cached = cache::remove(home, name).unwrap_or(false);
    let signed_in = oauth::remove(home, name).unwrap_or(false);
    let mut extra = Vec::new();
    if cached {
        extra.push("its tool cache");
    }
    if signed_in {
        extra.push("its saved sign-in");
    }
    if extra.is_empty() {
        println!("Removed {name}.");
    } else {
        println!("Removed {name} and {}.", extra.join(" and "));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// list / doctor

/// A URL for display: without its query, which may carry a credential.
fn shown_url(url: &str) -> String {
    match url.split_once('?') {
        Some((base, _)) => format!("{base}?…"),
        None => url.to_string(),
    }
}

pub(crate) fn transport_text(config: &ServerConfig) -> String {
    match config.transport() {
        Ok(Transport::Http { url }) => shown_url(url),
        Ok(Transport::Stdio { command }) => {
            let mut text = command.to_string();
            for arg in config.args.iter().take(3) {
                text.push(' ');
                text.push_str(arg);
            }
            if config.args.len() > 3 {
                text.push_str(" …");
            }
            text
        }
        Err(_) => "?".into(),
    }
}

pub(crate) struct Status {
    /// Cached tool count, when the cache is current.
    pub tools: Option<usize>,
    pub ready: bool,
    pub text: String,
}

pub(crate) fn status(
    home: &Path,
    name: &str,
    config: &ServerConfig,
    lookup: &oscar_mcp::Lookup,
) -> Status {
    let bad = |text: String| Status {
        tools: None,
        ready: false,
        text,
    };
    if let Err(e) = config.transport() {
        return bad(format!("invalid entry: {e}"));
    }
    if !config.is_enabled() {
        return bad("turned off (\"enabled\": false)".into());
    }
    let mut status = status_on(home, name, config, lookup);
    let mut marks = Vec::new();
    if config.trust() == oscar_mcp::Trust::Untrusted {
        marks.push("untrusted: writes ask a person");
    }
    if config.is_lazy() {
        marks.push("lazy");
    }
    if config.sampling_allowed() {
        marks.push("may use the model (sampling)");
    }
    if !marks.is_empty() {
        status.text = format!("{} [{}]", status.text, marks.join(", "));
    }
    status
}

fn status_on(home: &Path, name: &str, config: &ServerConfig, lookup: &oscar_mcp::Lookup) -> Status {
    let bad = |text: String| Status {
        tools: None,
        ready: false,
        text,
    };
    let missing: Vec<String> = config
        .variables()
        .into_iter()
        .filter(|var| lookup(var).is_none())
        .collect();
    let tools = match cache::state(home, name, config) {
        CacheState::Fresh(n) => Some(n),
        _ => None,
    };
    if !missing.is_empty() {
        return Status {
            tools,
            ready: false,
            text: format!(
                "missing {} (environment or credentials.env)",
                missing.join(", ")
            ),
        };
    }
    if config.is_oauth() {
        let hint = match oauth::login_state(home, name, config, lookup) {
            LoginState::Active | LoginState::Renewable => None,
            LoginState::Missing => Some("sign-in needed"),
            LoginState::Expired => Some("sign-in expired"),
            LoginState::OtherUrl => Some("sign-in is for another URL"),
            LoginState::Unreadable => Some("saved sign-in unreadable"),
        };
        if let Some(hint) = hint {
            return Status {
                tools,
                ready: false,
                text: format!("{hint}: run `oscar mcp login {name}`"),
            };
        }
    }
    match cache::state(home, name, config) {
        CacheState::Fresh(n) => Status {
            tools: Some(n),
            ready: true,
            text: if config.is_oauth() {
                "ready (signed in)".into()
            } else {
                "ready".into()
            },
        },
        CacheState::Stale => bad(format!(
            "entry changed since tools were cached: run `oscar mcp refresh {name}`"
        )),
        CacheState::Missing => bad(format!(
            "tools not cached yet: run `oscar mcp refresh {name}`"
        )),
    }
}

fn list(home: &Path) -> Result<()> {
    let config = load(home)?;
    if config.servers.is_empty() {
        println!(
            "No MCP servers configured. Browse the catalog with `oscar mcp catalog`, then `oscar mcp add <name>`."
        );
        return Ok(());
    }
    let lookup = lookup(home);
    println!(
        "{:<16} {:<44} {:<5}  {:>5}  STATUS",
        "NAME", "SERVER", "AUTH", "TOOLS"
    );
    for (name, server) in &config.servers {
        let s = status(home, name, server, &lookup);
        let mut transport = transport_text(server);
        if transport.chars().count() > 44 {
            transport = transport.chars().take(43).collect::<String>() + "…";
        }
        println!(
            "{:<16} {:<44} {:<5}  {:>5}  {}",
            name,
            transport,
            server.auth().as_str(),
            s.tools.map(|n| n.to_string()).unwrap_or_else(|| "-".into()),
            s.text
        );
    }
    Ok(())
}

/// One `doctor` line per configured MCP server.
pub fn report(home: &Path) -> Vec<(String, String)> {
    let config = match load(home) {
        Ok(c) => c,
        Err(e) => return vec![("mcp".into(), format!("mcp.json ignored: {e}"))],
    };
    if config.servers.is_empty() {
        return vec![(
            "mcp".into(),
            "none configured (`oscar mcp catalog` lists servers to add)".into(),
        )];
    }
    let lookup = lookup(home);
    config
        .servers
        .iter()
        .map(|(name, server)| {
            let s = status(home, name, server, &lookup);
            let kind = match server.transport() {
                Ok(Transport::Http { .. }) if server.is_oauth() => "http, oauth",
                Ok(Transport::Http { .. }) => "http",
                Ok(Transport::Stdio { .. }) => "stdio",
                Err(_) => "invalid",
            };
            let tools = match s.tools {
                Some(n) if s.ready => format!(", {n} tools"),
                Some(n) => format!(" ({n} tools cached)"),
                None => String::new(),
            };
            (format!("mcp {name}"), format!("{kind}: {}{tools}", s.text))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// login / logout / refresh

fn headless() -> bool {
    let ssh = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some());
    let display =
        std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some();
    ssh || (cfg!(target_os = "linux") && !display)
}

/// Best effort: hand the URL to the desktop's browser.
fn open_browser(url: &str) {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(program)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

async fn login(home: &Path, name: &str, flow: Flow) -> Result<()> {
    let config = load(home)?;
    let server = configured(&config, name)?.clone();
    if !server.is_oauth() {
        bail!(
            "'{name}' does not sign in with OAuth (its auth is none); set \"auth\": \"oauth\" in mcp.json if it should"
        );
    }
    let lookup = lookup(home);
    let headless = headless();
    let server_name = name.to_string();
    let notify: Arc<dyn Fn(Notice) + Send + Sync> = Arc::new(move |notice| match notice {
        Notice::OpenUrl { url, redirect_uri } => {
            eprintln!(
                "\nTo sign in to {server_name}, open this address in a browser:\n\n  {url}\n"
            );
            if !headless {
                open_browser(&url);
            }
            eprintln!("Waiting for the browser to return to {redirect_uri} …");
            eprintln!(
                "If the browser runs on another machine it will end on an error page: copy that \
                 page's full address, paste it here and press Enter."
            );
        }
        Notice::DeviceCode {
            uri,
            code,
            complete,
        } => {
            eprintln!(
                "\nTo sign in to {server_name}, open {uri} on any device and enter this code:\n\n  {code}\n"
            );
            if let Some(complete) = complete {
                eprintln!("(Or open {complete} directly.)");
            }
            eprintln!("Waiting for approval …");
        }
        Notice::PasteIgnored(reason) => {
            eprintln!("Ignored: {reason}. Paste the full address from the browser's address bar.");
        }
    });

    // Pasted redirect URLs come from stdin, read on a plain thread (a
    // blocking read must never hold up the runtime at exit).
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut line = String::new();
        while matches!(stdin.read_line(&mut line), Ok(n) if n > 0) {
            if tx.blocking_send(std::mem::take(&mut line)).is_err() {
                break;
            }
        }
    });

    let mut options = LoginOptions::new(notify);
    options.flow = flow;
    options.headless = headless;
    options.paste = Some(rx);
    let outcome = oauth::login(name, &server, home, &lookup, options)
        .await
        .map_err(|e| anyhow!("sign-in to {name} failed: {e}"))?;
    let how = match outcome.flow {
        Flow::Device => "device code",
        _ => "browser",
    };
    let expiry = match outcome.expires_at {
        Some(at) => {
            let at = chrono::DateTime::from_timestamp(at, 0)
                .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                .unwrap_or_default();
            if outcome.renewable {
                format!("; the token renews itself (current one valid until {at})")
            } else {
                format!("; valid until {at}, then sign in again")
            }
        }
        None => String::new(),
    };
    println!(
        "Signed in to {name} ({how}). Saved to {} (owner-only){expiry}.",
        oauth::token_path(home, name).display()
    );

    // Fill the tool cache now so the next session has the tools.
    let manager = McpManager::from_config(config)
        .with_home(home)
        .with_lookup(lookup);
    match tokio::time::timeout(Duration::from_secs(30), manager.open(name)).await {
        Ok(Ok(client)) => println!("{name}: {} tools cached.", client.tools().len()),
        Ok(Err(e)) => println!("Listing {name}'s tools failed: {e}"),
        Err(_) => {
            println!("Listing {name}'s tools timed out; run `oscar mcp refresh {name}` later.")
        }
    }
    Ok(())
}

fn logout(home: &Path, name: &str) -> Result<()> {
    match oauth::remove(home, name) {
        Ok(true) => println!("Signed out of {name}: the saved token was deleted."),
        Ok(false) => println!("No saved sign-in for {name}."),
        Err(e) => bail!("{}: {e}", oauth::token_path(home, name).display()),
    }
    Ok(())
}

async fn refresh(home: &Path, only: Option<&str>) -> Result<()> {
    let config = load(home)?;
    let names: Vec<String> = match only {
        Some(name) => {
            configured(&config, name)?;
            vec![name.to_string()]
        }
        None => config.servers.keys().cloned().collect(),
    };
    if names.is_empty() {
        println!("No MCP servers configured.");
        return Ok(());
    }
    let manager = Arc::new(
        McpManager::from_config(config)
            .with_home(home)
            .with_lookup(lookup(home)),
    );
    let mut tasks = Vec::new();
    for name in &names {
        let manager = manager.clone();
        let name = name.clone();
        let limit = manager
            .config(&name)
            .map(|c| c.timeout().min(Duration::from_secs(60)))
            .unwrap_or(Duration::from_secs(60));
        tasks.push(tokio::spawn(async move {
            let outcome = match tokio::time::timeout(limit, manager.open(&name)).await {
                Ok(Ok(client)) => Ok(client.tools().len()),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err(format!("no answer within {} seconds", limit.as_secs())),
            };
            (name, outcome)
        }));
    }
    let mut failed = 0;
    for task in tasks {
        let (name, outcome) = task.await?;
        match outcome {
            Ok(n) => println!("{name}: {n} tools cached"),
            Err(e) => {
                failed += 1;
                println!("{name}: failed: {e}");
            }
        }
    }
    if failed > 0 {
        bail!(
            "{failed} of {} server(s) could not be refreshed",
            names.len()
        );
    }
    Ok(())
}

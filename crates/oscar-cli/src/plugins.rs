//! `oscar plugins list | info | install | remove | enable | disable | update
//! | config | search | browse | outdated`, and what enabled plugins
//! contribute to the rest of Oscar: Lua tools, skills, hooks, MCP servers,
//! slash commands (aliases, and `exec` commands that run a declared program
//! through the approval gate) and static dashboard pages (see
//! `oscar_plugins` and docs/plugins.md).
//!
//! Nothing a plugin ships runs at install. Installing or enabling shows the
//! permissions and what the plugin brings, and needs a yes (a prompt on a
//! terminal, `--yes` elsewhere); a plugin the safety scan calls dangerous
//! is refused unless `--force`. These commands need only Oscar's home.

use crate::hooks::{Event, Hook};
use crate::{setup, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_plugins::catalog::Catalog;
use oscar_plugins::{CommandKind, Found, Manifest, Plugins, Prepared, Source, Status};
use std::path::{Path, PathBuf};
use std::time::Duration;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Subcommand)]
pub enum PluginsCmd {
    /// Plugins in $OSCAR_HOME/plugins and whether they are on.
    List,
    /// A plugin's manifest, permissions, what it brings, where it came from
    /// and any load problems.
    Info { name: String },
    /// Install from a git URL (…/repo.git, git+https://…, ssh://…), a
    /// folder, or an archive (.tar.gz, .tgz, .zip; a file or an https URL).
    Install {
        source: String,
        /// Install despite dangerous scan findings (after you read them);
        /// replace a plugin installed before.
        #[arg(long)]
        force: bool,
        /// Accept the permissions without a prompt (needed off a terminal).
        #[arg(long, short)]
        yes: bool,
    },
    /// Remove a plugin, its record and its settings.
    Remove {
        name: String,
        #[arg(long, short)]
        yes: bool,
    },
    /// Turn a plugin on, accepting the permissions it declares.
    Enable {
        name: String,
        /// Enable despite dangerous scan findings.
        #[arg(long)]
        force: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Turn a plugin off: it contributes nothing until enabled again.
    Disable { name: String },
    /// Update installed plugins (all, or the one named) from their source.
    Update {
        name: Option<String>,
        /// Only report what would change.
        #[arg(long)]
        check: bool,
        /// Replace local edits; update despite dangerous findings.
        #[arg(long)]
        force: bool,
        #[arg(long, short)]
        yes: bool,
    },
    /// Show a plugin's settings, set one (`KEY VALUE`) or reset one
    /// (`KEY --reset`).
    Config {
        name: String,
        key: Option<String>,
        value: Option<String>,
        #[arg(long)]
        reset: bool,
    },
    /// Plugins in the catalogs (`plugin_catalog`) whose name, description
    /// or tags have every word.
    Search {
        words: Vec<String>,
        /// Fetch the catalogs again instead of using the cached copy.
        #[arg(long)]
        refresh: bool,
    },
    /// Every plugin in the catalogs, installed ones marked.
    Browse {
        #[arg(long)]
        refresh: bool,
    },
    /// Installed plugins the catalogs list in a newer version (`oscar
    /// plugins update <name>` installs it).
    Outdated {
        #[arg(long)]
        refresh: bool,
    },
}

/// The enabled plugins under `home`.
pub fn enabled(home: &Path) -> Vec<Found> {
    // `--safe-mode`: no plugin contributes anything.
    if crate::overrides::safe_mode() {
        return Vec::new();
    }
    Plugins::new(home).enabled(VERSION)
}

// ---- what plugins contribute ---------------------------------------------

/// Lua tools from enabled plugins. `reserved` are names already taken
/// (built-ins and the user's own Lua tools).
pub fn lua_tools(
    home: &Path,
    reserved: &[String],
) -> (Vec<oscar_lua::LuaTool>, Vec<oscar_lua::LoadProblem>) {
    let enabled = enabled(home);
    let (tools, problems) = oscar_plugins::lua_tools(&enabled, reserved);
    let problems = problems
        .into_iter()
        .map(|p| oscar_lua::LoadProblem {
            file: Plugins::new(home).dir(&p.plugin),
            reason: format!("plugin {}: {}", p.plugin, p.message),
        })
        .collect();
    (tools, problems)
}

/// The skill folders of enabled plugins.
pub fn skill_roots(home: &Path) -> Vec<PathBuf> {
    oscar_plugins::skill_roots(&enabled(home)).0
}

pub(crate) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

/// Where a declared command runs from: inside the plugin folder for a
/// relative path, as given otherwise. `Err` when a shipped program is gone.
fn program(plugin: &Found, command: &str) -> Result<String, String> {
    if command.starts_with('/') || !command.contains('/') {
        return Ok(command.to_string());
    }
    let path = plugin.dir.join(command);
    if path.is_file() {
        Ok(path.display().to_string())
    } else {
        Err(format!("{command} is missing from the plugin"))
    }
}

/// The hooks of enabled plugins, run like `[[hooks]]` with the plugin's
/// name, folder and settings in their environment.
pub fn hooks(home: &Path) -> Vec<Hook> {
    let mut out = Vec::new();
    for plugin in enabled(home) {
        let Some(manifest) = &plugin.manifest else {
            continue;
        };
        for def in &manifest.hooks {
            let Some(event) = Event::parse(&def.event) else {
                continue;
            };
            let Ok(program) = program(&plugin, &def.command) else {
                continue;
            };
            let mut command = shell_quote(&program);
            for arg in &def.args {
                command.push(' ');
                command.push_str(&shell_quote(arg));
            }
            out.push(Hook {
                event,
                command,
                tools: def.tools.clone(),
                timeout: def
                    .timeout
                    .map(Duration::from_secs)
                    .unwrap_or(crate::hooks::DEFAULT_TIMEOUT),
                block_on_error: def.block_on_error,
                plugin: Some(plugin.name.clone()),
                env: vec![
                    ("OSCAR_PLUGIN".into(), plugin.name.clone()),
                    ("OSCAR_PLUGIN_DIR".into(), plugin.dir.display().to_string()),
                    (
                        "OSCAR_PLUGIN_CONFIG".into(),
                        serde_json::to_string(&plugin.settings).unwrap_or_default(),
                    ),
                ],
            });
        }
    }
    out
}

/// The MCP servers of enabled plugins, as `mcp.json` entries: names
/// `plugin-<plugin>-<server>`, programs resolved inside the plugin folder,
/// `${NAME}` references (only the declared secrets) resolved from the
/// environment and credentials.env. Servers that cannot start are left out
/// with a warning.
pub fn mcp_servers(
    home: &Path,
    lookup: &oscar_mcp::Lookup,
) -> (Vec<(String, oscar_mcp::config::ServerConfig)>, Vec<String>) {
    let mut servers = Vec::new();
    let mut warnings = Vec::new();
    for plugin in enabled(home) {
        let Some(manifest) = &plugin.manifest else {
            continue;
        };
        for def in &manifest.mcp {
            let name = manifest.server_name(&def.name);
            let resolve = |text: &str| oscar_mcp::config::expand(text, lookup);
            let built = (|| -> Result<oscar_mcp::config::ServerConfig, String> {
                let mut server = oscar_mcp::config::ServerConfig {
                    timeout: def.timeout,
                    // Third-party code: a call to a tool not marked
                    // read-only asks a human every time. A same-named
                    // server in mcp.json (the user's own choice) wins.
                    trust: Some("untrusted".into()),
                    ..Default::default()
                };
                if let Some(command) = &def.command {
                    server.command = program(&plugin, command)?;
                    server.args = def
                        .args
                        .iter()
                        .map(|a| resolve(a).map_err(|n| format!("needs {n}")))
                        .collect::<Result<_, _>>()?;
                    for (k, v) in &def.env {
                        server
                            .env
                            .insert(k.clone(), resolve(v).map_err(|n| format!("needs {n}"))?);
                    }
                    server
                        .env
                        .insert("OSCAR_PLUGIN".into(), plugin.name.clone());
                    server
                        .env
                        .insert("OSCAR_PLUGIN_DIR".into(), plugin.dir.display().to_string());
                    server.env.insert(
                        "OSCAR_PLUGIN_CONFIG".into(),
                        serde_json::to_string(&plugin.settings).unwrap_or_default(),
                    );
                } else if let Some(url) = &def.url {
                    // The URL and headers keep their references; the MCP
                    // client resolves them when it connects.
                    server.url = Some(url.clone());
                    server.headers = def.headers.clone();
                }
                Ok(server)
            })();
            match built {
                Ok(server) => servers.push((name, server)),
                Err(why) => warnings.push(format!(
                    "plugin {}: MCP server {} left out: {why}",
                    plugin.name, def.name
                )),
            }
        }
    }
    (servers, warnings)
}

/// Slash commands Oscar has itself; an alias never replaces one.
fn builtin_command(name: &str) -> bool {
    oscar_tui::COMMANDS
        .iter()
        .any(|c| c.name.trim_start_matches('/') == name)
        || [
            "undo",
            "retry",
            "new",
            "model",
            "compress",
            "reasoning",
            "rollback",
            "exit",
            "quit",
            "help",
        ]
        .contains(&name)
}

/// Slash commands of enabled plugins: (plugin, command), the first plugin
/// (by name) winning a name two declare.
pub fn commands(home: &Path) -> Vec<(String, oscar_plugins::CommandDef)> {
    let mut out: Vec<(String, oscar_plugins::CommandDef)> = Vec::new();
    for plugin in enabled(home) {
        let Some(manifest) = &plugin.manifest else {
            continue;
        };
        for c in &manifest.commands {
            if builtin_command(&c.name) || out.iter().any(|(_, o)| o.name == c.name) {
                continue;
            }
            out.push((plugin.name.clone(), c.clone()));
        }
    }
    out
}

/// `/alias words` → the message it stands for, when a plugin defines it
/// (an `exec` command is not a message: see [`exec_for`]).
pub fn expand_command(home: &Path, line: &str) -> Option<String> {
    let rest = line.trim().strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    commands(home)
        .into_iter()
        .find(|(_, c)| c.name == name && c.kind == CommandKind::Prompt)
        .map(|(_, c)| c.expand(args))
}

/// A plugin's `exec` command, ready to go through the gate.
#[derive(Debug, Clone)]
pub struct ExecCommand {
    pub plugin: String,
    pub name: String,
    /// The program, resolved inside the plugin folder when relative.
    pub program: String,
    pub args: Vec<String>,
    pub timeout: Duration,
    pub env: Vec<(String, String)>,
}

impl ExecCommand {
    /// The command line, for the approval prompt and messages.
    pub fn shown(&self) -> String {
        std::iter::once(&self.program)
            .chain(self.args.iter())
            .map(|w| shell_quote(w))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// `/name words` → the `exec` command it runs, when an enabled plugin
/// defines one by that name.
pub fn exec_for(home: &Path, line: &str) -> Option<ExecCommand> {
    let rest = line.trim().strip_prefix('/')?;
    let (name, words) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let (plugin_name, def) = commands(home)
        .into_iter()
        .find(|(_, c)| c.name == name && c.kind == CommandKind::Exec)?;
    let plugin = enabled(home).into_iter().find(|p| p.name == plugin_name)?;
    let program = program(&plugin, def.command.as_deref()?).ok()?;
    Some(ExecCommand {
        plugin: plugin.name.clone(),
        name: def.name.clone(),
        program,
        args: def.exec_args(words),
        timeout: Duration::from_secs(
            def.timeout
                .unwrap_or(oscar_plugins::manifest::EXEC_DEFAULT_TIMEOUT),
        ),
        env: vec![
            ("OSCAR_PLUGIN".into(), plugin.name.clone()),
            ("OSCAR_PLUGIN_DIR".into(), plugin.dir.display().to_string()),
            (
                "OSCAR_PLUGIN_CONFIG".into(),
                serde_json::to_string(&plugin.settings).unwrap_or_default(),
            ),
        ],
    })
}

/// Most of an exec command's output that is shown.
const EXEC_OUTPUT: usize = 16 * 1024;

/// An exec command as a tool, so that it goes through the approval gate
/// like any call: the gate decides from the command line it shows. What
/// runs is fixed here; the call's arguments only describe it.
struct ExecTool {
    exec: ExecCommand,
    workspace: PathBuf,
}

const EXEC_TOOL: &str = "plugin_command";

#[async_trait::async_trait]
impl oscar_core::Tool for ExecTool {
    fn spec(&self) -> oscar_core::ToolSpec {
        oscar_core::ToolSpec {
            name: EXEC_TOOL.into(),
            description: "Runs a plugin's command (typed by the user as a slash command).".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "plugin": {"type": "string"},
                    "command": {"type": "string"},
                    "runs": {"type": "string"},
                },
                "required": ["plugin", "command", "runs"],
            }),
            needs_approval: true,
        }
    }

    async fn run(
        &self,
        _args: serde_json::Value,
        _ctx: &oscar_core::ToolContext,
    ) -> Result<oscar_core::ToolOutput, oscar_core::ToolError> {
        let e = &self.exec;
        let mut cmd = tokio::process::Command::new(&e.program);
        cmd.args(&e.args)
            .current_dir(&self.workspace)
            .env_clear()
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        for name in crate::hooks::PASSED_ENV {
            if let Some(value) = std::env::var_os(name) {
                cmd.env(name, value);
            }
        }
        if std::env::var_os("PATH").is_none() {
            cmd.env("PATH", "/usr/local/bin:/usr/bin:/bin");
        }
        cmd.env("OSCAR_WORKSPACE", &self.workspace);
        for (k, v) in &e.env {
            cmd.env(k, v);
        }
        let child = match cmd.spawn() {
            Ok(child) => child,
            Err(err) => {
                return Ok(oscar_core::ToolOutput::error(format!(
                    "could not start {}: {err}",
                    e.program
                )));
            }
        };
        let pid = child.id();
        match tokio::time::timeout(e.timeout, child.wait_with_output()).await {
            Ok(Ok(out)) => {
                let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
                let err = String::from_utf8_lossy(&out.stderr);
                if !err.trim().is_empty() {
                    if !text.is_empty() && !text.ends_with('\n') {
                        text.push('\n');
                    }
                    text.push_str(err.trim_end());
                }
                if text.len() > EXEC_OUTPUT {
                    let mut end = EXEC_OUTPUT;
                    while !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text.truncate(end);
                    text.push_str("\n… [truncated]");
                }
                let code = out.status.code().unwrap_or(-1);
                if out.status.success() {
                    Ok(oscar_core::ToolOutput::ok(text))
                } else {
                    Ok(oscar_core::ToolOutput::error(format!(
                        "exited with {code}\n{text}"
                    )))
                }
            }
            Ok(Err(err)) => Ok(oscar_core::ToolOutput::error(format!("wait: {err}"))),
            Err(_) => {
                if let Some(pid) = pid {
                    let _ = std::process::Command::new("kill")
                        .args(["-KILL", "--", &format!("-{pid}")])
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::null())
                        .status();
                }
                Ok(oscar_core::ToolOutput::error(format!(
                    "stopped after {}s",
                    e.timeout.as_secs()
                )))
            }
        }
    }
}

/// Run a plugin's exec command through the approval gate with `approver`
/// (the surface's own: asked like any call, audited like any call). What
/// it printed (masked), or why it did not run.
pub async fn run_exec(
    workspace: &Path,
    approver: &dyn oscar_core::Approver,
    exec: ExecCommand,
) -> String {
    let label = format!("/{} (plugin {})", exec.name, exec.plugin);
    let call = oscar_core::ToolCall {
        id: format!("plugin-{}", exec.name),
        name: EXEC_TOOL.into(),
        arguments: serde_json::json!({
            "plugin": exec.plugin,
            "command": format!("/{}", exec.name),
            "runs": exec.shown(),
        }),
    };
    let toolbox = oscar_core::tool::Registry::new().with(ExecTool {
        exec,
        workspace: workspace.to_path_buf(),
    });
    let ctx = oscar_core::ToolContext::new(workspace.to_path_buf());
    match oscar_core::gate::run_gated(&toolbox, approver, &call, &ctx, || {}).await {
        oscar_core::Gated::Rejected(rejection) => {
            format!("{label} did not run: {}", rejection.message)
        }
        oscar_core::Gated::Ran { content, ok, .. } => {
            let content = crate::ops::mask_text(content.trim_end());
            match (ok, content.is_empty()) {
                (true, true) => format!("{label} ran (no output)"),
                (true, false) => content,
                (false, _) => format!("{label} failed: {content}"),
            }
        }
    }
}

/// Dashboard pages of enabled plugins that may have them: (plugin, page).
pub fn pages(home: &Path) -> Vec<(String, oscar_plugins::PageDef)> {
    let mut out = Vec::new();
    for plugin in enabled(home) {
        let Some(m) = &plugin.manifest else { continue };
        if !m.permissions.dashboard {
            continue;
        }
        for page in &m.pages {
            out.push((plugin.name.clone(), page.clone()));
        }
    }
    out
}

/// The largest file a plugin page may serve.
pub const MAX_PAGE_FILE: u64 = 2 * 1024 * 1024;

/// The MIME type of a file plugin pages may serve, by its extension.
fn page_mime(path: &str) -> Option<&'static str> {
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase())?;
    Some(match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "txt" => "text/plain; charset=utf-8",
        "woff2" => "font/woff2",
        _ => return None,
    })
}

/// A file from an enabled plugin's `dashboard/` folder: (MIME type, bytes).
/// Only plugins whose permissions include dashboard pages; only plain
/// files of known types, inside that folder (links leading out refused).
pub fn page_file(home: &Path, plugin: &str, rel: &str) -> Result<(&'static str, Vec<u8>), String> {
    let found = enabled(home)
        .into_iter()
        .find(|p| p.name == plugin)
        .ok_or_else(|| format!("no enabled plugin `{plugin}`"))?;
    let allowed = found
        .manifest
        .as_ref()
        .is_some_and(|m| m.permissions.dashboard);
    if !allowed {
        return Err(format!("{plugin} has no dashboard pages"));
    }
    let clean = oscar_skills::hub::archive::clean_path(rel)?;
    if clean.split('/').any(|p| p.starts_with('.')) {
        return Err("hidden files are not served".into());
    }
    let mime = page_mime(&clean).ok_or("not a file type pages may serve")?;
    let root = found.dir.join(oscar_plugins::manifest::DASHBOARD_DIR);
    let real_root = root.canonicalize().map_err(|_| {
        format!(
            "{plugin} has no {} folder",
            oscar_plugins::manifest::DASHBOARD_DIR
        )
    })?;
    let real = root
        .join(&clean)
        .canonicalize()
        .map_err(|_| format!("no {clean} in {plugin}"))?;
    if !real.starts_with(&real_root) {
        return Err("the file leads outside the plugin's dashboard folder".into());
    }
    let meta = std::fs::metadata(&real).map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > MAX_PAGE_FILE {
        return Err(format!("{clean} is not a file of at most 2 MiB"));
    }
    let bytes = std::fs::read(&real).map_err(|e| e.to_string())?;
    Ok((mime, bytes))
}

/// Every problem that keeps a part of an enabled plugin from loading (and
/// plugins that are stopped), for `oscar doctor` and `info`.
fn problems(home: &Path, found: &[Found]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for f in found {
        match &f.status {
            Status::Invalid(why) => out.push((f.name.clone(), why.clone())),
            Status::PermissionsChanged => out.push((
                f.name.clone(),
                format!(
                    "its permissions changed since you enabled it; `oscar plugins enable {}` \
                     shows them",
                    f.name
                ),
            )),
            Status::NeedsNewer(v) => {
                out.push((f.name.clone(), format!("needs Oscar {v} or newer")))
            }
            _ => {}
        }
    }
    let enabled: Vec<Found> = found.iter().filter(|f| f.enabled()).cloned().collect();
    let builtin: Vec<String> = Vec::new();
    for p in oscar_plugins::lua_tools(&enabled, &builtin)
        .1
        .into_iter()
        .chain(oscar_plugins::skill_roots(&enabled).1)
    {
        out.push((p.plugin, p.message));
    }
    for f in &enabled {
        let Some(m) = &f.manifest else { continue };
        for hook in &m.hooks {
            if let Err(why) = program(f, &hook.command) {
                out.push((
                    f.name.clone(),
                    format!("{} hook not run: {why}", hook.event),
                ));
            }
        }
        for c in &m.commands {
            if builtin_command(&c.name) {
                out.push((
                    f.name.clone(),
                    format!(
                        "/{} is one of Oscar's own commands; the alias is ignored",
                        c.name
                    ),
                ));
            }
        }
    }
    let (_, warnings) = mcp_servers(home, &crate::mcp_cmd::lookup(home));
    for w in warnings {
        out.push((String::new(), w));
    }
    out
}

/// Installed plugins (name, version, source) for comparing with catalogs.
fn installed_versions(plugins: &Plugins) -> Vec<(String, String, Option<String>)> {
    let lock = plugins.lock().unwrap_or_default();
    plugins
        .discover(VERSION)
        .into_iter()
        .filter_map(|f| {
            let version = f.manifest.as_ref()?.version.clone();
            let source = lock.plugins.get(&f.name).map(|i| i.source.clone());
            Some((f.name, version, source))
        })
        .collect()
}

/// The plugin catalogs: the cached copy while it is fresh (and `refresh`
/// is not asked), else fetched again and cached.
pub async fn catalog(home: &Path, refresh: bool) -> Result<Catalog> {
    let urls = oscar_plugins::catalog::urls(
        &crate::connectors::Lookup::load(home)
            .get("OSCAR_PLUGIN_CATALOG")
            .unwrap_or_default(),
    );
    if urls.is_empty() {
        bail!(
            "no plugin catalog is set: `oscar config set plugin_catalog <https://…/index.json>` \
             (comma-separated for more than one)"
        );
    }
    if !refresh
        && let Some(cached) = Catalog::cached(home)
        && cached.fresh_for(&urls)
    {
        return Ok(cached);
    }
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let fetched = Catalog::fetch(&urls, &base).await;
    if let Err(e) = fetched.save(home) {
        tracing::warn!("plugin catalog not cached: {e}");
    }
    Ok(fetched)
}

/// The doctor's word on updates, from the cached catalog only (no network).
fn update_notice(home: &Path, plugins: &Plugins) -> Option<String> {
    let cached = Catalog::cached(home)?;
    let old = oscar_plugins::catalog::outdated(&installed_versions(plugins), &cached);
    if old.is_empty() {
        return None;
    }
    let names: Vec<String> = old
        .iter()
        .map(|o| format!("{} {} → {}", o.name, o.installed, o.latest))
        .collect();
    Some(format!(
        "updates: {} (`oscar plugins outdated`, then `oscar plugins update <name>`)",
        names.join(", ")
    ))
}

/// `oscar doctor` lines.
pub fn report(home: &Path) -> Vec<(String, String)> {
    let found = Plugins::new(home).discover(VERSION);
    if found.is_empty() {
        return vec![(
            "plugins".into(),
            format!(
                "none in {} (`oscar plugins install <source>`)",
                Plugins::new(home).root().display()
            ),
        )];
    }
    let on = found.iter().filter(|f| f.enabled()).count();
    let mut lines = vec![(
        "plugins".to_string(),
        format!("{} found, {on} enabled", found.len()),
    )];
    for f in &found {
        let version = f
            .manifest
            .as_ref()
            .map(|m| format!(" {}", m.version))
            .unwrap_or_default();
        lines.push((
            String::new(),
            format!("{}{version} — {}", f.name, f.status.label()),
        ));
    }
    for (plugin, why) in problems(home, &found) {
        let who = if plugin.is_empty() {
            String::new()
        } else {
            format!("{plugin}: ")
        };
        lines.push((String::new(), format!("  problem: {who}{why}")));
    }
    if let Some(notice) = update_notice(home, &Plugins::new(home)) {
        lines.push((String::new(), notice));
    }
    lines
}

/// (name, version, status) of every plugin, for the dashboard.
pub fn summary(home: &Path) -> Vec<(String, Option<String>, String)> {
    Plugins::new(home)
        .discover(VERSION)
        .into_iter()
        .map(|f| {
            (
                f.name.clone(),
                f.manifest.as_ref().map(|m| m.version.clone()),
                f.status.label(),
            )
        })
        .collect()
}

// ---- the commands ----------------------------------------------------------

pub async fn run(home: &Path, cmd: PluginsCmd) -> Result<()> {
    crate::ops::register_home_secrets(home);
    let plugins = Plugins::new(home);
    match cmd {
        PluginsCmd::List => list(home, &plugins),
        PluginsCmd::Info { name } => info(home, &plugins, &name),
        PluginsCmd::Install { source, force, yes } => install(&plugins, &source, force, yes).await,
        PluginsCmd::Remove { name, yes } => remove(&plugins, &name, yes),
        PluginsCmd::Enable { name, force, yes } => enable(&plugins, &name, force, yes),
        PluginsCmd::Disable { name } => {
            find(&plugins, &name)?;
            plugins.disable(&name).map_err(|e| anyhow!(e))?;
            println!("disabled {name}: it contributes nothing until `oscar plugins enable {name}`");
            Ok(())
        }
        PluginsCmd::Update {
            name,
            check,
            force,
            yes,
        } => update(&plugins, name.as_deref(), check, force, yes).await,
        PluginsCmd::Config {
            name,
            key,
            value,
            reset,
        } => config(&plugins, &name, key, value, reset),
        PluginsCmd::Search { words, refresh } => {
            let catalog = catalog(home, refresh).await?;
            report_index_errors(&catalog);
            let hits = catalog.search(&words);
            if hits.is_empty() {
                println!("nothing in the catalogs matches");
                return Ok(());
            }
            print_entries(&plugins, &hits);
            Ok(())
        }
        PluginsCmd::Browse { refresh } => {
            let catalog = catalog(home, refresh).await?;
            report_index_errors(&catalog);
            let all = catalog.entries();
            if all.is_empty() {
                println!("the catalogs list no plugins");
                return Ok(());
            }
            print_entries(&plugins, &all);
            Ok(())
        }
        PluginsCmd::Outdated { refresh } => {
            let catalog = catalog(home, refresh).await?;
            report_index_errors(&catalog);
            let old = oscar_plugins::catalog::outdated(&installed_versions(&plugins), &catalog);
            if old.is_empty() {
                println!("every installed plugin the catalogs list is up to date");
                return Ok(());
            }
            for o in &old {
                println!(
                    "{}  {} → {}{}",
                    visible_inline(&o.name),
                    visible_inline(&o.installed),
                    visible_inline(&o.latest),
                    if o.other_source {
                        format!(
                            " (the catalog's source is {}, not the one it was installed from)",
                            visible_inline(&o.source)
                        )
                    } else {
                        String::new()
                    }
                );
            }
            println!("`oscar plugins update <name>` installs a newer version (asking first)");
            Ok(())
        }
    }
}

fn report_index_errors(catalog: &Catalog) {
    for index in &catalog.indexes {
        if let Some(e) = &index.error {
            eprintln!(
                "catalog {}: {}",
                visible_inline(&index.url),
                visible_inline(e)
            );
        } else if index.skipped > 0 {
            eprintln!(
                "catalog {}: {} malformed entr{} left out",
                visible_inline(&index.url),
                index.skipped,
                if index.skipped == 1 { "y" } else { "ies" }
            );
        }
    }
}

fn print_entries(plugins: &Plugins, entries: &[&oscar_plugins::catalog::Entry]) {
    let installed = installed_versions(plugins);
    for e in entries {
        let mark = match installed.iter().find(|(n, _, _)| *n == e.name) {
            Some((_, v, _)) if *v == e.version => " [installed]".to_string(),
            Some((_, v, _)) => format!(" [installed {}]", visible_inline(v)),
            None => String::new(),
        };
        println!(
            "{}  {}{mark} — {}",
            visible_inline(&e.name),
            visible_inline(&e.version),
            visible_inline(&e.description)
        );
        println!("    oscar plugins install {}", visible_inline(&e.source));
    }
}

fn find(plugins: &Plugins, name: &str) -> Result<Found> {
    plugins
        .discover(VERSION)
        .into_iter()
        .find(|f| f.name == name)
        .ok_or_else(|| {
            anyhow!(
                "no plugin `{}` in {} (`oscar plugins list`)",
                visible_inline(name),
                plugins.root().display()
            )
        })
}

fn list(home: &Path, plugins: &Plugins) -> Result<()> {
    let found = plugins.discover(VERSION);
    if found.is_empty() {
        println!(
            "no plugins in {} — `oscar plugins install <git-url|folder|archive>` adds one",
            plugins.root().display()
        );
        return Ok(());
    }
    let lock = plugins.lock().unwrap_or_default();
    for f in &found {
        let (version, description) = f
            .manifest
            .as_ref()
            .map(|m| (m.version.clone(), m.description.clone()))
            .unwrap_or_default();
        let from = lock
            .plugins
            .get(&f.name)
            .map(|i| format!(" [from {}]", visible_inline(&i.source)))
            .unwrap_or_else(|| " [placed by hand]".into());
        println!(
            "{}  {}  {}  — {}{from}",
            visible_inline(&f.name),
            visible_inline(&version),
            f.status.label(),
            visible_inline(&description)
        );
    }
    let problems = problems(home, &found);
    if !problems.is_empty() {
        println!(
            "{} problem(s); `oscar plugins info <name>` or `oscar doctor` lists them",
            problems.len()
        );
    }
    Ok(())
}

/// What a manifest brings, one line each.
fn contents(manifest: &Manifest, tools: &[String], skills: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    if !tools.is_empty() {
        out.push(format!("tools     {}", tools.join(", ")));
    }
    if !skills.is_empty() {
        out.push(format!("skills    {}", skills.join(", ")));
    }
    for h in &manifest.hooks {
        out.push(format!(
            "hook      {} → {}{}",
            h.event,
            h.command,
            if h.block_on_error {
                " (blocks the call when it fails)"
            } else {
                ""
            }
        ));
    }
    for m in &manifest.mcp {
        let target = m
            .command
            .clone()
            .or_else(|| m.url.clone())
            .unwrap_or_default();
        out.push(format!(
            "mcp       {} ({target}); its tools are mcp_{}_… and ask before each call",
            manifest.server_name(&m.name),
            manifest.server_name(&m.name)
        ));
    }
    for c in &manifest.commands {
        let runs = match (c.kind, &c.command) {
            (CommandKind::Exec, Some(program)) => {
                format!(" (runs {program} after approval)")
            }
            _ => String::new(),
        };
        out.push(format!(
            "command   /{}{runs}{}",
            c.name,
            if c.description.is_empty() {
                String::new()
            } else {
                format!(" — {}", c.description)
            }
        ));
    }
    for page in &manifest.pages {
        out.push(format!(
            "page      {} ({}/{}) in the dashboard, sandboxed",
            page.title,
            oscar_plugins::manifest::DASHBOARD_DIR,
            page.file
        ));
    }
    if !manifest.config.is_empty() {
        let keys: Vec<String> = manifest
            .config
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        out.push(format!("settings  {}", keys.join(", ")));
    }
    out
}

fn describe_manifest(manifest: &Manifest) {
    println!(
        "{} {} — {}",
        visible_inline(&manifest.name),
        visible_inline(&manifest.version),
        visible_inline(&manifest.description)
    );
    for (label, value) in [
        ("author", &manifest.author),
        ("license", &manifest.license),
        ("homepage", &manifest.homepage),
        (
            "needs",
            &manifest
                .min_oscar
                .as_ref()
                .map(|v| format!("Oscar {v} or newer")),
        ),
    ] {
        if let Some(v) = value {
            println!("  {label:<9} {}", visible_inline(v));
        }
    }
    println!(
        "  tools are named {}…",
        manifest.tool_prefixes().join("… or ")
    );
}

fn print_report(report: &oscar_skills::hub::guard::Report) {
    for finding in report.findings.iter().take(20) {
        let at = if finding.line > 0 {
            format!("{}:{}", finding.file, finding.line)
        } else {
            finding.file.clone()
        };
        println!(
            "  scan      {} {} {} — {}",
            finding.level.label(),
            finding.rule,
            visible_inline(&at),
            finding.message
        );
    }
    if report.findings.len() > 20 {
        println!("  scan      … {} more", report.findings.len() - 20);
    }
}

fn describe(prepared: &Prepared) {
    let m = &prepared.manifest;
    describe_manifest(m);
    let f = &prepared.fetched;
    println!(
        "  from      {} ({}{})",
        visible_inline(&f.source),
        f.kind,
        f.revision
            .as_deref()
            .map(|r| format!(", {}", &r[..r.len().min(12)]))
            .unwrap_or_default()
    );
    println!(
        "  files     {} ({} KiB)",
        prepared.files.len(),
        prepared.total_bytes().div_ceil(1024)
    );
    let tools: Vec<String> = prepared
        .tools
        .iter()
        .filter_map(|t| t.as_ref().ok())
        .map(|(name, caps)| {
            if caps.is_empty() {
                name.clone()
            } else {
                format!("{name} ({})", caps.join(", "))
            }
        })
        .collect();
    println!("  brings:");
    for line in contents(m, &tools, &prepared.skills) {
        println!("    {}", visible_inline(&line));
    }
    println!("  permissions:");
    for line in m.permissions.lines() {
        println!("    {}", visible_inline(&line));
    }
    print_report(&prepared.report);
    for error in prepared.errors() {
        println!("  problem   {}", visible_inline(&error));
    }
}

/// Dangerous findings stop it unless forced; everything needs a yes.
fn decide(question: &str, dangerous: bool, force: bool, yes: bool, verb: &str) -> Result<()> {
    if dangerous && !force {
        bail!(
            "not {verb}: the scan found dangerous content (above). Read the files; --force {verb} \
             it anyway"
        );
    }
    if yes {
        return Ok(());
    }
    if setup::terminal() {
        if setup::confirm(question, false)? {
            return Ok(());
        }
        bail!("not {verb}");
    }
    bail!("not {verb}: confirm on a terminal, or pass --yes after reading the permissions above")
}

/// A scratch folder for a clone, inside the plugins folder.
struct Scratch(PathBuf);

impl Scratch {
    fn new(plugins: &Plugins) -> Result<Self> {
        let dir = plugins.root().join(format!(
            ".fetch-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_millis()
        ));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn fetch(plugins: &Plugins, source: &Source) -> Result<Prepared> {
    eprintln!("fetching {} …", visible_inline(&source.canonical()));
    let scratch = Scratch::new(plugins)?;
    let fetched = source.fetch(&scratch.0).await.map_err(|e| anyhow!(e))?;
    oscar_plugins::prepare(fetched).map_err(|e| anyhow!(e))
}

async fn install(plugins: &Plugins, raw: &str, force: bool, yes: bool) -> Result<()> {
    let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
    let source = Source::parse(raw, &base).map_err(|e| anyhow!(e))?;
    let prepared = fetch(plugins, &source).await?;
    let name = prepared.manifest.name.clone();
    describe(&prepared);
    if let Some(v) = prepared.manifest.needs_newer(VERSION) {
        bail!("not installed: {name} needs Oscar {v} or newer (`oscar update`)");
    }
    let errors = prepared.errors();
    if !errors.is_empty() {
        bail!("not installed: {name} has problems (above); fix them at its source");
    }
    if plugins.dir(&name).exists() && !force {
        bail!(
            "not installed: {} already exists; `oscar plugins update {name}` updates an installed \
             plugin, --force replaces one installed before",
            plugins.dir(&name).display()
        );
    }
    decide(
        &format!("Install {name} and enable it with these permissions?"),
        prepared.report.dangerous(),
        force,
        yes,
        "installed",
    )?;
    let dir = plugins.install(&prepared, force).map_err(|e| anyhow!(e))?;
    plugins
        .enable(&name, &prepared.manifest)
        .map_err(|e| anyhow!(e))?;
    println!(
        "installed and enabled {name} → {} (new conversations use it; restart a running \
         gateway or dashboard to be sure)",
        dir.display()
    );
    Ok(())
}

fn remove(plugins: &Plugins, name: &str, yes: bool) -> Result<()> {
    find(plugins, name)?;
    if !yes && setup::terminal() && !setup::confirm(&format!("Remove plugin {name}?"), false)? {
        bail!("not removed");
    }
    let dir = plugins.remove(name).map_err(|e| anyhow!(e))?;
    println!("removed {name} ({})", dir.display());
    Ok(())
}

fn enable(plugins: &Plugins, name: &str, force: bool, yes: bool) -> Result<()> {
    let found = find(plugins, name)?;
    let manifest = match (&found.status, &found.manifest) {
        (Status::Invalid(why), _) => bail!("{name} cannot be enabled: {why}"),
        (Status::NeedsNewer(v), _) => bail!("{name} needs Oscar {v} or newer (`oscar update`)"),
        (Status::Enabled, _) => {
            println!("{name} is already enabled");
            return Ok(());
        }
        (_, Some(m)) => m.clone(),
        (_, None) => bail!("{name} has no readable plugin.toml"),
    };
    describe_manifest(&manifest);
    let files = oscar_plugins::source::read_dir_files(&found.dir).map_err(|e| anyhow!(e))?;
    let report = oscar_skills::hub::guard::scan(
        files
            .iter()
            .map(|f| (f.path.as_str(), f.bytes.as_slice(), f.executable)),
    );
    println!("  permissions:");
    for line in manifest.permissions.lines() {
        println!("    {}", visible_inline(&line));
    }
    print_report(&report);
    decide(
        &format!("Enable {name} with these permissions?"),
        report.dangerous(),
        force,
        yes,
        "enabled",
    )?;
    plugins.enable(name, &manifest).map_err(|e| anyhow!(e))?;
    println!("enabled {name}");
    Ok(())
}

fn info(home: &Path, plugins: &Plugins, name: &str) -> Result<()> {
    let found = find(plugins, name)?;
    println!("status    {}", found.status.label());
    println!("folder    {}", found.dir.display());
    if let Some(i) = plugins.lock().unwrap_or_default().plugins.get(name) {
        println!(
            "source    {} ({}{})",
            visible_inline(&i.source),
            i.kind,
            i.revision
                .as_deref()
                .map(|r| format!(", commit {r}"))
                .unwrap_or_default()
        );
        println!("installed {} (updated {})", i.installed_at, i.updated_at);
        println!(
            "content   {}{}",
            i.hash,
            if plugins.edited(name) == Some(true) {
                " — edited since install"
            } else {
                ""
            }
        );
    } else {
        println!("source    placed by hand (no install record)");
    }
    let Some(manifest) = &found.manifest else {
        return Ok(());
    };
    describe_manifest(manifest);
    let tools: Vec<String> = std::fs::read_dir(found.dir.join("tools"))
        .map(|entries| {
            let mut names: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().extension().is_some_and(|x| x == "lua"))
                .filter_map(|e| oscar_lua::LuaTool::load(&e.path()).ok())
                .map(|t| oscar_core::Tool::spec(&t).name)
                .collect();
            names.sort();
            names
        })
        .unwrap_or_default();
    let skills: Vec<String> = std::fs::read_dir(found.dir.join("skills"))
        .map(|entries| {
            let mut names: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().join("SKILL.md").is_file())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect();
            names.sort();
            names
        })
        .unwrap_or_default();
    println!("  brings:");
    for line in contents(manifest, &tools, &skills) {
        println!("    {}", visible_inline(&line));
    }
    println!("  permissions:");
    for line in manifest.permissions.lines() {
        println!("    {}", visible_inline(&line));
    }
    if !found.settings.is_empty() {
        println!("  settings:");
        for (k, v) in &found.settings {
            println!("    {k} = {}", visible_inline(v));
        }
    }
    for (plugin, why) in problems(home, std::slice::from_ref(&found)) {
        if plugin.is_empty() || plugin == name {
            println!("  problem   {}", visible_inline(&why));
        }
    }
    Ok(())
}

fn config(
    plugins: &Plugins,
    name: &str,
    key: Option<String>,
    value: Option<String>,
    reset: bool,
) -> Result<()> {
    let found = find(plugins, name)?;
    let manifest = found
        .manifest
        .as_ref()
        .ok_or_else(|| anyhow!("{name} has no readable plugin.toml"))?;
    match (key, value, reset) {
        (None, _, _) => {
            if found.settings.is_empty() {
                println!("{name} has no settings");
            }
            for (k, v) in &found.settings {
                let default = manifest.config.get(k);
                let note = if default == Some(v) {
                    " (default)".to_string()
                } else {
                    format!(
                        " (default {})",
                        visible_inline(default.map(String::as_str).unwrap_or(""))
                    )
                };
                println!("{k} = {}{note}", visible_inline(v));
            }
            Ok(())
        }
        (Some(key), None, true) => {
            plugins
                .set_setting(manifest, &key, None)
                .map_err(|e| anyhow!(e))?;
            println!("{name}: {key} is back to its default");
            Ok(())
        }
        (Some(key), Some(value), false) => {
            plugins
                .set_setting(manifest, &key, Some(&value))
                .map_err(|e| anyhow!(e))?;
            println!("{name}: {key} = {}", visible_inline(&value));
            Ok(())
        }
        (Some(key), None, false) => match found.settings.get(&key) {
            Some(v) => {
                println!("{}", visible_inline(v));
                Ok(())
            }
            None => bail!("{name} has no setting `{key}`"),
        },
        (Some(_), Some(_), true) => bail!("give a value or --reset, not both"),
    }
}

async fn update(
    plugins: &Plugins,
    only: Option<&str>,
    check: bool,
    force: bool,
    yes: bool,
) -> Result<()> {
    let lock = plugins.lock().map_err(|e| anyhow!(e))?;
    let names: Vec<String> = match only {
        Some(name) if lock.plugins.contains_key(name) => vec![name.to_string()],
        Some(name) => bail!("`{name}` was not installed by `oscar plugins install`"),
        None => lock.plugins.keys().cloned().collect(),
    };
    if names.is_empty() {
        println!("no installed plugins (see `oscar plugins install`)");
        return Ok(());
    }
    let mut failed = 0usize;
    for name in names {
        match update_one(plugins, &name, &lock.plugins[&name], check, force, yes).await {
            Ok(line) => println!("{name}: {line}"),
            Err(e) => {
                failed += 1;
                println!("{name}: {}", visible_inline(&e.to_string()));
            }
        }
    }
    if failed > 0 {
        bail!("{failed} plugin(s) not updated");
    }
    Ok(())
}

async fn update_one(
    plugins: &Plugins,
    name: &str,
    entry: &oscar_plugins::Installed,
    check: bool,
    force: bool,
    yes: bool,
) -> Result<String> {
    let source = Source::parse(&entry.source, Path::new("/")).map_err(|e| anyhow!(e))?;
    let prepared = fetch(plugins, &source).await?;
    if prepared.manifest.name != name {
        bail!(
            "the source now holds plugin `{}`, not `{name}`",
            prepared.manifest.name
        );
    }
    if prepared.hash == entry.hash {
        return Ok("up to date".into());
    }
    let found = find(plugins, name)?;
    let old = found.manifest.clone();
    let added = old
        .as_ref()
        .map(|m| prepared.manifest.permissions.added_since(&m.permissions))
        .unwrap_or_else(|| prepared.manifest.permissions.lines());
    let mut change = format!(
        "update available ({} → {})",
        entry.version, prepared.manifest.version
    );
    if !added.is_empty() {
        change.push_str(&format!("; asks for more: {}", added.join("; ")));
    }
    if check {
        return Ok(change);
    }
    if plugins.edited(name) == Some(true) && !force {
        bail!("{change}, but your copy was edited; --force replaces your edits");
    }
    println!("{name}: {change}");
    describe(&prepared);
    if let Some(v) = prepared.manifest.needs_newer(VERSION) {
        bail!("not updated: it needs Oscar {v} or newer");
    }
    if !prepared.errors().is_empty() {
        bail!("not updated: the new version has problems (above)");
    }
    let was_enabled = found.enabled();
    if added.is_empty() {
        if prepared.report.dangerous() && !force {
            bail!("not updated: the scan found dangerous content (above); --force updates anyway");
        }
    } else {
        decide(
            &format!("Update {name}, accepting the added permissions?"),
            prepared.report.dangerous(),
            force,
            yes,
            "updated",
        )?;
    }
    plugins.install(&prepared, true).map_err(|e| anyhow!(e))?;
    if was_enabled {
        plugins
            .enable(name, &prepared.manifest)
            .map_err(|e| anyhow!(e))?;
    }
    Ok(format!("updated to {}", prepared.manifest.version))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_keeps_a_path_one_word() {
        assert_eq!(shell_quote("/a b/it's.sh"), r"'/a b/it'\''s.sh'");
    }

    #[test]
    fn page_files_have_known_types_only() {
        assert_eq!(page_mime("a/index.html"), Some("text/html; charset=utf-8"));
        assert_eq!(page_mime("app.JS"), Some("text/javascript; charset=utf-8"));
        assert_eq!(page_mime("run.sh"), None);
        assert_eq!(page_mime("noext"), None);
    }

    #[test]
    fn aliases_never_replace_builtin_commands() {
        assert!(builtin_command("help"));
        assert!(builtin_command("model"));
        assert!(!builtin_command("standup"));
    }
}

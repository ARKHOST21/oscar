//! Toolsets: which tools each surface offers the model.
//!
//! Every surface (the terminal chats, `oscar run`, each chat gateway, the
//! API server, editors over ACP, scheduled jobs) starts with every tool it
//! has. `tools` in config.toml applies to all of them, `tools_<surface>` to
//! one, and `--tools` / `--no-tools` to one `oscar run` or `oscar chat`.
//! A disabled tool is not offered to the model at all: not to the main
//! agent, not to scripts (`execute_code`), not to helpers (`task`).
//!
//! A list is names and groups, separated by commas or spaces:
//! - `name` (a tool, a group such as `web`, or a prefix ending in `*`):
//!   a list with at least one plain entry is an allow-list, so the layer
//!   starts from nothing and turns on what it names;
//! - `+name` turns something on without making the list an allow-list;
//! - `-name` (or `!name`) turns it off;
//! - `all` turns everything on, `none` turns everything off.
//!
//! Layers apply in order: `tools`, then `tools_<surface>`, then the flags.
//! An allow-list layer replaces what the layers before it decided.

use std::collections::BTreeMap;

/// Where an agent runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Surface {
    /// `oscar run` and the line chat.
    Cli,
    /// The full-screen chat.
    Tui,
    Matrix,
    Telegram,
    Discord,
    Slack,
    /// The OpenAI-compatible HTTP API.
    Api,
    /// Editors over the Agent Client Protocol.
    Acp,
    /// Scheduled jobs and the board worker.
    Cron,
}

impl Surface {
    pub const ALL: [Surface; 9] = [
        Surface::Cli,
        Surface::Tui,
        Surface::Matrix,
        Surface::Telegram,
        Surface::Discord,
        Surface::Slack,
        Surface::Api,
        Surface::Acp,
        Surface::Cron,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Surface::Cli => "cli",
            Surface::Tui => "tui",
            Surface::Matrix => "matrix",
            Surface::Telegram => "telegram",
            Surface::Discord => "discord",
            Surface::Slack => "slack",
            Surface::Api => "api",
            Surface::Acp => "acp",
            Surface::Cron => "cron",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        Self::ALL.into_iter().find(|s| s.id() == text)
    }

    /// The chat platform a gateway serves, by its name.
    pub fn of_platform(platform: &str) -> Self {
        match platform {
            "telegram" => Surface::Telegram,
            "discord" => Surface::Discord,
            "slack" => Surface::Slack,
            _ => Surface::Matrix,
        }
    }

    /// The variable (and config key) for this surface's list.
    fn variable(self) -> &'static str {
        match self {
            Surface::Cli => "OSCAR_TOOLS_CLI",
            Surface::Tui => "OSCAR_TOOLS_TUI",
            Surface::Matrix => "OSCAR_TOOLS_MATRIX",
            Surface::Telegram => "OSCAR_TOOLS_TELEGRAM",
            Surface::Discord => "OSCAR_TOOLS_DISCORD",
            Surface::Slack => "OSCAR_TOOLS_SLACK",
            Surface::Api => "OSCAR_TOOLS_API",
            Surface::Acp => "OSCAR_TOOLS_ACP",
            Surface::Cron => "OSCAR_TOOLS_CRON",
        }
    }

    /// Someone is watching: background-process notices are shown and wake
    /// the model by default.
    pub fn interactive(self) -> bool {
        matches!(
            self,
            Surface::Cli
                | Surface::Tui
                | Surface::Matrix
                | Surface::Telegram
                | Surface::Discord
                | Surface::Slack
        )
    }
}

/// Tool groups, with what they hold (for `oscar tools list` and the docs).
pub const GROUPS: &[(&str, &str)] = &[
    (
        "files",
        "read_file, write_file, edit_file, patch, search_files, checkpoint",
    ),
    ("shell", "bash, process_manage"),
    ("web", "web_fetch, web_search"),
    ("browser", "browser, browser_vault"),
    (
        "memory",
        "memory, session_search, source_query and the memory provider's tools",
    ),
    (
        "media",
        "vision_analyze, video_analyze, text_to_speech, image_generate",
    ),
    ("mcp", "mcp_list, mcp_call and every mcp_<server>_<tool>"),
    ("jobs", "cronjob, kanban"),
    (
        "skills",
        "skill_view, skills_list, skill_manage, skill_create",
    ),
    ("code", "execute_code"),
    ("delegation", "task, helpers"),
    ("chat", "clarify, todo_list, send_file, send_message"),
    ("lua", "your Lua tools from $OSCAR_HOME/tools"),
];

/// Memory providers' tools carry their provider's name.
const MEMORY_PREFIXES: &[&str] = &[
    "hindsight_",
    "mnemosyne_",
    "honcho_",
    "mem0_",
    "supermemory_",
    "retaindb_",
    "brv_",
    "cognee_",
    "local_memory_",
    "viking_",
    "memori_",
];

/// The group a tool belongs to. `lua` names the user's Lua tools, which
/// the caller knows by name.
pub fn group_of(tool: &str, lua: &[String]) -> &'static str {
    match tool {
        "read_file" | "write_file" | "edit_file" | "patch" | "search_files" | "checkpoint" => {
            "files"
        }
        "bash" | "process_manage" => "shell",
        "web_fetch" | "web_search" | "x_search" => "web",
        "browser" | "browser_vault" => "browser",
        "memory" | "session_search" | "source_query" => "memory",
        "vision_analyze" | "video_analyze" | "text_to_speech" | "image_generate" => "media",
        "cronjob" | "kanban" => "jobs",
        "skill_view" | "skill_create" | "skill_manage" | "skills_list" => "skills",
        "execute_code" => "code",
        "task" | "helpers" => "delegation",
        "clarify" | "todo_list" | "send_file" | "send_message" => "chat",
        t if t.starts_with("mcp_") => "mcp",
        t if MEMORY_PREFIXES.iter().any(|p| t.starts_with(p)) => "memory",
        t if lua.iter().any(|l| l == t) => "lua",
        _ => "other",
    }
}

/// One list of rules and where it came from (for "why").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layer {
    /// e.g. `tools_matrix (config.toml)` or `--no-tools`.
    pub source: String,
    pub text: String,
}

/// Whether a tool is on, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub on: bool,
    pub why: String,
}

/// What one surface offers: a decision per tool, and warnings about names
/// that matched nothing.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub decisions: BTreeMap<String, Decision>,
    pub warnings: Vec<String>,
}

impl Selection {
    /// Tools that are off.
    pub fn disabled(&self) -> Vec<String> {
        self.decisions
            .iter()
            .filter(|(_, d)| !d.on)
            .map(|(name, _)| name.clone())
            .collect()
    }

    pub fn is_on(&self, tool: &str) -> bool {
        self.decisions.get(tool).is_none_or(|d| d.on)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Item {
    On(String),
    Add(String),
    Off(String),
    All,
    None,
}

fn parse_layer(text: &str) -> Vec<Item> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|raw| {
            let lower = raw.to_ascii_lowercase();
            match lower.as_str() {
                "all" | "*" => Item::All,
                "none" => Item::None,
                _ => {
                    if let Some(rest) = lower.strip_prefix('-').or_else(|| lower.strip_prefix('!'))
                    {
                        Item::Off(rest.trim().to_string())
                    } else if let Some(rest) = lower.strip_prefix('+') {
                        Item::Add(rest.trim().to_string())
                    } else {
                        Item::On(lower)
                    }
                }
            }
        })
        .collect()
}

/// More toolset names other agents use, beyond the shared table
/// (`oscar_approval::aliases`, which has `terminal`, `file`, `vision`, …):
/// what they are here. Used only when no tool has the name.
pub const ALIASES: &[(&str, &str)] = &[
    ("process", "shell"),
    ("cronjob", "jobs"),
    ("search", "web"),
    ("delegate", "delegation"),
    ("messaging", "chat"),
];

/// What `name` stands for here: itself, or what its alias names.
fn unalias(name: &str) -> &str {
    ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map(|(_, real)| *real)
        .unwrap_or(name)
}

/// The tools among `tools` that `name` stands for: the tool itself, a
/// group's members, or every tool with a prefix (`mcp_github_*`). A name
/// that is neither a tool nor a group may be an alias (`terminal`).
fn matching<'a>(name: &str, tools: &'a [String], lua: &[String]) -> Vec<&'a String> {
    // Another agent's name for a tool or toolset (`terminal`, `file`,
    // `delegate_task`, `mcp__github__*`) stands for Oscar's.
    let name = &*oscar_approval::aliases::canonical_group(name);
    if let Some(prefix) = name.strip_suffix('*') {
        return tools.iter().filter(|t| t.starts_with(prefix)).collect();
    }
    if GROUPS.iter().any(|(g, _)| *g == name) {
        return tools.iter().filter(|t| group_of(t, lua) == name).collect();
    }
    let exact: Vec<&String> = tools.iter().filter(|t| t.as_str() == name).collect();
    if exact.is_empty() && unalias(name) != name {
        return matching(unalias(name), tools, lua);
    }
    exact
}

/// Decide every tool in `tools` from `layers`, in order. `lua` lists the
/// user's Lua tools (the `lua` group). Names that match nothing are
/// warned about, not refused: a tool may simply not be configured here.
pub fn resolve(tools: &[String], lua: &[String], layers: &[Layer]) -> Selection {
    let mut decisions: BTreeMap<String, Decision> = tools
        .iter()
        .map(|t| {
            (
                t.clone(),
                Decision {
                    on: true,
                    why: "on by default".into(),
                },
            )
        })
        .collect();
    let mut warnings = Vec::new();
    for layer in layers {
        let items = parse_layer(&layer.text);
        if items.is_empty() {
            continue;
        }
        if items.iter().any(|i| matches!(i, Item::On(_))) {
            for d in decisions.values_mut() {
                *d = Decision {
                    on: false,
                    why: format!("not listed in {}", layer.source),
                };
            }
        }
        for item in items {
            let (name, on, label) = match &item {
                Item::All => {
                    for d in decisions.values_mut() {
                        *d = Decision {
                            on: true,
                            why: format!("`all` in {}", layer.source),
                        };
                    }
                    continue;
                }
                Item::None => {
                    for d in decisions.values_mut() {
                        *d = Decision {
                            on: false,
                            why: format!("`none` in {}", layer.source),
                        };
                    }
                    continue;
                }
                Item::On(n) => (n, true, n.clone()),
                Item::Add(n) => (n, true, format!("+{n}")),
                Item::Off(n) => (n, false, format!("-{n}")),
            };
            let hits = matching(name, tools, lua);
            if hits.is_empty() {
                let known_group = GROUPS.iter().any(|(g, _)| *g == unalias(name));
                if !known_group {
                    warnings.push(format!(
                        "{}: `{name}` is not a tool or group available here",
                        layer.source
                    ));
                }
                continue;
            }
            for tool in hits {
                if let Some(d) = decisions.get_mut(tool.as_str()) {
                    *d = Decision {
                        on,
                        why: format!("`{label}` in {}", layer.source),
                    };
                }
            }
        }
    }
    Selection {
        decisions,
        warnings,
    }
}

/// The configured layers for `surface`: `tools`, then `tools_<surface>`,
/// read like every other setting (environment, then config.toml).
pub fn configured_layers(lookup: &dyn Fn(&str) -> Option<String>, surface: Surface) -> Vec<Layer> {
    let mut layers = Vec::new();
    if let Some(text) = lookup("OSCAR_TOOLS") {
        layers.push(Layer {
            source: "`tools`".into(),
            text,
        });
    }
    if let Some(text) = lookup(surface.variable()) {
        layers.push(Layer {
            source: format!("`tools_{}`", surface.id()),
            text,
        });
    }
    layers
}

/// `--tools` / `--no-tools` of one run or chat, as layers after the
/// configured ones.
pub fn flag_layers(tools: Option<&str>, no_tools: Option<&str>) -> Vec<Layer> {
    let mut layers = Vec::new();
    if let Some(list) = tools.filter(|t| !t.trim().is_empty()) {
        layers.push(Layer {
            source: "--tools".into(),
            text: list.to_string(),
        });
    }
    if let Some(list) = no_tools.filter(|t| !t.trim().is_empty()) {
        // Every entry turns something off, whatever prefix it was given.
        let text = list
            .split(|c: char| c == ',' || c.is_whitespace())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("-{}", s.trim_start_matches(['-', '!', '+'])))
            .collect::<Vec<_>>()
            .join(",");
        layers.push(Layer {
            source: "--no-tools".into(),
            text,
        });
    }
    layers
}

/// The selection for one agent: the tools in `registry` plus the two added
/// around it (`execute_code`, `task`), decided by the configured layers
/// and this run's flags. Warnings are logged once per process.
pub fn select(
    cfg: &crate::Cfg,
    surface: Surface,
    registry: &oscar_core::tool::Registry,
    lua: &[String],
) -> Selection {
    use oscar_core::Toolbox;
    let mut names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    names.extend([
        "execute_code".to_string(),
        "task".to_string(),
        "helpers".to_string(),
    ]);
    let selection = resolve(&names, lua, &layers(cfg, surface));
    static WARNED: std::sync::Once = std::sync::Once::new();
    if !selection.warnings.is_empty() {
        let warnings = selection.warnings.clone();
        WARNED.call_once(|| {
            for w in warnings {
                tracing::warn!("toolsets: {w}");
            }
        });
    }
    selection
}

/// Whether the configured rules and this run's flags leave `tool` on for
/// `surface` (the background skill review asks about `skill_manage`).
pub fn offers(cfg: &crate::Cfg, surface: Surface, tool: &str) -> bool {
    resolve(&[tool.to_string()], &[], &layers(cfg, surface)).is_on(tool)
}

/// Every layer for `surface`: config, then this run's flags.
fn layers(cfg: &crate::Cfg, surface: Surface) -> Vec<Layer> {
    let lookup = crate::connectors::Lookup::load(&cfg.home);
    let mut layers = configured_layers(&lookup.as_fn(), surface);
    layers.extend(cfg.tool_flags.iter().cloned());
    layers
}

#[derive(clap::Subcommand, Debug)]
pub enum ToolsCmd {
    /// Every tool a surface can offer: on or off, and why.
    List {
        /// cli, tui, matrix, telegram, discord, slack, api, acp or cron (default:
        /// all of them, one after the other).
        #[arg(long)]
        surface: Option<String>,
    },
}

/// The tools a surface can have, for listing: the built-in and configured
/// ones, the conversation's, and what that surface adds itself.
fn catalogue(cfg: &crate::Cfg, surface: Surface) -> (Vec<String>, Vec<String>) {
    use oscar_core::Toolbox;
    let jail = oscar_tools::Jail::detect(&cfg.workspace);
    let registry = crate::builtin_registry(cfg, &jail, Some(surface), None);
    let (lua, _) = crate::lua_tools(cfg, &registry);
    let lua: Vec<String> = lua.iter().map(|t| oscar_core::Tool::spec(t).name).collect();
    let mut names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
    names.extend(lua.iter().cloned());
    for always in [
        "session_search",
        "todo_list",
        "process_manage",
        "kanban",
        "execute_code",
        "task",
        "helpers",
    ] {
        names.push(always.into());
    }
    let browser = crate::connectors::browser(&crate::connectors::Lookup::load(&cfg.home)).is_some();
    if browser {
        names.push("browser".into());
        if surface != Surface::Cron {
            names.push("browser_vault".into());
        }
    }
    let extra: &[&str] = match surface {
        Surface::Cli | Surface::Tui => &["clarify", "cronjob", "send_message"],
        Surface::Matrix | Surface::Telegram | Surface::Discord | Surface::Slack => {
            &["clarify", "send_file", "send_message", "cronjob"]
        }
        Surface::Api | Surface::Acp => &["clarify"],
        Surface::Cron => &["send_file"],
    };
    names.extend(extra.iter().map(|s| s.to_string()));
    names.sort();
    names.dedup();
    (names, lua)
}

/// `oscar tools list [--surface S]`.
pub fn run(cfg: &crate::Cfg, cmd: ToolsCmd) -> anyhow::Result<()> {
    let ToolsCmd::List { surface } = cmd;
    let surfaces: Vec<Surface> = match surface {
        Some(text) => vec![Surface::parse(&text).ok_or_else(|| {
            anyhow::anyhow!(
                "unknown surface `{text}`; one of {}",
                Surface::ALL.map(Surface::id).join(", ")
            )
        })?],
        None => Surface::ALL.to_vec(),
    };
    for (i, surface) in surfaces.iter().enumerate() {
        if i > 0 {
            println!();
        }
        let (names, lua) = catalogue(cfg, *surface);
        let selection = resolve(&names, &lua, &layers(cfg, *surface));
        let on = selection.decisions.values().filter(|d| d.on).count();
        println!(
            "{} — {on} of {} tools on",
            surface.id(),
            selection.decisions.len()
        );
        print!("{}", table(&selection, &lua));
        for w in &selection.warnings {
            println!("  warning: {w}");
        }
    }
    println!(
        "\nGroups: {}. Set `tools` / `tools_<surface>` in config.toml; tools that \
         need configuring appear once they are configured.",
        GROUPS
            .iter()
            .map(|(g, _)| *g)
            .collect::<Vec<_>>()
            .join(", ")
    );
    Ok(())
}

/// One surface's tools as `oscar tools list --surface` shows them, with the
/// groups (`/toolsets` in the chats).
pub fn surface_text(cfg: &crate::Cfg, surface: Surface) -> String {
    let (names, lua) = catalogue(cfg, surface);
    let selection = resolve(&names, &lua, &layers(cfg, surface));
    let on = selection.decisions.values().filter(|d| d.on).count();
    let mut out = format!(
        "{} — {on} of {} tools on\n{}",
        surface.id(),
        selection.decisions.len(),
        table(&selection, &lua)
    );
    for w in &selection.warnings {
        out.push_str(&format!("  warning: {w}\n"));
    }
    out.push_str("\nGroups:\n");
    for (group, holds) in GROUPS {
        out.push_str(&format!("  {group:<10}  {holds}\n"));
    }
    out.push_str(
        "Set `tools` / `tools_<surface>` in config.toml (`/tools disable <name>` turns one off \
         for this session).",
    );
    out
}

/// Rows for `oscar tools list`: tool, group, on/off, why.
pub fn table(selection: &Selection, lua: &[String]) -> String {
    let width = selection
        .decisions
        .keys()
        .map(|k| k.len())
        .max()
        .unwrap_or(4)
        .max(4);
    let mut out = String::new();
    for (name, decision) in &selection.decisions {
        out.push_str(&format!(
            "{name:<width$}  {:<10}  {:<3}  {}\n",
            group_of(name, lua),
            if decision.on { "on" } else { "off" },
            decision.why
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn layer(source: &str, text: &str) -> Layer {
        Layer {
            source: source.into(),
            text: text.into(),
        }
    }

    const TOOLS: &[&str] = &[
        "read_file",
        "write_file",
        "bash",
        "process_manage",
        "web_fetch",
        "web_search",
        "browser",
        "mcp_github_issues",
        "mcp_list",
        "execute_code",
        "task",
        "honcho_search",
        "my_lua",
    ];

    #[test]
    fn other_agents_tool_and_toolset_names_work_in_lists() {
        let s = resolve(
            &names(TOOLS),
            &[],
            &[layer(
                "`tools`",
                "terminal, file, web_extract, mcp__github__*",
            )],
        );
        for on in [
            "bash",
            "process_manage",
            "read_file",
            "web_fetch",
            "mcp_github_issues",
        ] {
            assert!(s.is_on(on), "{on}");
        }
        assert!(!s.is_on("web_search"));
        assert!(!s.is_on("browser"));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        let s = resolve(&names(TOOLS), &[], &[layer("`tools`", "-terminal")]);
        assert!(!s.is_on("bash") && !s.is_on("process_manage"));
    }

    #[test]
    fn everything_is_on_without_rules() {
        let s = resolve(&names(TOOLS), &[], &[]);
        assert!(s.disabled().is_empty());
        assert_eq!(s.decisions["bash"].why, "on by default");
    }

    #[test]
    fn more_toolset_names_of_other_agents_work_too() {
        let s = resolve(
            &names(TOOLS),
            &[],
            &[layer("--tools", "search, delegate, process")],
        );
        assert!(
            s.is_on("web_fetch") && s.is_on("web_search"),
            "search = web"
        );
        assert!(s.is_on("task"), "delegate = delegation");
        assert!(
            s.is_on("bash") && s.is_on("process_manage"),
            "process = shell"
        );
        assert!(!s.is_on("read_file") && !s.is_on("browser"));
        assert!(s.warnings.is_empty(), "{:?}", s.warnings);
        let s = resolve(&names(TOOLS), &[], &[layer("--no-tools", "-search")]);
        assert!(!s.is_on("web_fetch"));
        // A real tool's name is never read as an alias.
        assert_eq!(unalias("bash"), "bash");
        for (alias, real) in ALIASES {
            assert!(GROUPS.iter().any(|(g, _)| g == real), "{alias} -> {real}");
        }
    }

    #[test]
    fn minus_turns_groups_and_tools_off_and_says_where() {
        let s = resolve(
            &names(TOOLS),
            &[],
            &[layer("`tools`", "-web, !browser -mcp_github_*")],
        );
        assert_eq!(
            s.disabled(),
            names(&["browser", "mcp_github_issues", "web_fetch", "web_search"])
        );
        assert_eq!(s.decisions["web_fetch"].why, "`-web` in `tools`");
        assert!(s.is_on("mcp_list"));
    }

    #[test]
    fn a_plain_entry_makes_an_allow_list_and_later_layers_refine_it() {
        let s = resolve(
            &names(TOOLS),
            &names(&["my_lua"]),
            &[
                layer("`tools`", "-browser"),
                layer("`tools_matrix`", "files, shell, lua"),
                layer("--no-tools", "-process_manage"),
            ],
        );
        let on: Vec<&String> = s
            .decisions
            .iter()
            .filter(|(_, d)| d.on)
            .map(|(n, _)| n)
            .collect();
        assert_eq!(on, ["bash", "my_lua", "read_file", "write_file"]);
        assert_eq!(s.decisions["task"].why, "not listed in `tools_matrix`");
        assert_eq!(
            s.decisions["process_manage"].why,
            "`-process_manage` in --no-tools"
        );
    }

    #[test]
    fn plus_adds_back_without_resetting() {
        let s = resolve(
            &names(TOOLS),
            &[],
            &[layer("x", "-web +web_fetch"), layer("y", "none +bash")],
        );
        assert_eq!(s.decisions.iter().filter(|(_, d)| d.on).count(), 1, "{s:?}");
        assert!(s.is_on("bash"));
        let s = resolve(&names(TOOLS), &[], &[layer("x", "-web +web_fetch")]);
        assert!(s.is_on("web_fetch") && !s.is_on("web_search"));
    }

    #[test]
    fn unknown_names_warn_but_known_groups_with_no_tools_do_not() {
        let s = resolve(&names(TOOLS), &[], &[layer("`tools`", "-jobs, -nosuch")]);
        assert_eq!(s.warnings.len(), 1);
        assert!(s.warnings[0].contains("nosuch"), "{:?}", s.warnings);
    }

    #[test]
    fn groups_cover_providers_mcp_and_lua() {
        let lua = names(&["my_lua"]);
        assert_eq!(group_of("honcho_search", &lua), "memory");
        assert_eq!(group_of("mcp_x_y", &lua), "mcp");
        assert_eq!(group_of("my_lua", &lua), "lua");
        assert_eq!(group_of("task", &lua), "delegation");
        assert_eq!(group_of("something", &lua), "other");
    }

    #[test]
    fn flags_become_layers_and_no_tools_only_turns_off() {
        let layers = flag_layers(Some("files,web"), Some("+bash, web_search"));
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[1].text, "-bash,-web_search");
        let s = resolve(&names(TOOLS), &[], &layers);
        assert!(s.is_on("read_file") && s.is_on("web_fetch"));
        assert!(!s.is_on("bash") && !s.is_on("web_search") && !s.is_on("task"));
    }

    #[test]
    fn surfaces_parse_and_read_their_own_variable() {
        assert_eq!(Surface::parse(" Matrix "), Some(Surface::Matrix));
        assert_eq!(Surface::parse("nope"), None);
        let lookup = |name: &str| match name {
            "OSCAR_TOOLS" => Some("-browser".to_string()),
            "OSCAR_TOOLS_API" => Some("files".to_string()),
            _ => None,
        };
        let layers = configured_layers(&lookup, Surface::Api);
        assert_eq!(layers.len(), 2);
        assert_eq!(layers[1].source, "`tools_api`");
        assert_eq!(configured_layers(&lookup, Surface::Cli).len(), 1);
    }
}

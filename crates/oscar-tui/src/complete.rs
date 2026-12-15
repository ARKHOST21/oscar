//! The `/` command palette: what commands exist and what Tab offers.

/// One chat command as the palette shows it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Command {
    pub name: &'static str,
    /// Argument hint shown after the name ("" when it takes none).
    pub args: &'static str,
    pub help: &'static str,
}

pub const COMMANDS: &[Command] = &[
    Command {
        name: "/help",
        args: "",
        help: "commands and keys",
    },
    Command {
        name: "/model",
        args: "[id]",
        help: "pick or switch the model: id, provider:model, alias, reset (--global saves, --reasoning sets, --once: the next turn only)",
    },
    Command {
        name: "/undo",
        args: "",
        help: "remove your last message and its reply",
    },
    Command {
        name: "/retry",
        args: "",
        help: "ask your last message again",
    },
    Command {
        name: "/new",
        args: "",
        help: "start a new session (/reset)",
    },
    Command {
        name: "/resume",
        args: "[id|title]",
        help: "continue an earlier session (no name: pick from a list)",
    },
    Command {
        name: "/sessions",
        args: "",
        help: "recent sessions: pick one to continue",
    },
    Command {
        name: "/inbox",
        args: "[n|read all|remove n]",
        help: "results of your scheduled jobs: open one to continue its conversation",
    },
    Command {
        name: "/branch",
        args: "[title]",
        help: "fork this session here and continue in the copy (/fork)",
    },
    Command {
        name: "/handoff",
        args: "<telegram|discord|slack|matrix> [chat]",
        help: "move this session to a chat (a new thread where it can); !handoff cli brings it back",
    },
    Command {
        name: "/rewind",
        args: "[n]",
        help: "remove the last n exchanges (Esc Esc: edit your last message)",
    },
    Command {
        name: "/title",
        args: "[text]",
        help: "show or set this session's title",
    },
    Command {
        name: "/save",
        args: "[md|json|html]",
        help: "write this session to a file in the workspace",
    },
    Command {
        name: "/insights",
        args: "[days]",
        help: "sessions, tokens, cost, models and tools over the last days",
    },
    Command {
        name: "/cost",
        args: "",
        help: "tokens and cost for this session",
    },
    Command {
        name: "/usage",
        args: "",
        help: "tokens and cost for this session (as /cost)",
    },
    Command {
        name: "/queue",
        args: "[text|list|add|edit n|rm n|move n m|clear|run]",
        help: "queue a message for after this turn; alone: the queue; edit, rm, move or clear it (/q)",
    },
    Command {
        name: "/steer",
        args: "<text>",
        help: "add a message to the running turn after its next tool result (/s)",
    },
    Command {
        name: "/stop",
        args: "",
        help: "stop the running turn (like Ctrl-C on an empty prompt)",
    },
    Command {
        name: "/btw",
        args: "<question>",
        help: "a side question about the conversation; the turn keeps running",
    },
    Command {
        name: "/bg",
        args: "[prompt|stop <id>]",
        help: "run a prompt as a background session; alone: list them",
    },
    Command {
        name: "/agents",
        args: "[id|stop <id>|steer <id> <text>]",
        help: "helpers and background processes of this chat (Ctrl+T: the live monitor; /tasks)",
    },
    Command {
        name: "/busy",
        args: "[interrupt|queue|steer]",
        help: "what Enter does while Oscar works",
    },
    Command {
        name: "/approvals",
        args: "[ask|auto|smart|never|yolo] [save]",
        help: "show or change the approval mode for this session (save keeps it)",
    },
    Command {
        name: "/yolo",
        args: "[off] [save]",
        help: "approvals yolo for this session: dangerous commands run too, without asking",
    },
    Command {
        name: "/goal",
        args: "[text|status|pause|resume|clear]",
        help: "a standing goal Oscar keeps working toward, turn after turn",
    },
    Command {
        name: "/compress",
        args: "[focus|here n] [--preview]",
        help: "summarise the older part of the conversation now (here n keeps the last n exchanges; --preview only shows what would go)",
    },
    Command {
        name: "/reasoning",
        args: "[level|show|hide]",
        help: "how hard the model thinks (none, minimal, low … xhigh, max; add save to keep), and whether you see it",
    },
    Command {
        name: "/fast",
        args: "[on|off]",
        help: "priority processing where the provider offers it (OpenAI, Anthropic fast mode)",
    },
    Command {
        name: "/image",
        args: "<path>",
        help: "attach an image to your next message (/image clear drops them)",
    },
    Command {
        name: "/paste",
        args: "",
        help: "attach the image on the clipboard to your next message (as Ctrl+V / Alt+V)",
    },
    Command {
        name: "/prompt",
        args: "[text]",
        help: "write the message in $EDITOR (as Ctrl+G); it comes back to the input box",
    },
    Command {
        name: "/memory",
        args: "[user|pending|approve <id>|reject <id>]",
        help: "show memory cards, or decide on changes waiting for approval",
    },
    Command {
        name: "/refine",
        args: "",
        help: "review this conversation now for memories and skills, and show what was kept",
    },
    Command {
        name: "/learn",
        args: "<url|path|text>",
        help: "turn a source into a skill, written at once or proposed (a large one gets reference files)",
    },
    Command {
        name: "/review",
        args: "[focus]",
        help: "an independent reviewer checks the recent work and reports back",
    },
    Command {
        name: "/curator",
        args: "[status|run]",
        help: "the skill curator: what it manages and protects, or run it now",
    },
    Command {
        name: "/bundle",
        args: "[name] [prompt]",
        help: "load a bundle of skills for this message; alone, the bundles",
    },
    Command {
        name: "/proposals",
        args: "",
        help: "skills proposed from your work, waiting for you",
    },
    Command {
        name: "/accept",
        args: "<id>… | all",
        help: "accept skill proposals",
    },
    Command {
        name: "/reject",
        args: "<id>… | all",
        help: "reject skill proposals",
    },
    Command {
        name: "/checkpoint",
        args: "",
        help: "list checkpoints",
    },
    Command {
        name: "/rollback",
        args: "[list|diff n|n [file…]|--all]",
        help: "list automatic checkpoints, show one's changes, or put a turn's files back and rewind the chat to it (asks first)",
    },
    Command {
        name: "/cron",
        args: "[status|run|pause|resume|cancel|remove|runs <id>|pause-all|resume-all]",
        help: "scheduled jobs: list them, their status, or act on one",
    },
    Command {
        name: "/blueprint",
        args: "[name [key=value…]|confirm|cancel]",
        help: "a scheduled job from ready-made ones (daily digest, price watch, …), shown before it is created",
    },
    Command {
        name: "/suggestions",
        args: "",
        help: "scheduled jobs proposed from your recent sessions (automation_suggestions = on; read locally)",
    },
    Command {
        name: "/reload-mcp",
        args: "",
        help: "read mcp.json again and reconnect the MCP servers",
    },
    Command {
        name: "/kanban",
        args: "[board|#card]",
        help: "the board you share with Oscar",
    },
    Command {
        name: "/voice",
        args: "[on|off|reply off|voice|always|status]",
        help: "voice mode in the full-screen chat: Ctrl+B records, replies spoken",
    },
    Command {
        name: "/browser",
        args: "[connect [url]|disconnect|close|status]",
        help: "attach the browser tool to your running Chrome, or see its sessions",
    },
    Command {
        name: "/personality",
        args: "[name|list|off]",
        help: "a tone preset for this session, after SOUL.md (saved with the session)",
    },
    Command {
        name: "/worktree",
        args: "[list|new [label]|switch <name|main>]",
        help: "work in a git worktree for this session: make one, switch, or list them",
    },
    Command {
        name: "/theme",
        args: "[name]",
        help: "show or switch the colour theme (oscar, tokyo-night, gruvbox, catppuccin, nord, dracula, one-dark, monokai, rose-pine, kanagawa, everforest, solarized-dark, ayu-dark, nightfox, light, auto, or a skin)",
    },
    Command {
        name: "/clear",
        args: "",
        help: "clear the screen and start a new session (the old one is kept: /resume)",
    },
    Command {
        name: "/mouse",
        args: "[on|off]",
        help: "the mouse wheel scrolls the transcript (off: the terminal selects text)",
    },
    Command {
        name: "/status",
        args: "",
        help: "model, provider, session, approvals, context, tokens, cost, folder and git branch",
    },
    Command {
        name: "/context",
        args: "",
        help: "what fills the context window: system prompt, skills, tools, conversation, files (/ctx)",
    },
    Command {
        name: "/tools",
        args: "[enable|disable <name>]",
        help: "the tools of this session; turn one off, or back on, for this session",
    },
    Command {
        name: "/copy",
        args: "[n]",
        help: "copy the last reply (or the nth from last) to the clipboard",
    },
    Command {
        name: "/diff",
        args: "[--stat] [path…]",
        help: "git changes in the workspace since this session started",
    },
    Command {
        name: "/init",
        args: "[notes]",
        help: "write or refresh AGENTS.md from the repository (the write asks like any write)",
    },
    Command {
        name: "/plan",
        args: "<task>",
        help: "a plan only, with read-only tools and no changes; then asks whether to carry it out",
    },
    Command {
        name: "/reload",
        args: "",
        help: "read config.toml, skills and context files (AGENTS.md…) again",
    },
    Command {
        name: "/verbose",
        args: "[off|brief|normal|full]",
        help: "how much tool activity the transcript shows (alone: the next level)",
    },
    Command {
        name: "/heartbeat",
        args: "[every <interval> [prompt]|status|pause|resume|clear]",
        help: "a check-in turn in this session whenever it is idle and the interval has passed",
    },
    Command {
        name: "/loop",
        args: "[<interval> <prompt> [--times n]|status|pause|resume|stop]",
        help: "repeat a prompt in this session every interval, until /loop stop",
    },
    Command {
        name: "/subgoal",
        args: "[text|remove n|clear]",
        help: "add a criterion the active /goal must also meet; alone: the list",
    },
    Command {
        name: "/commands",
        args: "",
        help: "search every command, skill and quick command (as Ctrl+P)",
    },
    Command {
        name: "/timestamps",
        args: "[off|time|full]",
        help: "times beside your messages and Oscar's replies",
    },
    Command {
        name: "/pet",
        args: "[list|on|still|off|<name>|new <description>|again|save|edit|reload]",
        help: "the pixel pet that shows what Oscar is doing; new draws one",
    },
    Command {
        name: "/todo",
        args: "",
        help: "the conversation's task list",
    },
    Command {
        name: "/history",
        args: "[n]",
        help: "the last exchanges of this session (10 by default)",
    },
    Command {
        name: "/skills",
        args: "[bundled|custom|off|show <name>|disable|enable <names…>|categories|search <words>|install <hub-id>|install confirm|pending|approve <id…|all>|reject <id…|all>|diff <id>|approval on|off]",
        help: "your skills and where they come from; turn them off or on; search the hubs, or fetch and scan one (installed only after confirm); the proposals waiting for you",
    },
    Command {
        name: "/config",
        args: "[key [value]]",
        help: "show the settings (secrets masked) or check and set one",
    },
    Command {
        name: "/toolsets",
        args: "",
        help: "the tool groups and which tools this chat offers",
    },
    Command {
        name: "/plugins",
        args: "",
        help: "installed plugins and their status",
    },
    Command {
        name: "/version",
        args: "",
        help: "Oscar's version",
    },
    Command {
        name: "/update",
        args: "[--check|confirm]",
        help: "look for a new signed release, then install it only after confirm",
    },
    Command {
        name: "/debug",
        args: "",
        help: "paths, settings, keys by name and recent errors (nothing secret)",
    },
    Command {
        name: "/focus",
        args: "[on|off]",
        help: "hide the dock and the status line: only the conversation and the prompt",
    },
    Command {
        name: "/statusbar",
        args: "[on|off|reset|field,field…]",
        help: "show, hide or pick the status line's fields for this chat",
    },
    Command {
        name: "/moa",
        args: "<preset> <prompt>",
        help: "one turn through a mixture-of-agents preset, then back to your model",
    },
    Command {
        name: "/exit",
        args: "",
        help: "leave (/quit works too)",
    },
];

/// Other names for commands: typed, they run the command they stand for.
pub const ALIASES: &[(&str, &str)] = &[
    ("/reset", "/new"),
    ("/fork", "/branch"),
    ("/q", "/queue"),
    ("/s", "/steer"),
    ("/tasks", "/agents"),
    ("/ctx", "/context"),
    ("/quit", "/exit"),
];

/// A typed command line as the chats handle it: the command word in lower
/// case (`/HELP` is `/help`) and an alias replaced by the command it
/// stands for (`/q later` is `/queue later`). The arguments stay as typed.
/// Anything that is not a `/command` comes back unchanged.
pub fn normalize(line: &str) -> String {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('/') || trimmed.starts_with("//") {
        return line.to_string();
    }
    let (word, rest) = match trimmed.find(char::is_whitespace) {
        Some(at) => (&trimmed[..at], &trimmed[at..]),
        None => (trimmed, ""),
    };
    let lower = word.to_lowercase();
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == lower)
        .map(|(_, to)| to.to_string())
        .unwrap_or(lower);
    format!("{name}{rest}")
}

/// The command closest to an unknown `name` (a typo, a missing letter), from
/// the built-in commands, their aliases and `extra` (skills, quick
/// commands): `None` when nothing is close.
pub fn closest(name: &str, extra: &[String]) -> Option<String> {
    let name = name.trim().to_lowercase();
    let name = name.split_whitespace().next().unwrap_or("");
    if name.chars().count() < 3 {
        return None;
    }
    let mut pool: Vec<String> = COMMANDS.iter().map(|c| c.name.to_string()).collect();
    pool.extend(ALIASES.iter().map(|(a, _)| a.to_string()));
    pool.extend(extra.iter().map(|e| {
        if e.starts_with('/') {
            e.clone()
        } else {
            format!("/{e}")
        }
    }));
    // A command the name starts (`/comp` → `/compress`) first.
    if let Some(prefixed) = pool
        .iter()
        .filter(|c| c.starts_with(name) && c.len() > name.len())
        .min_by_key(|c| c.len())
    {
        return Some(prefixed.clone());
    }
    let limit = match name.chars().count() {
        0..=4 => 1,
        5..=8 => 2,
        _ => 3,
    };
    pool.into_iter()
        .map(|c| (edit_distance(name, &c), c))
        .filter(|(d, _)| *d <= limit)
        .min_by(|a, b| a.0.cmp(&b.0).then(a.1.len().cmp(&b.1.len())))
        .map(|(_, c)| c)
}

/// Levenshtein distance, by characters.
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut row: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let current = row[j + 1];
            row[j + 1] = if ca == cb {
                previous
            } else {
                1 + previous.min(row[j]).min(row[j + 1])
            };
            previous = current;
        }
    }
    row[b.len()]
}

/// One completion: what the input becomes, and how the palette shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub replacement: String,
    pub label: String,
    pub help: String,
}

/// Paths for `@` references: what the text after `@` can become. The CLI
/// implements it with the same reach rules as `read_file`; this crate does
/// no I/O of its own.
pub trait PathSource: Send + Sync + std::fmt::Debug {
    /// Completions of `partial`, folders ending in `/`.
    fn complete(&self, partial: &str) -> Vec<String>;
}

/// The skill proposals waiting, for `/accept <Tab>`: read when asked (the
/// review adds them during a chat, accepting removes them).
pub trait ProposalSource: Send + Sync + std::fmt::Debug {
    /// Each waiting proposal: id, skill name, what it is for.
    fn waiting(&self) -> Vec<(String, String, String)>;
}

/// Completion sources that change at runtime (models, sessions).
#[derive(Debug, Clone, Default)]
pub struct Completer {
    pub models: Vec<String>,
    pub sessions: Vec<String>,
    /// Titles by session id, shown beside `/resume` completions.
    pub session_titles: std::collections::HashMap<String, String>,
    /// The provider's live/cached model list, once loaded: what `/model`
    /// validates against. Empty until then (only routing is checked).
    pub models_from_catalog: Vec<String>,
    /// What shows beside each `/model` completion: the provider (or
    /// subscription) it runs on, the lab and the context window
    /// (`OpenCode Go · Z.ai · 1000k window`). Missing: "model".
    pub model_notes: std::collections::HashMap<String, String>,
    /// Where `@path` completions come from; none: no `@` completion.
    pub paths: Option<std::sync::Arc<dyn PathSource>>,
    /// Skills usable as commands (`/<name> [prompt]`): name and description.
    /// Built-in commands win over a skill of the same name.
    pub skills: Vec<(String, String)>,
    /// Quick commands from config.toml (`[[quick_commands]]`): name and
    /// what they do. Built-in commands win over them too.
    pub quick: Vec<(String, String)>,
    /// The tools of this session, for `/tools enable|disable <Tab>`.
    pub tools: Vec<String>,
    /// The skill proposals, for `/accept <Tab>` and friends; none: no
    /// completion of ids.
    pub proposals: Option<std::sync::Arc<dyn ProposalSource>>,
}

impl Completer {
    /// Suggestions for the whole input line. Empty when the input is not a
    /// command or nothing matches.
    pub fn suggest(&self, input: &str) -> Vec<Suggestion> {
        if let Some(found) = self.suggest_path(input) {
            return found;
        }
        if let Some(found) = self.suggest_proposals(input) {
            return found;
        }
        if !input.starts_with('/') || input.contains('\n') {
            return Vec::new();
        }
        match input.split_once(' ') {
            None => {
                // Commands are found in any case (`/HEL` offers `/help`).
                let input = input.to_lowercase();
                let input = input.as_str();
                let mut found: Vec<Suggestion> = COMMANDS
                    .iter()
                    .filter(|c| c.name.starts_with(input))
                    .map(|c| Suggestion {
                        replacement: if c.args.is_empty() {
                            c.name.to_string()
                        } else {
                            format!("{} ", c.name)
                        },
                        label: if c.args.is_empty() {
                            c.name.to_string()
                        } else {
                            format!("{} {}", c.name, c.args)
                        },
                        help: c.help.to_string(),
                    })
                    .collect();
                found.extend(
                    self.skills
                        .iter()
                        .filter(|(name, _)| {
                            let command = format!("/{name}");
                            command.starts_with(input) && !is_command(&command)
                        })
                        .map(|(name, help)| Suggestion {
                            replacement: format!("/{name} "),
                            label: format!("/{name} [prompt]"),
                            help: format!("skill: {}", help.chars().take(80).collect::<String>()),
                        }),
                );
                found.extend(
                    self.quick
                        .iter()
                        .filter(|(name, _)| {
                            let command = format!("/{name}");
                            command.starts_with(input) && !is_command(&command)
                        })
                        .map(|(name, help)| Suggestion {
                            replacement: format!("/{name}"),
                            label: format!("/{name}"),
                            help: format!(
                                "quick command: {}",
                                help.chars().take(80).collect::<String>()
                            ),
                        }),
                );
                found
            }
            Some((command, arg)) if command == "/tools" && arg.trim_start().contains(' ') => {
                // `/tools disable <Tab>`: the session's tools.
                let arg = arg.trim_start();
                let (action, name) = arg.split_once(' ').unwrap_or((arg, ""));
                if !matches!(action, "enable" | "disable") {
                    return Vec::new();
                }
                let name = name.trim_start();
                self.tools
                    .iter()
                    .filter(|t| t.starts_with(name) && t.as_str() != name)
                    .map(|t| Suggestion {
                        replacement: format!("/tools {action} {t}"),
                        label: t.clone(),
                        help: format!("{action} it for this session"),
                    })
                    .collect()
            }
            Some((command, arg)) => {
                let (pool, help): (Vec<&str>, &str) = match command {
                    "/model" => (self.models.iter().map(String::as_str).collect(), "model"),
                    "/resume" => (
                        self.sessions.iter().map(String::as_str).collect(),
                        "session",
                    ),
                    "/memory" => (
                        vec!["user", "pending", "approve", "reject"],
                        "the user profile, or changes waiting for approval",
                    ),
                    "/save" => (vec!["md", "json", "html"], "file format"),
                    "/theme" => (crate::theme::ThemeName::ids(), "colour theme"),
                    "/reasoning" => (
                        vec![
                            "none", "minimal", "low", "medium", "high", "xhigh", "max", "show",
                            "hide",
                        ],
                        "reasoning effort, or show/hide it",
                    ),
                    "/mouse" => (vec!["on", "off"], "mouse wheel scrolling"),
                    "/fast" => (vec!["on", "off"], "priority processing"),
                    "/busy" => (
                        vec!["interrupt", "queue", "steer"],
                        "what Enter does while Oscar works",
                    ),
                    "/approvals" => (
                        vec!["ask", "auto", "smart", "never", "yolo", "save"],
                        "approval mode",
                    ),
                    "/goal" => (vec!["status", "pause", "resume", "clear"], "goal"),
                    "/queue" => (
                        vec!["list", "add", "edit", "rm", "move", "clear", "run"],
                        "manage the queued messages",
                    ),
                    "/rollback" => (vec!["list", "diff", "--all"], "checkpoints"),
                    "/compress" => (vec!["here", "--preview"], "what to keep, or a preview"),
                    "/tools" => (vec!["list", "enable", "disable"], "tools of this session"),
                    "/verbose" => (
                        vec!["off", "brief", "normal", "full"],
                        "how much tool activity shows",
                    ),
                    "/timestamps" => (vec!["off", "time", "full"], "times on messages"),
                    "/pet" => (
                        vec![
                            "list", "new", "again", "save", "edit", "reload", "on", "still", "off",
                            "blob", "cat", "bot", "ghost", "fox", "frog", "duck", "penguin",
                            "crab", "octopus", "rocket", "owl",
                        ],
                        "the pet",
                    ),
                    "/heartbeat" => (
                        vec!["every", "status", "pause", "resume", "clear"],
                        "the session's heartbeat",
                    ),
                    "/loop" => (
                        vec!["status", "pause", "resume", "stop"],
                        "the session's loop",
                    ),
                    "/subgoal" => (vec!["remove", "clear"], "the goal's sub-goals"),
                    "/diff" => (vec!["--stat"], "only the summary"),
                    "/skills" => (
                        vec![
                            "list",
                            "bundled",
                            "custom",
                            "off",
                            "show",
                            "disable",
                            "enable",
                            "categories",
                            "search",
                            "install",
                            "pending",
                            "approve",
                            "reject",
                            "diff",
                            "approval",
                        ],
                        "your skills, or the proposals waiting",
                    ),
                    _ => return Vec::new(),
                };
                let arg = arg.trim_start();
                let mut hits: Vec<&str> = pool
                    .iter()
                    .copied()
                    .filter(|v| v.starts_with(arg))
                    .collect();
                // Then substring matches, so `/model glm` finds `z-ai/glm-5.3`.
                for v in &pool {
                    if !hits.contains(v) && !arg.is_empty() && v.contains(arg) {
                        hits.push(v);
                    }
                }
                hits.into_iter()
                    .filter(|v| *v != arg)
                    .map(|v| Suggestion {
                        replacement: format!("{command} {v}"),
                        label: v.to_string(),
                        help: match command {
                            "/resume" => self
                                .session_titles
                                .get(v)
                                .cloned()
                                .unwrap_or_else(|| help.to_string()),
                            "/model" => self
                                .model_notes
                                .get(v)
                                .cloned()
                                .unwrap_or_else(|| help.to_string()),
                            _ => help.to_string(),
                        },
                    })
                    .collect()
            }
        }
    }
}

impl Completer {
    /// `/accept <Tab>`, `/reject <Tab>`, `/skills approve|reject|diff <Tab>`:
    /// `all` and the proposals waiting, found by id or by the skill's name;
    /// ids already typed stay, so Tab adds one more each time. `None`: not
    /// one of those commands.
    fn suggest_proposals(&self, input: &str) -> Option<Vec<Suggestion>> {
        let source = self.proposals.as_ref()?;
        let (rest, several) = if let Some(rest) = input
            .strip_prefix("/accept ")
            .or_else(|| input.strip_prefix("/reject "))
        {
            (rest, true)
        } else {
            let after = input.strip_prefix("/skills ")?.trim_start();
            let (action, rest) = after.split_once(' ')?;
            let several = match action.to_ascii_lowercase().as_str() {
                "approve" | "apply" | "accept" | "reject" | "deny" | "drop" => true,
                "diff" => false,
                _ => return None,
            };
            (rest, several)
        };
        let head = &input[..input.len() - rest.len()];
        // The words typed already, then the one being completed.
        let (typed, partial) = match rest.rfind([' ', ',']) {
            Some(i) => (&rest[..=i], &rest[i + 1..]),
            None => ("", rest),
        };
        let done: Vec<&str> = typed.split([' ', ',']).filter(|w| !w.is_empty()).collect();
        if done.iter().any(|w| w.eq_ignore_ascii_case("all")) || (!several && !done.is_empty()) {
            return Some(Vec::new());
        }
        let partial_lower = partial.to_ascii_lowercase();
        let mut out = Vec::new();
        if several && done.is_empty() && "all".starts_with(&partial_lower) && partial != "all" {
            out.push(Suggestion {
                replacement: format!("{head}all"),
                label: "all".into(),
                help: "every proposal waiting".into(),
            });
        }
        for (id, name, about) in source.waiting() {
            let fits =
                id.starts_with(partial) || name.to_ascii_lowercase().contains(&partial_lower);
            if done.contains(&id.as_str()) || id == partial || !fits {
                continue;
            }
            out.push(Suggestion {
                replacement: format!("{head}{typed}{id}"),
                label: id,
                help: format!("{name}: {}", about.chars().take(80).collect::<String>()),
            });
        }
        Some(out)
    }

    /// Everything the command palette (Ctrl+P, `/commands`) lists: the
    /// built-in commands, then skills and quick commands not shadowed by
    /// one, each as (what choosing it puts in the input box, label, help).
    pub fn palette(&self) -> Vec<Suggestion> {
        let mut out: Vec<Suggestion> = COMMANDS
            .iter()
            .map(|c| Suggestion {
                replacement: if c.args.is_empty() {
                    c.name.to_string()
                } else {
                    format!("{} ", c.name)
                },
                label: if c.args.is_empty() {
                    c.name.to_string()
                } else {
                    format!("{} {}", c.name, c.args)
                },
                help: c.help.to_string(),
            })
            .collect();
        for (name, help, kind) in self
            .skills
            .iter()
            .map(|(n, h)| (n, h, "skill"))
            .chain(self.quick.iter().map(|(n, h)| (n, h, "quick command")))
        {
            let command = format!("/{name}");
            if is_command(&command) {
                continue;
            }
            out.push(Suggestion {
                replacement: if kind == "skill" {
                    format!("{command} ")
                } else {
                    command.clone()
                },
                label: command,
                help: format!("{kind}: {}", help.chars().take(100).collect::<String>()),
            });
        }
        out
    }

    /// `@path` completion for the word being typed at the end of the input,
    /// or `None` when that word is not an `@` reference.
    fn suggest_path(&self, input: &str) -> Option<Vec<Suggestion>> {
        let paths = self.paths.as_ref()?;
        let start = input
            .rfind(char::is_whitespace)
            .map(|i| i + input[i..].chars().next().map_or(1, char::len_utf8))
            .unwrap_or(0);
        let word = &input[start..];
        let partial = word.strip_prefix('@')?;
        // An email address is not a reference: `@` must start the word.
        if partial.starts_with(['"', '\'']) {
            return Some(Vec::new());
        }
        Some(
            paths
                .complete(partial)
                .into_iter()
                .filter(|p| p != partial)
                .map(|p| Suggestion {
                    replacement: format!("{}@{p}", &input[..start]),
                    help: if p.ends_with('/') {
                        "folder (its listing is attached)".into()
                    } else {
                        "file (its text is attached)".into()
                    },
                    label: format!("@{p}"),
                })
                .collect(),
        )
    }
}

/// True when `input` names a known command exactly (with or without args),
/// or one of their aliases.
pub fn is_command(input: &str) -> bool {
    let name = input.split_whitespace().next().unwrap_or("");
    COMMANDS.iter().any(|c| c.name == name) || ALIASES.iter().any(|(a, _)| *a == name)
}

/// The command `input` names, if it is a complete command taking no
/// arguments (Enter on it runs it rather than completing).
pub fn command_without_args(input: &str) -> Option<&'static Command> {
    COMMANDS
        .iter()
        .find(|c| c.name == input.trim() && c.args.is_empty())
}

#[cfg(test)]
mod tests {

    #[derive(Debug)]
    struct Waiting;

    impl ProposalSource for Waiting {
        fn waiting(&self) -> Vec<(String, String, String)> {
            vec![
                (
                    "p-1".into(),
                    "belgian-papers".into(),
                    "Apostille documents.".into(),
                ),
                (
                    "p-2".into(),
                    "php-sessions".into(),
                    "Flush stale sessions.".into(),
                ),
            ]
        }
    }

    #[test]
    fn proposal_ids_complete_one_after_another() {
        let c = Completer {
            proposals: Some(std::sync::Arc::new(Waiting)),
            ..Default::default()
        };
        let labels = |input: &str| -> Vec<String> {
            c.suggest(input).into_iter().map(|s| s.label).collect()
        };
        assert_eq!(labels("/accept "), ["all", "p-1", "p-2"]);
        // By the skill's name too.
        let found = c.suggest("/accept bel");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].replacement, "/accept p-1");
        assert!(
            found[0].help.starts_with("belgian-papers: "),
            "{}",
            found[0].help
        );
        // One more each time; typed ids are not offered again.
        let next = c.suggest("/accept p-1 ");
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].replacement, "/accept p-1 p-2");
        assert_eq!(labels("/reject p-1,"), ["p-2"]);
        assert!(labels("/accept all ").is_empty());
        assert_eq!(labels("/skills approve al"), ["all"]);
        assert_eq!(labels("/skills diff "), ["p-1", "p-2"]);
        assert!(labels("/skills diff p-1 ").is_empty());
        assert!(labels("/skills pending ").is_empty());
        assert!(labels("/skills ").contains(&"approve".to_string()));
        // Without a source, nothing.
        assert!(Completer::default().suggest("/accept ").is_empty());
    }

    use super::*;

    fn completer() -> Completer {
        Completer {
            models: vec![
                "deepseek-v4.1-flash".into(),
                "glm-5.3".into(),
                "z-ai/glm-5.3".into(),
            ],
            sessions: vec!["s-20261122-160102".into(), "s-20261121-090000".into()],
            ..Default::default()
        }
    }

    #[test]
    fn commands_complete_by_prefix_with_a_space_when_they_take_arguments() {
        let s = completer().suggest("/m");
        let replacements: Vec<&str> = s.iter().map(|x| x.replacement.as_str()).collect();
        assert_eq!(
            replacements,
            vec!["/model ", "/memory ", "/mouse ", "/moa "]
        );
        assert_eq!(completer().suggest("/un")[0].replacement, "/undo");
        assert_eq!(completer().suggest("/").len(), COMMANDS.len());
        assert!(completer().suggest("hello").is_empty());
        assert!(completer().suggest("/zzz").is_empty());
    }

    /// With several providers connected, each `/model` completion says which
    /// provider (or subscription) it runs on, beside the model.
    #[test]
    fn model_completions_name_their_provider() {
        let mut c = completer();
        c.models.push("openrouter:z-ai/glm-5.3".into());
        c.model_notes
            .insert("glm-5.3".into(), "OpenCode Go · Z.ai · 1000k window".into());
        c.model_notes
            .insert("openrouter:z-ai/glm-5.3".into(), "OpenRouter · Z.ai".into());
        let s = c.suggest("/model glm");
        let got: Vec<(&str, &str)> = s
            .iter()
            .map(|x| (x.label.as_str(), x.help.as_str()))
            .collect();
        assert!(
            got.contains(&("glm-5.3", "OpenCode Go · Z.ai · 1000k window")),
            "{got:?}"
        );
        assert!(
            got.contains(&("openrouter:z-ai/glm-5.3", "OpenRouter · Z.ai")),
            "{got:?}"
        );
        // A model without a note still says what it is.
        assert!(got.contains(&("z-ai/glm-5.3", "model")), "{got:?}");
    }

    #[test]
    fn arguments_complete_from_runtime_sources() {
        let s = completer().suggest("/model gl");
        assert_eq!(s[0].replacement, "/model glm-5.3");
        assert!(
            s.iter().any(|x| x.replacement == "/model z-ai/glm-5.3"),
            "substring match"
        );
        let s = completer().suggest("/resume s-202611");
        assert_eq!(s.len(), 2);
        let mut titled = completer();
        titled
            .session_titles
            .insert("s-20261121-090000".into(), "Walrus trip plan".into());
        let s = titled.suggest("/resume s-20261121");
        assert_eq!(s[0].help, "Walrus trip plan");
        assert_eq!(
            completer().suggest("/memory ")[0].replacement,
            "/memory user"
        );
        assert!(
            completer()
                .suggest("/model glm-5.3")
                .iter()
                .all(|x| x.label != "glm-5.3")
        );
        assert!(completer().suggest("/cost x").is_empty());
    }

    #[test]
    fn commands_are_read_in_any_case_and_aliases_stand_for_their_command() {
        assert_eq!(normalize("/HELP"), "/help");
        assert_eq!(
            normalize("/Model GLM-5.3"),
            "/model GLM-5.3",
            "args as typed"
        );
        assert_eq!(normalize("/reset"), "/new");
        assert_eq!(normalize("/fork try trains"), "/branch try trains");
        assert_eq!(normalize("/q then deploy"), "/queue then deploy");
        assert_eq!(
            normalize("/S use the staging db"),
            "/steer use the staging db"
        );
        assert_eq!(normalize("/tasks"), "/agents");
        assert_eq!(normalize("/ctx"), "/context");
        assert_eq!(normalize("/quit"), "/exit");
        assert_eq!(normalize("hello /new"), "hello /new", "not a command");
        assert_eq!(normalize("//not a command"), "//not a command");
        assert!(is_command("/fork"));
        assert_eq!(completer().suggest("/HEL")[0].replacement, "/help");
    }

    #[test]
    fn an_unknown_command_gets_the_closest_one() {
        assert_eq!(closest("/cmopress", &[]).as_deref(), Some("/compress"));
        assert_eq!(closest("/stauts", &[]).as_deref(), Some("/status"));
        assert_eq!(closest("/comp", &[]).as_deref(), Some("/compress"));
        assert_eq!(
            closest("/deplyo", &["deploy".to_string()]).as_deref(),
            Some("/deploy")
        );
        assert_eq!(closest("/zzzzzzzz", &[]), None);
        assert_eq!(closest("/x", &[]), None);
    }

    #[test]
    fn the_palette_lists_commands_skills_and_quick_commands() {
        let c = Completer {
            skills: vec![
                ("deploy".into(), "ship it".into()),
                ("help".into(), "shadowed by /help".into()),
            ],
            quick: vec![("gpu".into(), "nvidia-smi".into())],
            ..completer()
        };
        let all = c.palette();
        assert_eq!(all.len(), COMMANDS.len() + 2);
        assert!(
            all.iter()
                .any(|s| s.label == "/deploy" && s.help.contains("skill"))
        );
        assert!(
            all.iter()
                .any(|s| s.replacement == "/gpu" && s.help.contains("quick command"))
        );
        assert_eq!(c.suggest("/gp")[0].replacement, "/gpu");
        let c = Completer {
            tools: vec!["bash".into(), "browser".into(), "read_file".into()],
            ..completer()
        };
        let offered: Vec<String> = c
            .suggest("/tools disable b")
            .into_iter()
            .map(|s| s.replacement)
            .collect();
        assert_eq!(offered, ["/tools disable bash", "/tools disable browser"]);
        assert_eq!(c.suggest("/queue m")[0].replacement, "/queue move");
    }

    #[derive(Debug)]
    struct FakePaths;

    impl PathSource for FakePaths {
        fn complete(&self, partial: &str) -> Vec<String> {
            ["src/", "src/main.rs", "README.md"]
                .iter()
                .filter(|p| p.starts_with(partial))
                .map(|p| p.to_string())
                .collect()
        }
    }

    #[test]
    fn at_references_complete_paths_in_place() {
        let c = Completer {
            paths: Some(std::sync::Arc::new(FakePaths)),
            ..completer()
        };
        let s = c.suggest("explain @sr");
        let replacements: Vec<&str> = s.iter().map(|x| x.replacement.as_str()).collect();
        assert_eq!(replacements, ["explain @src/", "explain @src/main.rs"]);
        assert!(s[0].help.contains("folder"));
        assert!(s[1].help.contains("file"));
        assert_eq!(c.suggest("@R")[0].replacement, "@README.md");
        // Only the word being typed; emails and finished words are left alone.
        assert!(c.suggest("mail bob@sr").is_empty());
        assert!(c.suggest("@src/main.rs ").is_empty());
        assert!(
            c.suggest("explain @README.md").is_empty(),
            "complete already"
        );
        // Without a path source there is no @ completion.
        assert!(completer().suggest("@sr").is_empty());
        // Commands still complete.
        assert_eq!(c.suggest("/un")[0].replacement, "/undo");
    }
}

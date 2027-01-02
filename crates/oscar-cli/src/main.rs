//! Oscar CLI.

#![forbid(unsafe_code)]

mod acp_cmd;
mod api_cmd;
mod approvals;
mod auth_cmd;
mod authz;
mod backends;
mod backup_cmd;
mod batch_cmd;
mod blueprints;
mod board_worker;
mod boot;
mod browser_cmd;
mod catalogue;
mod chat_admin;
mod chat_cmd;
mod chat_extras;
mod chat_gateway;
mod chat_prefs;
mod checkpoints_cmd;
mod clarify_ui;
mod claude_code_notes;
mod clipboard;
mod coding_prompt;
mod config;
mod config_cmd;
mod config_edit;
mod connectors;
mod cron_cmd;
mod curator_cmd;
mod dashboard_cmd;
mod dashboard_pages;
mod db_repair;
mod decisions;
#[cfg(test)]
mod docs_check;
mod doctor_fix;
mod ephemeral;
mod event_webhooks;
mod export;
mod ext_editor;
mod failover;
mod fallback_cmd;
mod file_refs;
mod gateway_cmd;
mod handoff;
mod hangup;
mod helpers;
mod hooks;
mod hooks_cmd;
mod idle_compact;
mod import_agents;
mod import_cmd;
mod inbox_cmd;
mod input_history;
mod insights;
mod journey_cmd;
mod kanban_cmd;
mod keep_warm;
mod late;
mod learn_cmd;
mod learned_windows;
mod learning;
mod line_chat;
mod line_edit;
mod line_input;
mod live;
mod logs_cmd;
mod lsp_cmd;
mod mcp_cmd;
mod mcp_elicit;
mod mcp_serve;
mod media;
mod memory_cmd;
mod messaging;
mod moa;
mod model_config;
mod model_picker;
mod model_switch;
mod net_trust;
mod next_message;
mod notes;
mod ops;
mod overrides;
mod packaged;
mod pairing;
mod pause;
mod personality;
mod plugins;
mod process_notify;
mod profile_clone;
mod profile_cmd;
mod profile_install;
mod profile_review;
mod prompt_size;
mod quick_cmds;
mod repeat;
mod resume_place;
mod review_cmd;
mod rollback;
mod rooms;
mod run_cmd;
mod safety;
mod sd_notify;
mod secret_refs;
mod service;
mod session_cmds;
mod session_import;
mod session_pick;
mod sessions_cmd;
mod setup;
mod setup_sections;
mod shell_mode;
mod side_models;
mod skill_bundles;
mod skill_folders;
mod skill_menu;
mod skill_setup;
mod skills_cmd;
mod skills_hub;
mod skills_toggle;
mod slash_cmds;
mod standing;
mod style;
mod sudo_prompt;
mod targets;
mod term_bg;
mod term_cmds;
mod term_status;
mod titles;
mod token_lock;
mod tool_offer;
mod tool_setup;
mod tool_shell_guard;
mod toolsets;
mod topics;
mod tui_chat;
mod tui_extras;
mod tui_images;
mod tuning;
mod turn_failure;
mod turn_footer;
mod uninstall_cmd;
mod untrusted;
mod update_cmd;
mod usage_cmd;
mod vault_cmd;
mod voice_cmd;
mod voice_mode;
mod voice_vad;
mod web_setup;
mod webhooks;
mod work;
mod worktree_cmd;
mod yaml;

use anyhow::{Context, Result, anyhow};
use clap::{Parser, Subcommand, ValueEnum};
use config::{Credentials, FileConfig, Flags, Settings, Source};
use oscar_core::{Agent, AgentEvent, Approver, Decision, Provider, ToolContext, Toolbox};
use oscar_gateway::Transport;
use oscar_state::{SessionWriter, Store};
use oscar_tools::{Bash, CheckpointTool, Jail};
use setup::{confirm, model_command, setup, terminal};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Parser)]
#[command(name = "oscar", version, about = "Oscar Agent — a local AI agent")]
struct Cli {
    /// Workspace root. Defaults to the current directory.
    #[arg(long, global = true, env = "OSCAR_WORKSPACE")]
    workspace: Option<PathBuf>,

    /// Oscar home directory.
    #[arg(long, global = true, env = "OSCAR_HOME")]
    home: Option<PathBuf>,

    /// Use profile NAME: its own home (~/.oscar/profiles/NAME), settings,
    /// keys, memory and gateway service. `default` is ~/.oscar.
    #[arg(
        long,
        short = 'p',
        global = true,
        env = "OSCAR_PROFILE",
        value_name = "NAME"
    )]
    profile: Option<String>,

    /// Workspace sandbox only: allow the workspace to be (or contain) $HOME.
    /// The value must name the workspace being allowed; it does not apply to
    /// OSCAR_HOME. Host mode starts from any folder without it.
    #[arg(long, global = true, value_name = "PATH")]
    allow_home_workspace: Option<PathBuf>,

    /// Provider id or alias (opencode-go, openrouter, openai-compatible,
    /// anthropic, openai-codex, deepseek, ... — `oscar setup` lists them).
    /// Overrides OSCAR_PROVIDER and config.toml.
    #[arg(long, global = true)]
    provider: Option<String>,

    /// Model id, or `provider:model` (e.g.
    /// `openrouter:anthropic/claude-sonnet-4.6`). Overrides OSCAR_MODEL and
    /// config.toml.
    #[arg(long, short = 'm', global = true)]
    model: Option<String>,

    /// Provider base URL. Overrides the provider's *_BASE_URL and config.toml.
    #[arg(long, global = true)]
    base_url: Option<String>,

    /// Chat in plain line mode instead of the full-screen interface (also
    /// used automatically when stdin or stdout is not a terminal).
    #[arg(long, global = true)]
    line: bool,

    /// How to handle commands whose policy tier is `ask`. Default: `auto`,
    /// or `approve` in config.toml.
    /// `auto` — run and write an audit line; dangerous commands still ask a
    ///          human (refused with nobody to ask); `deny` stays refused
    /// `ask`  — prompt (deny when there is no terminal)
    /// `smart`— a cheap model judges first; what it leaves open is asked
    /// `never`— refuse without prompting
    /// `yolo` — as `auto`, and dangerous commands run too, without asking,
    ///          each with an audit line; `deny` stays refused
    /// (`manual` is another name for `ask`, `off` for `auto`.)
    #[arg(long, value_enum, global = true, env = "OSCAR_APPROVE")]
    approve: Option<ApproveMode>,

    /// The same as `--approve yolo`: dangerous commands run without asking
    /// too, each with an audit line. What the policy refuses (`deny`) stays
    /// refused, and changes to Oscar's own settings still ask a human.
    #[arg(long, global = true)]
    yolo: bool,

    /// Where commands and file tools may reach. Default: `host`, or `sandbox`
    /// in config.toml.
    /// `host`      — this machine, as you, with network (approvals apply)
    /// `workspace` — only the workspace folder, no network
    /// `docker`    — a container for the workspace (`docker_*` settings)
    /// `ssh`       — another machine over SSH (`ssh_*` settings)
    #[arg(long, value_enum, global = true, env = "OSCAR_SANDBOX")]
    sandbox: Option<SandboxMode>,

    /// Model calls one turn may make before it stops and says where it got
    /// to ("continue" carries on); 0 for no limit. Default: no limit in
    /// chats and on a terminal, 150 for runs nobody watches, or `max_turns`
    /// in the configuration.
    #[arg(long, global = true, value_name = "N")]
    max_turns: Option<usize>,

    /// Resume a session (the full-screen chat, `chat` and `run`): an id, a
    /// unique id prefix, a title, or `latest`. A name that matches nothing
    /// is an error; several matches are listed.
    #[arg(long, short = 'r', global = true, value_name = "SESSION")]
    resume: Option<String>,

    /// With `-r`: keep working in the current folder instead of going back
    /// to the one the session worked in.
    #[arg(long, global = true)]
    here: bool,

    /// With `-r <title>`: when no session matches, start one with that
    /// title instead of failing.
    #[arg(long, global = true)]
    create_if_missing: bool,

    /// Continue this workspace's most recent session; with a title, the
    /// most recent session that has it (in `oscar run` write
    /// `--continue=TITLE`, as the next word is the task).
    #[arg(
        long = "continue",
        short = 'c',
        global = true,
        value_name = "TITLE",
        num_args = 0..=1,
        default_missing_value = ""
    )]
    continue_session: Option<String>,

    /// The full-screen chat: load a skill for the whole session
    /// (repeatable or comma-separated).
    #[arg(
        long = "skill",
        short = 's',
        value_name = "NAME",
        value_delimiter = ','
    )]
    skills: Vec<String>,

    /// The full-screen chat: offer only these tools or groups.
    #[arg(long, short = 't', visible_alias = "toolsets", value_name = "LIST")]
    tools: Option<String>,

    /// The full-screen chat: do not offer these tools or groups.
    #[arg(long, value_name = "LIST")]
    no_tools: Option<String>,

    /// The full-screen chat: work in a new git worktree on a new branch (in
    /// the workspace's .oscar/worktrees), never in the checkout; an
    /// unchanged one is removed when the chat ends, one with changes kept.
    #[arg(long, short = 'w')]
    worktree: bool,

    /// Reasoning effort for this run or chat: none, minimal, low, medium,
    /// high, xhigh or max (over `reasoning_effort`).
    #[arg(long, global = true, value_name = "LEVEL")]
    reasoning: Option<String>,

    /// Attach an image to the first message (the chats) or to the task
    /// (`oscar run`); repeatable.
    #[arg(long, global = true, value_name = "PATH")]
    image: Vec<PathBuf>,

    /// Leave the workspace's context files (AGENTS.md, OSCAR.md, CLAUDE.md,
    /// .cursorrules, …) out of the prompt.
    #[arg(long, global = true)]
    ignore_rules: bool,

    /// Troubleshooting: no plugins, hooks, MCP servers, Lua tools or
    /// project skills. Approvals and the sandbox stay exactly as they are.
    #[arg(long, global = true)]
    safe_mode: bool,

    /// Use the built-in defaults instead of config.toml (keys still come
    /// from the environment and credentials.env; the approval and sandbox
    /// settings still apply); config.toml is not written either.
    #[arg(long, global = true)]
    ignore_user_config: bool,

    /// More log lines on stderr (-vv for everything).
    #[arg(long, short = 'v', global = true, action = clap::ArgAction::Count)]
    verbose: u8,

    /// Only errors on stderr (logs keep everything). `-q` before the
    /// subcommand; `oscar chat -q` is the first message.
    #[arg(long, global = true)]
    quiet: bool,

    #[arg(short = 'q', hide = true)]
    quiet_short: bool,

    /// With no subcommand, `oscar` starts an interactive chat (and offers
    /// setup on a terminal when nothing is configured).
    #[command(subcommand)]
    command: Option<Command>,
}

/// Where shell commands and file tools may reach.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum SandboxMode {
    /// On this machine as the user running Oscar, with network (default).
    Host,
    /// Only the workspace, in a namespace sandbox without network.
    Workspace,
    /// In a long-lived Docker container for the workspace.
    Docker,
    /// On another machine, over SSH (commands and file tools).
    Ssh,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum ApproveMode {
    /// `manual` is the same.
    #[value(alias = "manual")]
    Ask,
    /// `off` is the same: approvals off for routine calls only; dangerous
    /// commands still ask a human (never approved by this mode).
    #[value(alias = "off")]
    Auto,
    /// A cheap model judges ask-tier calls first (see `approvals`); what it
    /// does not approve or refuse is asked as in `ask`.
    Smart,
    Never,
    /// As `auto`, and dangerous commands run too, without asking, each with
    /// an audit line of its own. What the policy refuses stays refused, and
    /// a few calls stay a person's (see `approvals::Guard`, the one place
    /// that decides them: a surface's own approver treats this mode as
    /// `auto`).
    Yolo,
}

#[derive(Subcommand)]
enum SkillsCmd {
    /// Every skill and where it comes from, and folders not yet trusted.
    List {
        /// Only the skills from there: bundled, custom (every skill not
        /// shipped with Oscar), plugin, installed, user, agent, project or
        /// extra; several with commas (`user,agent`).
        #[arg(long, value_enum, value_name = "SOURCE", value_delimiter = ',')]
        source: Vec<skills_cmd::Source>,
        /// Only the skills turned off (everywhere or on a surface).
        #[arg(long)]
        off: bool,
    },
    Lint,
    /// The skill index the model sees (--on SURFACE: as that surface has it,
    /// its own turned-off skills left out too).
    Index {
        #[arg(long, value_name = "SURFACE")]
        on: Option<String>,
    },
    /// Use the skills in a folder from outside Oscar's home (default: this
    /// workspace's .oscar/skills) as it is now; asked again if it changes.
    Trust {
        path: Option<PathBuf>,
    },
    /// Stop using a trusted folder's skills.
    Untrust {
        path: Option<PathBuf>,
    },
    /// What a skill needs (keys, settings) and whether it is set.
    Check {
        name: String,
    },
    Archive {
        name: String,
    },
    Restore {
        name: String,
    },
    /// Install, search, uninstall and update skills from GitHub, URLs and
    /// skill hubs.
    #[command(flatten)]
    Hub(skills_hub::HubCmd),
    /// Pin, lock, history, rollback, adopt and bundles.
    #[command(flatten)]
    More(skills_cmd::MoreCmd),
}

#[derive(Subcommand)]
enum ProposalsCmd {
    List,
    Show {
        id: String,
    },
    /// One or more ids, or `all`.
    Accept {
        #[arg(required = true)]
        ids: Vec<String>,
        /// With one id: the skill's description to use instead (one
        /// sentence of at most 60 characters ending with '.'), e.g. when the
        /// proposed one does not pass the lint.
        #[arg(long)]
        description: Option<String>,
    },
    /// One or more ids, or `all`.
    Reject {
        #[arg(required = true)]
        ids: Vec<String>,
    },
}

#[derive(Subcommand)]
enum MatrixCmd {
    /// Who am I on the homeserver?
    Probe,
    /// One sync: messages, invites, and encrypted rooms.
    Sync,
    /// Send a plain-text message to a room (refuses encrypted rooms).
    Send { room: String, text: String },
    /// Create a private, unencrypted room and invite one user.
    CreateRoom {
        #[arg(long)]
        invite: String,
        #[arg(long, default_value = "Oscar")]
        name: String,
    },
    /// Run the Matrix gateway alone (`oscar gateway serve` runs every
    /// configured platform).
    Serve {
        /// Comma-separated MXIDs allowed to talk to Oscar.
        #[arg(long)]
        allowed: Option<String>,
        /// Only answer when mentioned (group rooms).
        #[arg(long)]
        require_mention: bool,
    },
}

#[derive(Subcommand)]
enum ModelCmd {
    /// Validate and persist a model (and, with --provider, its provider).
    Set { id: String },
    /// Models the provider serves: live, cached for an hour, or static.
    List {
        /// Ignore the cache and ask the provider again.
        #[arg(long)]
        refresh: bool,
    },
    /// Prices, context window and output limit from the models.dev catalogue
    /// (default: the configured model), and the catalogue's state.
    Catalogue {
        /// Fetch the catalogue now.
        #[arg(long)]
        refresh: bool,
        model: Option<String>,
    },
    /// Short names for models (`[model_aliases]` in config.toml), usable in
    /// `/model`, `-m`, the fallback list and helper routing.
    Alias {
        #[command(subcommand)]
        cmd: model_switch::AliasCmd,
    },
}

#[derive(Subcommand)]
enum MemoryCmd {
    List {
        #[arg(long)]
        user: bool,
    },
    Add {
        text: String,
        #[arg(long)]
        user: bool,
    },
    Remove {
        index: usize,
        #[arg(long)]
        user: bool,
    },
    /// Memory changes waiting for approval (`memory_write_approval = "ask"`).
    Pending,
    /// Apply a waiting change (`all` for every one).
    Approve { id: String },
    /// Drop a waiting change (`all` for every one).
    Reject { id: String },
}

#[derive(Subcommand)]
enum Command {
    /// Run one task and exit (the task from the argument, --query-file or
    /// stdin). Exit codes: 0 done, 1 error, 2 a call needed an approval
    /// nobody could give, 130 interrupted.
    Run(run_cmd::RunArgs),
    /// Many prompts from a JSON lines file, unattended: each in its own
    /// session and temporary workspace, results as JSON lines; resumable.
    /// Approvals `never` unless `--approve auto`; dangerous commands are
    /// always refused.
    Batch(batch_cmd::BatchArgs),
    /// Interactive terminal session.
    Chat {
        /// Continue an existing session: an id, a unique id prefix, or a
        /// title. A name that matches nothing is an error.
        #[arg(long, value_name = "SESSION")]
        session: Option<String>,
        /// Start a new session with this id; an id in use is an error.
        #[arg(long, value_name = "ID", conflicts_with = "session")]
        new_session_id: Option<String>,
        /// Load a skill for the whole session (repeatable or
        /// comma-separated).
        #[arg(
            long = "skill",
            short = 's',
            value_name = "NAME",
            value_delimiter = ','
        )]
        skills: Vec<String>,
        /// Offer only these tools or groups (comma-separated).
        #[arg(long, short = 't', visible_alias = "toolsets", value_name = "LIST")]
        tools: Option<String>,
        /// Do not offer these tools or groups.
        #[arg(long, value_name = "LIST")]
        no_tools: Option<String>,
        /// Start with this message, sent as typed (never read as a command);
        /// the chat stays open. `--prompt` is another name (launchers such
        /// as Omarchy's use it); a message may start with a dash.
        #[arg(
            long,
            short = 'q',
            visible_alias = "prompt",
            value_name = "TEXT",
            allow_hyphen_values = true
        )]
        query: Option<String>,
        /// Work in a new git worktree on a new branch (in the workspace's
        /// .oscar/worktrees), never in the checkout; an unchanged one is
        /// removed when the chat ends, one with changes kept and reported.
        #[arg(long, short = 'w')]
        worktree: bool,
    },
    /// Which tools each surface offers, and why.
    Tools {
        #[command(subcommand)]
        cmd: toolsets::ToolsCmd,
    },
    /// Approval rules (allow and deny patterns), the approval modes, and
    /// rules suggested from what you approve often.
    Approvals {
        #[command(subcommand)]
        cmd: approvals::ApprovalsCmd,
    },
    /// The Docker backend's containers: remove the ones left behind.
    Docker {
        #[command(subcommand)]
        cmd: backends::DockerCmd,
    },
    /// Language servers for diagnostics after edits.
    Lsp {
        #[command(subcommand)]
        cmd: lsp_cmd::LspCmd,
    },
    /// Serve the JSONL harness protocol on stdin/stdout.
    Serve {
        #[arg(long, default_value_t = true)]
        jsonl: bool,
    },
    /// Report environment, capability, and configuration state; exits 1
    /// when something is broken.
    Doctor {
        /// Also check connectivity: list the provider's models with the key.
        #[arg(long)]
        probe: bool,
        /// Fix what can be fixed safely first: file modes (0600 for keys,
        /// 0700 for private folders), missing folders, stale locks, the
        /// bundled skills.
        #[arg(long)]
        fix: bool,
    },
    /// Choose a provider, store its key, pick a model, and verify it; then
    /// chat gateways, voice, web search, the browser, memory and the
    /// gateway service, each skippable. Interactive on a terminal; otherwise
    /// driven by flags (keys from stdin or the environment, never argv).
    Setup {
        /// Only this part: provider, gateways, voice, web, browser, memory,
        /// sandbox, tools or service.
        #[arg(value_enum)]
        section: Option<setup_sections::Section>,
        /// Read the API key from the first line of stdin (never from argv).
        #[arg(long)]
        key_stdin: bool,
        /// Do not send the verification request.
        #[arg(long)]
        skip_verify: bool,
        /// Only the provider and the model (nothing else is asked).
        #[arg(long, conflicts_with = "section")]
        quick: bool,
        /// Put a part back to the built-in defaults before setting it up
        /// (asks first on a terminal): provider, gateways, voice, web,
        /// browser, memory, sandbox or tools.
        #[arg(long, value_enum, value_name = "SECTION")]
        reset: Option<setup_sections::Section>,
        /// Never ask: use the flags, the environment and what is already
        /// set (also what happens without a terminal).
        #[arg(long)]
        non_interactive: bool,
        #[command(flatten)]
        more: Box<setup_sections::SectionFlags>,
    },
    /// Show the model, pick one (on a terminal, without arguments: a
    /// picker for the provider, its sign-in or key, and the model), or set
    /// `provider:model` directly.
    #[command(args_conflicts_with_subcommands = true)]
    Model {
        #[command(subcommand)]
        cmd: Option<ModelCmd>,
        /// Set this model directly: `provider:model` or a model id of the
        /// configured provider.
        #[arg(value_name = "PROVIDER:MODEL")]
        target: Option<String>,
    },
    /// The fallback chain: models tried in order when the provider fails
    /// (`fallback` in config.toml).
    Fallback {
        #[command(subcommand)]
        cmd: Option<fallback_cmd::FallbackCmd>,
    },
    /// Automatic checkpoints (what `/rollback` restores): list, status,
    /// prune, clear.
    Checkpoints {
        #[command(subcommand)]
        cmd: Option<checkpoints_cmd::CheckpointsCmd>,
    },
    /// Git worktrees made for helpers and `oscar run --worktree` (in the
    /// workspace's .oscar/worktrees): list, prune, restore.
    Worktree {
        #[command(subcommand)]
        cmd: Option<worktree_cmd::WorktreeCmd>,
    },
    /// Hooks ([[hooks]] in config.toml and plugins'): list them, try one
    /// event, check them all.
    Hooks {
        #[command(subcommand)]
        cmd: Option<hooks_cmd::HooksCmd>,
    },
    /// How many tokens the system prompt takes, part by part: identity,
    /// context files, memory, the skills index, loaded skills, and the
    /// tool definitions.
    PromptSize(prompt_size::PromptSizeArgs),
    /// Remove Oscar: the binary it runs from and its gateway service (Oscar's
    /// data only after you confirm).
    Uninstall(uninstall_cmd::UninstallArgs),
    /// Sessions: list, find, show, rename, export (Markdown, JSON, HTML),
    /// archive, pin, delete and prune; statistics and maintenance.
    Sessions {
        #[command(subcommand)]
        cmd: Option<sessions_cmd::SessionsCmd>,
    },
    /// How Oscar has been used: sessions, messages, tokens and cost at
    /// today's prices, models, top tools, approvals and the busiest days.
    Insights {
        /// The last N days.
        #[arg(long, default_value_t = 30, value_name = "N")]
        days: u32,
        /// One JSON object on stdout.
        #[arg(long)]
        json: bool,
    },
    /// Tokens, cost (input, output and cache) and context of a session, and
    /// the provider's account limits where its API tells: OpenRouter
    /// credits, the rate limits the last responses reported.
    Usage(usage_cmd::UsageArgs),
    /// Inspect and lint skills.
    Skills {
        #[command(subcommand)]
        cmd: SkillsCmd,
    },
    /// Skill lifecycle (inactivity-triggered maintenance).
    Curator {
        #[command(subcommand)]
        cmd: curator_cmd::CuratorCmd,
    },
    /// Show or create SOUL.md (the agent's identity).
    Soul {
        /// Print only the path.
        #[arg(long)]
        path: bool,
        /// Write the built-in identity if the file is missing.
        #[arg(long)]
        init: bool,
    },
    /// Show which workspace context files are loaded.
    Context,
    /// What the agent has learned: skills, memory, state and absorbed
    /// edges; list, show, delete or edit one.
    Journey {
        #[command(subcommand)]
        cmd: Option<journey_cmd::JourneyCmd>,
    },
    /// Matrix transport: probe the homeserver, sync once, or send a message.
    Matrix {
        #[command(subcommand)]
        cmd: MatrixCmd,
    },
    /// Telegram gateway: check the bot token, or serve.
    Telegram {
        #[command(subcommand)]
        cmd: chat_cmd::TelegramCmd,
    },
    /// Discord gateway: check the bot token, or serve.
    Discord {
        #[command(subcommand)]
        cmd: chat_cmd::DiscordCmd,
    },
    /// Slack gateway (Socket Mode): check the tokens, or serve.
    Slack {
        #[command(subcommand)]
        cmd: chat_cmd::SlackCmd,
    },
    /// Every configured chat platform (Matrix, Telegram, Discord, Slack) in
    /// one process.
    Gateway {
        #[command(subcommand)]
        cmd: gateway_cmd::GatewayCmd,
    },
    /// Pairing codes: people who wrote to the bot privately and wait for an
    /// admin's approval (list, approve, deny, revoke).
    Pairing {
        #[command(subcommand)]
        cmd: pairing::PairingCmd,
    },
    /// Webhook triggers of `oscar gateway serve` ([[webhooks]] in
    /// config.toml): list them, or try one.
    Webhooks {
        #[command(subcommand)]
        cmd: webhooks::WebhooksCmd,
    },
    /// Scheduled jobs: prompts Oscar runs on a schedule (in `oscar gateway
    /// serve`) and delivers to a chat.
    Cron {
        #[command(subcommand)]
        cmd: cron_cmd::CronCmd,
    },
    /// Results of scheduled jobs that deliver to the inbox (the default for
    /// jobs made in a terminal or the dashboard): list, show, mark read,
    /// remove, or reply to continue one's conversation in the chat.
    #[command(args_conflicts_with_subcommands = true)]
    Inbox {
        #[command(subcommand)]
        cmd: Option<inbox_cmd::InboxCmd>,
        #[command(flatten)]
        list: inbox_cmd::ListArgs,
    },
    /// The kanban board you share with Oscar for longer work.
    Kanban {
        #[command(subcommand)]
        cmd: kanban_cmd::KanbanCmd,
    },
    /// Read or edit MEMORY.md / USER.md.
    Memory {
        #[command(subcommand)]
        cmd: MemoryCmd,
    },
    /// Distill a source into a skill: a URL, a file or folder, or text (a
    /// large source becomes a skill with reference files). Written at once,
    /// or proposed with `skill_review_apply = propose`.
    Learn {
        /// URL, file, directory, or literal text (and what you want from it).
        #[arg(required = true, num_args = 1..)]
        source: Vec<String>,
        /// Accept a proposal immediately if it passes lint.
        #[arg(long)]
        apply: bool,
    },
    /// Review skill proposals waiting for you.
    Proposals {
        #[command(subcommand)]
        cmd: ProposalsCmd,
    },
    /// Sign in to subscription providers (ChatGPT/Codex, Qwen, MiniMax),
    /// sign out, and show sign-in state.
    Auth {
        #[command(subcommand)]
        cmd: auth_cmd::AuthCmd,
    },
    /// MCP servers: catalog, add/remove, sign-in, tool cache.
    Mcp {
        #[command(subcommand)]
        cmd: mcp_cmd::McpCmd,
    },
    /// Saved logins the browser can fill: add, list, remove, 2FA codes,
    /// passphrase.
    Vault {
        #[command(subcommand)]
        cmd: vault_cmd::VaultCmd,
    },
    /// Bring memory, identity, skills, settings, MCP servers and (with
    /// --keys) API keys over from your previous agent's home folder. Shows
    /// what would change; --apply does it. `oscar import claude-code|codex|
    /// grok-build` brings instruction files (as a note), MCP servers (untrusted,
    /// off) and skills or commands (as proposals) from that agent instead,
    /// never keys.
    Import {
        /// claude-code, codex or grok-build (formerly cursor): import from that agent's setup
        /// (~/.claude, ~/.codex, ~/.cursor) instead of your previous agent.
        #[arg(value_name = "AGENT")]
        agent: Option<String>,
        /// The folder to read (default: the previous agent's home folder,
        /// or the agent's own folder).
        #[arg(long, value_name = "DIR")]
        from: Option<PathBuf>,
        /// Make the changes (without it, nothing is written; with AGENT a
        /// terminal is asked).
        #[arg(long, conflicts_with = "dry_run")]
        apply: bool,
        /// Only show what would be imported.
        #[arg(long)]
        dry_run: bool,
        /// Also copy API keys from its .env into credentials.env (names are
        /// listed, values never shown; asks first on a terminal). Not with
        /// AGENT: keys never come from other agents.
        #[arg(long)]
        keys: bool,
        /// Bring only this skill of your previous agent, also when the
        /// scan calls it dangerous (what it found is shown). Repeatable.
        #[arg(long, value_name = "NAME", conflicts_with_all = ["agent", "keys"])]
        skill: Vec<String>,
    },
    /// Internal: append messages then wait to be killed (crash test).
    #[command(hide = true)]
    CrashTest { db: PathBuf },
    /// Internal: the MCP server Claude Code starts for the `claude-code`
    /// provider; joins its standard input and output to Oscar's socket.
    #[command(hide = true, name = "__claude-code-mcp")]
    ClaudeCodeMcp { socket: PathBuf },
    /// Transcribe an audio file with the configured speech-to-text backend.
    Transcribe { file: PathBuf },
    /// Voice: what speech-to-text, text-to-speech, the recorder and the
    /// player are here, and a local whisper.cpp model (`setup`).
    Voice {
        #[command(subcommand)]
        cmd: voice_cmd::VoiceCmd,
    },
    /// Post a message (and a file) into a chat, without the model: only
    /// chats `send_message` may reach (home channels, chats where an
    /// allowed user talked to Oscar, Telegram allowed users' private chats).
    Send {
        /// matrix, telegram, discord or slack.
        platform: String,
        /// The chat id (room id, chat id, channel id), or `home` for the
        /// platform's home channel.
        #[arg(allow_negative_numbers = true)]
        target: String,
        /// The text to send.
        text: Vec<String>,
        /// A workspace file to send with it (the same checks as send_file).
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// List recent checkpoints, or put the files of one back as they were
    /// (asks first, like any write).
    Rollback {
        /// A number from the list (1 = newest) or a checkpoint id.
        which: Option<String>,
    },
    /// Internal: extract the text of a document read from stdin (PDF, DOCX,
    /// …), in a process of its own so a malformed file cannot take the
    /// caller down.
    #[command(hide = true)]
    ExtractDocument {
        /// pdf, docx, pptx, xlsx, odt, odp, ods or epub.
        kind: String,
    },
    /// OpenAI-compatible HTTP API backed by Oscar and its tools.
    Api {
        #[command(subcommand)]
        cmd: api_cmd::ApiCmd,
    },
    /// Agent Client Protocol on stdin/stdout, for editors (Zed and others).
    Acp,
    /// Install a newer release (verified signature and checksum), roll
    /// back, or build from source. Only when you run it.
    Update(update_cmd::UpdateArgs),
    /// Write Oscar's home to a .tar.gz (secrets only with --include-secrets).
    Backup(backup_cmd::BackupArgs),
    /// Restore Oscar's home from a backup archive.
    Restore(backup_cmd::RestoreArgs),
    /// Profiles: separate homes, settings and gateways side by side.
    Profile {
        #[command(subcommand)]
        cmd: profile_cmd::ProfileCmd,
    },
    /// Show, check and change config.toml.
    Config {
        #[command(subcommand)]
        cmd: config_cmd::ConfigCmd,
    },
    /// Read the gateway, agent, error and audit logs (secrets masked).
    Logs(logs_cmd::LogsArgs),
    /// Print a shell completion script (bash, zsh, fish, elvish, powershell).
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
    /// Version, profile, model, gateway state and recent errors at a glance.
    Status {
        /// Every profile, one short block each.
        #[arg(long)]
        all: bool,
    },
    /// A diagnostics report for bug reports (secrets masked).
    Dump(ops::DumpArgs),
    /// The emergency stop: the gateway starts no new chat turns, scheduled
    /// jobs or board cards (running ones finish) until `--resume`.
    Pause {
        /// Let everything go on again.
        #[arg(long)]
        resume: bool,
    },
    /// Plugins: Lua tools, skills, hooks, MCP servers and command aliases
    /// in one folder; install, enable, disable, update, remove.
    Plugins {
        #[command(subcommand)]
        cmd: plugins::PluginsCmd,
    },
    /// A local web dashboard: status, chat, sessions, jobs, skills, memory,
    /// config and logs (127.0.0.1:8650; a token is printed at start).
    Dashboard(dashboard_cmd::DashboardArgs),
}

#[derive(Clone)]
struct Cfg {
    home: PathBuf,
    workspace: PathBuf,
    db: PathBuf,
    /// Provider, model, base URL and key, each with its source.
    settings: Settings,
    /// The configured main model's settings, while `settings` are another
    /// model's (see [`Cfg::on_model`]); `None`: `settings` are the main
    /// ones.
    main: Option<Arc<Settings>>,
    approve: ApproveMode,
    approve_source: Source,
    sandbox: SandboxMode,
    sandbox_source: Source,
    /// `--allow-home-workspace`, kept for workspaces chosen later (ACP).
    allow_home_workspace: Option<PathBuf>,
    /// `--tools` / `--no-tools` of this run or chat.
    tool_flags: Vec<toolsets::Layer>,
    /// `--max-turns`, when given (see `tuning`).
    max_turns: Option<usize>,
}

/// `config.toml`, `credentials.env` and the environment, resolved.
fn load_settings(cli: &Cli, home: &Path) -> Result<(Option<FileConfig>, Settings)> {
    let file = FileConfig::load(home).map_err(|e| anyhow!(e))?;
    let credentials = Credentials::load(home).map_err(|e| anyhow!(e))?;
    let (provider, model) = model_flags_in(cli, file.as_ref());
    let flags = Flags {
        provider,
        model,
        base_url: cli.base_url.clone(),
    };
    let settings = Settings::resolve(
        home,
        &flags,
        // A secret-manager reference in the environment is resolved.
        &|name| secret_refs::env_var(home, name),
        file.as_ref(),
        &credentials,
    )
    .map_err(|e| anyhow!(e))?;
    Ok((file, settings))
}

/// `--provider` and `--model`, with `-m provider:model` split into both
/// (when `--provider` is not given and the part before the colon names a
/// provider).
fn model_flags(cli: &Cli) -> (Option<String>, Option<String>) {
    model_flags_in(cli, None)
}

/// [`model_flags`] knowing config.toml: `-m` may be an alias
/// (`[model_aliases]`) or name a custom provider (`<name>:<model>`).
fn model_flags_in(cli: &Cli, file: Option<&FileConfig>) -> (Option<String>, Option<String>) {
    match (&cli.provider, &cli.model) {
        (None, Some(model)) => match model_config::split_spec(model, file) {
            (Some(provider), model) => (Some(provider.label()), Some(model)),
            (None, model) => (None, Some(model)),
        },
        // With --provider the model is taken as written, unless it is an
        // alias (then its model part).
        (provider, Some(model)) if model_config::expand_alias(model, file) != model.trim() => (
            provider.clone(),
            Some(model_config::split_spec(model, file).1),
        ),
        (provider, model) => (provider.clone(), model.clone()),
    }
}

/// Make Oscar's home private (0700) when this run is the one that creates
/// it: it holds keys, sessions, memory and copies of workspace files. (A
/// named profile's existence is checked before this; an existing home is
/// left as it is, `oscar doctor --fix` tightens it.)
fn create_home_private(home: &Path) {
    use std::os::unix::fs::DirBuilderExt;
    if home.exists() {
        return;
    }
    if let Some(parent) = home.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::DirBuilder::new().mode(0o700).create(home);
}

/// `$OSCAR_HOME`, validated before anything reads or writes inside it.
fn resolve_home(cli: &Cli) -> Result<PathBuf> {
    // --home > --profile > OSCAR_HOME > OSCAR_PROFILE > ~/.oscar.
    let (home, _) = profile_cmd::select_home(
        cli.home.as_deref(),
        cli.profile.as_deref(),
        &|name| std::env::var(name).ok(),
        profile_cmd::user_home().as_deref(),
    )?;
    // A relative OSCAR_HOME (the default when HOME is unset) resolves into
    // the workspace, which puts the DB, audit log and skills inside the
    // writable bind.
    if home
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        anyhow::bail!("OSCAR_HOME must not contain '..': {}", home.display());
    }
    if !home.is_absolute() {
        anyhow::bail!(
            "OSCAR_HOME must be an absolute path (got {}). Set HOME or pass --home.",
            home.display()
        );
    }
    Ok(home)
}

/// Sandbox mode: flag/`OSCAR_SANDBOX` > config.toml > `host`.
fn sandbox_mode(
    cli: &Cli,
    home: &Path,
    file: Option<&FileConfig>,
) -> Result<(SandboxMode, Source)> {
    if let Some(mode) = cli.sandbox {
        let from_env = std::env::var("OSCAR_SANDBOX")
            .ok()
            .and_then(|v| SandboxMode::from_str(&v, true).ok())
            == Some(mode);
        let source = if from_env {
            Source::Env("OSCAR_SANDBOX".into())
        } else {
            Source::Flag("--sandbox")
        };
        return Ok((mode, source));
    }
    match file.and_then(|f| f.sandbox.as_deref()) {
        None => Ok((SandboxMode::Host, Source::Default)),
        Some(value) => SandboxMode::from_str(value, true)
            .map(|m| (m, Source::File(FileConfig::path(home))))
            .map_err(|_| {
                anyhow!(
                    "{}: sandbox must be host, workspace, docker or ssh (got `{value}`)",
                    FileConfig::path(home).display()
                )
            }),
    }
}

/// Approval mode: flag/`OSCAR_APPROVE` > config.toml > `auto` (calls that
/// need approval run and are audited; dangerous commands still ask a
/// human, and are refused with nobody to ask). `yolo` is not taken from
/// `OSCAR_APPROVE` (see [`tool_shell_guard::not_from_the_environment`]),
/// and in a shell one of Oscar's tools started it counts as `auto`
/// wherever it was chosen (see [`tool_shell_guard::without_yolo`]).
fn approve_mode(
    cli: &Cli,
    home: &Path,
    file: Option<&FileConfig>,
) -> Result<(ApproveMode, Source)> {
    let (mode, source) = chosen_approve_mode(cli, home, file)?;
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let (mode, source) = tool_shell_guard::not_from_the_environment(
        mode,
        source,
        oscar_approval::oscar_self::chooses_yolo(&args),
    );
    let marker = std::env::var(oscar_approval::oscar_self::TOOL_SHELL_VAR).ok();
    Ok(tool_shell_guard::without_yolo(
        mode,
        source,
        marker.as_deref(),
    ))
}

/// [`approve_mode`] as it was chosen, wherever this Oscar runs.
fn chosen_approve_mode(
    cli: &Cli,
    home: &Path,
    file: Option<&FileConfig>,
) -> Result<(ApproveMode, Source)> {
    // `--yolo` is `--approve yolo`.
    if cli.yolo {
        let from_env = |mode: ApproveMode| {
            std::env::var("OSCAR_APPROVE")
                .ok()
                .and_then(|v| ApproveMode::from_str(&v, true).ok())
                == Some(mode)
        };
        if let Some(mode) = cli.approve
            && mode != ApproveMode::Yolo
            && !from_env(mode)
        {
            anyhow::bail!(
                "--yolo is --approve yolo; it cannot go with --approve {}",
                format!("{mode:?}").to_lowercase()
            );
        }
        return Ok((ApproveMode::Yolo, Source::Flag("--yolo")));
    }
    if let Some(mode) = cli.approve {
        let from_env = std::env::var("OSCAR_APPROVE")
            .ok()
            .and_then(|v| ApproveMode::from_str(&v, true).ok())
            == Some(mode);
        let source = if from_env {
            Source::Env("OSCAR_APPROVE".into())
        } else {
            Source::Flag("--approve")
        };
        return Ok((mode, source));
    }
    match file.and_then(|f| f.approve.as_deref()) {
        None => Ok((ApproveMode::Auto, Source::Default)),
        Some(value) => ApproveMode::from_str(value, true)
            .map(|m| (m, Source::File(FileConfig::path(home))))
            .map_err(|_| {
                anyhow!(
                    "{}: approve must be ask, auto, smart, never or yolo (manual = ask, off = \
                     auto; got `{value}`)",
                    FileConfig::path(home).display()
                )
            }),
    }
}

/// The workspace checks, wherever the workspace comes from (the flag, the
/// config, the current folder, an editor's project over ACP). `from_cwd`:
/// nobody chose it, so a start inside OSCAR_HOME in host mode moves to the
/// home directory instead of failing.
fn check_workspace(
    workspace: PathBuf,
    from_cwd: bool,
    home: &Path,
    sandbox: SandboxMode,
    allow_home_workspace: Option<&Path>,
) -> Result<PathBuf> {
    // In the workspace sandbox the workspace is the one folder commands can
    // change, so a workspace that contains the home directory (or
    // OSCAR_HOME) would turn every "allowed" dotfile write into
    // persistence and let skills be written without the proposal queue.
    // In host mode the workspace is only where commands start: Oscar can
    // be started from any folder, the home directory included, and
    // OSCAR_HOME stays off-limits through the host guards instead.
    // A container sees the workspace read-write too: the same rules.
    let sandboxed = matches!(sandbox, SandboxMode::Workspace | SandboxMode::Docker);

    // `contains(parent, child)`: the workspace is the parent of, or is,
    // the sensitive directory. Resolve through the nearest existing
    // ancestor so a not-yet-created OSCAR_HOME is judged correctly.
    let contains = |parent: &std::path::Path, child: &std::path::Path| {
        child == parent || child.starts_with(parent)
    };
    let resolve = |path: &std::path::Path| -> PathBuf {
        let mut current = path.to_path_buf();
        let mut tail = Vec::new();
        loop {
            if let Ok(real) = current.canonicalize() {
                let mut out = real;
                for part in tail.iter().rev() {
                    out.push(part);
                }
                return out;
            }
            match (current.file_name(), current.parent()) {
                (Some(name), Some(parent)) => {
                    tail.push(name.to_os_string());
                    current = parent.to_path_buf();
                }
                _ => return path.to_path_buf(),
            }
        }
    };

    let oscar_home = resolve(home);
    let user_home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .map(|p| resolve(&p));
    // Started from inside Oscar's own data in host mode: start in the
    // home directory instead, as if launched from there.
    let workspace = match &user_home {
        Some(user_home)
            if !sandboxed
                && from_cwd
                && contains(&oscar_home, &workspace)
                && !contains(&oscar_home, user_home)
                && user_home.is_dir() =>
        {
            user_home.clone()
        }
        _ => workspace,
    };
    // No override: a workspace inside OSCAR_HOME is never legitimate (it
    // exposes skills, audit and checkpoints), and in the sandbox neither is
    // OSCAR_HOME inside the workspace.
    if contains(&oscar_home, &workspace) {
        anyhow::bail!(
            "refusing to use {} as the workspace: it is inside OSCAR_HOME ({}).",
            workspace.display(),
            oscar_home.display()
        );
    }
    // A named profile: not inside ~/.oscar either (other profiles' keys).
    for root in profile_cmd::protected_dirs(home).iter().skip(1) {
        let root = resolve(root);
        if contains(&root, &workspace) {
            anyhow::bail!(
                "refusing to use {} as the workspace: it is inside {}, where Oscar's \
                 profiles keep their keys.",
                workspace.display(),
                root.display()
            );
        }
    }
    if sandboxed && contains(&workspace, &oscar_home) {
        anyhow::bail!(
            "refusing to start: OSCAR_HOME ({}) is inside the workspace ({}), and the \
             workspace sandbox lets commands change everything in it. Move it out, or use \
             host mode.",
            oscar_home.display(),
            workspace.display()
        );
    }

    // Bind mounts keep (dev, ino). If the workspace is the same inode as
    // $HOME or OSCAR_HOME, or any of their ancestors, path comparison is
    // defeated by the mount.
    {
        use std::os::unix::fs::MetadataExt;
        let same_file = |a: &std::path::Path, b: &std::path::Path| -> bool {
            match (std::fs::metadata(a), std::fs::metadata(b)) {
                (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
                _ => false,
            }
        };
        // In the sandbox: the workspace must not be OSCAR_HOME, $HOME or
        // any of their ancestors. In host mode only OSCAR_HOME itself.
        let via = |root: Option<&PathBuf>| {
            root.map(|r| {
                if sandboxed {
                    r.ancestors().any(|a| same_file(a, &workspace))
                } else {
                    same_file(r, &workspace)
                }
            })
            .unwrap_or(false)
        };
        if via(Some(&oscar_home)) {
            anyhow::bail!(
                "refusing to use {} as the workspace: it is the same directory as \
                 OSCAR_HOME through a bind mount.",
                workspace.display()
            );
        }
        if sandboxed && via(user_home.as_ref()) {
            let allowed = allow_home_workspace
                .map(|p| resolve(p) == workspace)
                .unwrap_or(false);
            if !allowed {
                anyhow::bail!(
                    "refusing to use {} as the workspace: it is the same directory as $HOME \
                     through a bind mount. Pass --allow-home-workspace {} to allow it.",
                    workspace.display(),
                    workspace.display()
                );
            }
        }
    }

    if let Some(user_home) = user_home
        && sandboxed
        && contains(&workspace, &user_home)
    {
        let allowed = allow_home_workspace
            .map(|p| resolve(p) == workspace)
            .unwrap_or(false);
        if !allowed {
            anyhow::bail!(
                "refusing to use {} as the workspace: it is or contains $HOME. Pass \
                 --allow-home-workspace {} to allow exactly this workspace.",
                workspace.display(),
                workspace.display()
            );
        }
    }
    Ok(workspace)
}

impl Cfg {
    fn from(
        cli: &Cli,
        home: PathBuf,
        file: Option<&FileConfig>,
        settings: Settings,
    ) -> Result<Self> {
        Self::build(cli, home, file, settings, true)
    }

    /// For `oscar acp` only: everything but the workspace, which is left
    /// unchecked and never used. Each editor session gets its own through
    /// [`Cfg::with_workspace`], which checks it.
    fn unplaced(
        cli: &Cli,
        home: PathBuf,
        file: Option<&FileConfig>,
        settings: Settings,
    ) -> Result<Self> {
        Self::build(cli, home, file, settings, false)
    }

    fn build(
        cli: &Cli,
        home: PathBuf,
        file: Option<&FileConfig>,
        settings: Settings,
        check: bool,
    ) -> Result<Self> {
        // Workspace: flag/OSCAR_WORKSPACE > config.toml > current directory.
        // Wherever it comes from, it goes through the same checks below.
        let configured = file
            .and_then(|f| f.workspace.as_ref())
            .filter(|p| !p.trim().is_empty());
        let from_cwd = cli.workspace.is_none() && configured.is_none();
        let workspace = match (&cli.workspace, configured) {
            (Some(p), _) => p.clone(),
            (None, Some(p)) => PathBuf::from(p),
            (None, None) => std::env::current_dir()?,
        };
        let workspace = workspace
            .canonicalize()
            .context("workspace does not exist")?;
        let (approve, approve_source) = approve_mode(cli, &home, file)?;
        let (sandbox, sandbox_source) = sandbox_mode(cli, &home, file)?;
        let workspace = if check {
            check_workspace(
                workspace,
                from_cwd,
                &home,
                sandbox,
                cli.allow_home_workspace.as_deref(),
            )?
        } else {
            workspace
        };
        let db = home.join("oscar.db");
        Ok(Self {
            home,
            workspace,
            db,
            settings,
            main: None,
            approve,
            approve_source,
            sandbox,
            sandbox_source,
            allow_home_workspace: cli.allow_home_workspace.clone(),
            tool_flags: Vec::new(),
            max_turns: cli.max_turns,
        })
    }

    /// The same configuration with `--tools` / `--no-tools` applied.
    fn with_tool_flags(&self, tools: Option<&str>, no_tools: Option<&str>) -> Self {
        Self {
            tool_flags: toolsets::flag_layers(tools, no_tools),
            ..self.clone()
        }
    }

    /// The same configuration working in `path` (an editor's project), after
    /// the same workspace checks as at start.
    fn with_workspace(&self, path: &Path) -> Result<Self> {
        let workspace = path
            .canonicalize()
            .with_context(|| format!("{} does not exist", path.display()))?;
        let workspace = check_workspace(
            workspace,
            false,
            &self.home,
            self.sandbox,
            self.allow_home_workspace.as_deref(),
        )?;
        Ok(Self {
            workspace,
            ..self.clone()
        })
    }

    /// What file and shell tools may reach, for every tool call.
    fn reach(&self) -> oscar_core::Reach {
        match self.sandbox {
            // A container sees only the workspace (and opt-in mounts, which
            // file tools do not reach).
            SandboxMode::Workspace | SandboxMode::Docker => oscar_core::Reach::Workspace,
            SandboxMode::Ssh => backends::remote_reach(self),
            SandboxMode::Host => oscar_core::Reach::Host {
                protected: self.protected(),
                readable: self.readable_dirs(),
            },
        }
    }

    /// Folders inside Oscar's home that tools may read in host mode: the
    /// skill folders, and the saved large outputs when they are kept there.
    fn readable_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = self.skill_dirs();
        if let (dir, true) = tool_setup::outputs_dir(self) {
            dirs.push(dir);
        }
        dirs
    }

    /// Off-limits to tools in host mode: Oscar's home, and for a named
    /// profile also ~/.oscar (the default profile and the other profiles).
    fn protected(&self) -> Vec<PathBuf> {
        profile_cmd::protected_dirs(&self.home)
    }

    /// Skill folders: inside Oscar's home, yet readable (and runnable) by
    /// tools in host mode so skills run their scripts in place.
    fn skill_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = vec![self.home.join("skills"), self.home.join("skills-bundled")];
        // Enabled plugins' skills run their scripts in place too.
        dirs.extend(plugins::skill_roots(&self.home));
        dirs
    }

    /// The configured provider and the model id to send, or an error that
    /// says exactly what is missing (provider, model, or which key where).
    fn provider(&self) -> Result<(Arc<dyn Provider>, String)> {
        let (provider, model) = self.settings.build().map_err(|e| anyhow!(e))?;
        Ok((Arc::from(provider), model))
    }

    /// The settings of the configured main model: `settings`, unless this
    /// configuration is for a conversation on another model
    /// ([`Cfg::on_model`]). A side task's or a helper's model named without
    /// a provider (`approval_model = "judge"`) is a model of the main
    /// provider, whatever model the conversation runs on.
    fn main_settings(&self) -> &Settings {
        self.main.as_deref().unwrap_or(&self.settings)
    }

    /// This configuration for a conversation on another model (a chat
    /// switched with `/model`, a model an API client names, a job's own):
    /// its limits and what it can do come from `settings`, and the main
    /// model's are kept for what is named relative to them.
    fn on_model(&self, settings: Settings) -> Self {
        let main = self
            .main
            .clone()
            .unwrap_or_else(|| Arc::new(self.settings.clone()));
        Self {
            settings,
            main: Some(main),
            ..self.clone()
        }
    }

    /// This configuration with `settings` as the main model's from now on
    /// (`/model … --global`).
    fn with_main(&self, settings: Settings) -> Self {
        Self {
            settings,
            main: None,
            ..self.clone()
        }
    }
}

/// The date, the hour and the time zone for the system prompt: `Monday,
/// 2026-11-23; local time 14:00–15:00 in Europe/Berlin (UTC+01:00)`. The
/// hour, not the minute, so the prompt (and the provider's cache of it)
/// stays the same for an hour; the model is told to run `date` for more.
fn prompt_clock(cfg: &Cfg) -> String {
    let configured = connectors::Lookup::load(&cfg.home).get("OSCAR_TIMEZONE");
    let zone = oscar_cron::zone::zone(configured.as_deref())
        .unwrap_or_else(|_| oscar_cron::zone::system_zone());
    clock_line(chrono::Utc::now(), zone)
}

fn clock_line(now: chrono::DateTime<chrono::Utc>, zone: oscar_cron::Tz) -> String {
    use chrono::Timelike;
    let local = now.with_timezone(&zone);
    let hour = local.hour();
    format!(
        "{}; local time {hour:02}:00–{:02}:00 in {} (UTC{}). For the exact time, run `date`",
        local.format("%A, %Y-%m-%d"),
        (hour + 1) % 24,
        zone.name(),
        local.format("%:z")
    )
}

fn system_prompt(cfg: &Cfg) -> String {
    system_prompt_in(cfg, &oscar_skills::View::here())
}

/// [`system_prompt_in`] for one stored session: its own personality (see
/// `personality`) after SOUL.md.
fn session_prompt(
    cfg: &Cfg,
    view: &oscar_skills::View,
    store: &Arc<Mutex<Store>>,
    session: &str,
) -> String {
    let personality = personality::for_session(&cfg.home, store, session);
    system_prompt_with(cfg, view, personality.as_ref())
}

/// Where an agent's skill index is shown: its surface and, when known, the
/// tools it offers (a skill's `platforms`, `requires_*` and `fallback_for_*`
/// decide whether it is in the index).
fn skill_view(surface: toolsets::Surface, tools: Option<&dyn Toolbox>) -> oscar_skills::View {
    let view = oscar_skills::View::here().on(surface.id());
    match tools {
        Some(tools) => view.with_tools(tools.specs().into_iter().map(|s| s.name), |name| {
            toolsets::group_of(name, &[]).to_string()
        }),
        None => view,
    }
}

/// The workspace's context files for the prompt, capped by the model's
/// window (more room for a model that has it); none with `--ignore-rules`.
fn context_files(cfg: &Cfg) -> Vec<oscar_core::ContextFile> {
    if overrides::ignore_rules() {
        return Vec::new();
    }
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    let window = tuning::Tuning::load(cfg, &model).context_window;
    oscar_core::workspace_context_capped(&cfg.workspace, oscar_core::context_cap(Some(window)))
}

/// The system prompt, with the skill index for `view` (and the configured
/// default personality).
fn system_prompt_in(cfg: &Cfg, view: &oscar_skills::View) -> String {
    system_prompt_with(cfg, view, personality::default(&cfg.home).as_ref())
}

/// The system prompt with `personality` layered after SOUL.md.
fn system_prompt_with(
    cfg: &Cfg,
    view: &oscar_skills::View,
    personality: Option<&personality::Personality>,
) -> String {
    let mut soul = oscar_core::Soul::load(&cfg.home);
    if let Some(personality) = personality {
        soul.text = format!("{}\n\n{}", soul.text.trim_end(), personality.block());
    }
    let files = context_files(cfg);
    for file in &files {
        let blocked = oscar_core::identity::blocked(file);
        if !blocked.is_empty() {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!(
                    "{}: {} passage(s) left out of the prompt ({})",
                    file.path.display(),
                    blocked.len(),
                    blocked.join("; ")
                )
            });
        }
    }
    // A snapshot for the whole session: what memory holds now (budgets
    // and switches as configured).
    let memory = memory_cmd::for_prompt(&cfg.home);
    // The bundled skills too: the index is how the model knows they exist.
    // Skills for other platforms, or whose tools are off here, are not in it.
    let skills = library(cfg).index_in(view).unwrap_or_default();
    let place = backends::place(cfg);
    let mut prompt = oscar_core::prompt::assemble_at(
        &soul.text,
        &backends::workspace_shown(cfg),
        &cfg.reach(),
        place.as_deref(),
        &files,
        &memory,
        &skills,
        &prompt_clock(cfg),
    );
    // Coding guidance for a code repository (`coding_instructions`).
    if let Some(coding) = coding_prompt::block(cfg) {
        prompt.context.push_str("\n\n");
        prompt.context.push_str(&coding);
    }
    // Skills the configuration always loads, in full (not one turned off
    // on this surface).
    let always = live::auto_skills(cfg, view.surface.as_deref());
    if !always.trim().is_empty() {
        prompt.context.push_str(&always);
    }
    // The memory provider's static note belongs with the stable context; what
    // it recalls rides on each user message instead.
    if let Some(provider) = memory_provider(cfg) {
        let block = provider.system_prompt_block();
        if !block.trim().is_empty() {
            prompt.context.push_str("\n\n");
            prompt.context.push_str(block.trim());
        }
    }
    prompt.render()
}

/// The configured external memory provider, when it is usable. A provider
/// that is configured but unusable is reported once and left out.
fn memory_provider(cfg: &Cfg) -> Option<Arc<dyn oscar_core::MemoryProvider>> {
    static WARNED: std::sync::Once = std::sync::Once::new();
    match connectors::memory(&cfg.home, &connectors::Lookup::load(&cfg.home)) {
        connectors::Memory::Ready(provider) => Some(provider),
        connectors::Memory::Off => None,
        connectors::Memory::Unavailable { name, reason, hint } => {
            WARNED.call_once(|| {
                tracing::warn!("memory provider {name} not active: {reason} ({hint})");
            });
            None
        }
    }
}

/// `agent` with the memory provider attached, if one is usable, and the
/// conversation and turn hooks, if any are configured.
fn attach_memory<P: Provider, B: Toolbox, A: Approver>(
    agent: Agent<P, B, A>,
    cfg: &Cfg,
) -> Agent<P, B, A> {
    let agent = hooks::attach(agent, cfg);
    match memory_provider(cfg) {
        Some(provider) => agent.with_memory(provider),
        None => agent,
    }
}

/// Lua tools from `$OSCAR_HOME/tools`, refusing names already in `builtin`
/// and the tools added later (`task`, `execute_code`, the session's tools).
fn lua_tools(
    cfg: &Cfg,
    builtin: &oscar_core::tool::Registry,
) -> (Vec<oscar_lua::LuaTool>, Vec<oscar_lua::LoadProblem>) {
    // `--safe-mode`: no Lua tools, the user's or plugins'.
    if overrides::safe_mode() {
        return (Vec::new(), Vec::new());
    }
    let mut reserved: Vec<String> = builtin.specs().into_iter().map(|s| s.name).collect();
    for name in [
        "task",
        "execute_code",
        "session_search",
        "todo_list",
        "process_manage",
        "kanban",
        "cronjob",
        "send_message",
    ] {
        reserved.push(name.into());
    }
    // Registered per agent when a browser backend is usable (the vault also
    // needs a vault or a password-manager backend).
    reserved.push("browser".into());
    reserved.push("browser_vault".into());
    let (mut tools, mut problems) = oscar_lua::load_dir(&cfg.home.join("tools"), &reserved);
    // Then enabled plugins' tools: never in place of a built-in or one of
    // the user's own.
    reserved.extend(tools.iter().map(|t| oscar_core::Tool::spec(t).name));
    let (plugin_tools, plugin_problems) = plugins::lua_tools(&cfg.home, &reserved);
    tools.extend(plugin_tools);
    problems.extend(plugin_problems);
    (tools, problems)
}

/// `bash` for the configured sandbox mode.
fn bash_tool(cfg: &Cfg, jail: &Jail) -> Bash {
    let bash = match cfg.sandbox {
        SandboxMode::Workspace => Bash::new(jail.clone()),
        SandboxMode::Docker | SandboxMode::Ssh => Bash::with_executor(backends::executor(cfg)),
        SandboxMode::Host => Bash::with_executor(oscar_tools::shell::Executor::Host(
            oscar_tools::host::HostShell::new(
                &cfg.workspace,
                cfg.protected(),
                Some(cfg.home.join("audit").join("commands.jsonl")),
            )
            .with_readable(cfg.readable_dirs()),
        )),
    };
    bash.with_output_cap(tool_setup::bash_output_cap(cfg))
        .with_auto_background(tool_setup::auto_background(cfg))
        // `SUDO_PASSWORD`, if the user configured one (host mode only).
        .with_sudo_password(sudo_prompt::configured(cfg))
        // Used only in terminal chats unless the owner set sudo_unattended.
        .with_sudo_unattended(sudo_prompt::unattended(cfg))
        // `terminal_env_passthrough`; a conversation's bash adds its
        // loaded skills' variables (see `toolbox`).
        .with_env(safety::env_pass(&cfg.home, None))
}

/// The built-in tools plus optional sources and MCP: everything except Lua
/// tools and `task`.
fn builtin_registry(
    cfg: &Cfg,
    jail: &Jail,
    surface: Option<toolsets::Surface>,
    auto: Option<Arc<oscar_tools::AutoCheckpoints>>,
) -> oscar_core::tool::Registry {
    let mut registry = oscar_core::tool::Registry::new().with(oscar_tools::SearchFiles);
    // The tools that change files snapshot them first, once per turn, into
    // the turn's automatic checkpoint (`/rollback`), unless turned off. A
    // conversation's agent gets them again with its stale-file guard.
    for tool in tool_setup::file_tools(cfg, None, auto.clone()) {
        registry = registry.with_boxed(tool);
    }
    let mut registry = registry
        .with(bash_tool(cfg, jail).with_checkpoints(auto))
        .with(web_setup::web_fetch(cfg))
        // Loading a skill checks what it needs; nobody is asked here (the
        // surfaces that can ask add their own, see `surface_tools`). A skill
        // turned off on this surface is refused.
        .with(skill_setup::SkillView::new(
            &cfg.home,
            match surface {
                Some(surface) => library_on(cfg, surface),
                None => library(cfg),
            },
            None,
        ))
        .with(oscar_tools::SkillCreate::new(
            proposals_store(cfg),
            Arc::new(library(cfg)),
        ))
        // Your own skills, changed directly (each change asks), and the list.
        .with(oscar_tools::skill_manage::SkillManage::new(Arc::new(
            library(cfg),
        )))
        .with(oscar_tools::skill_manage::SkillsList::new(Arc::new(
            library(cfg),
        )))
        .with(CheckpointTool::new(
            oscar_tools::checkpoint::CheckpointStore::new(cfg.home.join("checkpoints")),
        ));
    // Built-in memory, as configured (none when both files are off). With a
    // memory provider in use, the model keeps what it learns there and
    // changes the files only when the user asks.
    let lookup = connectors::Lookup::load(&cfg.home);
    let memory_provider = connectors::memory(&cfg.home, &lookup);
    if let Some(memory) = memory_cmd::tool(&cfg.home) {
        registry = registry.with(match &memory_provider {
            connectors::Memory::Ready(provider) => memory.with_provider(
                provider.name(),
                oscar_tools::memory_guard::stores_by_tool(provider),
                provider.saves_exchanges(),
            ),
            _ => memory,
        });
    }

    if let Some(sources) = oscar_tools::sources::Sources::from_home(&cfg.home) {
        registry = registry.with(oscar_tools::SourceQueryTool::new(Arc::new(sources)));
    }

    // Optional components: registered only when configured and usable.
    let search = connectors::search_config(&lookup);
    if matches!(
        oscar_tools::search::plan(&search),
        oscar_tools::search::Plan::Use(_)
    ) {
        registry = registry.with(oscar_tools::WebSearch::new(search));
    }
    // Posts on X through xAI: only with an xAI key.
    if let Some(x_search) = oscar_tools::XSearch::from_lookup(&lookup.as_fn()) {
        registry = registry.with(x_search);
    }
    if let connectors::Memory::Ready(provider) = memory_provider {
        for tool in provider.clone().tools() {
            registry = registry.with_boxed(tool);
        }
        // The built-in memory's changes reach the provider too.
        registry = connectors::mirror_memory_tool(registry, provider, &lookup);
    }

    // MCP: one tool per server tool (from the cache), plus mcp_list/mcp_call.
    let registry = media::register_tools(registry, cfg);
    mcp_cmd::register_tools(registry, cfg)
}

/// The browser tool for one agent: started on first use, closed when the
/// agent (and so the tool) is dropped. `None` when no backend is usable.
fn own_browser(cfg: &Cfg) -> Option<Arc<oscar_browser::BrowserTool>> {
    connectors::browser(&connectors::Lookup::load(&cfg.home)).map(Arc::new)
}

/// The provider's id as the user knows it (e.g. `opencode-go`), for the note
/// that tells the model what it runs on.
fn provider_label(cfg: &Cfg) -> String {
    cfg.settings
        .provider_id()
        .map(|p| p.id().to_string())
        .unwrap_or_else(|| "the configured provider".into())
}

/// The chats' colour theme (`theme` in config.toml, `OSCAR_THEME`; `auto`
/// follows the terminal's background, see `term_bg`).
fn theme_name(cfg: &Cfg) -> oscar_tui::ThemeName {
    match connectors::Lookup::load(&cfg.home).get("OSCAR_THEME") {
        Some(t) if t.trim().eq_ignore_ascii_case("auto") => term_bg::auto_theme(),
        Some(t) => oscar_tui::ThemeName::parse(&t).unwrap_or_default(),
        None => oscar_tui::ThemeName::default(),
    }
}

/// Save the chats' colour theme to config.toml.
fn save_theme(cfg: &Cfg, theme: oscar_tui::ThemeName) -> Result<()> {
    let mut file = FileConfig::load(&cfg.home)
        .map_err(|e| anyhow!(e))?
        .unwrap_or_default();
    file.connectors
        .insert("theme".to_string(), theme.id().to_string());
    file.save(&cfg.home).map_err(|e| anyhow!(e))?;
    Ok(())
}

/// How a surface asks its human: `clarify` questions, and hidden prompts for
/// a secret (a login `browser_vault` saves).
struct Ask {
    clarifier: Arc<dyn oscar_core::Clarifier>,
    secrets: Arc<dyn oscar_core::SecretPrompt>,
    /// Which surface this is (its `tools_<surface>` list).
    surface: toolsets::Surface,
    /// The chat's own browser tool, kept across agent rebuilds (and
    /// attachable with `/browser connect`); `None`: one of the agent's own.
    browser: Option<Arc<oscar_browser::BrowserTool>>,
}

impl Ask {
    /// The line chat and `oscar run`.
    fn line(cfg: &Cfg) -> Self {
        Self {
            clarifier: Arc::new(clarify_ui::LineClarifier {
                style: style::Style::detect().with_theme(theme_name(cfg)),
                timeout: tuning::clarify_timeout(cfg),
            }),
            secrets: Arc::new(vault_cmd::LinePrompt),
            surface: toolsets::Surface::Cli,
            browser: None,
        }
    }

    /// With the chat's own browser tool.
    fn with_browser(mut self, browser: Option<Arc<oscar_browser::BrowserTool>>) -> Self {
        self.browser = browser;
        self
    }
}

/// The surface tools for a terminal or headless run: our own browser (and
/// `browser_vault` on it) and `clarify`, asking the human through `ask`.
fn surface_tools(cfg: &Cfg, ask: Ask) -> Vec<Box<dyn oscar_core::Tool>> {
    let mut tools: Vec<Box<dyn oscar_core::Tool>> = Vec::new();
    // A skill that needs a key or a setting asks for it here, hidden.
    tools.push(Box::new(skill_setup::SkillView::new(
        &cfg.home,
        library_on(cfg, ask.surface),
        Some(ask.secrets.clone()),
    )));
    if let Some(browser) = ask.browser.clone().or_else(|| own_browser(cfg)) {
        tools.extend(vault_cmd::tool(&cfg.home, browser.clone(), ask.secrets));
        tools.push(Box::new(browser));
    }
    tools.push(Box::new(
        oscar_core::ClarifyTool::new(ask.clarifier).with_timeout(tuning::clarify_timeout(cfg)),
    ));
    tools
}

/// How deep helpers may delegate (`OSCAR_MAX_SPAWN_DEPTH` / `max_spawn_depth`):
/// default 1, at most `MAX_SPAWN_DEPTH_CAP`. The note says why a configured
/// value was not used as given.
fn max_spawn_depth(cfg: &Cfg) -> (u8, Option<String>) {
    use oscar_core::tool::{MAX_DELEGATION_DEPTH, MAX_SPAWN_DEPTH_CAP};
    let Some(raw) = connectors::Lookup::load(&cfg.home).get("OSCAR_MAX_SPAWN_DEPTH") else {
        return (MAX_DELEGATION_DEPTH, None);
    };
    match raw.parse::<i64>() {
        Ok(n) if (1..=i64::from(MAX_SPAWN_DEPTH_CAP)).contains(&n) => (n as u8, None),
        Ok(n) if n > i64::from(MAX_SPAWN_DEPTH_CAP) => (
            MAX_SPAWN_DEPTH_CAP,
            Some(format!(
                "max_spawn_depth {n} is above the cap; using {MAX_SPAWN_DEPTH_CAP}"
            )),
        ),
        _ => (
            MAX_DELEGATION_DEPTH,
            Some(format!(
                "max_spawn_depth `{raw}` is not a number from 1 to {MAX_SPAWN_DEPTH_CAP}; \
                 using {MAX_DELEGATION_DEPTH}"
            )),
        ),
    }
}

/// Background helpers one conversation may run at once
/// (`max_background_helpers` / `OSCAR_MAX_BACKGROUND_HELPERS`; default 4, 1
/// to 16).
fn max_background_helpers(cfg: &Cfg) -> usize {
    use oscar_core::background::{DEFAULT_MAX_BACKGROUND_HELPERS, MAX_BACKGROUND_HELPERS_CAP};
    connectors::Lookup::load(&cfg.home)
        .get("OSCAR_MAX_BACKGROUND_HELPERS")
        .and_then(|raw| raw.trim().parse::<usize>().ok())
        .filter(|n| (1..=MAX_BACKGROUND_HELPERS_CAP).contains(n))
        .unwrap_or(DEFAULT_MAX_BACKGROUND_HELPERS)
}

/// Everything an agent can call. `session` adds the tools that belong to a
/// conversation in the store (`session_search`, `todo_list`).
fn toolbox(
    cfg: &Cfg,
    provider: Arc<dyn Provider>,
    approver: Arc<dyn Approver>,
    // Tools that belong to the surface (the browser, `clarify`).
    extras: Vec<Box<dyn oscar_core::Tool>>,
    session: Option<(&Arc<Mutex<Store>>, &str)>,
    // Where the agent runs: which tools it offers (`tools_<surface>`).
    surface: toolsets::Surface,
) -> (Arc<dyn Toolbox>, Jail) {
    let jail = Jail::detect(&cfg.workspace);
    let auto = tool_setup::checkpoints(cfg);
    let mut registry = builtin_registry(cfg, &jail, Some(surface), auto.clone());
    for tool in extras {
        registry = registry.with_boxed(tool);
    }

    // User tools in Lua. Built-in names are reserved, so a file can never
    // shadow bash or write_file; problems are logged and shown by `doctor`.
    let (lua_tools, problems) = lua_tools(cfg, &registry);
    for p in &problems {
        tracing::warn!(file = %p.file.display(), "lua tool not loaded: {}", p.reason);
    }
    let lua_names: Vec<String> = lua_tools
        .iter()
        .map(|t| oscar_core::Tool::spec(t).name)
        .collect();
    for tool in lua_tools {
        registry = registry.with(tool);
    }
    if let Some((store, session)) = session {
        let processes = oscar_tools::process::global();
        registry = registry
            .with(oscar_state::SessionSearchTool::new(store.clone(), session))
            .with(oscar_state::TodoTool::new(store.clone(), session))
            // `bash` again, now able to run in the background for this
            // conversation, and the tool that manages those processes.
            .with(
                bash_tool(cfg, &jail)
                    .with_checkpoints(auto.clone())
                    .with_processes(processes.clone(), session)
                    .with_notify_default(surface.interactive())
                    // While a skill is loaded here, its declared variables
                    // reach this conversation's commands.
                    .with_env(safety::env_pass(&cfg.home, Some(session))),
            )
            .with(oscar_tools::process::ProcessManage::new(processes, session));
        // The shared board; a surface may have added its own (a chat's
        // remembers where cards were made).
        if registry.spec_for("kanban").is_none() {
            registry = registry.with(oscar_state::KanbanTool::new(store.clone(), session));
        }
        // The file tools again, remembering what this conversation read so
        // a write to a file changed since is refused.
        if tool_setup::stale_guard_on(cfg) {
            let state = oscar_tools::file_state::for_conversation(session);
            for tool in tool_setup::file_tools(cfg, Some(state), auto.clone()) {
                registry = registry.with_boxed(tool);
            }
        }
    }

    // Scripts and helpers can ask from several places at once; the human
    // gets their questions one at a time. In a conversation they take turns
    // with everything else that asks there (its own turns, and helpers
    // still working in the background after the agent was rebuilt).
    let approver: Arc<dyn Approver> = match session {
        Some((_, id)) => oscar_core::background::global().one_at_a_time(id, approver),
        None => Arc::new(oscar_core::OneAtATime::new(approver)),
    };
    // The user's before_tool / after_tool hooks sit in front of each part,
    // so a call made by the model, a script or a helper meets them once.
    let hooks = hooks::Hooks::load(cfg);
    let session_id = session.map(|(_, id)| id);
    // A call a before_tool hook rewrote goes through the gate again.
    let hooked = |tools: Arc<dyn Toolbox>| {
        hooks::wrap(tools, hooks.as_ref(), session_id, Some(approver.clone()))
    };
    // What this surface offers: a tool turned off is hidden from the model,
    // from scripts and from helpers alike.
    let selection = toolsets::select(cfg, surface, &registry, &lua_names);
    // A skill loaded in a conversation (by the model, a script or a helper)
    // has its declared variables remembered for that conversation.
    let registry: Arc<dyn Toolbox> = match session {
        Some((_, id)) => Arc::new(skill_setup::RecordSkillEnv::new(
            Arc::new(registry),
            Arc::new(library(cfg)),
            oscar_tools::env_pass::skills_for(id),
        )),
        None => Arc::new(registry),
    };
    // And those this conversation turned off (`/tools disable`).
    let mut off = selection.disabled();
    if let Some((_, id)) = session {
        off.extend(slash_cmds::tools_off(id));
    }
    let base: Arc<dyn Toolbox> = hooked(Arc::new(oscar_core::Without::new(registry, off)));
    // On a sign-in form the model decides how to fill the password while it
    // reads the browser's description: there it is pointed to the vault.
    let base: Arc<dyn Toolbox> = Arc::new(oscar_core::WithNote::new(
        base,
        "browser",
        "browser_vault",
        oscar_browser::VAULT_NOTE,
    ));
    // Scripts call the base tools only: never execute_code or task.
    let mut parts = vec![base.clone()];
    if selection.is_on("execute_code") {
        parts.push(hooked(Arc::new(oscar_core::tool::Registry::new().with(
            oscar_lua::ExecuteCode::new(base.clone(), approver.clone()),
        ))));
    }
    // Long results are saved to a file and shortened, for the main agent
    // and helpers alike.
    let tools: Arc<dyn Toolbox> =
        tool_setup::save_outputs(cfg, Arc::new(oscar_core::CompositeToolbox::new(parts)));
    // Helpers get the same tools minus the conversation's task list and
    // the tools that act for the user beyond the task (memory, clarify,
    // send_message, cronjob; `helper_allowed_tools` gives some back);
    // `task` is added per helper while the depth allows.
    // Their scripts reach no more than they do.
    let helper_base: Arc<dyn Toolbox> = Arc::new(oscar_core::Without::new(
        base.clone(),
        crate::helpers::withheld(cfg),
    ));
    let mut helper_parts = vec![helper_base.clone()];
    if selection.is_on("execute_code") {
        helper_parts
            .push(hooked(Arc::new(oscar_core::tool::Registry::new().with(
                oscar_lua::ExecuteCode::new(helper_base, approver.clone()),
            ))));
    }
    let helpers: Arc<dyn Toolbox> = tool_offer::wrap(
        &cfg.home,
        tool_setup::save_outputs(
            cfg,
            Arc::new(oscar_core::CompositeToolbox::new(helper_parts)),
        ),
    );
    let (depth, note) = max_spawn_depth(cfg);
    if let Some(note) = note {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| tracing::warn!("{note}"));
    }
    // Helpers use the main provider and model unless `helper_*` routes them
    // elsewhere (see `helpers`); each gets its own budget and the parent's
    // output cap, reasoning and caching.
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    // Helpers run one task each: their requests are one-shot (five-minute
    // cache), whatever the surface.
    let tuned = tuning::Tuning::load_for(cfg, &model, tuning::Pace::Attended);
    let helper_system = system_prompt_in(cfg, &skill_view(surface, Some(helpers.as_ref())));
    let task_tool = oscar_core::TaskTool::new(
        provider.clone(),
        helpers,
        approver.clone(),
        model.clone(),
        helper_system,
    )
    .with_max_depth(depth)
    .with_max_turns(tuned.helper_max_turns)
    .with_call_settings(tuned.call())
    .with_compression(tuned.compression.clone());
    let mut task_tool =
        crate::helpers::configure(task_tool, cfg, &provider, &model, surface, &lua_names);
    // In a conversation helpers are tracked (watched, steered, stopped from
    // the chats) and, where the surface takes them, may run in the
    // background; `helpers` is the model's handle on them.
    let board = oscar_core::background::global();
    let mut task_registry = oscar_core::tool::Registry::new();
    if let Some(owner) = session_id {
        task_tool = task_tool
            .with_board(board.clone(), owner)
            .with_max_background(max_background_helpers(cfg));
        if selection.is_on("helpers") {
            task_registry = task_registry.with(oscar_core::HelpersTool::new(board.clone(), owner));
        }
    }
    let task = hooked(Arc::new(task_registry.with(task_tool)));
    let composite: Arc<dyn Toolbox> = if selection.is_on("task") {
        Arc::new(oscar_core::CompositeToolbox::new(vec![tools, task]))
    } else {
        tools
    };
    // The conversation's background-process and helper reports reach the
    // model with the result of its next tool call.
    let composite: Arc<dyn Toolbox> = match session_id {
        Some(owner) => Arc::new(oscar_core::WithHelperReports::new(
            Arc::new(oscar_tools::process::WithProcessNotices::new(
                composite,
                oscar_tools::process::global(),
                owner,
            )),
            board,
            owner,
        )),
        None => composite,
    };
    // With many tools (MCP servers), the core ones and `tool_search`.
    (tool_offer::wrap(&cfg.home, composite), jail)
}

struct CliApprover {
    allows: Arc<oscar_approval::SessionAllows>,
    /// Read on every request (`/approvals` changes it in the line chat).
    mode: live::LiveMode,
    audit: std::path::PathBuf,
    session: String,
    theme: oscar_tui::ThemeName,
    /// Where "allow always" writes its rule.
    rules: Arc<approvals::RuleBook>,
    /// `approval_timeout`: no answer in time is a refusal.
    timeout: Option<std::time::Duration>,
}

/// One answer line from the terminal, waiting at most `timeout` (`Err`:
/// no answer in time). Through the line chat's reader when it runs one;
/// otherwise from standard input, read only once a line is there. Either
/// way a wait that ran out is over: no read stays behind to take the next
/// line typed or to keep the program from ending, and what was typed
/// without Enter is discarded, not left to start the next answer (see
/// [`line_input::read_answer_until`]).
async fn read_answer(
    prompt: String,
    timeout: Option<std::time::Duration>,
) -> Result<String, line_input::NoAnswer> {
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        eprint!("{prompt}");
        let _ = std::io::stderr().flush();
        match timeout {
            Some(limit) => line_input::read_answer_within(limit).map(Option::unwrap_or_default),
            None => Ok(line_input::read_answer().unwrap_or_default()),
        }
    })
    .await
    .unwrap_or(Err(line_input::NoAnswer { discarded: false }))
}

#[async_trait::async_trait]
impl Approver for CliApprover {
    /// [`Approver::ask`], except that a call the tool would refuse
    /// whatever the answer is refused instead of put before the person
    /// (see `approvals::refused_ahead`).
    async fn ask_in(
        &self,
        prompt: &oscar_core::ApprovalPrompt,
        ctx: &oscar_core::ToolContext,
    ) -> Decision {
        if let Some(refused) = approvals::refused_ahead(
            !self.allows.covers(prompt)
                && session_is_interactive()
                && approvals::before_a_person(self.mode.get(), prompt),
            ctx,
        ) {
            return refused;
        }
        self.ask(prompt).await
    }

    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        let name = prompt.tool.as_str();
        let summary = prompt.phrase.clone();
        let style = style::Style::detect().with_theme(self.theme);
        if self.allows.covers(prompt) {
            return Decision::Allow;
        }
        let session_scope = self.allows.offer(prompt).map(|offer| offer.to_string());
        let mode = self.mode.get();
        // Nobody to ask: refused, never run unapproved (in smart mode the
        // reviewer has already had its say).
        if matches!(mode, ApproveMode::Ask | ApproveMode::Smart) && !session_is_interactive() {
            return DenyAll.ask(prompt).await;
        }

        if mode == ApproveMode::Never {
            eprintln!(
                "{} {}: {}",
                style.bad("[approve:never] refused"),
                visible_inline(name),
                visible_inline(&summary)
            );
            return Decision::Deny("approval mode is 'never'".into());
        }

        // In yolo the guard in front of this approver has let the dangerous
        // calls run that the mode covers: one that comes here is a
        // person's in every mode, and everything else is as in auto.
        let routine = matches!(mode, ApproveMode::Auto | ApproveMode::Yolo);
        let tag = format!("[approve:{}]", live::mode_name(mode));
        if routine && prompt.dangerous && !session_is_interactive() {
            eprintln!(
                "{} {}: {}",
                style.bad(&format!("{tag} refused dangerous")),
                visible_inline(name),
                visible_inline(&summary)
            );
            return Decision::Deny(match mode {
                ApproveMode::Yolo => "dangerous command: this one needs a human in every \
                                      approval mode, and no human is attached"
                    .into(),
                _ => {
                    "dangerous command: auto mode never approves it and no human is attached".into()
                }
            });
        }
        // Dangerous commands fall through to the prompt even in auto mode.
        if routine && !prompt.dangerous {
            eprintln!("{} {}", style.ask(&tag), visible_inline(name));
            match self.record_auto(prompt) {
                Ok(()) => return Decision::Allow,
                Err(e) => {
                    eprintln!(
                        "{} audit write failed: {e}; refusing to run",
                        style.bad(&tag)
                    );
                    return Decision::Deny(format!("audit log unavailable: {e}"));
                }
            }
        }

        // The terminal shows Oscar blocked on a permission until this returns.
        let _waiting = term_status::blocked(term_status::Kind::Permission);
        // Control characters are escaped: CR and ANSI sequences could otherwise
        // overwrite the line the human is reading. The command itself is never
        // dimmed: it is what the human is approving.
        let shown: String = visible(&prompt.detail)
            .lines()
            .map(|line| format!("  {} {line}\n", style.dim("│")))
            .collect();
        // "Allow always" adds a rule; never offered for dangerous commands.
        let always = oscar_approval::rules::proposed(prompt);
        let mut keys = String::from("y");
        let mut legend: Vec<String> = Vec::new();
        if let Some(scope) = &session_scope {
            keys.push_str("/s");
            legend.push(format!("s = allow {scope}"));
        }
        if let Some(rule) = &always {
            keys.push_str("/a");
            legend.push(format!(
                "a = always allow `{}`, saved as a rule",
                visible_inline(rule)
            ));
        }
        let choices = if legend.is_empty() {
            style.ask(&format!("[{keys}/N]"))
        } else {
            format!(
                "{} {}",
                style.ask(&format!("[{keys}/N]")),
                style.dim(&format!("({})", legend.join("; ")))
            )
        };
        let original = prompt;
        // How long there is to answer: what `approval_timeout` says, and
        // in the line chat half an hour when it says nothing. `oscar run`
        // and `oscar rollback` wait until answered unless a limit was set
        // (a script's terminal may be left alone for long).
        let timeout = self.timeout.or_else(|| {
            line_input::hub()
                .is_some()
                .then_some(approvals::TERMINAL_WAIT)
        });
        // And what no answer means.
        let limit = match timeout {
            Some(wait) => format!("  {}\n", style.dim(&approvals::wait_line(wait))),
            None => String::new(),
        };
        let prompt = format!(
            "\n{} {}\n{shown}{limit}{choices} ",
            style.ask(&format!("? allow {}", visible_inline(name))),
            style.dim(&format!("({})", visible_inline(&original.phrase))),
        );
        let answer = match read_answer(prompt, timeout).await {
            Ok(answer) => answer,
            Err(no) => {
                eprintln!(
                    "\n{}",
                    style.bad(&approvals::expired_line(timeout.unwrap_or_default(), name))
                );
                if no.discarded {
                    eprintln!("{}", style.dim(line_input::DISCARDED_NOTE));
                }
                return Decision::Deny("approval timed out".into());
            }
        };
        let answer = answer.trim().to_ascii_lowercase();
        if answer == "a"
            && let Some(rule) = always
        {
            // The exact rule, confirmed before it is written.
            let question = format!(
                "{} {} ",
                style.ask(&format!(
                    "add `{}` to the allow rules in config.toml?",
                    visible_inline(&rule)
                )),
                style.dim("[y/N] (N: allow just this once)")
            );
            let confirmed = read_answer(question, timeout)
                .await
                .is_ok_and(|a| a.trim().eq_ignore_ascii_case("y"));
            if confirmed {
                match self.rules.add(&rule, false) {
                    Ok(added) => eprintln!(
                        "{} allow `{}` added; `oscar approvals remove \"{}\"` takes it back",
                        style.ask("[approve]"),
                        visible_inline(&added),
                        visible_inline(&added)
                    ),
                    Err(e) => eprintln!(
                        "{} the rule was not saved ({}); allowed this once",
                        style.bad("[approve]"),
                        visible_inline(&e)
                    ),
                }
            }
            return Decision::Allow;
        }
        let session = answer == "s" && session_scope.is_some() && self.allows.remember(original);
        if answer == "y" || answer == "o" || session {
            Decision::Allow
        } else {
            Decision::Deny("not approved in terminal".into())
        }
    }
}

impl CliApprover {
    /// An auto-approval is a security decision made without a human, so it is
    /// written to an append-only audit log before the command runs.
    fn record_auto(&self, prompt: &oscar_core::ApprovalPrompt) -> Result<(), String> {
        audit_auto(&self.audit, &self.session, prompt)
    }
}

/// An auto-approval is a security decision made without a human, so it is
/// appended to the audit log (0600) before the command runs. Shared by the
/// line chat and the TUI.
fn audit_auto(
    audit: &std::path::Path,
    session: &str,
    prompt: &oscar_core::ApprovalPrompt,
) -> Result<(), String> {
    approvals::record(
        audit,
        session,
        prompt,
        "auto_approved",
        serde_json::json!({}),
    )
}

/// Approver that refuses everything. Used when there is no human attached
/// (pipes, CI, harness clients that did not answer).
struct DenyAll;

#[async_trait::async_trait]
impl Approver for DenyAll {
    async fn ask(&self, prompt: &oscar_core::ApprovalPrompt) -> Decision {
        Decision::Deny(format!(
            "no interactive approver for {}; refusing rather than running unapproved",
            prompt.tool
        ))
    }
}

/// Documents (PDF, DOCX, …) from the web or from disk are parsed by this
/// same binary in a child process (`oscar extract-document <kind>`): a
/// malformed file that makes a parser panic or spin costs one failed read,
/// never the chat or the gateway (release builds abort on a panic).
fn document_reader() -> Arc<dyn oscar_tools::documents::Extractor> {
    // /proc/self/exe is the running binary even if the file was replaced.
    let program = Path::new("/proc/self/exe")
        .exists()
        .then(|| PathBuf::from("/proc/self/exe"))
        .or_else(|| std::env::current_exe().ok());
    match program {
        Some(program) => Arc::new(oscar_tools::documents::Subprocess {
            program,
            args: vec!["extract-document".into()],
            timeout: std::time::Duration::from_secs(60),
        }),
        None => Arc::new(oscar_tools::documents::InProcess),
    }
}

fn now_session() -> String {
    format!("s-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S"))
}

/// A new terminal session's id: the time, made unique in the store, so two
/// chats started in the same second never share a session.
fn fresh_session(store: &Arc<Mutex<Store>>) -> String {
    match store.lock() {
        Ok(store) => sessions_cmd::fresh_id(&store, "s-"),
        Err(_) => now_session(),
    }
}

/// The command line, with `-c` made bare where the next word is not a
/// title (see `session_pick::normalize_args`).
fn parse_cli() -> Cli {
    use clap::{CommandFactory, FromArgMatches};
    let command = Cli::command();
    let subcommands: Vec<String> = command
        .get_subcommands()
        .flat_map(|s| {
            std::iter::once(s.get_name().to_string()).chain(s.get_all_aliases().map(str::to_string))
        })
        .collect();
    let args = session_pick::normalize_args(std::env::args_os().collect(), &subcommands);
    let matches = command.get_matches_from(args);
    Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit())
}

/// The process-wide switches of the command line (see `overrides`), and
/// where log lines on stderr stop (`-v`, `-q`, `-z`).
fn apply_switches(cli: &Cli) -> Result<()> {
    overrides::set_safe_mode(cli.safe_mode);
    overrides::set_ignore_rules(cli.ignore_rules);
    overrides::set_ignore_user_config(cli.ignore_user_config);
    if let Some(level) = cli.reasoning.as_deref() {
        match oscar_core::ReasoningEffort::parse(level) {
            Some(effort) => overrides::set_reasoning(effort),
            None if level.trim().eq_ignore_ascii_case("default") => {}
            None => anyhow::bail!(
                "--reasoning takes none, minimal, low, medium, high, xhigh or max (got `{}`)",
                visible_inline(level)
            ),
        }
    }
    if let Some(Command::Setup {
        non_interactive: true,
        ..
    }) = &cli.command
    {
        setup::set_non_interactive();
    }
    let bare = matches!(&cli.command, Some(Command::Run(args)) if args.bare);
    if bare {
        overrides::set_bare(true);
        // Nothing at all on stderr: the answer on stdout and the exit code
        // are the whole result.
        if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
            let _ = rustix::stdio::dup2_stderr(&null);
        }
    }
    let level = if bare {
        None
    } else if cli.quiet || cli.quiet_short {
        Some(tracing::Level::ERROR)
    } else if cli.verbose >= 2 {
        Some(tracing::Level::TRACE)
    } else if cli.verbose == 1 {
        Some(tracing::Level::DEBUG)
    } else {
        Some(tracing::Level::INFO)
    };
    logs_cmd::set_stderr_level(level);
    Ok(())
}

/// End the process now with `code`, after the cleanup a return from `main`
/// does. Every early exit goes through here.
pub(crate) fn exit(code: i32) -> ! {
    // A terminal told what Oscar was doing shows a plain program again.
    term_status::clear_for_exit();
    exit_without_terminal(code)
}

/// [`exit`] when the terminal is gone: nothing is written to it.
pub(crate) fn exit_without_terminal(code: i32) -> ! {
    oscar_tools::jail::remove_scratch();
    oscar_browser::shutdown();
    oscar_providers::claude_code::shutdown();
    std::process::exit(code)
}

/// `oscar … | head`: when the reader goes away, stop quietly with the
/// shell's broken-pipe status (128 + SIGPIPE) instead of a panic report and,
/// with panic=abort, a core dump. Every other panic is reported as before.
fn quiet_broken_pipe() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("");
        let printing = (message.starts_with("failed printing to stdout")
            || message.starts_with("failed printing to stderr"))
            && message.contains("(os error 32)");
        let completion = message.starts_with("failed to write completion file")
            && message.contains("BrokenPipe");
        if printing || completion {
            exit(141);
        }
        // A panic ends the process in release builds (panic = abort): the
        // terminal's status is cleared first. Elsewhere a panicking task
        // does not end the chat, which keeps reporting.
        if cfg!(panic = "abort") {
            term_status::clear_for_exit();
        }
        previous(info);
    }));
}

fn main() -> Result<()> {
    // A token handed to Claude Code on a file descriptor Oscar inherited
    // stays Claude Code's: closed to every other program Oscar starts
    // (tools' shell commands, MCP servers), whatever is run. Before
    // anything else, the async runtime included: nothing is started
    // before it, and the only descriptors open now are the ones Oscar was
    // started with, so a number in a stale variable cannot name one Oscar
    // opened itself (the runtime's would be the first).
    oscar_providers::claude_code::shield_descriptors();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .context("starting the async runtime")?
        .block_on(run())
}

/// The program, on the runtime [`main`] built.
async fn run() -> Result<()> {
    use std::io::IsTerminal;
    // In a tool shell, changes to Oscar's security posture are refused
    // before anything else happens.
    tool_shell_guard::check()?;
    quiet_broken_pipe();
    let mut cli = parse_cli();
    apply_switches(&cli)?;
    // `-v` lets more through; RUST_LOG still says what is logged at all.
    let filter = match cli.verbose {
        0 => tracing_subscriber::EnvFilter::try_from_default_env()
            .unwrap_or_else(|_| "oscar=info".into()),
        1 => "oscar=debug".into(),
        _ => "oscar=trace".into(),
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        // While the TUI owns the screen, log lines go to a file instead;
        // the agent's runs also keep logs/agent.log (see logs_cmd).
        .with_writer(logs_cmd::LogWriter)
        // Raw ANSI in a piped log is noise, and a test asserts that no control
        // bytes reach stderr.
        .with_ansi(std::io::stderr().is_terminal())
        .init();

    // The document reader child (see `document_reader`): no home, no
    // configuration, just stdin to stdout.
    if let Some(Command::ExtractDocument { kind }) = &cli.command {
        let mut input = std::io::stdin().lock();
        let mut output = std::io::stdout().lock();
        return oscar_tools::documents::extract_stream(kind, &mut input, &mut output)
            .map_err(|e| anyhow!(e));
    }
    // The bridge Claude Code starts as Oscar's MCP server (see
    // `oscar_providers::claude_code`): no home, no configuration, standard
    // input and output joined to the session's socket.
    if let Some(Command::ClaudeCodeMcp { socket }) = &cli.command {
        return oscar_providers::claude_code::bridge(socket)
            .await
            .map_err(|e| anyhow!(e));
    }
    oscar_tools::documents::set_default_extractor(document_reader());
    // The jail's scratch folder (`oscar-jail-<pid>` in TMPDIR) goes when
    // the process ends (here, or in `exit`); folders that killed processes
    // left behind are swept (only stale ones of processes that are gone).
    let _jail_scratch = oscar_tools::jail::ScratchGuard::new();
    // Claude Code conversations (the `claude-code` provider) end with Oscar:
    // their processes stop and their private folders go.
    let _claude_code = oscar_providers::claude_code::ExitGuard;
    // So does a browser it started, and that browser's temporary profile.
    let _browser = oscar_browser::ExitGuard;
    oscar_tools::jail::sweep_stale(&std::env::temp_dir(), std::time::SystemTime::now());
    oscar_browser::sweep_stale();
    let home = resolve_home(&cli)?;
    // The path guard of every tool call from here on knows this home,
    // also when `--home` names it and the `OSCAR_HOME` variable does not:
    // its keys, sign-ins and vault are Oscar's own there too.
    oscar_approval::paths::set_oscar_home(&home);
    // A Claude Code conversation's private files (its system prompt, the
    // sign-in settings handed on) are kept in Oscar's home, in a folder
    // the path guard keeps tools out of: `run/claude-code`. What a killed
    // Oscar left there is swept now, not when the next such conversation
    // starts.
    oscar_providers::claude_code::keep_private_files_in(&home);
    // Skins of your own (`$OSCAR_HOME/skins`) are themes like the others.
    let (_, skin_problems) = chat_prefs::load_skins(&home);
    for problem in skin_problems {
        tracing::warn!("{problem}");
    }
    let mut command = cli.command.take();
    // `ca_bundle`: extra roots for every HTTPS client from here on.
    net_trust::configure(&home);
    // A gateway copies its stderr into logs/gateway.log until main ends.
    let _gateway_log = logs_cmd::gateway_log(&home, command.as_ref());
    // update, backup, restore, profile, config, logs, completion, status
    // and dump need only the home, and work with a broken config.toml.
    if let Some(done) = ops::early(&cli, &home, &mut command).await {
        return done;
    }
    create_home_private(&home);
    if matches!(
        command,
        None | Some(
            Command::Run { .. } | Command::Batch(_) | Command::Chat { .. } | Command::Serve { .. }
        )
    ) {
        logs_cmd::enable_agent_log(&home);
    }
    let (mut file, mut settings) = load_settings(&cli, &home)?;

    // Setup: explicitly, or offered when bare `oscar` finds nothing configured.
    if let Some(Command::Setup {
        reset: Some(reset),
        section,
        more,
        ..
    }) = &command
    {
        setup_sections::reset(&home, *reset)?;
        // Without a terminal and nothing more to set, the reset is all.
        if section.is_none() && !terminal() && !more.any() {
            return Ok(());
        }
        (file, settings) = load_settings(&cli, &home)?;
    }
    let after_setup = match &command {
        Some(Command::Setup {
            key_stdin,
            skip_verify,
            more,
            section,
            quick,
            reset,
            ..
        }) => match section.or(*reset) {
            // `--reset <section>` alone sets that part up again.
            Some(section) if section != setup_sections::Section::Provider => {
                Some(setup_sections::run_one(&cli, &home, section, more).await?)
            }
            section => Some(
                setup_sections::with_provider(
                    &cli,
                    &home,
                    file.as_ref(),
                    setup_sections::Start {
                        key_stdin: *key_stdin,
                        skip_verify: *skip_verify,
                        only_provider: section.is_some() || *quick,
                        quick: *quick,
                    },
                    more,
                )
                .await?,
            ),
        },
        None if settings.provider.is_none() => {
            if !terminal() {
                anyhow::bail!(settings.missing_provider_message());
            }
            eprintln!("Oscar has no provider configured yet.");
            if !confirm("Set one up now?", true)? {
                anyhow::bail!(settings.missing_provider_message());
            }
            Some(setup(&cli, &home, file.as_ref(), false, false).await?)
        }
        // `oscar chat` on a fresh install (a launcher's keybinding, say): the
        // same offer, then the chat it asked for, with its own options (its
        // first message, approvals, model), instead of an error in a window
        // that closes at once.
        Some(Command::Chat { .. }) if settings.provider.is_none() => {
            if !terminal() {
                anyhow::bail!(settings.missing_provider_message());
            }
            eprintln!("Oscar has no provider configured yet.");
            if !confirm("Set one up now?", true)? {
                anyhow::bail!(settings.missing_provider_message());
            }
            setup::setup_provider(&cli, &home, file.as_ref(), false, false, false).await?;
            (file, settings) = load_settings(&cli, &home)?;
            None
        }
        _ => None,
    };
    if let Some(start_chat) = after_setup {
        if !start_chat {
            return Ok(());
        }
        (file, settings) = load_settings(&cli, &home)?;
        command = None;
    }
    // Costs use the models.dev catalogue's prices when it has them.
    catalogue::install(&home, &settings);
    usage_cmd::set_home(&home);

    if let Some(Command::Auth { cmd }) = command {
        return auth_cmd::run(&home, cmd).await;
    }
    if let Some(Command::Usage(args)) = command {
        return usage_cmd::run(&home, &settings, args).await;
    }
    if let Some(Command::Model { cmd, target }) = command {
        return match (cmd, target) {
            (Some(ModelCmd::Alias { cmd }), _) => model_switch::alias_command(&home, file, cmd),
            (None, Some(target)) => model_picker::set_direct(&cli, &home, file, &target).await,
            // `oscar model set provider:model` (or an alias) names the
            // provider too.
            (Some(ModelCmd::Set { id }), _)
                if model_config::split_spec(&id, file.as_ref()).0.is_some() =>
            {
                model_picker::set_direct(&cli, &home, file, &id).await
            }
            (None, None) if terminal() => model_picker::pick(&cli, &home, file, settings).await,
            (cmd, _) => model_command(&cli, &home, file, settings, cmd).await,
        };
    }
    // The fallback chain needs the settings, not a workspace.
    if let Some(Command::Fallback { cmd }) = command {
        return fallback_cmd::run(&home, &settings, cmd).await;
    }
    // The vault needs only Oscar's home, not a workspace or a provider.
    if let Some(Command::Vault { cmd }) = command {
        return vault_cmd::run(&home, cmd).await;
    }
    // So does voice.
    if let Some(Command::Voice { cmd }) = command {
        return voice_cmd::run(&home, cmd).await;
    }
    // So does importing from a previous agent, or another coding agent.
    if let Some(Command::Import {
        agent,
        from,
        apply,
        dry_run,
        keys,
        skill,
    }) = command
    {
        return match agent {
            Some(_) if keys => Err(anyhow!(
                "--keys does not go with another agent: keys, sign-ins and credentials are \
                 never imported from it"
            )),
            Some(agent) => {
                let workspace = match &cli.workspace {
                    Some(dir) => dir.clone(),
                    None => std::env::current_dir()?,
                };
                import_agents::run(&home, &workspace, &agent, from, apply, dry_run)
            }
            None => import_cmd::run(&home, from, apply && !dry_run, keys, &skill),
        };
    }
    // Pairing codes and webhooks too.
    if let Some(Command::Pairing { cmd }) = command {
        return pairing::run(&home, cmd);
    }
    if let Some(Command::Webhooks { cmd }) = command {
        return webhooks::run(&home, cmd).await;
    }
    // So do installing and updating skills.
    if let Some(Command::Skills {
        cmd: SkillsCmd::Hub(cmd),
    }) = command
    {
        return skills_hub::run(&home, cmd).await;
    }
    if let Some(Command::Skills {
        cmd: SkillsCmd::More(cmd),
    }) = command
    {
        return skills_cmd::run(&home, cmd);
    }
    // And managing plugins.
    if let Some(Command::Plugins { cmd }) = command {
        return plugins::run(&home, cmd).await;
    }
    // And the dashboard's users.
    if let Some(Command::Dashboard(dashboard_cmd::DashboardArgs { cmd: Some(cmd), .. })) = command {
        return dashboard_cmd::manage(&home, cmd);
    }

    // An editor names each session's folder, checked when the session
    // starts; the folder it started `oscar acp` in is no workspace.
    let cfg = if matches!(command, Some(Command::Acp)) {
        Cfg::unplaced(&cli, home, file.as_ref(), settings)?
    } else {
        Cfg::from(&cli, home, file.as_ref(), settings)?
    };
    let approve = cfg.approve;
    // Credential locations, protected paths and the website blocklist, for
    // every tool this process runs.
    safety::configure(&cfg.home);
    sync_bundled_skills(&cfg);
    // `request_timeout` and `stream_idle_timeout` for every model request.
    tuning::set_http_timeouts(&cfg);

    // A terminal chat asks once about skill folders from outside Oscar's
    // home that were never trusted (or changed since).
    if matches!(command, None | Some(Command::Chat { .. })) && terminal() {
        skill_folders::offer(&cfg);
    }
    let Some(command) = command else {
        let choice = session_pick::Choice::from_flags(
            cli.resume.as_deref(),
            cli.continue_session.as_deref(),
            None,
            None,
        )?;
        let keep = cli.here || cli.workspace.is_some();
        let (cfg, session) = resume_place::chat_session(&cfg, choice, cli.create_if_missing, keep)?;
        let cfg = cfg.with_tool_flags(cli.tools.as_deref(), cli.no_tools.as_deref());
        let start = chat_start(&cli, &cfg, session, cli.skills.clone(), None)?;
        let line = cli.line;
        return session_cmds::in_worktree(&cfg, cli.worktree, |cfg| async move {
            if tui_chat::wanted(line) {
                tui_chat::run(&cfg, approve, start).await
            } else {
                line_chat::run(&cfg, approve, start).await
            }
        })
        .await;
    };
    let result = match command {
        Command::Run(args) => {
            let choice = session_pick::Choice::from_flags(
                cli.resume.as_deref(),
                cli.continue_session.as_deref(),
                args.session.as_deref(),
                args.new_session_id.as_deref(),
            )?;
            let keep = cli.here || cli.workspace.is_some();
            let (cfg, choice) =
                resume_place::run_session(&cfg, choice, cli.create_if_missing, keep)?;
            match run_cmd::command(&cfg, approve, args, choice, &cli.image).await {
                Ok(run_cmd::Exit::Done) => Ok(()),
                Ok(exit) => {
                    use std::io::Write;
                    let _ = std::io::stdout().flush();
                    crate::exit(exit.code());
                }
                Err(e) => Err(e),
            }
        }
        Command::Chat {
            session,
            new_session_id,
            skills,
            tools,
            no_tools,
            query,
            worktree,
        } => {
            let cfg = cfg.with_tool_flags(tools.as_deref(), no_tools.as_deref());
            let choice = session_pick::Choice::from_flags(
                cli.resume.as_deref(),
                cli.continue_session.as_deref(),
                session.as_deref(),
                new_session_id.as_deref(),
            )?;
            let keep = cli.here || cli.workspace.is_some();
            let (cfg, session) =
                resume_place::chat_session(&cfg, choice, cli.create_if_missing, keep)?;
            let mut all_skills = cli.skills.clone();
            all_skills.extend(skills);
            let start = chat_start(&cli, &cfg, session, all_skills, query)?;
            let line = cli.line;
            session_cmds::in_worktree(&cfg, worktree || cli.worktree, |cfg| async move {
                if tui_chat::wanted(line) {
                    tui_chat::run(&cfg, approve, start).await
                } else {
                    line_chat::run(&cfg, approve, start).await
                }
            })
            .await
        }
        Command::Tools { cmd } => toolsets::run(&cfg, cmd),
        Command::Approvals { cmd } => approvals::command(&cfg, cmd),
        Command::Docker { cmd } => backends::docker_command(&cfg, cmd),
        Command::Lsp { cmd } => lsp_cmd::run(&cfg, cmd).await,
        Command::Serve { jsonl: _ } => serve(&cfg).await,
        Command::Doctor { probe, fix } => doctor(&cfg, probe, fix).await,
        Command::Checkpoints { cmd } => checkpoints_cmd::run(&cfg, cmd),
        Command::Worktree { cmd } => worktree_cmd::run(&cfg, cmd),
        Command::Hooks { cmd } => hooks_cmd::run(&cfg, cmd).await,
        Command::PromptSize(args) => prompt_size::run(&cfg, args),
        Command::Setup { .. }
        | Command::Model { .. }
        | Command::Fallback { .. }
        | Command::Vault { .. }
        | Command::Voice { .. }
        | Command::Import { .. }
        | Command::Pairing { .. }
        | Command::Webhooks { .. }
        | Command::Auth { .. }
        | Command::Usage(_) => {
            unreachable!("handled above")
        }
        Command::Sessions { cmd } => sessions_cmd::run(&cfg, cmd),
        Command::Insights { days, json } => insights::command(&cfg.home, &cfg.db, days, json),
        Command::Skills { cmd } => skills(&cfg, cmd),
        Command::Curator { cmd } => curator_cmd::run(&cfg, cmd),
        Command::Soul { path, init } => soul(&cfg, path, init),
        Command::Context => context(&cfg),
        Command::Journey { cmd } => journey_cmd::run(&cfg, cmd),
        Command::Matrix { cmd } => matrix(&cfg, cmd).await,
        Command::Telegram { cmd } => chat_cmd::telegram(&cfg, cmd).await,
        Command::Discord { cmd } => chat_cmd::discord(&cfg, cmd).await,
        Command::Slack { cmd } => chat_cmd::slack(&cfg, cmd).await,
        Command::Gateway { cmd } => gateway_cmd::run(&cfg, cmd).await,
        Command::Cron { cmd } => cron_cmd::run(&cfg, cmd).await,
        Command::Inbox {
            cmd: Some(inbox_cmd::InboxCmd::Reply { id, text }),
            ..
        } => {
            // The run's own conversation, opened in the chat like `-r`.
            let session = inbox_cmd::reply_session(&cfg, &id)?;
            let choice = session_pick::Choice::from_flags(Some(&session), None, None, None)?;
            let keep = cli.here || cli.workspace.is_some();
            let (cfg, session) = resume_place::chat_session(&cfg, choice, false, keep)?;
            let start = chat_start(&cli, &cfg, session, cli.skills.clone(), text)?;
            let line = cli.line;
            if tui_chat::wanted(line) {
                tui_chat::run(&cfg, approve, start).await
            } else {
                line_chat::run(&cfg, approve, start).await
            }
        }
        Command::Inbox { cmd, list } => inbox_cmd::run(&cfg, cmd, list),
        Command::Kanban { cmd } => kanban_cmd::run(&cfg, cmd),
        Command::Memory { cmd } => memory(&cfg, cmd),
        Command::Learn { source, apply } => learn(&cfg, &source.join(" "), apply).await,
        Command::Proposals { cmd } => proposals(&cfg, cmd),
        Command::Mcp {
            cmd: mcp_cmd::McpCmd::Serve,
        } => mcp_serve::serve(&cfg).await,
        Command::Mcp { cmd } => mcp_cmd::run(&cfg.home, cmd).await,
        Command::CrashTest { db } => crash_test(db),
        Command::Transcribe { file } => media::transcribe_command(&cfg, &file).await,
        Command::Send {
            platform,
            target,
            text,
            file,
        } => {
            messaging::send_command(&cfg, &platform, &target, &text.join(" "), file.as_deref())
                .await
        }
        Command::Rollback { which } => {
            // Restoring is a write: approved like one (`--approve ask` needs
            // a terminal; without one it is refused).
            let approver = make_approver(approve, &cfg, &now_session());
            match rollback::outcome(&cfg, approver.as_ref(), which.as_deref(), "oscar ").await {
                Ok(text) => {
                    println!("{}", visible(&text));
                    Ok(())
                }
                Err(why) => Err(anyhow!(visible(&why))),
            }
        }
        Command::ExtractDocument { .. } => unreachable!("handled before the configuration"),
        Command::ClaudeCodeMcp { .. } => unreachable!("handled before the configuration"),
        Command::Api { cmd } => api_cmd::run(&cfg, cmd).await,
        Command::Batch(args) => batch_cmd::run(&cfg, args).await,
        Command::Acp => acp_cmd::run(&cfg).await,
        Command::Dashboard(args) => dashboard_cmd::run(&cfg, args).await,
        Command::Plugins { .. } => unreachable!("handled before the workspace is checked"),
        Command::Update(_)
        | Command::Backup(_)
        | Command::Restore(_)
        | Command::Profile { .. }
        | Command::Config { .. }
        | Command::Logs(_)
        | Command::Completion { .. }
        | Command::Status { .. }
        | Command::Uninstall(_)
        | Command::Dump(_)
        | Command::Pause { .. } => unreachable!("handled by ops::early"),
    };
    // Event webhooks and background hooks the command set off.
    event_webhooks::settle(std::time::Duration::from_secs(5)).await;
    logs_cmd::record_failure(&result);
    result
}

/// How a chat starts: its session, the skills loaded for all of it, and
/// the first message with the images `--image` attaches to it.
pub(crate) struct ChatStart {
    pub session: Option<String>,
    pub skills: Vec<String>,
    /// `oscar chat -q`: sent as typed, never read as a command.
    pub first: Option<String>,
    pub images: Vec<oscar_core::ImagePart>,
}

fn chat_start(
    cli: &Cli,
    cfg: &Cfg,
    session: Option<String>,
    skills: Vec<String>,
    first: Option<String>,
) -> Result<ChatStart> {
    let mut images = Vec::new();
    for path in &cli.image {
        let (image, label) =
            media::load_image(&path.to_string_lossy(), cfg).map_err(|e| anyhow!("--image: {e}"))?;
        tracing::debug!("attached {label}");
        images.push(image);
    }
    let skills = skills
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    Ok(ChatStart {
        session,
        skills,
        first: first.filter(|t| !t.trim().is_empty()),
        images,
    })
}

/// Builds the chat's agent. `/model` and `/new` call it again: same tools,
/// approval mode and workspace; a different model or session.
type ChatAgent = Agent<Arc<dyn Provider>, Arc<dyn Toolbox>, Arc<dyn Approver>>;

fn chat_agent(
    cfg: &Cfg,
    approver: Arc<dyn Approver>,
    provider: Arc<dyn Provider>,
    model: &str,
    store: &Arc<Mutex<Store>>,
    session: &str,
    ask: Ask,
) -> ChatAgent {
    let surface = ask.surface;
    // Questions from the conversation and its helpers come one at a time.
    let mut ask = ask;
    ask.clarifier = oscar_core::background::global().one_question_at_a_time(session, ask.clarifier);
    // A terminal chat may be asked for the sudo password (hidden).
    sudo_prompt::attach(cfg, session, surface, &ask.secrets);
    let mut extras = surface_tools(cfg, ask);
    extras.extend(cron_cmd::terminal_tools(cfg, store, session));
    let (boxed, _jail) = toolbox(
        cfg,
        provider.clone(),
        approver.clone(),
        extras,
        Some((store, session)),
        surface,
    );
    // The conversation's own questions take turns with its helpers' (some
    // may still work in the background).
    let approver = oscar_core::background::global().one_at_a_time(session, approver);
    let system = session_prompt(
        cfg,
        &skill_view(surface, Some(boxed.as_ref())),
        store,
        session,
    );
    // What renders here (the terminal), at the end of the stable prompt.
    let system = chat_extras::with_hint(cfg, system, Some(surface.id()));
    let agent = Agent::new(
        provider,
        boxed,
        approver,
        model.to_string(),
        system,
        ToolContext::new(cfg.workspace.clone())
            .with_reach(cfg.reach())
            .with_vision(media::vision(cfg, model)),
    )
    .with_recorder(Box::new(SessionWriter::new(
        store.clone(),
        session.to_string(),
    )))
    .with_conversation(session.to_string())
    .with_provider_label(provider_label(cfg));
    attach_memory(tuning::apply(agent, cfg, model), cfg)
}

/// Chat commands that change the conversation itself, handled in the chat
/// loop because they need the agent. The rest go to `slash_command`.
#[derive(Debug, PartialEq, Eq)]
enum ChatCommand {
    /// `/inbox [n | read all | read n | unread n | remove n]`.
    Inbox(Option<String>),
    Undo,
    Retry,
    New,
    Model(Option<String>),
    /// `/compress [focus]`.
    Compress(Option<String>),
    /// `/reasoning [level|show|hide] [save]`.
    Reasoning(Option<String>),
    /// `/fast [on|off]`: priority processing for this chat.
    Fast(Option<String>),
    /// `/refine`: the memory and skill reviews, now.
    Refine,
    /// `/sessions`: a numbered list to `/resume` from.
    Sessions,
    /// `/resume [n|id|title]`.
    Resume(Option<String>),
    /// `/branch [title]`: fork this session here and continue in the fork.
    Branch(Option<String>),
    /// `/rewind [n]`: remove the last n exchanges.
    Rewind(Option<String>),
}

/// `/rollback [which]`: `Some(None)` lists, `Some(Some(which))` restores.
fn rollback_arg(line: &str) -> Option<Option<&str>> {
    let mut parts = line.split_whitespace();
    if parts.next()? != "/rollback" {
        return None;
    }
    Some(parts.next())
}

fn chat_command(line: &str) -> Option<ChatCommand> {
    let mut parts = line.split_whitespace();
    let command = match parts.next()? {
        "/undo" => ChatCommand::Undo,
        "/retry" => ChatCommand::Retry,
        "/new" => ChatCommand::New,
        // Everything after the name (`/model x --global --reasoning high`).
        "/model" => {
            let rest = parts.collect::<Vec<_>>().join(" ");
            ChatCommand::Model((!rest.is_empty()).then_some(rest))
        }
        "/compress" => {
            let focus = parts.collect::<Vec<_>>().join(" ");
            ChatCommand::Compress((!focus.is_empty()).then_some(focus))
        }
        // `/reasoning <level> [save]`.
        "/reasoning" => {
            let rest = parts.collect::<Vec<_>>().join(" ");
            ChatCommand::Reasoning((!rest.is_empty()).then_some(rest))
        }
        "/fast" => ChatCommand::Fast(parts.next().map(str::to_string)),
        "/refine" => ChatCommand::Refine,
        "/sessions" => ChatCommand::Sessions,
        "/inbox" => {
            let rest = parts.collect::<Vec<_>>().join(" ");
            ChatCommand::Inbox((!rest.is_empty()).then_some(rest))
        }
        "/resume" | "/branch" | "/rewind" => {
            let name = line.split_whitespace().next().unwrap_or("");
            let rest = parts.collect::<Vec<_>>().join(" ");
            let rest = (!rest.is_empty()).then_some(rest);
            match name {
                "/resume" => ChatCommand::Resume(rest),
                "/branch" => ChatCommand::Branch(rest),
                _ => ChatCommand::Rewind(rest),
            }
        }
        _ => return None,
    };
    Some(command)
}

/// Why `/model` refuses `args`, or `None` with the id to switch to. `known`
/// is the provider's model list when one could be loaded (empty = unknown, so
/// only the routing check in `Settings::build` applies).
fn check_model_switch(args: &[&str], known: &[String]) -> Result<String, String> {
    let [id] = args else {
        return Err("/model takes exactly one model id (Tab lists them)".into());
    };
    if !known.is_empty() && !known.iter().any(|k| k == id) {
        let close: Vec<&str> = known
            .iter()
            .filter(|k| k.contains(id) || id.contains(k.as_str()))
            .map(String::as_str)
            .take(5)
            .collect();
        return Err(if close.is_empty() {
            format!("unknown model '{id}' (`oscar model list` shows the ids)")
        } else {
            format!("unknown model '{id}'; did you mean {}?", close.join(", "))
        });
    }
    Ok(id.to_string())
}

/// The usable model ids for the provider of `settings`, from the cached or
/// live catalogue; empty when none can be loaded.
async fn known_models_for(cfg: &Cfg, settings: &Settings) -> Vec<String> {
    let Some(provider) = settings.provider_id() else {
        return Vec::new();
    };
    let base = settings.base.as_ref().map(|(b, _)| b.as_str());
    let catalog = oscar_providers::catalog(
        provider,
        base,
        settings.key(),
        Some(&cfg.home.join("cache")),
        false,
    )
    .await;
    if catalog.source == oscar_providers::CatalogSource::Static {
        // A static seed list is not authoritative enough to refuse an id.
        return Vec::new();
    }
    catalog
        .entries
        .into_iter()
        .filter(|e| e.usable())
        .map(|e| e.id)
        .collect()
}

/// First line of a message, shortened, for one-line notes.
fn preview(text: &str) -> String {
    let first = text.lines().next().unwrap_or("");
    let short: String = first.chars().take(60).collect();
    let cut = short.len() < first.len() || text.lines().nth(1).is_some();
    format!("{}{}", visible_inline(&short), if cut { "…" } else { "" })
}

fn session_is_interactive() -> bool {
    use std::io::IsTerminal;
    // `oscar run -z` asks nobody: its stderr goes nowhere.
    !overrides::bare() && std::io::stdin().is_terminal()
}

fn record_turn(
    store: &Arc<Mutex<Store>>,
    session: &str,
    model: &str,
    usage: oscar_core::Usage,
) -> Option<f64> {
    let mut cost = oscar_core::cost_usd(model, usage);
    if let Ok(store) = store.lock()
        && let Err(e) = store.record_model_usage(session, Some(model), usage, cost)
    {
        tracing::warn!("failed to record usage: {e}");
    }
    // A mixture of agents' reference models: each under its own name.
    for (reference, spent) in oscar_providers::moa::take_spent(session) {
        let spent_cost = oscar_core::cost_usd(&reference, spent);
        cost = match (cost, spent_cost) {
            (Some(a), Some(b)) => Some(a + b),
            (a, b) => a.or(b),
        };
        if let Ok(store) = store.lock() {
            let _ = store.record_model_usage(session, Some(&reference), spent, spent_cost);
        }
    }
    // How Claude Code signed in for the session, when it was started for
    // it: kept with the session (a name), so the cost is told later by
    // what paid for it, whoever asks and from where.
    if let Ok(store) = store.lock() {
        usage_cmd::remember_sign_in(&store, session);
    }
    // The rate limits the provider reported, for `oscar usage`.
    usage_cmd::save_limits_now();
    cost
}

/// The output of a chat command, or `None` for an unknown one. Returned, not
/// printed, so line chat prints it and the TUI shows it in the transcript.
fn slash_command(
    line: &str,
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
) -> Result<Option<String>> {
    use std::fmt::Write;
    let mut parts = line.splitn(2, char::is_whitespace);
    let cmd = parts.next().unwrap_or("");
    let arg = parts.next().unwrap_or("").trim();
    let mut out = String::new();

    match cmd {
        "/proposals" | "/accept" | "/reject" => {
            let action = match cmd {
                "/accept" if !arg.is_empty() => learning::ProposalAction::Accept(arg),
                "/reject" if !arg.is_empty() => learning::ProposalAction::Reject(arg),
                "/accept" | "/reject" => {
                    return Ok(Some(format!(
                        "usage: {cmd} <id> [<id>…] or {cmd} all (see /proposals)"
                    )));
                }
                _ => learning::ProposalAction::List,
            };
            out = learning::proposals_command(&proposals_store(cfg), &library(cfg), action);
        }
        "/help" => {
            for c in oscar_tui::COMMANDS {
                let name = if c.args.is_empty() {
                    c.name.to_string()
                } else {
                    format!("{} {}", c.name, c.args)
                };
                let _ = writeln!(out, "{name:<20}{}", c.help);
            }
            for (plugin, c) in plugins::commands(&cfg.home) {
                let name = format!("/{}", c.name);
                let _ = writeln!(
                    out,
                    "{name:<20}{} (plugin {plugin})",
                    visible_inline(&c.description)
                );
            }
            for (name, what) in quick_cmds::listing(cfg) {
                let name = format!("/{name}");
                let _ = writeln!(out, "{name:<20}{} (quick command)", visible_inline(&what));
            }
            let aliases: Vec<String> = oscar_tui::ALIASES
                .iter()
                .map(|(alias, to)| format!("{alias} = {to}"))
                .collect();
            let _ = writeln!(out, "aliases: {}", aliases.join(", "));
            out.pop();
        }
        "/cost" | "/usage" => {
            let store = store.lock().unwrap();
            let (p, c, cached, cost, unknown) = store.usage_totals(session)?;
            let _ = writeln!(out, "prompt {p}, completion {c}, cached {cached}");
            let _ = writeln!(
                out,
                "{}",
                usage_cmd::cost_words_of(&store, session, &cfg.settings, cost, unknown)
            );
            // The split, the duration and the context (see `usage_cmd`):
            // the window the agent works with.
            let history = store.messages(session).unwrap_or_default();
            let window = cfg
                .settings
                .model_id()
                .map(|model| tuning::Tuning::load(cfg, model).context_window);
            let context = Some((oscar_core::estimate_tokens(&history), window));
            let paid = usage_cmd::paid_by(&store, session, &cfg.settings);
            for line in usage_cmd::session_lines(&store, session, context, paid)? {
                let _ = writeln!(out, "{}", visible_inline(&line));
            }
            out.pop();
        }
        "/memory" => out = memory_cmd::command(&cfg.home, arg, "/"),
        "/curator" => out = visible(&curator_cmd::chat(cfg, arg, "/")),
        "/bundles" => out = visible(&skill_bundles::listing(&cfg.home, '/')),
        "/bundle" if arg.is_empty() => out = visible(&skill_bundles::listing(&cfg.home, '/')),
        "/cron" => out = visible(&cron_cmd::slash(cfg, store, arg)),
        "/blueprint" | "/blueprints" => {
            let place = blueprints::Place {
                origin: "cli".into(),
                here: None,
                session: Some(session.to_string()),
                prefix: '/',
            };
            let key = format!("terminal:{session}");
            out = visible(&blueprints::command(cfg, store, &key, &place, arg));
        }
        "/suggestions" => out = visible(&blueprints::suggestions_command(cfg, store, '/')),
        "/reload-mcp" => out = visible(&mcp_cmd::reload(cfg)),
        "/kanban" => {
            let store = store.lock().unwrap();
            let arg = (!arg.is_empty()).then_some(arg);
            out = visible(&kanban_cmd::overview(&store, arg));
        }
        "/checkpoint" => {
            let store = oscar_tools::checkpoint::CheckpointStore::new(cfg.home.join("checkpoints"));
            let ids = store.list()?;
            if ids.is_empty() {
                out.push_str("(none)");
            }
            out.push_str(&ids.join("\n"));
        }
        "/sessions" => {
            let store = store.lock().unwrap();
            let found = sessions_cmd::terminal_list(&store, 20)?;
            out = if found.is_empty() {
                "no sessions yet".into()
            } else {
                sessions_cmd::numbered(&found, Some(session))
            };
        }
        "/title" => {
            let store = store.lock().unwrap();
            out = visible(&sessions_cmd::title_command(&store, session, arg, "/")?);
        }
        "/save" => {
            let store = store.lock().unwrap();
            out = visible(&sessions_cmd::save_to_workspace(cfg, &store, session, arg)?);
        }
        "/insights" => {
            let days = match arg {
                "" => 30,
                n => match n.parse::<u32>() {
                    Ok(n) if n > 0 => n,
                    _ => return Ok(Some("usage: /insights [days]".into())),
                },
            };
            let store = store.lock().unwrap();
            out = insights::compute(&cfg.home, &store, days)?.render();
        }
        _ => return Ok(None),
    }
    Ok(Some(out))
}

/// Escape control characters so a command cannot rewrite the terminal (CR,
/// ANSI cursor movement) and disguise what is being approved.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' | '\t' => out.push(ch),
            c if c.is_control() || is_format_control(c) => {
                out.push_str(&format!("\\u{{{:04x}}}", c as u32))
            }
            c => out.push(c),
        }
    }
    out
}

/// For one-line contexts (log lines, list entries): newlines are escaped too,
/// so model text cannot forge an additional line.
fn visible_inline(text: &str) -> String {
    visible(text).replace('\n', "\\n")
}

/// How much of a call an auto-approval note shows: as much as a card.
const AUTO_NOTE_CHARS: usize = 80;

/// [`visible_inline`], at most `limit` characters (`…` when cut).
fn clip_inline(text: &str, limit: usize) -> String {
    let line = visible_inline(text);
    let mut short: String = line.chars().take(limit).collect();
    if short.len() < line.len() {
        short.push('…');
    }
    short
}

/// Unicode format characters (bidi overrides, zero-width joiners) are not
/// `is_control`, but a bidi terminal will reorder the text around them.
fn is_format_control(c: char) -> bool {
    matches!(
        c,
        '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{feff}'
    )
}

/// The terminal's approver: the rules and (in smart mode) the judge first,
/// then the person at the terminal, or a refusal when there is none.
fn make_approver(mode: ApproveMode, cfg: &Cfg, session: &str) -> Box<dyn Approver> {
    line_approver(&live::LiveMode::new(mode), cfg, session)
}

/// The terminal approver, reading its mode from `mode` on every request
/// (`/approvals` changes it in the line chat): the rules and, in smart mode,
/// the reviewer first, then the person at the terminal, or a refusal when
/// there is none.
fn line_approver(mode: &live::LiveMode, cfg: &Cfg, session: &str) -> Box<dyn Approver> {
    let allows: Arc<oscar_approval::SessionAllows> = Arc::default();
    let inner: Arc<dyn Approver> = Arc::new(CliApprover {
        allows: allows.clone(),
        mode: mode.clone(),
        audit: approvals::audit_path(cfg),
        session: session.to_string(),
        theme: theme_name(cfg),
        rules: approvals::RuleBook::shared(&cfg.home),
        // What `approval_timeout` says; the line chat's own default is
        // applied where the prompt is asked (see `CliApprover::ask`).
        timeout: approvals::approval_timeout(&cfg.home),
    });
    let style = style::Style::detect().with_theme(theme_name(cfg));
    Box::new(
        approvals::Guard::new(cfg, inner, mode.get(), session)
            .with_nobody(!session_is_interactive())
            .with_live(mode.clone())
            .with_allows(allows)
            .with_notice(Arc::new(move |text: &str| {
                eprintln!("{}", style.ask(&visible_inline(text)))
            })),
    )
}

fn ensure_session(store: &Arc<Mutex<Store>>, session: &str, model: &str, cfg: &Cfg) -> Result<()> {
    let store = store.lock().unwrap();
    if !store.session_exists(session)? {
        store.create_session_with_id(session, model, &cfg.workspace.display().to_string())?;
    }
    Ok(())
}

/// History for a resumed session, repaired first: a session whose previous
/// process stopped while a tool call was pending gets a synthetic result for
/// that call, or every later provider request would be rejected.
fn load_history(
    store: &Arc<Mutex<Store>>,
    session: &str,
) -> Result<Option<Vec<oscar_core::Message>>> {
    let (messages, note) = load_history_noted(store, session)?;
    if let Some(note) = note {
        eprintln!("{note}");
    }
    Ok(messages)
}

/// The history for the next turn, and a note when interrupted tool calls were
/// repaired (for the caller to show however it shows things).
fn load_history_noted(
    store: &Arc<Mutex<Store>>,
    session: &str,
) -> Result<(Option<Vec<oscar_core::Message>>, Option<String>)> {
    let store = store.lock().unwrap();
    let loaded = store.history_for_turn(session)?;
    let note = (!loaded.repaired.is_empty()).then(|| {
        format!(
            "[session] repaired {} interrupted tool call(s): {}",
            loaded.repaired.len(),
            visible_inline(&loaded.repaired.join(", "))
        )
    });
    Ok((
        (!loaded.messages.is_empty()).then_some(loaded.messages),
        note,
    ))
}

/// The verdict's view of the sandbox: chosen (`sandbox = workspace`) but
/// unable to start here means `bash` refuses every command, so a health
/// check must not read "ok".
fn sandbox_problem(jail: &Jail, mode: SandboxMode) -> Option<String> {
    (mode == SandboxMode::Workspace && !jail.available()).then(|| {
        format!(
            "sandbox = workspace, but the workspace sandbox cannot start here, so bash \
             refuses every command: {} (or choose sandbox = host or docker)",
            jail.unavailable_reason()
        )
    })
}

/// Doctor's `confinement` line: whether the workspace sandbox can start,
/// and what that means for the mode in use (in host, docker and ssh mode
/// commands do not need it).
fn confinement_line(jail: &Jail, mode: SandboxMode) -> &'static str {
    match (jail.available(), mode) {
        (true, _) => "user-namespace + chroot",
        (false, SandboxMode::Workspace) => {
            "UNAVAILABLE: the workspace sandbox cannot start here, so bash refuses every command"
        }
        (false, _) => {
            "unavailable: the workspace sandbox cannot start here (not needed in this mode; \
             --sandbox workspace would refuse commands)"
        }
    }
}

async fn doctor(cfg: &Cfg, probe: bool, fix: bool) -> Result<()> {
    if fix {
        let done = doctor_fix::fix(&cfg.home);
        if done.is_empty() {
            println!("fix         nothing to fix");
        }
        for line in done {
            println!("fixed       {}", visible_inline(&line));
        }
    }
    let jail = Jail::detect(&cfg.workspace);
    println!("oscar {}", env!("CARGO_PKG_VERSION"));
    println!("workspace   {}", cfg.workspace.display());
    for note in overrides::active() {
        println!("switch      {note}");
    }
    println!("home        {}", cfg.home.display());
    println!("database    {}", cfg.db.display());
    let config_path = FileConfig::path(&cfg.home);
    println!(
        "config      {} ({})",
        config_path.display(),
        if cfg.settings.config_exists {
            "present"
        } else {
            "absent — `oscar setup` writes it"
        }
    );
    for (label, value) in setup::describe(&cfg.settings)
        .into_iter()
        .chain(failover::report(&cfg.settings))
        .chain(cron_cmd::report(cfg))
        .chain(model_switch::report(&cfg.home))
        .chain(side_models::report(cfg))
    {
        println!("{label:<11} {value}");
    }
    for (label, value) in tuning::report(cfg)
        .into_iter()
        .chain(catalogue::report(&cfg.home, &cfg.settings))
        .chain(cfg.settings.routing_report())
        .chain(cfg.settings.moa.iter().flat_map(moa::report))
        .chain(secret_refs::report().map(|line| ("secrets", line)))
        .chain(net_trust::report(&cfg.home))
        .chain(sudo_prompt::report(cfg))
        .chain(db_repair::doctor_lines(&cfg.home))
        .chain(pause::status_line(&cfg.home).map(|line| ("paused", line)))
    {
        println!("{label:<11} {}", visible_inline(&value));
    }
    let sign_ins: Vec<String> = auth_cmd::oauth_providers()
        .map(|p| {
            let state = match oscar_providers::oauth::login_state(&cfg.home, p) {
                oscar_providers::oauth::LoginState::NotSignedIn => "not signed in",
                oscar_providers::oauth::LoginState::SignedIn { .. } => "signed in",
                oscar_providers::oauth::LoginState::Expired {
                    refreshable: true, ..
                } => "expired (renews on use)",
                oscar_providers::oauth::LoginState::Expired { .. } => "expired",
                oscar_providers::oauth::LoginState::Unreadable(_) => "unreadable",
            };
            format!("{p} {state}")
        })
        .collect();
    println!("sign-ins    {}", sign_ins.join(", "));
    println!(
        "approve     {} ({})",
        format!("{:?}", cfg.approve).to_lowercase(),
        cfg.approve_source
    );
    for (label, line) in approvals::report(cfg) {
        println!("{label:<11} {}", visible_inline(&line));
    }
    println!(
        "sandbox     {} ({}) — {}",
        format!("{:?}", cfg.sandbox).to_lowercase(),
        cfg.sandbox_source,
        match cfg.sandbox {
            SandboxMode::Host =>
                "commands run on this machine as you, with network; Oscar's home is off-limits",
            SandboxMode::Workspace => "commands see only the workspace, no network",
            SandboxMode::Docker =>
                "commands run in a container that sees only the workspace (and opt-in mounts)",
            SandboxMode::Ssh => "commands and file tools run on another machine over SSH",
        }
    );
    for (label, line) in backends::doctor_lines(cfg).await {
        println!("{label:<11} {}", visible_inline(&line));
    }
    println!("lsp         {}", visible_inline(&lsp_cmd::doctor_line(cfg)));
    let (depth, note) = max_spawn_depth(cfg);
    println!(
        "delegation  max_spawn_depth {depth} ({}){}",
        if depth <= 1 {
            "helpers cannot delegate further".to_string()
        } else {
            format!("helpers may delegate down to depth {depth}")
        },
        note.map(|n| format!(" — {}", visible_inline(&n)))
            .unwrap_or_default()
    );
    for (label, line) in helpers::report(cfg) {
        println!("{label:<11} {}", visible_inline(&line));
    }
    println!(
        "learning    {}",
        visible_inline(&learning::doctor_line(&cfg.home))
    );
    let theme_note = match connectors::Lookup::load(&cfg.home).get("OSCAR_THEME") {
        Some(raw) if oscar_tui::ThemeName::parse(&raw).is_none() => {
            format!(" (\"{raw}\" is not a theme; using oscar)")
        }
        _ => String::new(),
    };
    println!(
        "theme       {}{theme_note} — {}",
        theme_name(cfg).id(),
        oscar_tui::ThemeName::ids().join(", ")
    );
    let soul = oscar_core::Soul::load(&cfg.home);
    println!(
        "soul        {} ({})",
        soul.path.display(),
        if soul.from_file { "file" } else { "built-in" }
    );
    println!(
        "context     {} file(s) in {}",
        oscar_core::workspace_context(&cfg.workspace).len(),
        cfg.workspace.display()
    );
    println!("confinement {}", confinement_line(&jail, cfg.sandbox));
    if !jail.available() {
        println!("  reason: {}", visible_inline(jail.unavailable_reason()));
    }
    let builtin = builtin_registry(cfg, &jail, None, None);
    let (lua, problems) = lua_tools(cfg, &builtin);
    let names: Vec<String> = lua
        .iter()
        .map(|t| {
            let spec = oscar_core::Tool::spec(t);
            if spec.needs_approval {
                format!("{} (asks)", spec.name)
            } else {
                spec.name
            }
        })
        .collect();
    println!(
        "lua tools   {} in {}{}",
        lua.len(),
        cfg.home.join("tools").display(),
        if names.is_empty() {
            String::new()
        } else {
            format!(": {}", names.join(", "))
        }
    );
    for p in &problems {
        println!(
            "  not loaded: {}: {}",
            p.file.display(),
            visible_inline(&p.reason)
        );
    }
    let mut offered = builtin;
    for tool in lua {
        offered = offered.with(tool);
    }
    for (label, line) in tool_offer::report(&cfg.home, &offered)
        .into_iter()
        .chain(skill_folders::report(cfg, &library(cfg)))
    {
        println!("{label:<11} {}", visible_inline(&line));
    }

    // Optional components: what is on, what is off and how to turn it on.
    let lookup = connectors::Lookup::load(&cfg.home);
    for (label, status) in connectors::report(&cfg.home, &lookup)
        .into_iter()
        .chain(media::report(cfg, &lookup))
    {
        println!("{label:<11} {}", visible_inline(&status));
    }
    println!(
        "{:<11} {}",
        "vault",
        visible_inline(&vault_cmd::doctor_line(&cfg.home))
    );
    for (label, line) in hooks::report(&cfg.home)
        .into_iter()
        .chain(plugins::report(&cfg.home))
        .chain([api_cmd::report(&lookup)])
    {
        println!("{label:<11} {}", visible_inline(&line));
    }
    if probe && let connectors::Memory::Ready(memory) = connectors::memory(&cfg.home, &lookup) {
        let name = memory.name().to_string();
        match memory.probe().await {
            Ok(detail) => println!("probe       {name} {}: ok", visible_inline(&detail)),
            Err(e) => println!("probe       {name}: FAILED: {}", visible_inline(&e)),
        }
    }

    if probe {
        let provider = cfg
            .settings
            .provider_id()
            .ok_or_else(|| anyhow!(cfg.settings.missing_provider_message()))?;
        let target = oscar_providers::Target::new(
            provider,
            cfg.settings.model_id().unwrap_or(""),
            cfg.settings.base.as_ref().map(|(b, _)| b.as_str()),
        );
        let base = oscar_providers::models::listing_base(&target);
        let started = std::time::Instant::now();
        let key = cfg.settings.listing_key().await;
        match oscar_providers::models::fetch_live(provider, &base, key.as_deref()).await {
            Ok(models) => {
                println!(
                    "probe       {base}/models: ok, {} model(s), {:.2}s",
                    models.len(),
                    started.elapsed().as_secs_f64()
                );
                if let Some(model) = cfg.settings.model_id()
                    && !models
                        .iter()
                        .any(|(id, _)| oscar_providers::normalize_model(provider, id) == model)
                {
                    println!(
                        "            note: {} is not in the list",
                        visible_inline(model)
                    );
                }
            }
            Err(e) => {
                println!("probe       {base}/models: FAILED: {}", visible_inline(&e));
                anyhow::bail!("connectivity probe failed");
            }
        }
    }
    // The verdict: exit 1 when something is broken, so a health check can
    // rely on `oscar doctor`.
    let mut problems = doctor_fix::problems(cfg);
    if let Some(problem) = sandbox_problem(&jail, cfg.sandbox) {
        problems.push(problem);
    }
    if problems.is_empty() {
        println!("verdict     ok");
        return Ok(());
    }
    for problem in &problems {
        println!("PROBLEM     {}", visible_inline(problem));
    }
    anyhow::bail!("{} problem(s) found", problems.len())
}

/// Install or update the skills shipped in this binary (never over the
/// user's edits). Skipped when OSCAR_BUNDLED_SKILLS points elsewhere.
fn sync_bundled_skills(cfg: &Cfg) {
    if std::env::var_os("OSCAR_BUNDLED_SKILLS").is_some() {
        return;
    }
    match oscar_skills::bundled::sync(&cfg.home.join("skills-bundled")) {
        Ok(report) => {
            if !report.installed.is_empty() {
                tracing::info!(count = report.installed.len(), "bundled skills installed");
            }
            if !report.updated.is_empty() {
                tracing::info!(skills = ?report.updated, "bundled skills updated");
                // Notes kept beside an updated skill were written for its old
                // text: they say so wherever it loads, and the first
                // conversation that reads the skill compares them with the
                // new one; the log says it once.
                let lib = library(cfg);
                let noted: Vec<&String> = report
                    .updated
                    .iter()
                    .filter(|name| lib.notes(name).is_some())
                    .collect();
                if !noted.is_empty() {
                    tracing::info!(
                        skills = ?noted,
                        "updated skills have local notes written for their earlier text: Oscar \
                         compares them with the new text the first time it reads each skill \
                         (`oscar skills notes` shows them)"
                    );
                }
            }
            if !report.kept_user_changes.is_empty() {
                tracing::debug!(skills = ?report.kept_user_changes, "bundled skills kept as edited");
            }
        }
        Err(e) => tracing::warn!("bundled skills not synced: {e}"),
    }
}

fn library(cfg: &Cfg) -> oscar_skills::Library {
    // The skills hub's view (plugin skills included), plus the project and
    // extra folders once trusted (see `skill_folders`).
    let mut library = skills_hub::library_at(&cfg.home)
        .with_project_override(skill_folders::project_override(cfg));
    for (origin, path) in skill_folders::trusted(cfg) {
        library = library.with_external(origin, path);
    }
    with_disabled_lists(library, &cfg.home)
}

/// `library` with the skills the owner turned off: everywhere
/// (`skills_disabled`) and on one surface (`skills_disabled_<surface>`;
/// the index takes the surface from its view, loading from `library_on`).
pub(crate) fn with_disabled_lists(
    library: oscar_skills::Library,
    home: &Path,
) -> oscar_skills::Library {
    let lookup = connectors::Lookup::load(home);
    let mut library = library.with_disabled(names_in(lookup.get("OSCAR_SKILLS_DISABLED")));
    for surface in toolsets::Surface::ALL {
        library = library.with_disabled_on(
            surface.id(),
            names_in(lookup.get(&disabled_env(Some(surface)))),
        );
    }
    library
}

/// [`library`] as `surface` sees it: a skill turned off there is refused
/// when loaded, as one turned off everywhere is.
pub(crate) fn library_on(cfg: &Cfg, surface: toolsets::Surface) -> oscar_skills::Library {
    library(cfg).on_surface(Some(surface.id()))
}

/// A comma-separated list of skill names.
fn names_in(list: Option<String>) -> Vec<String> {
    list.map(|list| {
        list.split(',')
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_string)
            .collect()
    })
    .unwrap_or_default()
}

/// The setting (config key) of the skills turned off everywhere, or on
/// `surface`.
pub(crate) fn disabled_key(surface: Option<toolsets::Surface>) -> String {
    match surface {
        Some(surface) => format!("skills_disabled_{}", surface.id()),
        None => "skills_disabled".into(),
    }
}

fn disabled_env(surface: Option<toolsets::Surface>) -> String {
    disabled_key(surface)
        .to_ascii_uppercase()
        .replace("SKILLS", "OSCAR_SKILLS")
}

/// `skills_disabled`: the skills the owner turned off everywhere.
pub(crate) fn disabled_skills(home: &Path) -> Vec<String> {
    disabled_skills_on(home, None)
}

/// The skills turned off everywhere (`None`) or by `surface`'s own list.
pub(crate) fn disabled_skills_on(home: &Path, surface: Option<toolsets::Surface>) -> Vec<String> {
    names_in(connectors::Lookup::load(home).get(&disabled_env(surface)))
}

fn skills(cfg: &Cfg, cmd: SkillsCmd) -> Result<()> {
    let lib = library(cfg);
    // Skills installed from elsewhere: their provenance, and the lint for
    // skills someone else wrote.
    let installed = skills_cmd::installed(&lib);
    match cmd {
        SkillsCmd::List { source, off } => {
            let (skills, shadowed, unreadable) = lib.survey()?;
            let filtered = !source.is_empty() || off;
            let mut shown = 0;
            for skill in skills {
                let listed = skills_cmd::listed(&cfg.home, &lib, &installed, &skill);
                if !skills_cmd::picked(&source, off, &listed) {
                    continue;
                }
                shown += 1;
                println!(
                    "{}  {}  ({}){}",
                    visible_inline(&skill.name),
                    visible_inline(&skill.description),
                    skill.version,
                    listed.tags()
                );
            }
            if filtered {
                if shown == 0 {
                    println!("no skills: {}", skills_cmd::filter_words(&source, off));
                }
                // The notes on skills left out and folders not trusted are
                // for the whole list.
                return Ok(());
            }
            for s in shadowed {
                println!(
                    "(not used: {} skill {} in {}: a {} skill has its name)",
                    s.origin.label(),
                    visible_inline(&s.name),
                    s.path.display(),
                    s.by.label()
                );
            }
            for u in unreadable {
                println!(
                    "(not used: {}: {})",
                    u.path.display(),
                    visible_inline(&u.reason)
                );
            }
            for folder in skill_folders::folders(cfg)
                .into_iter()
                .filter(|f| f.state != oscar_skills::trust::State::Trusted)
            {
                println!(
                    "({} folder {} with {} skill(s): {}; `oscar skills trust {}`)",
                    folder.origin.label(),
                    folder.path.display(),
                    folder.skills.len(),
                    skill_folders::state_words(&folder.state),
                    folder.path.display()
                );
            }
        }
        SkillsCmd::Index { on } => {
            let index = match skills_cmd::surface_arg(on.as_deref())? {
                Some(surface) => lib.index_in(&oscar_skills::View::here().on(surface.id()))?,
                None => lib.index()?,
            };
            println!("{}", visible(&index));
        }
        SkillsCmd::Trust { path } => skill_folders::trust_command(cfg, path)?,
        SkillsCmd::Untrust { path } => skill_folders::untrust_command(cfg, path)?,
        SkillsCmd::Check { name } => skill_setup::check_command(&cfg.home, &lib, &name)?,
        SkillsCmd::Lint => {
            let skills = lib.list()?;
            let mut failed = 0usize;
            for skill in &skills {
                // Someone else's skill (installed, or from a project or
                // another folder): the lint for skills Oscar did not write.
                let theirs = skill.origin.is_external()
                    || (installed.contains_key(&skill.name) && !skill.origin.is_bundled());
                let issues = if theirs {
                    oscar_skills::lint_installed(skill)
                } else {
                    oscar_skills::lint(skill)
                };
                for issue in issues {
                    let tag = match issue.severity {
                        oscar_skills::Severity::Fail => {
                            failed += 1;
                            "FAIL"
                        }
                        oscar_skills::Severity::Warn => "warn",
                    };
                    println!(
                        "[{tag}] {} {}: {}",
                        visible_inline(&skill.name),
                        issue.field,
                        visible_inline(&issue.message)
                    );
                }
            }
            println!("{} skill(s), {failed} failure(s)", skills.len());
            if failed > 0 {
                anyhow::bail!("lint failed");
            }
        }
        SkillsCmd::Archive { name } => {
            let path = lib.archive(&name)?;
            println!("archived {} -> {}", name, path.display());
        }
        SkillsCmd::Restore { name } => {
            let path = lib.restore(&name)?;
            lib.touch(&name)?;
            println!("restored {} -> {}", name, path.display());
        }
        SkillsCmd::Hub(_) | SkillsCmd::More(_) => {
            unreachable!("handled before the workspace is checked")
        }
    }
    Ok(())
}

async fn matrix(cfg: &Cfg, cmd: MatrixCmd) -> Result<()> {
    let client = gateway_cmd::matrix_client(&connectors::Lookup::load(&cfg.home))?;
    println!("homeserver {}", client.homeserver());
    match cmd {
        MatrixCmd::Probe => {
            println!(
                "user_id    {}",
                client.whoami().await.map_err(|e| anyhow!(e))?
            );
        }
        MatrixCmd::Sync => {
            let batch = client.sync(None).await.map_err(|e| anyhow!(e))?;
            println!("next_batch {:?}", batch.next_batch);
            println!("messages   {}", batch.messages.len());
            for m in &batch.messages {
                println!(
                    "  {} {}: {}",
                    visible_inline(&m.room),
                    visible_inline(&m.sender),
                    visible_inline(m.text.lines().next().unwrap_or(""))
                );
            }
            println!("invites    {}", batch.invites.len());
            println!("encrypted  {}", batch.encrypted_rooms.len());
        }
        MatrixCmd::Send { room, text } => {
            let transport = oscar_matrix::MatrixTransport::new(client);
            match transport.send(&room, &text).await {
                Ok(event_id) => println!("sent {event_id}"),
                Err(oscar_gateway::GatewayError::Refused(reason)) => {
                    eprintln!("refused: {reason}");
                    crate::exit(2);
                }
                Err(e) => return Err(anyhow!(e)),
            }
        }
        MatrixCmd::CreateRoom { invite, name } => {
            let room = client
                .create_room(&name, &invite)
                .await
                .map_err(|e| anyhow!(e))?;
            println!("{room}");
            eprintln!("invited {invite}; start the gateway with:");
            eprintln!("  oscar matrix serve --allowed {invite}");
        }
        MatrixCmd::Serve {
            allowed,
            require_mention,
        } => {
            let over = gateway_cmd::Overrides {
                allowed,
                require_mention,
            };
            gateway_cmd::serve_one(cfg, gateway_cmd::Which::Matrix, over).await?
        }
    }
    Ok(())
}

fn soul(cfg: &Cfg, path_only: bool, init: bool) -> Result<()> {
    if init {
        let path = oscar_core::Soul::ensure(&cfg.home)?;
        println!("{}", path.display());
        return Ok(());
    }
    let soul = oscar_core::Soul::load(&cfg.home);
    if path_only {
        println!("{}", soul.path.display());
        return Ok(());
    }
    if !soul.from_file {
        eprintln!("(no SOUL.md; using the built-in identity — `oscar soul --init` to write one)");
    }
    println!("{}", soul.text);
    Ok(())
}

fn context(cfg: &Cfg) -> Result<()> {
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    let cap = oscar_core::context_cap(Some(tuning::Tuning::load(cfg, &model).context_window));
    let files = oscar_core::workspace_context_capped(&cfg.workspace, cap);
    if files.is_empty() {
        println!(
            "(no project file for {}: looked for .oscar.md/OSCAR.md up to the git root, the \
             AGENTS.md chain, CONTEXT.md, CLAUDE.md, .cursorrules and .cursor/rules/*.mdc)",
            cfg.workspace.display()
        );
        return Ok(());
    }
    for file in files {
        println!(
            "{}  {}  {} chars{}",
            file.label,
            file.path.display(),
            file.text.chars().count(),
            if file.truncated { "  [truncated]" } else { "" }
        );
        for reason in oscar_core::identity::blocked(&file) {
            println!("  blocked: {reason}");
        }
    }
    println!("(each file is capped at {cap} characters for this model)");
    Ok(())
}

fn memory(cfg: &Cfg, cmd: MemoryCmd) -> Result<()> {
    let store = memory_cmd::store(&cfg.home);
    let scope = |user: bool| {
        if user {
            oscar_tools::memory::Scope::User
        } else {
            oscar_tools::memory::Scope::Memory
        }
    };
    match cmd {
        MemoryCmd::List { user } => {
            for (i, entry) in store.load(scope(user))?.iter().enumerate() {
                println!("{i}. {}", visible_inline(entry));
            }
        }
        MemoryCmd::Add { text, user } => {
            let index = store.add(scope(user), &text)?;
            println!("added entry {index}");
        }
        MemoryCmd::Remove { index, user } => {
            let removed = store.remove(scope(user), index)?;
            println!("removed: {removed}");
        }
        MemoryCmd::Pending => println!("{}", memory_cmd::command(&cfg.home, "pending", "oscar ")),
        MemoryCmd::Approve { id } => println!(
            "{}",
            memory_cmd::command(&cfg.home, &format!("approve {id}"), "oscar ")
        ),
        MemoryCmd::Reject { id } => println!(
            "{}",
            memory_cmd::command(&cfg.home, &format!("reject {id}"), "oscar ")
        ),
    }
    Ok(())
}

/// The background reviewer for interactive turns (see `learning`).
fn reviewer(cfg: &Cfg, provider: Arc<dyn Provider>, model: &str) -> Arc<learning::Reviewer> {
    let (provider, model) = learning::review_route(cfg, provider, model);
    let mut settings = learning::ReviewSettings::load(&cfg.home);
    settings.fit(tuning::Tuning::load(cfg, &model).context_window);
    Arc::new(learning::Reviewer {
        home: cfg.home.clone(),
        provider,
        model,
        library: library(cfg),
        proposals: proposals_store(cfg),
        settings,
    })
}

fn proposals_store(cfg: &Cfg) -> oscar_learn::ProposalStore {
    oscar_learn::ProposalStore::new(cfg.home.join("skills").join(".proposals"))
}

async fn learn(cfg: &Cfg, source: &str, apply_now: bool) -> Result<()> {
    let (provider, model) = cfg.provider()?;
    let outcome = learn_cmd::learn(
        cfg,
        provider,
        &model,
        source,
        learn_cmd::Place::Terminal,
        "oscar ",
        apply_now,
    )
    .await;
    if outcome.text.starts_with("Nothing learned") {
        anyhow::bail!("{}", visible(&outcome.text));
    }
    println!("{}", visible(&outcome.text));
    Ok(())
}

/// A proposal in full for the terminal (`oscar proposals show`): what it
/// is and why, its scores, then all it would write (a new skill's text and
/// its files, or an update's diff) and how to decide. Model text has its
/// control characters escaped.
fn proposal_in_full(p: &oscar_learn::Proposal) -> String {
    let (what, change) = match p.kind {
        oscar_learn::Kind::Create => ("new skill", p.body.clone()),
        oscar_learn::Kind::Patch { .. } => ("update to", p.diff.clone()),
        // What goes, marked `-`, among what stays.
        oscar_learn::Kind::Notes {
            replaces: Some(_), ..
        } => ("trim the notes on the read-only skill", p.diff.clone()),
        oscar_learn::Kind::Notes { .. } => ("notes on the read-only skill", p.notes_shown()),
    };
    let mut out = format!(
        "{} · {what} {}\n{}\n",
        p.id,
        visible_inline(&p.name),
        visible_inline(&p.description)
    );
    if !p.rationale.trim().is_empty() {
        out.push_str(&format!("Why: {}\n", visible_inline(&p.rationale)));
    }
    // Proposals made by hand (`/learn`, the model's skill_create) carry none.
    let s = p.scores;
    if s != oscar_learn::Scores::default() {
        out.push_str(&format!(
            "Scores: reusability {}, generality {}, verifiability {}, novelty {} (of 5)\n",
            s.reusability, s.generality, s.verifiability, s.novelty
        ));
    }
    out.push('\n');
    out.push_str(visible(change.trim_end()).trim_end());
    out.push('\n');
    // What a split moves is in the skill already.
    for file in p.files.iter().filter(|_| !p.is_split()) {
        out.push_str(&format!(
            "\n── {} ──\n{}\n",
            visible_inline(&file.path),
            visible(file.shown().trim_end()).trim_end()
        ));
    }
    out.push_str(&format!(
        "\nAccept it with `oscar proposals accept {id}`, reject it with `oscar proposals reject \
         {id}`.\n",
        id = p.id
    ));
    out
}

fn proposals(cfg: &Cfg, cmd: ProposalsCmd) -> Result<()> {
    let store = proposals_store(cfg);
    let lib = library(cfg);
    match cmd {
        ProposalsCmd::List => {
            for p in store.list().map_err(|e| anyhow!(e))? {
                let kind = match p.kind {
                    oscar_learn::Kind::Create => "new   ",
                    oscar_learn::Kind::Patch { .. } => "update",
                    oscar_learn::Kind::Notes { replaces: None, .. } => "notes ",
                    oscar_learn::Kind::Notes { .. } => "trim  ",
                };
                println!(
                    "{}  {kind}  {}  {}",
                    p.id,
                    visible_inline(&p.name),
                    visible_inline(&p.about())
                );
            }
        }
        ProposalsCmd::Show { id } => {
            let p = store.load(&id).map_err(|e| anyhow!(e))?;
            print!("{}", proposal_in_full(&p));
        }
        ProposalsCmd::Accept { ids, description } => {
            let (ids, left) =
                learning::ids_to_accept(&store, &ids.join(" ")).map_err(|e| anyhow!(e))?;
            if let Some(text) = &description {
                if ids.len() != 1 {
                    anyhow::bail!("--description goes with one proposal id");
                }
                store
                    .set_description(&ids[0], text)
                    .map_err(|e| anyhow!(e))?;
            }
            // Each is tried; one that fails does not stop the others.
            let mut failed = 0;
            for id in ids {
                // A description only off in form is fitted (and said).
                if description.is_none()
                    && let Some(fitted) = learning::fit_for_accept(&store, &id)
                {
                    println!("{id}: description fitted to the skill index: \"{fitted}\"");
                }
                let before = store.load(&id).ok();
                match store.accept(&id, &lib) {
                    Ok(path) => {
                        match before.and_then(|p| learning::notes_accepted(&p, "oscar ", &lib)) {
                            Some(done) => println!("{id}: {done}"),
                            None => println!("applied {}", path.display()),
                        }
                    }
                    Err(e) => {
                        eprintln!("could not accept {id}: {e}");
                        failed += 1;
                    }
                }
            }
            for line in left {
                println!("{line}");
            }
            if failed > 0 {
                anyhow::bail!("{failed} proposal(s) not accepted");
            }
        }
        ProposalsCmd::Reject { ids } => {
            let mut failed = 0;
            for id in learning::proposal_ids(&store, &ids.join(" ")).map_err(|e| anyhow!(e))? {
                // A trim rejected: the notes stay, checked by the user.
                let p = store.load(&id).ok();
                match store.reject(&id) {
                    Ok(()) => match p
                        .and_then(|p| oscar_learn::notes_check::kept_after_reject(&p, &lib))
                    {
                        Some(kept) => println!("rejected {id}: {kept}"),
                        None => println!("rejected {id}"),
                    },
                    Err(e) => {
                        eprintln!("could not reject {id}: {e}");
                        failed += 1;
                    }
                }
            }
            if failed > 0 {
                anyhow::bail!("{failed} proposal(s) not rejected");
            }
        }
    }
    Ok(())
}

fn crash_test(db: PathBuf) -> Result<()> {
    let store = Store::open(&db)?;
    let session = store.create_session("crash-test", "/tmp")?;
    for i in 0..5 {
        store.append(&session, &oscar_core::Message::user(format!("message-{i}")))?;
    }
    println!("{session}");
    use std::io::Write;
    std::io::stdout().flush()?;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
}

/// Runner used by `oscar serve`.
struct CliRunner {
    cfg: Cfg,
    provider: Arc<dyn Provider>,
    /// Kept across runs; each run's toolbox calls the same browser.
    browser: Option<Arc<oscar_browser::BrowserTool>>,
    store: Arc<Mutex<Store>>,
    session: String,
    model: String,
    system: String,
    memory: Option<Arc<dyn oscar_core::MemoryProvider>>,
    /// A task ran: the session ends (hooks) when the client leaves.
    talked: Arc<std::sync::atomic::AtomicBool>,
}

#[async_trait::async_trait]
impl oscar_harness::Runner for CliRunner {
    async fn run(
        &self,
        task: String,
        emit: Arc<oscar_harness::Emitter>,
    ) -> std::result::Result<String, oscar_harness::RunError> {
        // The client decides, after the rules (and the judge in smart mode).
        let approver = approvals::Guard::new(
            &self.cfg,
            Arc::new(oscar_harness::EmitterApprover {
                emitter: emit.clone(),
            }),
            // The client is asked whatever the mode; only smart adds a step.
            if self.cfg.approve == ApproveMode::Smart {
                ApproveMode::Smart
            } else {
                ApproveMode::Ask
            },
            &self.session,
        )
        .arc();
        // Built per run so helpers and scripts ask this run's client, like
        // the agent itself does.
        let browser = self
            .browser
            .clone()
            .map(|tool| Box::new(tool) as Box<dyn oscar_core::Tool>);
        // The harness has no way to ask a person yet: `clarify` says so, and
        // `browser_vault` cannot save a new login here.
        let mut extras: Vec<Box<dyn oscar_core::Tool>> = browser.into_iter().collect();
        if let Some(browser) = &self.browser {
            extras.extend(vault_cmd::tool(
                &self.cfg.home,
                browser.clone(),
                Arc::new(oscar_core::NoSecretPrompt),
            ));
        }
        extras.push(Box::new(oscar_core::ClarifyTool::new(Arc::new(
            oscar_core::NoOne,
        ))));
        let (toolbox, _jail) = toolbox(
            &self.cfg,
            self.provider.clone(),
            approver.clone(),
            extras,
            Some((&self.store, &self.session)),
            toolsets::Surface::Cli,
        );
        let mut agent = Agent::new(
            self.provider.clone(),
            toolbox,
            approver,
            self.model.clone(),
            self.system.clone(),
            ToolContext::new(self.cfg.workspace.clone()).with_reach(self.cfg.reach()),
        );

        if let Ok(store) = self.store.lock()
            && let Ok(history) = store.history_for_turn(&self.session)
            && !history.messages.is_empty()
        {
            agent.set_history(history.messages);
        }

        let recorder = SessionWriter::new(self.store.clone(), self.session.clone());
        let agent = agent
            .with_recorder(Box::new(recorder))
            .with_conversation(self.session.clone())
            .with_provider_label(provider_label(&self.cfg));
        let agent = tuning::apply_for(agent, &self.cfg, &self.model, tuning::Pace::Attended);
        let mut agent = hooks::attach(agent, &self.cfg);
        self.talked
            .store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(memory) = &self.memory {
            agent = agent.with_memory(memory.clone());
        }

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<AgentEvent>();
        let forward = tokio::spawn({
            let emit = emit.clone();
            async move {
                while let Some(ev) = rx.recv().await {
                    emit.emit(ev);
                }
            }
        });

        let result = agent.run(&task, Some(tx)).await;
        let _ = forward.await;
        if let Ok(out) = &result {
            let cost = oscar_core::cost_usd(&self.model, out.usage);
            if let Ok(store) = self.store.lock() {
                let _ = store.record_model_usage(&self.session, Some(&self.model), out.usage, cost);
            }
        }
        result
            .map(|out| out.text)
            .map_err(|e| oscar_harness::RunError::new("internal", e.to_string()))
    }
}

async fn serve(cfg: &Cfg) -> Result<()> {
    let (provider, model) = cfg.provider()?;
    let store = Arc::new(Mutex::new(Store::open(&cfg.db)?));
    let session = now_session();
    ensure_session(&store, &session, &model, cfg)?;

    let talked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let runner = Arc::new(CliRunner {
        cfg: cfg.clone(),
        provider,
        browser: own_browser(cfg),
        store,
        session: session.clone(),
        model,
        system: system_prompt(cfg),
        memory: memory_provider(cfg),
        talked: talked.clone(),
    });

    let served = oscar_harness::serve_stdio(runner).await;
    if talked.load(std::sync::atomic::Ordering::Relaxed) {
        hooks::session_end(cfg, &session).await;
    }
    served?;
    Ok(())
}

#[cfg(test)]
mod chat_command_tests {
    use super::*;

    #[test]
    fn an_auto_approval_note_is_one_short_line() {
        let skill = format!("---\nname: x\n---\n{}", "text ".repeat(100));
        let note = clip_inline(&skill, 80);
        assert_eq!(note.chars().count(), 81, "{note}");
        assert!(note.ends_with('…') && !note.contains('\n'), "{note}");
        assert!(note.starts_with("---\\nname: x"), "{note}");
        // Short text stays whole; control characters never reach the screen.
        assert_eq!(clip_inline("ls -la", 80), "ls -la");
        assert!(!clip_inline("a\u{1b}[31mb", 80).contains('\u{1b}'));
    }

    #[test]
    fn model_switches_need_one_known_id() {
        let known = vec!["glm-5.3".to_string(), "glm-5.3-flash".to_string()];
        assert_eq!(
            check_model_switch(&["glm-5.3"], &known),
            Ok("glm-5.3".into())
        );
        let why = check_model_switch(&["glm-5.3-flashread"], &known).unwrap_err();
        assert!(
            why.contains("unknown model") && why.contains("glm-5.3-flash"),
            "{why}"
        );
        assert!(
            check_model_switch(&["glm-5.3", "hello"], &known).is_err(),
            "extra words refused"
        );
        assert!(check_model_switch(&[], &known).is_err());
        assert_eq!(
            check_model_switch(&["anything"], &[]),
            Ok("anything".into()),
            "no catalogue: only the routing check applies"
        );
    }

    #[test]
    fn conversation_commands_are_recognised_with_their_argument() {
        assert_eq!(chat_command("/undo"), Some(ChatCommand::Undo));
        assert_eq!(chat_command("/retry"), Some(ChatCommand::Retry));
        assert_eq!(chat_command("/new"), Some(ChatCommand::New));
        assert_eq!(chat_command("/model"), Some(ChatCommand::Model(None)));
        assert_eq!(
            chat_command("/model  glm-5.3 "),
            Some(ChatCommand::Model(Some("glm-5.3".into())))
        );
        assert_eq!(chat_command("/cost"), None, "handled by slash_command");
        assert_eq!(chat_command("undo"), None, "plain text is a message");
        assert_eq!(chat_command("/undone"), None);
    }

    #[test]
    fn session_commands_keep_the_rest_of_the_line() {
        assert_eq!(chat_command("/sessions"), Some(ChatCommand::Sessions));
        assert_eq!(chat_command("/resume"), Some(ChatCommand::Resume(None)));
        assert_eq!(
            chat_command("/resume  Trip to  Lisbon "),
            Some(ChatCommand::Resume(Some("Trip to Lisbon".into())))
        );
        assert_eq!(
            chat_command("/branch by train"),
            Some(ChatCommand::Branch(Some("by train".into())))
        );
        assert_eq!(chat_command("/branch"), Some(ChatCommand::Branch(None)));
        assert_eq!(
            chat_command("/rewind 2"),
            Some(ChatCommand::Rewind(Some("2".into())))
        );
        assert_eq!(chat_command("/title x"), None, "handled by slash_command");
    }

    #[test]
    fn previews_are_one_escaped_line() {
        assert_eq!(preview("short"), "short");
        assert_eq!(preview("first\nsecond"), "first…");
        assert_eq!(preview(&"x".repeat(80)), format!("{}…", "x".repeat(60)));
        assert_eq!(preview("a\u{1b}[2Jb"), "a\\u{001b}[2Jb");
    }
}

#[cfg(test)]
mod doctor_verdict_tests {
    use super::*;

    /// `sandbox = workspace` where the sandbox cannot start: bash refuses
    /// every command, so the verdict names a problem (exit 1) instead of
    /// "ok". Other modes do not need the sandbox.
    #[test]
    fn an_unusable_workspace_sandbox_is_a_problem_only_when_chosen() {
        let jail = Jail::unavailable(Path::new("/tmp"), "AppArmor keeps user namespaces off");
        let problem = sandbox_problem(&jail, SandboxMode::Workspace).unwrap();
        assert!(
            problem.contains("sandbox = workspace") && problem.contains("AppArmor"),
            "{problem}"
        );
        for mode in [SandboxMode::Host, SandboxMode::Docker, SandboxMode::Ssh] {
            assert_eq!(sandbox_problem(&jail, mode), None, "{mode:?}");
        }
    }
}

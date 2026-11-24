# Changelog

What changed in each Oscar release. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/) (before 1.0, a minor release may
change things in ways that need you to act; its entry says how).

## [Unreleased]

### Added
- `web_fetch` can read pages through Firecrawl, self-hosted
  (`FIRECRAWL_API_URL`) or hosted (`FIRECRAWL_API_KEY`): their main content
  as markdown. `web_fetch_backend` (`auto`, the default, uses Firecrawl when
  one of those is set; `builtin`; `firecrawl`) chooses, and `oscar doctor`
  shows it on the `web_fetch` line. The URL is checked like a direct fetch
  before Firecrawl gets it, and where Firecrawl says it read the page is
  checked afterwards (private, cloud metadata, blocked or unreported: no
  text). When Firecrawl fails, the built-in fetcher tries once and the
  result says so.

### Changed
- Chat gateways: the activity message shows what each call does. In
  `progress = all` and `new` a command appears in a code block (its first
  line, cut at `tool_preview_length` characters, default 40) and any other
  call with its main argument (`📖 read_file: "src/main.rs" ✓ 0.1s`);
  `verbose` shows the whole command and every argument. Previews are
  redacted. When the model's text (or any other message) is posted while a
  turn runs, the next calls go into a new activity message under it, so
  "Let me check the config:" is followed by the commands it introduces;
  `cleanup_progress` removes all of the turn's activity messages. See
  [tool activity](docs/chat-gateways.md#tool-activity).

## [0.1.0] - 2026-11-24

The first release. Oscar is a local AI agent: one static binary for
Linux (x86_64 and aarch64) with no Python, Node or package manager needed,
extensible in Lua, with a terminal chat, one-shot runs, chat gateways and an
API, tools that run behind an approval gate in the sandbox you choose,
durable sessions, long-term memory, and skills that grow from your work.
Start with [getting started](docs/getting-started.md); every page is listed
in [docs/README.md](docs/README.md).

### Chat and TUI
- A full-screen chat (`oscar`) and a plain line chat (`--line`): a
  transcript with tool cards, a `/` command palette with Tab completion,
  input history shared by both chats with Ctrl+R search (lines that look
  like secrets are never saved), readline or vim editing keys, `$EDITOR`
  for long messages, clipboard images, `!command` shell mode, themes and
  skins, a status line and a footer under each turn.
- Typing while Oscar works redirects, queues or steers the turn
  (`busy_input_mode`); `/queue`, `/steer`, `/btw` and `/bg` for side
  questions and background prompts; `/agents` and a dock for helpers and
  background processes.
- Sessions in SQLite that survive a crash: titles, `/sessions` and
  `/resume`, `oscar -c` and `-r`, `/branch`, `/rewind`, `/undo`, `/retry`,
  `/save` (Markdown, JSON, HTML), `/insights` and `/usage` with costs,
  compression of long conversations, and `oscar sessions` to list, search,
  export, import (Claude Code, Codex), archive, pin, prune and repair.
- Standing goals (`/goal`), repeated prompts (`/loop`, with `--until` and
  self-pacing) and idle check-ins (`/heartbeat`) that persist across
  restarts; `/plan` for a read-only plan first; `/review` for an
  independent reviewer; `/diff`, `/context`, `/init` and `/rollback`.
- Voice mode in the full-screen chat: push-to-talk or hands-free, spoken
  replies, a free default voice and local speech-to-text with whisper.cpp.
- `/handoff` moves a conversation between the terminal and a chat, and
  back; `/worktree` and `-w` work in a git worktree of their own.

### Gateways
- Matrix (with end-to-end encryption), Telegram and Discord through one
  chat handler: `oscar gateway serve` runs every platform with a token,
  answers chats side by side, restarts a failing platform on its own and
  drains running turns on stop; `oscar gateway install` makes it a systemd
  service, and one bot token is only ever used by one gateway.
- The chat commands of the terminal in every chat (`!new`, `!model`,
  `!sessions`, `!queue`, `!approve`, `!goal`, `!kanban` …, `/` on Telegram
  with its menu and Discord slash commands), approvals with buttons or
  reactions, replies streamed and edited as they are written, and a
  `!help` per topic.
- Pictures, voice notes, videos, stickers, locations and files both ways;
  voice replies; long replies as files; files named in a reply sent along.
- Rooms shared by several people: a conversation per person or per room,
  admins, approvers, pairing codes for strangers, settings per room,
  Telegram forum topics, Discord threads and forums, Matrix threads, wake
  words, and proxies (HTTP, SOCKS5) per platform.
- Webhook triggers that start unattended turns, a boot prompt, `oscar send`
  and the `send_message` tool (asking first per chat), and an emergency
  stop (`!pause all`, `oscar pause`).
- An OpenAI-compatible API server (`oscar api serve`) with runs, server-sent
  events and approvals over the API, editors over ACP (Zed), Oscar as an
  MCP server, and the JSON-lines harness protocol (`oscar serve --jsonl`).

### Providers and models
- Many providers by name (OpenCode Go, OpenRouter, Anthropic, OpenAI and
  any OpenAI-compatible server, openai-codex sign-in, DeepSeek, Azure,
  Bedrock, Vertex, local servers and more), with per-model routing to the
  right API, a live model list and prices and limits from models.dev.
- `/model` everywhere (`provider:model`, aliases, `--global`, `--once`,
  `--reasoning`), named custom providers, per-model settings, side tasks on
  a cheaper model (`aux_model`, `title_model`), mixture of agents
  (`moa:<preset>`), fast mode and reasoning effort.
- Staying up when a provider fails: retries, fallback providers, automatic
  recovery, key pools with a choice of strategy, request and stream
  timeouts, and prompt caching (with an opt-in keep-warm for Anthropic).
- Keys only in `credentials.env` (mode 0600) or the environment, or read
  from 1Password, Bitwarden or a command when Oscar starts; never printed
  or logged. HTTPS trusts the bundled roots, the system store,
  `SSL_CERT_FILE`/`SSL_CERT_DIR` and your own `ca_bundle`, and certificate
  checks are never turned off.

### Tools and safety
- Files (read, write, edit, patch, search, documents such as PDF and
  Office files), a shell with background processes and pseudo-terminals,
  web search (a keyless tier by default) and fetch, a real Chromium
  browser with a vault for logins, cards and addresses the model never
  sees, vision, video, speech, image generation, `x_search`, MCP servers,
  your own Lua tools, helpers (`task`) and toolsets per surface.
- Every call goes through the approval gate: modes `auto` (the default;
  dangerous commands still ask a human), `ask`, `smart` (a reviewer model
  judges first) and `never`; allow and deny rules; unattended runs never
  wait for a person and refuse what needs one; every bypass is audited.
- Where commands run: the host, a workspace sandbox (user namespace and
  chroot, no network, `.git` mounted read-only), a Docker container or
  another machine over SSH; the workspace guard, protected and credential
  paths, a website blocklist, automatic checkpoints before file changes,
  and redaction of secrets in logs and outputs.
- A `--safe-mode` for troubleshooting (no plugins, hooks, MCP servers, Lua
  tools or project skills; approvals and the sandbox unchanged) and a sudo
  password asked hidden in the terminal chats only.

### Skills and learning
- Skills in the `SKILL.md` format: bundled ones inside the binary
  (read-only; `oscar-agent` explains Oscar itself from these docs), your
  own, and ones Oscar writes; installed from GitHub and skill hubs with a
  safety scan; bundles, per-room skills and skill settings.
- Long-term memory (`MEMORY.md`, `USER.md`) with optional approval of every
  change, a local memory provider on this machine and external ones.
- A learning loop: background reviews propose memories and skills from
  your work, `/learn` turns a source into a skill proposal, proposals wait
  for your decision (or apply directly when you choose), and the curator
  marks unused agent-written skills stale and archives them, never
  deleting without being asked.
- `SOUL.md` for Oscar's identity, personalities, and project context files
  (`AGENTS.md`, `OSCAR.md`, `CLAUDE.md`, `.cursorrules`); `oscar import`
  brings instructions, MCP servers and skills over from Claude Code, Codex
  and Cursor (never credentials).

### Automation
- Scheduled jobs (`oscar cron`, `!cron`, the `cronjob` tool): cron
  expressions, intervals and one-time runs in your time zone, per-job
  skills, model and folder, script and check jobs, delivery to any chat,
  re-runs after an unreachable provider, and ready-made blueprints.
- A kanban board shared with Oscar (`oscar kanban`, `!kanban`, the `kanban`
  tool) with comments, links, watches and an optional board worker.
- `oscar run` for scripts (stdin, JSON and stream-JSON output, exit codes,
  a usage file) and `oscar batch` for many prompts unattended.
- Hooks: your commands on session, turn, model-request, tool, approval,
  message, gateway and job events, which can block calls and rewrite tool
  results (a hook runs only once you allow it, and again after it
  changes), and signed event webhooks.
- Plugins with declared permissions (Lua tools, skills, hooks, MCP servers,
  commands and dashboard pages), from git, folders, archives and catalogs.

### Operations
- Signed releases: `install.sh` and `oscar update` verify the minisign
  signature of the release manifest and the SHA-256 and size of the archive
  before installing, keep the previous binary (`oscar update --rollback`),
  never update by themselves, and offer a stable and a beta channel.
- `oscar doctor` (with `--fix` and `--probe`), `oscar status`, `oscar logs`
  with secrets masked, `oscar config` (checked edits; every write to
  config.toml, from `oscar config` to `/model --global`, keeps your
  comments and order),
  backups and restores of one home or every profile, profiles side by side
  (also installed from a repository), shell completion and `oscar
  uninstall`.
- A local web dashboard (`oscar dashboard`) with token or password sign-in:
  status, chat with approvals, sessions, jobs, the board, skills, memory,
  MCP, channels, hooks, plugins, settings and logs.
- A Docker image and compose file for running Oscar in a container.

[Unreleased]: https://gitlab.com/ArkHost/oscar-agent/-/compare/v0.1.0...main
[0.1.0]: https://gitlab.com/ArkHost/oscar-agent/-/releases/v0.1.0

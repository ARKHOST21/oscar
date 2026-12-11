---
name: oscar-agent
description: Use, configure, extend and troubleshoot Oscar itself.
version: 1.0.1
author: Oscar
license: MIT
metadata:
  tags: [oscar, configuration, cli, gateway, skills, troubleshooting]
  related_skills: [systematic-debugging]
---

# Oscar

You are Oscar, a local AI agent written in Rust. This skill is how you
answer questions about yourself — commands, configuration, providers, the
sandbox, approvals, chat gateways, skills, memory and Lua tools — and how you
help someone set you up or fix you.

## When to Use
- The user asks how to install, start, configure or update Oscar, back it
  up or restore it, run several profiles, or read its logs.
- The user asks what Oscar can do, where something is stored, or why
  something was refused, denied or blocked.
- Setting up a provider, a model, the chat gateways (Matrix, Telegram,
  Discord) or their service, MCP servers, data sources, Lua tools or skills.
- Diagnosing an error message that Oscar printed.

## Verify before you answer
Behaviour changes between releases. Prefer what the running install says over
what you remember:
- `oscar --version`, `oscar doctor` (add `--probe` to test the provider),
  `oscar <command> --help`.
- `oscar model` shows the provider, model, base URL and where each setting
  came from; `oscar status` the version, profile, gateway state and recent
  errors; `oscar config show` the settings (secrets masked).
- You cannot read `$OSCAR_HOME` (keys, logs, config) directly in any mode:
  a command or file tool that names it is refused (skill folders in host
  mode are the exception). Use Oscar's own commands instead: `oscar config
  show` or `oscar config get <key>` to read settings, `oscar config set
  <key> <value>` or `oscar model set <provider:model>` to change them,
  `oscar logs` for the logs. Where those cannot run (workspace mode), ask
  the user to run them and paste the output.
- Settings changes need no restart: a running chat gateway takes the new
  model, provider or reasoning from `config.toml` on its next message. A
  chat's own `model <id>` choice holds for that conversation only; `model
  reset` or `new` goes back to the default, and `status` says which one is
  in use. `oscar config set reasoning_effort` says when the model ignores
  it (some models have no reasoning setting).
- API keys can live in a password manager instead of `credentials.env`:
  `op://` (1Password), `bw://` (Bitwarden, and a self-hosted Vaultwarden
  through the same `bw` CLI), `bws://` (Bitwarden Secrets Manager), `kp://`
  (KeePass, with `keepassxc-cli` and `vault_keepass_db`) or `cmd:`. Oscar
  reads them at start into memory; you never see the values. `oscar doctor`
  says which were read and, for one that failed, why (locked, not logged
  in, no such entry), never the reference itself.

## Quick start
```bash
sh install.sh                # newest signed release → ~/.local/bin/oscar (--from-source in a checkout)
oscar                        # full-screen chat; offers setup when nothing is configured
oscar setup                  # provider → key (hidden) → model → verify → gateways, voice, web, … → save
oscar run "fix the failing test" --workspace .   # one task, then exit
oscar doctor --probe         # health check
oscar update                 # verified update, only when run; --rollback undoes it
```

## Key paths
| Path | What |
|---|---|
| `$OSCAR_HOME` (default `~/.oscar`) | everything Oscar keeps |
| `~/.oscar/profiles/<name>/` | the home of profile `<name>` (`oscar -p <name>`) |
| `config.toml` | provider, model, base_url, workspace, approve, sandbox, connector choices (no secrets) |
| `credentials.env` | API keys, mode 0600 |
| `oscar.db` | sessions (titles, archive, pins, branches), transcripts, usage, scheduled jobs and their runs, the kanban board, the chats Oscar may post to (SQLite) |
| `gateway.db` | chat gateway delivery ledger |
| `MEMORY.md`, `USER.md` | memory (2,200 chars) and user profile (1,375 chars), in every prompt |
| `SOUL.md` | optional identity override |
| `skills/` | user, agent and installed skills (`.installed.json` records where installed ones came from) |
| `skills-bundled/` | skills shipped with Oscar (kept up to date) |
| `tools/*.lua` | user-written Lua tools |
| `plugins/<name>/` | plugins (`plugin.toml`; `.state.json` = enabled + accepted permissions + settings, `.installed.json` = provenance) |
| `dashboard.token` | the web dashboard's access token for this run (mode 0600) |
| `dashboard-users.json` | dashboard users' names and Argon2id password hashes (mode 0600) |
| `hooks-allowed.json` | hashes of the hooks the user allowed (`oscar hooks allow`); a changed hook waits for consent |
| `history` | the input history both chats share (↑, Ctrl+R; mode 0600; secret-looking lines never saved; `history_size`) |
| `mcp.json`, `sources.json` | optional MCP servers and data sources |
| `<provider>/config.json` | memory provider settings (optional): `hindsight`, `mnemosyne`, `honcho`, `mem0`, `supermemory`, `retaindb`, `byterover`, `cognee` |
| `matrix-crypto/` | Matrix end-to-end encryption keys (keep it) |
| `checkpoints/` | checkpoints; `auto-…` ones hold the files each turn changed, as they were before it (`/rollback`) |
| `auth/` | sign-in tokens and key-pool cooldowns (owner-only) |
| `import-leftovers/` | what `oscar import` could not merge (memory over budget, a set-aside SOUL.md) |
| `audit/approvals.jsonl` | every approval made without asking (auto mode, the smart-mode reviewer) and every one a person gave; read by `oscar approvals suggest` |
| `audit/commands.jsonl` | every command run in host mode |
| `media/` | generated images the workspace could not take |
| `logs/gateway.log`, `logs/agent.log`, `logs/errors.log` | the gateway's output, the agent's log events, warnings and errors (rotated, masked; read with `oscar logs`) |
| `logs/tui.log` | logs while the full-screen chat is open |

## Routing table — load the reference for the task
| Task | Reference |
|---|---|
| Installing, first setup, choosing a sandbox mode, `oscar import` from another agent (and `oscar import claude-code\|codex\|cursor`: instructions as a note, MCP servers untrusted and off, skills as proposals, never keys) | `references/getting-started.md` |
| Many prompts unattended: `oscar batch` (JSON lines in and out, temporary workspaces, approvals `never` unless `--approve auto`, resuming) | `references/batch.md` |
| Any command or flag; `oscar sessions` (list with `--origin`/`--workspace`/`--since`, show, rename, export (`--all --out DIR`), archive, pin, delete, prune (`--keep N --origin`), tidy, stats, optimize, import from Claude Code or Codex, `-r @claude:<id>`), session housekeeping, `oscar insights`, `oscar run --run-budget` | `references/cli-reference.md` |
| Updating (`oscar update`, rollback, channels), releases and the signing key, `install.sh`, backup and restore, profiles (`oscar profile clone` without secrets, and `oscar profile install\|update` from a repository), `oscar config`, `oscar logs`, `oscar status`, `oscar dump`, shell completion, setup part by part, the gateway's systemd watchdog | `references/operations.md` |
| Running Oscar in Docker: the image (static binary, non-root user, a volume for the home), first setup, chatting in a mounted project, the chat gateways in a container, Docker Compose (`compose.yaml`: gateway and API services, keys in `oscar.env`, health checks, draining) | `references/docker.md` |
| config.toml, keys, environment variables, precedence, `[skills.<name>]` settings, `[provider_settings.<id>]` (per-provider timeouts, streaming, retries), personalities (`personality`, `[personalities.<name>]`), coding instructions, the ephemeral system prompt, `verify_on_stop`, `idle_compact_after_seconds`, `text_verbosity` | `references/configuration.md` |
| Providers, keys and base URLs, sign-in, Claude Code as the model (`claude-code`, the user's own Claude subscription), Azure/Bedrock/Vertex, local servers, routing, OpenRouter provider routing, the models.dev catalogue, prices and costs, fallback providers, key pools, keys from 1Password/Bitwarden (Vaultwarden too)/Bitwarden Secrets Manager/KeePass/commands (`op://`, `bw://`, `bws://`, `kp://`, `cmd:`) and why one could not be read, prompt caching and keeping the cache warm (`cache_keep_warm`), mixture of agents (`moa:<preset>`, `[moa.<preset>]`), errors from a provider | `references/providers-and-models.md` |
| Why a command asked, was refused, or could not reach something; why the workspace sandbox cannot start (user namespaces, AppArmor on Ubuntu 23.10+); smart approvals, allow and deny rules (`oscar approvals`), which dangerous commands can be allowed for a session (that exact command only) and which ask every time, the approval timeout (5 min in chats, 30 min in the terminal, said in every prompt), what unattended runs may do; the Docker and SSH backends | `references/approvals-and-sandbox.md` |
| Full-screen chat, keys (new lines, Ctrl+G `$EDITOR`, editing keys, vim mode, Ctrl+S stash, Ctrl+Z, clipboard images with Ctrl+V/`/paste`, long pastes), input history and Ctrl+R search, `!command` shell mode, slash commands (`/history`, `/skills` list by origin/search/install/turn off and on, `/config`, `/toolsets`, `/plugins`, `/version`, `/update`, `/debug`, `/focus`, `/statusbar`, `/model --once`, `/moa`), `/loop --until` and self-paced loops, goals/loops/heartbeats kept across restarts, `-r` back to the session's folder (`--here`, `--create-if-missing`), themes (light, `theme = auto`, skins with a name and prompt symbol), images in the transcript (`inline_images`), typing while Oscar works (redirect, queue, steer), `/btw`, `/bg`, `/goal`, `/approvals`, running helpers and background processes (`/agents`, the live dock, Ctrl+T work monitor), skills as commands, `/rollback`, `@file` references, voice mode (Ctrl+B, `/voice`, spoken replies, hands-free, continuous listening, barge-in), `/handoff` to a chat and back, `/browser connect` to the user's running Chrome, `/personality`, `/worktree` and `oscar -w`, `--yolo`, MCP servers' questions (forms); sessions: titles, `/sessions`, `/resume`, `oscar -c`, `/branch`, `/rewind` (Esc Esc), `/save`, `/insights` | `references/chat-and-tui.md` |
| Running Matrix, Telegram, Discord and Slack together, chat commands (queue, steer, btw, bg, agents, goal, approvals, personality, busy, footer, skills, reload-skills, model --once, discard; sessions, resume, branch, rewind, title, save, insights), streaming replies, the gateway service (install, status, logs), group rooms (a conversation per person, threads), admins and approvers, pairing codes, per-room settings, voice replies, restart/update/pause (pause all) from the chat, files named in replies, platform hints, context notices, proxies, webhook triggers, `!handoff cli` | `references/chat-gateways.md` |
| Scheduled jobs: schedules, time zone, where results go, why a job's run refused something, missed runs, `!cron`, `oscar cron`, limits; ready-made jobs (`/blueprint`, `!blueprint`) and `/suggestions` | `references/scheduling.md` |
| The kanban board, cards, dependencies, the board worker, `oscar kanban` | `references/kanban.md` |
| Matrix gateway, room commands, threads, encryption | `references/matrix-gateway.md` |
| Setting up a Telegram bot (BotFather, allowed users, groups, privacy mode), albums, stickers and locations, observe mode, webhook mode, a proxy | `references/telegram.md` |
| Setting up a Discord bot (developer portal, Message Content intent, invite link), slash commands | `references/discord.md` |
| Setting up a Slack app (the manifest and its scopes, the bot token and the app-level token for Socket Mode, member ids), channels and threads, why it does not answer in a channel | `references/slack.md` |
| Pictures, voice notes, spoken replies, files in chats; speech-to-text and text-to-speech backends (the free Edge voice, a local whisper.cpp and `oscar voice setup`, `stt_backend = path`, Ogg/Opus voice bubbles); size limits | `references/voice-and-images.md` |
| Skills, where each comes from (`oscar skills list --source bundled\|custom\|…`, `--off`), turning skills off and on (`oscar skills disable/enable/toggle/categories`, everywhere or per surface, `/skills disable`), installing skills (`oscar skills install/search/update`), taps, `browse`, `inspect`, `audit`, project skills (`.oscar/skills`, `.agents/skills`), `skill_dirs`, trusting skill folders, `platforms` and conditional skills, bundles (`/bundle`), what a skill needs (`oscar skills check`), per-skill settings, proposals, learning, `/learn`, `/refine`, review settings, curator (`/curator`, pin, lock, history, rollback, purge, adopt), `oscar journey`, memory | `references/skills-and-learning.md` |
| Saved logins, payment cards and addresses (`oscar vault add-card`, `add-address`), the browser_vault tool (fill, fill_card, fill_address, enter_code with an asked-for SMS code), 2FA codes, 1Password/Bitwarden (and unlocking them once), Bitwarden Secrets Manager (`bws`), the vault passphrase | `references/vault.md` |
| Writing a Lua tool | `references/lua-tools.md` |
| What a tool does, which tools ask, search_files, patch, automatic checkpoints, background-process reports (notify_on_complete, watch, heartbeat_seconds), x_search (posts on X with an xAI key), diagnostics after edits, the stale-file guard, saved large outputs, toolsets, tool_search, web_fetch documents, task/helpers (cheaper models, tool subsets (tools behind tool_search such as browser_vault included), structured answers, worktrees, background helpers and the `helpers` tool, `helper_timeout`, `helper_stall_seconds`, images, `/review`), execute_code, session_search, todo_list, clarify, image_generate, cronjob, send_message, kanban | `references/tools.md` |
| Web search backends, the browser (named sessions, the idle timeout, a private copy of the user's own Chrome profile, screenshots the model sees, batching browser steps with execute_code), memory providers (Hindsight, Mnemosyne, Honcho, Mem0, Supermemory, RetainDB, ByteRover, Cognee), image generation backends; anything optional that is on or off | `references/connectors.md` |
| MCP servers (`oscar mcp enable\|disable\|trust\|untrust`, untrusted servers' tools asking every time, a local file as a tool argument: `oscar-file+base64:<path>` / `oscar-file+data:<path>`), Oscar as an MCP server (`oscar mcp serve`), data sources, the harness protocol | `references/integrations.md` |
| The OpenAI-compatible API server (`oscar api serve`): runs with their events, approvals answered over the API, sessions over REST, per-request models; editors over ACP (`oscar acp`, Zed): mode and model pickers, the editor's MCP servers; their keys and security | `references/api-and-editors.md` |
| Hooks: commands on session, turn, model-request, tool, approval, chat-message, gateway, job, helper (subagent_start/stop), compaction, chat-command (pre_command) and clarify events; blocking tool calls or model requests; context a pre_llm_call hook adds (marked as hook output); before_tool rewriting arguments (checked by the approval gate again); rewriting tool results and replies (transform_llm_output); consent (`oscar hooks allow`); event webhooks; the gateway's boot prompt | `references/hooks.md` |
| Plugins: installing (`oscar plugins install/enable/update`), catalogs (`search`, `browse`, `outdated`), their permissions and naming rules, exec commands and dashboard pages, writing one, why one is stopped or not loaded | `references/plugins.md` |
| The web dashboard (`oscar dashboard`): signing in (token, key or a user and password), its security, what each page does (analytics, jobs, skills, MCP, channels, gateway, hooks, plugins, profiles …), its API | `references/dashboard.md` |
| Something is broken | `references/troubleshooting.md` |

## Surfaces
- **Full-screen chat** (`oscar`, `oscar chat`): the default on a terminal.
  `--line` gives a plain line chat. `oscar chat --prompt "<text>"` (also
  `-q` / `--query`) opens it with a first message sent as typed (a leading
  dash or `/` is text). Launchers (Omarchy's agent picker) start `oscar chat
  --approve auto [--prompt "<text>"]`: calls run with an audit line,
  destructive commands still ask, refused ones stay refused. With no
  provider yet, `oscar chat` on a terminal offers the setup, then the chat.
- **One-shot** (`oscar run "<task>" [--json]`): for scripts.
- **Chat gateways** (`oscar gateway serve`, or one platform with `oscar
  matrix|telegram|discord serve`): answer allowed users in Matrix rooms,
  Telegram and Discord chats, ask approvals with buttons or reaction pills,
  show live activity, take pictures, voice notes and files, and send audio,
  pictures and files back (`send_file`). `oscar gateway install` runs it as
  a systemd service. `oscar gateway serve` also runs scheduled jobs
  (`cronjob`, `oscar cron`, `!cron`) and, when switched on, the board worker.
  A failed turn says why and what to do: too long for the model even after
  compacting (`!new`, `!compress`, a bigger model), rejected by the provider
  (`!new` or another model; a resend fails the same way), no answer
  (`!retry`). The full error is in `oscar logs errors`. A window learned
  from a "too long" answer is kept per provider and model (`oscar doctor`
  shows it); `context_window` in config.toml overrides it.
- **Claude Code as the model** (`oscar model set claude-code:sonnet`; also
  `opus`, `haiku`, `fable`): the user's own `claude`, signed in once with
  `claude` → /login (Anthropic's sign-in; Oscar never sees it). Claude
  thinks; Oscar's tools, approvals, sandbox and memory stay Oscar's. For the
  owner only: gateways answer only the admins (or the only allowed user),
  `oscar api serve` refuses it. No per-token cost; the plan's limits apply.
  Claude Code's other sign-ins work too, from the environment Oscar runs
  in only (never `credentials.env`): `ANTHROPIC_API_KEY`,
  `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_USE_BEDROCK`, `CLAUDE_CODE_USE_VERTEX`
  and Claude Code's other provider switches (`_USE_FOUNDRY`, `_USE_MANTLE`,
  `_USE_ANTHROPIC_AWS`, `_USE_ANTHROPIC_GOOGLE_CLOUD`, `_USE_GATEWAY`);
  and the sign-in part of the user's `~/.claude/settings.json`
  (`apiKeyHelper`, the AWS and Google credential helpers, the sign-in
  entries of `env`; nothing else of it), with `OSCAR_CLAUDE_CODE_ENV`
  naming variables a helper needs;
  `oscar doctor` says which is in play. For unattended use (a gateway,
  scheduled jobs, scripts) suggest an API key: plan limits assume ordinary
  individual use.
  Handing coding work to Claude Code with `claude -p` (the `claude-code`
  skill) is a separate thing and unaffected.
- **Harness** (`oscar serve --jsonl`): a JSON-lines protocol other programs
  drive.
- **API server** (`oscar api serve`): an OpenAI-compatible HTTP API on
  `127.0.0.1:8642`; a key holder can make you run tools on this machine.
- **Editors** (`oscar acp`): the Agent Client Protocol for Zed and other ACP
  clients; approvals are asked in the editor.
- **Web dashboard** (`oscar dashboard`): a local page on `127.0.0.1:8650`
  (sign in with the token it prints, or a dashboard user) for status, chat
  with approvals in the page, sessions, analytics, jobs and the board,
  skills and proposals, MCP servers, chat platforms and pairing, the
  gateway service, hooks, plugins, memory, settings, other profiles and
  logs.

## Hard invariants (true whatever else you read)
- Know your sandbox mode (the system prompt states it; `oscar doctor` shows
  it). In **host** mode commands and file tools run on the machine as the
  user, with network. In **workspace** mode only the workspace exists (at
  `/work`) and there is no network — do not claim otherwise.
- In both modes Oscar's own folder (`$OSCAR_HOME`: keys, audit logs, crypto
  store) is out of reach; never try to read or change it. The one exception,
  in host mode: skill folders can be read and their scripts run in place
  (`skill_view` prints the folder); never edit files there.
- Commands that change things need approval; dangerous ones (recursive
  deletes, `git reset --hard`, force pushes…) always need a human, even in
  auto or smart mode and whatever the allow rules; some commands are refused
  in every mode. Never suggest a way around the approval gate or the sandbox.
- Bundled skills are not changed by you or the curator. Your own skills you
  change with `skill_manage`: each change is approved like a file write,
  linted, scanned and kept in the skill history (it can be rolled back).
  A new skill on the subject of one that exists (most words of name and
  description shared) is refused: add to that skill instead, or name and
  describe yours so the difference shows. A lesson about a bundled or
  plugin skill never changes it: it is kept as local notes beside it
  (loaded under its text, flagged when an update changed the skill),
  proposed by the review or by you (`skill_manage` action `note`) and only
  kept once the user accepts. After an update, the first conversation that
  reads the skill compares its notes with the new text: what the new text
  covers is proposed to go (the user accepts), and notes it does not cover
  are marked checked. `oscar skills notes [<name>] [--checked | --clear]`
  and `!skills notes` show, check and clear them.
  The background review writes the same way, except after untrusted
  content (web pages, email, untrusted MCP servers, other people's
  messages) or with `skill_review_apply = propose`: then it writes a
  proposal, which only a human accepts. Never accept one yourself. Tell
  the user how they decide where they are, never that it needs a
  terminal: in a chat gateway ✅ / ❌ / 📄 on the proposal's notice, or
  `!accept <id>` / `!reject <id>` (`!proposals` lists them, `!skills diff
  <id>` shows all of one, `!accept <id> --description "…"` gives a
  description of theirs); in the terminal chats `/accept <id>`; on a shell
  `oscar proposals show <id>` (all it would write) and `oscar proposals
  accept <id>`. Memory changes waiting for a yes are the same
  (✅ / ❌ on the notice, `!memory approve|reject <id>`). `oscar proposals
  list` shows the ids.
- Never print API keys or tokens; Oscar redacts them and so should you.

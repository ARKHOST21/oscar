# Oscar documentation

These pages are the user documentation for Oscar. They are also built into
Oscar itself: the bundled `oscar-agent` skill reads them as its references,
so Oscar can answer questions about how it works.

| Page | Covers |
|---|---|
| [getting-started.md](getting-started.md) | install, first setup, first chat, choosing a sandbox mode, importing from another agent (also Claude Code, Codex and Grok Build, formerly Cursor) |
| [cli-reference.md](cli-reference.md) | every command and flag |
| [batch.md](batch.md) | `oscar batch`: many prompts unattended, results as JSON lines, resuming, what a batch may do |
| [configuration.md](configuration.md) | `config.toml`, keys, environment variables, precedence |
| [operations.md](operations.md) | updating and rolling back, releases and the signing key, install.sh, backup and restore (also of every profile at once), profiles (also installed from a repository), `oscar config`, logs, status and diagnostics (every profile's gateway and status), keeping a gateway from crash-looping, completion |
| [docker.md](docker.md) | Oscar itself in a container: the image, its volume for Oscar's home, the project at `/work`, compose (not the same as `sandbox = "docker"`) |
| [providers-and-models.md](providers-and-models.md) | every provider with its key and base URL, sign-in, Azure, Bedrock, Vertex, local servers, routing, fallback providers, key pools, mixture of agents |
| [approvals-and-sandbox.md](approvals-and-sandbox.md) | host vs workspace mode, approval tiers and modes, smart approvals, allow and deny rules, the approval timeout, unattended runs |
| [chat-and-tui.md](chat-and-tui.md) | the full-screen chat, keys, slash commands, voice (hands-free), handing a session to a chat |
| [chat-gateways.md](chat-gateways.md) | Matrix, Telegram, Discord and Slack in one process, chat commands, the system service, shared rooms (per-person conversations, admins, approvers, pairing, room settings, voice replies), control from the chat, webhook triggers |
| [scheduling.md](scheduling.md) | scheduled jobs: schedules, time zone, where results go, approvals for unattended runs, missed runs, limits |
| [kanban.md](kanban.md) | the board you share with Oscar: boards, cards, comments, links, the board worker |
| [matrix-gateway.md](matrix-gateway.md) | running Oscar in Matrix rooms, commands, encryption |
| [skills-and-learning.md](skills-and-learning.md) | skills, installing skills from GitHub and hubs, proposals, the curator, memory |
| [vault.md](vault.md) | saved logins the browser fills without the model seeing them, 2FA codes, 1Password and Bitwarden |
| [telegram.md](telegram.md) | setting up a Telegram bot: BotFather, allowed users, groups and privacy mode |
| [discord.md](discord.md) | setting up a Discord bot: developer portal, Message Content intent, invite link, slash commands |
| [slack.md](slack.md) | setting up a Slack app: the manifest, bot and app-level tokens, Socket Mode, channels and threads |
| [voice-and-images.md](voice-and-images.md) | pictures, voice notes, spoken replies and files in chats; limits |
| [lua-tools.md](lua-tools.md) | writing your own tools in Lua |
| [tools.md](tools.md) | every tool the model can use, what asks for approval, delegation, scripts, questions, jobs, messages to other chats |
| [connectors.md](connectors.md) | optional components: web search, browser, memory providers, image generation, MCP |
| [integrations.md](integrations.md) | MCP servers, Oscar as an MCP server, data sources, the harness protocol |
| [harness.md](harness.md) | the JSON-lines protocol in detail |
| [api-and-editors.md](api-and-editors.md) | the OpenAI-compatible API server, editors over ACP (Zed), their security |
| [hooks.md](hooks.md) | your own commands on session, turn, model-request, tool, approval, chat-message, gateway and job events; blocking tool calls and model requests; rewriting tool results; consent; event webhooks; the boot prompt |
| [plugins.md](plugins.md) | plugins: writing one, installing, catalogs and updates, permissions, exec commands, dashboard pages, the example |
| [dashboard.md](dashboard.md) | the local web dashboard: running it, users with passwords, its security, what each page does (analytics, jobs, skills, MCP, channels, gateway, hooks, plugins, profiles …), its API |
| [troubleshooting.md](troubleshooting.md) | errors and what to do about them |

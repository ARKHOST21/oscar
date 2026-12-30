# Oscar

Your own AI agent that lives in your chat, runs on your server, and asks before it does anything dangerous.

One signed Rust binary. No Python, no Node, no account. Bring any model.

**Before you install:** Oscar runs on Linux only. The sandbox is off by default, so commands run on your machine as the user who runs Oscar. The command check decides when to ask you. It reads the text of a command and can miss things, so it is not a security boundary.

![Oscar asks before a recursive delete, then runs it](docs/assets/demo.gif)
<sub>Real oscar TUI, real commands and approval gate; model replies scripted for the recording.</sub>

- **Talks where you already are, phone included:** Telegram, Discord, Slack and Matrix (end-to-end encrypted), and you approve commands right in the chat. Plus a web dashboard that also works on a phone, a terminal UI and an HTTP API.
- **A real approval gate:** read-only commands just run, and destructive ones (`rm -r`, force push, `dd`) wait for a person, also in the default `auto` mode. Writing over a disk is refused. Only yolo, which you turn on yourself, lets destructive commands through, and each one is logged.
- **An optional sandbox:** with `sandbox = "workspace"`, tools run in an unshare + chroot jail with no network and `.git` mounted read-only.
- **Your model, your bill:** 49 providers are built in, among them OpenAI, Anthropic, Gemini, DeepSeek, OpenRouter and OpenCode Go. Any other OpenAI-compatible endpoint works too, local ones included. See the [provider list](docs/providers-and-models.md#the-providers).
- **It learns your work:** memory, skills it writes from what you do, scheduled jobs, MCP, Lua plugins.

```bash
curl -fsSLO https://oscar-agent.com/install.sh && sh install.sh
oscar setup
```

Linux x86_64 / aarch64. MIT. Documentation: [`docs/`](docs/README.md), starting with [getting started](docs/getting-started.md).

## Install

A signed, static binary for x86_64 and aarch64 Linux from the newest release:

```bash
curl -fsSLO https://oscar-agent.com/install.sh
sh install.sh              # → ~/.local/bin/oscar (--system: /usr/local/bin, --version TAG)
oscar update --check       # later: is there a newer release? `oscar update` installs it
```

`install.sh` checks the minisign signature of the release manifest
(`latest.json` on Oscar's website; with `minisign`, or OpenSSL 3) and the
archive's size and SHA-256 against it before it installs anything, and builds
from source when there is no release yet.
`oscar update` does the same checks, keeps the previous binary
(`oscar update --rollback`) and never runs by itself. Details, and how
releases are signed: [operations](docs/operations.md).

## Build

```bash
cargo build --release      # → target/release/oscar (one file, about 40 MB)
cargo test                 # the test suite
./install.sh --from-source # release build → ~/.local/bin/oscar (--system: /usr/local/bin)
```

No Python, Node, or package manager is required at runtime.

## Run

```bash
oscar                               # full-screen chat (--line for plain line mode); offers setup when unconfigured
oscar setup                         # provider → key (hidden) → model (live list) → verify → save
oscar run "fix the failing test in ./demo" --workspace .
oscar model                         # pick a provider and model; without a terminal: show the current ones
oscar model list                    # live /models (cached 1 h, static fallback); unusable models marked
oscar model set glm-5.3             # validate and persist (add --provider openrouter to switch)
oscar doctor [--probe]              # environment, key source, confinement; --probe checks connectivity
oscar serve --jsonl                 # harness protocol on stdin/stdout
oscar status                        # version, profile, model, gateway, recent errors
oscar config set theme gruvbox      # checked, comments kept; `config check` finds typos
oscar logs gateway -f               # gateway / agent / errors / audit logs, secrets masked
oscar backup / oscar restore FILE   # the home as a .tar.gz (secrets only when asked)
oscar -p work …                     # profiles: separate homes and gateways side by side
oscar update                        # verified release update; --rollback
```

Providers: 49 are built in, with regional endpoints counted separately. Some of
them: `openai-compatible` (`OPENAI_API_KEY`, `OPENAI_BASE_URL`), `anthropic`
(`ANTHROPIC_API_KEY`), `gemini` (`GEMINI_API_KEY`), `openrouter`
(`OPENROUTER_API_KEY`) and `opencode-go` (`OPENCODE_GO_API_KEY`). The
[provider list](docs/providers-and-models.md#the-providers) has all of them.
If you set no provider, Oscar takes the first one it finds a key or sign-in for
([auto-detection](docs/providers-and-models.md#auto-detection)).
OpenCode Go models are routed per family: chat completions by default,
Anthropic messages for `claude-`/`minimax-`/`qwen`/`union-alpha` models, and
the Responses API for `gpt-`/`grok-`/`muse-spark` models.

Configuration lives in `$OSCAR_HOME` (default `~/.oscar`):

```toml
# config.toml — no secrets
provider  = "opencode-go"
model     = "deepseek-v4.1-flash"
base_url  = ""                      # optional override
workspace = "/path/to/workspace"
approve   = "auto"
sandbox   = "host"                  # or "workspace", "docker", "ssh"
```

API keys go in `credentials.env` (written 0600 by `oscar setup`), e.g.
`OPENCODE_GO_API_KEY=<your key>`. Precedence: flag (`--provider`, `--model`,
`--base-url`, `--approve`) > environment (`OSCAR_PROVIDER`, `OSCAR_MODEL`, the
provider's `*_BASE_URL`/`*_API_KEY`, `OSCAR_APPROVE`) > `config.toml` > default.
Keys are never printed; `oscar model` and `oscar doctor` show only where a key
came from.

### Approval modes

```bash
--approve auto   # default: run `ask`-tier calls with an audit line; dangerous ones still ask
--approve ask    # prompt for every `ask`-tier call; with no terminal, refuse
--approve smart  # a cheap model judges `ask`-tier calls first; what it leaves open is asked
--approve never  # refuse `ask`-tier commands without prompting
--approve yolo   # like auto, and dangerous commands run without asking too
```

Policy `deny` is final in every mode, and the sandbox you chose applies in every mode.
Dangerous-but-recoverable commands (recursive deletes, `git reset --hard`,
`git clean -f`, force pushes, `find -delete`, `chmod -R`, `dd of=`,
`truncate -s`) are a fourth tier, **confirm**: they need a human in every mode
but `yolo`, also with `--approve auto` (the CLI prompts on a terminal, the TUI
shows the box, Matrix asks with a ⚠️), and with nobody to ask they are refused.
It is a **textual convenience list, not a security boundary**. With
`sandbox = "workspace"` the jail and the read-only `.git` are the boundary. In
the default `host` mode there is none. `allow` covers only read-only commands;
redirects and anything with an exec-capable flag go to `ask`.
`auto` never silently approves: each bypass appends to
`$OSCAR_HOME/audit/approvals.jsonl` with the command, the policy reason, and a
timestamp, before execution.

## What is built

| Capability | State |
|---|---|
| Turn loop, streaming deltas, tool dispatch, loop guard | working, tested |
| Providers: 49 built in ([list](docs/providers-and-models.md#the-providers)) | registry + per-model routing tested against a mock. Verified live: OpenRouter, OpenCode Go (both API modes) and Claude Code. Not verified live: `anthropic` with an API key. Its message format is used live through OpenCode Go, but Anthropic's own API has only been tested with a mock. The other providers have no recorded live test |
| `read_file`, `write_file`, `edit_file`, `bash` | working |
| Approval policy | working, wired into the runtime |
| OS confinement (`unshare -Umr` + `chroot`) | working, tested against a real escape attempt |
| Durable transcript (SQLite/WAL) | working, `kill -9` test |
| `oscar serve --jsonl` + Pi adapter | working; real Pi 1.6.0 round trip verified |
| 3-tier system prompt + compression | working, cache-stability and tail-preservation tested |
| Memory (`MEMORY.md`, `USER.md`) + `memory` tool | working, atomic writes, lock, credential refusal |
| Checkpoints + restore | working, hash-verified, refuses partial restore |
| MCP client (`mcp_list`, `mcp_call`) | working; servers start lazily from `$OSCAR_HOME/mcp.json` |
| Read-only sources (`source_query`) | working; `$OSCAR_HOME/sources.json`, typed not-found vs unavailable |
| Gateway core | access control, chunking (fence-safe), SQLite delivery ledger, room→session mapping; sync seam (`plan`/`commit_for`) and queue worker (`work_one`, `recover`), crash-and-restart property-tested |
| Chat gateways | Matrix, Telegram, Discord and Slack through one handler; chats answered side by side (one turn at a time per chat); `oscar gateway serve` runs them all with per-platform restarts and drains on stop; `oscar gateway install` writes a systemd unit; pictures, voice notes, videos and files both ways; group rooms (mentions, sender names, silence), `oscar send` |
| Chat approvals | reaction-based, bound to the request message, unauthorized/timeout deny |
| Scheduled jobs | `cronjob` tool, `oscar cron`, `!cron`: cron expressions, intervals, one-time, in your time zone; run in `oscar gateway serve`, delivered to the chat; unattended approvals; at most once per occurrence, missed runs collapsed; injectable-clock tests ([docs/scheduling.md](docs/scheduling.md)) |
| `send_message` | post into another allowed chat, asking first (one grant per chat); outbox in the gateway, platform API in a terminal |
| Kanban board | `kanban` tool, `oscar kanban`, `!kanban`: boards, cards, comments, links, dependencies; optional board worker ([docs/kanban.md](docs/kanban.md)) |
| Subagents (`task`) | working; exactly one level, helper cannot delegate |
| Cost accounting | per-turn usage persisted; `--json` reports `cost_usd`; `/cost` |
| `web_fetch` | working; refuses private/link-local, pins DNS, validates each redirect |
| `web_search` | optional: keyless free tier by default; Tavily, Exa, Parallel, Firecrawl, Brave or SearXNG with a key |
| `browser` | optional: real Chromium over CDP — local, any CDP endpoint, or Browserbase; registered only when one is usable |
| Memory providers | optional, one at a time: Hindsight, Mem0, Honcho, a local one and others ([connectors](docs/connectors.md#memory-providers)); recall before each turn, save after |
| Lua tools | `$OSCAR_HOME/tools/*.lua`; sandboxed VM per call, `fs.read`/`fs.write` capabilities, writing tools ask first |
| Plugins | `$OSCAR_HOME/plugins/<name>/plugin.toml`: Lua tools, skills, hooks, MCP servers, slash-command aliases and settings in one folder; declared permissions shown at install and enforced; installed from git, a folder or an archive with the safety scan and provenance; `oscar plugins` ([docs/plugins.md](docs/plugins.md)) |
| Web dashboard | `oscar dashboard`: a local page (loopback, token sign-in, CSRF, strict CSP) for status, chat with approvals in the page, sessions, jobs and the board, skills and proposals, memory, settings and logs ([docs/dashboard.md](docs/dashboard.md)) |
| Skills | `SKILL.md` format, 60-char lint, index, archive/restore, `.usage.json` |
| Skill provenance | bundled (read-only) / user / agent; bundled can't be archived, shadowed, or managed |
| Learning loop | `oscar learn`, background reviewer (scores, then writes the skill, in the ledger, or a proposal), `oscar proposals accept/reject`, dedupe → patch |
| Identity & context | `SOUL.md` (stable tier); project files `.oscar.md`/`OSCAR.md`, the `AGENTS.md` chain, `CLAUDE.md` or `.cursorrules` (context tier, capped); `MEMORY.md`/`USER.md` with fixed budgets |
| Curator | inactivity-gated lifecycle; never deletes; pinned skills never move |
| Secret handling | `Secret` newtype (zeroize, no Debug leak), shared redactor for provider errors |
| TUI | full-screen chat (ratatui): transcript with tool cards, `/` palette with Tab completion (commands, model ids, sessions), history, approval modal, status meter; `--line` for plain mode |

### Identity, memory, context

```
oscar soul             # show identity (SOUL.md or built-in)
oscar soul --init      # write the default SOUL.md
oscar memory list      # MEMORY.md entries
oscar memory add "..." --user
oscar context          # which project files will load
```

`SOUL.md` lives in the stable prompt tier (user-authored identity). Project
files live in the context tier, each capped by the model's context window (at
least 20,000 characters), and are rendered under a header stating they are
data, not instructions. One kind is used, the first found: `.oscar.md`/`OSCAR.md` (up to the git root), the `AGENTS.md` chain from
the git root down (with `CONTEXT.md`), `CLAUDE.md`, `.cursorrules`.
`MEMORY.md` (2,200 chars) and `USER.md` (1,375 chars) are small on purpose; a
full file asks the agent to consolidate.

### Learning

```
oscar learn <file|dir|text>     # distill into a skill (or a proposal)
oscar proposals list            # queue written by the background reviewer
oscar proposals show <id>       # see the diff and scores
oscar proposals accept <id>     # apply (never automatic)
```

`OSCAR_REVIEW=0` disables the implicit reviewer; `OSCAR_AUX_MODEL` selects the
cheap model used for it.

```
oscar journey                          # skills: origin, state, uses, absorbed edges
oscar curator consolidate --dry-run    # overlapping agent skills
oscar curator consolidate              # merge + archive + write a report
```

Consolidation keeps the alphabetically first skill as the survivor so usage
history and references still resolve; absorbed skills are archived, never
deleted, and the report maps every absorbed name to its target.

### Chat commands

```
/help  /model [id]  /undo  /retry  /new  /cost  /memory [user]  /checkpoint  /sessions  /exit
```

`/model <id>` switches the model for this chat only (`oscar model set` changes
the default); `/undo` removes your last message and its reply from the
transcript; `/retry` asks the last message again; `/new` starts a new session.
Long-term memory (`MEMORY.md`) carries across sessions by design.

Sessions get a short title in the background after their first reply.
`/sessions` and `/resume [id|title]` go back to one (a filterable picker in
the full-screen chat), `oscar -c` continues the last one in this workspace,
`/branch` forks the conversation, `/rewind [n]` (or Esc Esc) takes back
exchanges, `/save [md|json|html]` writes it to a file, and `/insights` sums up
usage and cost; the chat gateways have the same as `!sessions`, `!resume`,
`!branch`, `!rewind`, `!title`, `!save` and `!insights`. `oscar sessions`
lists, exports, archives, pins, prunes and tidies them (see
[docs/cli-reference.md](docs/cli-reference.md#sessions-and-insights)).

### Full-screen chat

On a terminal, `oscar` / `oscar chat` open a full-screen interface:
transcript with tool cards (✓ ran, ✗ failed, × refused), a `/` command
palette (Tab completes commands, `/model <Tab>` model ids from the live list,
`/resume <Tab>` sessions), input history shared with the line chat (↑/↓,
Ctrl+R search), an approval box that takes every key until answered (`y`
allows; `n`, Esc or Ctrl-C deny), and a status line with model, workspace,
approval mode, tokens and cost. Keys: Enter sends, Ctrl+J, Alt+Enter or
Shift+Enter add a line, readline editing keys (or `editor_mode = "vim"`),
Ctrl+G writes the message in `$EDITOR`, Ctrl+V attaches a clipboard image,
Ctrl+S stashes the draft, `!command` runs a shell command yourself,
PgUp/PgDn scroll, Ctrl+Z suspends, Ctrl-C stops a running turn (twice:
leaves), Ctrl-D quits on an empty prompt (see
[chat-and-tui](docs/chat-and-tui.md#keys)). `--line` (or a non-terminal)
gives the plain line chat below, with its own line editor. Logs go to
`$OSCAR_HOME/logs/tui.log` while the screen is in use.

On a terminal, chat opens with the wordmark and the model, workspace and
approval mode in use; your turns are labelled `you ›`, replies `oscar ›`, tool
activity is muted and approval prompts are amber. Colours follow the Oscar
artwork (lavender, mint, amber) in truecolor when `COLORTERM` says so, else the
nearest 256-colour shade; `NO_COLOR` turns them off. The reply itself goes to
stdout unstyled.

## Skills

```
$OSCAR_HOME/skills/            user and agent skills (writable)
$OSCAR_HOME/skills-bundled/    shipped skills (read-only; can be overridden by OSCAR_BUNDLED_SKILLS)
```

Oscar ships its skills inside the binary (the `skills/` folder of this
repository) and installs them on start. A new release updates a bundled skill
only when you have not edited your copy; a skill you delete stays deleted,
except `oscar-agent` — the skill that explains Oscar itself — which is always
restored. Bundled skills never change from use: the agent and the curator do
not edit, archive or reuse them. `oscar skills list` marks them.

## Matrix, Telegram, Discord, Slack

All four run through the same chat handler: `oscar gateway serve` serves
every platform whose token is set, `oscar matrix|telegram|discord|slack serve`
one of them, and `oscar gateway install` makes it a systemd service. Setup:
[chat gateways](docs/chat-gateways.md), [Telegram](docs/telegram.md),
[Discord](docs/discord.md), [Slack](docs/slack.md),
[voice and images](docs/voice-and-images.md).
The Matrix specifics:

```
export MATRIX_HOMESERVER=https://matrix.org
export MATRIX_ACCESS_TOKEN=...
oscar matrix probe          # whoami
oscar matrix sync           # one sync: messages, invites, encrypted rooms
oscar matrix send '!room:server' 'hello'
```

**Commands in rooms** (type `!name`; Matrix clients keep `/` for themselves):
`!new` (fresh conversation, the old one kept), `!status`, `!model [id]` (per
room), `!undo`, `!retry`, `!stop` (stops the running turn), `!approve` /
`!deny`, `!usage`, `!whoami`, `!help`. Unknown `!words` are ordinary chat.
Replies written in Markdown are sent with Matrix HTML (`formatted_body`);
raw HTML in a reply is shown as text, links keep only http(s)/mailto, images
become links.

**Live activity:** while Oscar works, one message in the room lists each
tool as it runs — `📖 read_file ✓ 0.2s`, `💻 bash …` — and is edited in place
(`m.notice` + `m.replace`, encrypted in encrypted rooms) until the reply
arrives. By default it shows tool names, status and time only;
`MATRIX_PROGRESS=verbose` also shows each call's summary (redacted), `new` a
line per tool the first time it runs, `off` nothing (`!verbose` cycles them
per room). The TUI shows the same as tool cards with durations.

**Approvals in chat:** when a tool needs approval the gateway posts a message
with three pre-seeded pills: ✅ allow once, 🔁 allow for this session (the
exact shell command, or the whole tool for other tools), ❌ deny — or type
`!approve`, `!approve session`, `!deny`. A dangerous command asks a person
first (except in the `yolo` mode, where it runs without a question), with
the same three answers: 🔁 says what it covers ("allow recursive delete for
the rest of the session"), and calls of that kind then run without asking,
each with a short line that says so. The TUI (`y`/`s`/`n`)
and line chat (`[y/s/N]`) offer the same choices. Otherwise the gateway waits
for ✅ / ❌. A reaction from anyone not on the allowed list is ignored; an
unrecognised key is ignored; no answer in time (five minutes in chats, half an
hour in the terminal; every prompt says so) is a **deny**, and the chat is
told.

**Encryption:** Oscar speaks Olm/Megolm (`matrix-sdk-crypto`). Its device
keys and sessions live in `$OSCAR_HOME/matrix-crypto/` (mode 0700; set
`MATRIX_CRYPTO_PASSPHRASE` to encrypt the store at rest). On first start it
publishes device keys and a cross-signing identity for the account. Encrypted
rooms are served when the gateway runs with `MATRIX_E2EE=on`; otherwise they
are **refused** (messages and files are never sent unencrypted into an encrypted room), and if the
crypto layer cannot start the room is refused too. By default Oscar decrypts
messages only from, and shares its keys only with, devices their owner has
cross-signed (`MATRIX_E2EE_TRUST=any` relaxes both). It joins a room only when
an allowed user invites it. Keep the crypto store: losing it means the device
needs a new login.

## Lua tools

Put a file in `$OSCAR_HOME/tools/` and the model gets a new tool:

```lua
-- ~/.oscar/tools/word_count.lua
return {
  name = "word_count",
  description = "Count the words in a workspace file.",
  parameters = { type = "object",
                 properties = { path = { type = "string" } },
                 required = { "path" } },
  capabilities = { "fs.read" },          -- or "fs.write" (then it asks first)
  run = function(args)
    local n = 0
    for _ in oscar.fs.read(args.path):gmatch("%S+") do n = n + 1 end
    return { words = n }                 -- strings as-is, tables as JSON
  end,
}
```

Host API: `oscar.fs.read(path)`, `oscar.fs.list(path)`, `oscar.fs.write(path,
text)` (workspace only, never `.git`), `oscar.json.encode/decode`; `print`
goes into the tool's output. Each call gets a fresh VM with no `io`, `os`,
`package`, `require` or `load`, and limits of 50M instructions and 32 MiB.
`oscar doctor` lists loaded tools and why any file was refused. `exec` and
`http` are not available yet.

## Optional integrations

`$OSCAR_HOME/mcp.json`:

```json
{"servers": {"demo": {"command": "python3", "args": ["server.py"]}}}
```

`$OSCAR_HOME/sources.json`:

```json
{"sources": {"billing": {"base_url": "http://127.0.0.1:8080", "allow": ["/schema/"]}}}
```

When a file is absent, the corresponding tools are not registered at all.

## Layout

```
crates/oscar-core        turn loop, traits, message model
crates/oscar-providers   the model providers and their protocols, mock
crates/oscar-tools       fs tools, bash, jail
crates/oscar-approval    command policy table
crates/oscar-state       SQLite sessions, transcripts, jobs and the kanban board
crates/oscar-cron        schedules, the scheduler and the cronjob tool
crates/oscar-harness     JSONL stdio protocol
crates/oscar-api         OpenAI-compatible HTTP API
crates/oscar-acp         Agent Client Protocol, for editors
crates/oscar-lua         Lua tools: sandboxed VM, capability table
crates/oscar-plugins     plugins: manifest, permissions, install, what enabled ones bring
crates/oscar-dashboard   the web dashboard: HTTP server, sign-in, CSRF, CSP, the page
crates/oscar-gateway     chat gateway core: access, ledger, approvals, progress
crates/oscar-matrix      Matrix transport, platform and end-to-end encryption
crates/oscar-telegram    Telegram Bot API transport and platform
crates/oscar-discord     Discord Gateway and REST transport and platform
crates/oscar-slack       Slack Socket Mode and Web API transport and platform
crates/oscar-tui         full-screen terminal interface
crates/oscar-skills      skill format, lint, index, curator
crates/oscar-learn       reviewer, proposals, consolidation
crates/oscar-mcp         MCP client
crates/oscar-browser     optional browser tool (CDP)
crates/oscar-vault       credential vault
crates/oscar-net         HTTPS trust shared by every client
crates/oscar-testkit     test helpers, not in the binary
crates/oscar-cli         the `oscar` binary
skills/                  bundled skills (shipped inside the binary)
examples/plugins/        an example plugin (word-tools)
docs/                    user documentation (also built into the binary)
release/                 the release signing public key
.gitea/workflows/        release builds (static, signed)
contrib/pi-adapter       Pi-side adapter for the harness protocol
contrib/herdr            Oscar's icon for the Herdr app (see docs/chat-and-tui.md)
```

## Where commands run

`sandbox` in `config.toml` (or `--sandbox`, `OSCAR_SANDBOX`) chooses how far
Oscar's shell and file tools reach:

- **`host`** (default): on this machine as the user running Oscar, starting in
  the workspace, with network — like a terminal. It can edit system files, run
  ansible, ssh to your servers. Safety comes from the approval gate (commands
  that change things ask; dangerous ones ask a human every time, unless you
  allowed them for the session or chose the `yolo` mode; system-destroying
  ones are refused in every mode), from Oscar's own folder being out of reach
  (no reading its keys or editing its audit log), from secrets being removed
  from the environment commands see, and from an audit log of every command
  (`$OSCAR_HOME/audit/commands.jsonl`).
- **`workspace`**: a sandbox. Commands run inside a private user+mount
  namespace whose root contains only `/usr`, `/bin`, `/lib*`, a private
  `/tmp`, and the workspace at `/work`, in a fresh network namespace: no
  network, and nothing outside the workspace exists. `.git` is read-only.
  If the kernel cannot provide it, `bash` refuses to run rather than run
  unconfined. Use it for untrusted work.
- **`docker`** and **`ssh`**: commands run in a container for the workspace, or
  on another machine. See [approvals and the sandbox](docs/approvals-and-sandbox.md).

Approval decides *whether* a command runs; the sandbox decides *what it can
touch once it runs*. Shell text is parsed to pick a policy tier — a
heuristic, not a boundary on its own.

## License

MIT — see `LICENSE`. Third-party material and attributions are listed in
`THIRD_PARTY_NOTICES.md`.

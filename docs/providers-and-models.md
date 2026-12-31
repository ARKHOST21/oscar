# Providers and models

Oscar talks to one provider at a time (plus an optional chain of fallbacks).
Choose it with `oscar setup` or `oscar model`, or set `provider`, `model` and
the provider's key yourself. With no provider configured, Oscar picks one
from the keys it finds (see [Auto-detection](#auto-detection)); with no key
either, it asks you to run setup.

## Auto-detection
When neither `--provider`, `OSCAR_PROVIDER` nor `provider` in `config.toml`
names a provider (or `provider = "auto"`), Oscar takes the first of these
whose key is in the environment or in `credentials.env`, or that you are
signed in to:

`openrouter`, `anthropic`, `openai-compatible`, `openai-codex`,
`opencode-go`, `gemini`, `deepseek`, `xai`, `zai`, `kimi-coding`, `minimax`,
`alibaba`, `nebius-token-factory`, `fireworks`, `deepinfra`, `huggingface`,
`nvidia`, `opencode-zen`, `ai-gateway`, `kilocode`, `novita`, `gmi`,
`ollama-cloud`.

(`OPENAI_BASE_URL` or `OPENAI_API_KEY` in the environment still mean
`openai-compatible`, before this list.) Without a `model`, the provider's
first suggested model is used. The welcome line of the chats and `oscar
doctor` say which provider was picked and why ("auto-detected:
OPENROUTER_API_KEY is set"); set `provider` to choose for good.

## Where a provider's settings come from
Each provider has a row below with the variable that holds its key and the
variable that overrides its base URL. For every setting, a flag beats the
environment, which beats `config.toml`:

- provider: `--provider` > `OSCAR_PROVIDER` > `provider` in `config.toml`;
- model: `--model` > `OSCAR_MODEL` > `model` in `config.toml`;
- base URL: `--base-url` > the provider's `*_BASE_URL` > `base_url` in
  `config.toml` > the default in the table;
- key: the provider's key variable in the environment, then in
  `$OSCAR_HOME/credentials.env` (mode 0600; `oscar setup` writes it).

The file's model and base URL belong to the file's provider: if the
environment switches provider, they no longer apply. Aliases work wherever
an id does (`or` for `openrouter`, `claude` for `anthropic`, `glm` for `zai`,
`chatgpt` or `codex` for `openai-codex`, `nebius` or `tokenfactory` for
`nebius-token-factory`, `ollama` for `custom`…); `oscar setup` lists them.
A [custom provider](#named-custom-providers) you name in `config.toml` works
wherever an id does too. `oscar model` and `oscar doctor` show each setting
and where it came from — never a key.

A model can be named together with its provider anywhere a model is asked
for: `-m openrouter:anthropic/claude-sonnet-5`, `/model mylab:qwen3-coder`,
the fallback list, helper routing and the side-task models. The part before
the first colon counts as a provider only when it is one, so `qwen3:8b`
stays a model id. A [model alias](#model-aliases) works in all of these
places as well.

## The providers
The API column is the protocol Oscar speaks to it: OpenAI chat completions
(`chat`), Anthropic messages (`anthropic`), the OpenAI Responses API
(`responses`) or Bedrock Converse (`converse`). "Per model" means Oscar picks
the protocol for each model (see [Routing](#routing)).

### Sign in (no API key)

| Provider id | Name | Credential | Default base URL (override) | API |
|---|---|---|---|---|
| `openai-codex` | ChatGPT / Codex subscription | `oscar auth login openai-codex` | `https://chatgpt.com/backend-api/codex` (`OPENAI_CODEX_BASE_URL`) | responses |
| `qwen-oauth` | Qwen (Qwen Code sign-in) | `oscar auth login qwen-oauth`, or `QWEN_API_KEY` | `https://portal.qwen.ai/v1` (`QWEN_BASE_URL`) | chat |
| `minimax-oauth` | MiniMax (sign-in) | `oscar auth login minimax-oauth` | `https://api.minimax.io/anthropic` (`MINIMAX_OAUTH_BASE_URL`) | anthropic |
| `claude-code` | Claude Code (your Claude subscription) | your own sign-in inside Claude Code (`claude`), or what the environment or your Claude Code settings set for it (an API key, a key helper, Bedrock, Vertex) | the program `claude` (`OSCAR_CLAUDE_CODE`) | [Claude Code](#claude-code-your-claude-subscription) |

### Model APIs

| Provider id | Name | Key variable(s) | Default base URL (override) | API |
|---|---|---|---|---|
| `openai-compatible` | OpenAI, or any OpenAI-compatible server | `OPENAI_API_KEY` | `https://api.openai.com/v1` (`OPENAI_BASE_URL`) | chat |
| `anthropic` | Anthropic | `ANTHROPIC_API_KEY` | `https://api.anthropic.com` (`ANTHROPIC_BASE_URL`) | anthropic |
| `deepseek` | DeepSeek | `DEEPSEEK_API_KEY` | `https://api.deepseek.com/v1` (`DEEPSEEK_BASE_URL`) | chat |
| `xai` | xAI | `XAI_API_KEY` | `https://api.x.ai/v1` (`XAI_BASE_URL`) | responses |
| `gemini` | Google AI Studio (Gemini) | `GOOGLE_API_KEY`, `GEMINI_API_KEY` | `https://generativelanguage.googleapis.com/v1beta/openai` (`GEMINI_BASE_URL`) | chat |
| `zai` | Z.AI (GLM) | `GLM_API_KEY`, `ZAI_API_KEY`, `Z_AI_API_KEY` | `https://api.z.ai/api/paas/v4` (`GLM_BASE_URL`) | chat |
| `kimi-coding` | Kimi / Moonshot | `KIMI_API_KEY`, `KIMI_CODING_API_KEY` | `https://api.moonshot.ai/v1` (`KIMI_BASE_URL`) | chat |
| `kimi-coding-cn` | Kimi / Moonshot (China) | `KIMI_CN_API_KEY` | `https://api.moonshot.cn/v1` (`KIMI_CN_BASE_URL`) | chat |
| `minimax` | MiniMax | `MINIMAX_API_KEY` | `https://api.minimax.io/anthropic` (`MINIMAX_BASE_URL`) | anthropic |
| `minimax-cn` | MiniMax (China) | `MINIMAX_CN_API_KEY` | `https://api.minimaxi.com/anthropic` (`MINIMAX_CN_BASE_URL`) | anthropic |
| `alibaba` | Qwen Cloud (Alibaba DashScope) | `DASHSCOPE_API_KEY` | `https://dashscope-intl.aliyuncs.com/compatible-mode/v1` (`DASHSCOPE_BASE_URL`) | chat |
| `alibaba-cn` | Alibaba DashScope (China) | `DASHSCOPE_API_KEY` | `https://dashscope.aliyuncs.com/compatible-mode/v1` (`DASHSCOPE_CN_BASE_URL`) | chat |
| `alibaba-coding-plan` | Alibaba Cloud (Coding Plan) | `ALIBABA_CODING_PLAN_API_KEY`, `DASHSCOPE_API_KEY` | `https://coding-intl.dashscope.aliyuncs.com/v1` (`ALIBABA_CODING_PLAN_BASE_URL`) | chat |
| `alibaba-coding-plan-cn` | Alibaba Cloud (Coding Plan, China) | `ALIBABA_CODING_PLAN_CN_API_KEY`, `ALIBABA_CODING_PLAN_API_KEY`, `DASHSCOPE_API_KEY` | `https://coding.dashscope.aliyuncs.com/v1` (`ALIBABA_CODING_PLAN_CN_BASE_URL`) | chat |
| `alibaba-token-plan` | Alibaba Cloud (Token Plan) | `ALIBABA_TOKEN_PLAN_API_KEY` | `https://token-plan.ap-southeast-1.maas.aliyuncs.com/compatible-mode/v1` (`ALIBABA_TOKEN_PLAN_BASE_URL`) | chat |
| `alibaba-token-plan-cn` | Alibaba Cloud (Token Plan, China) | `ALIBABA_TOKEN_PLAN_CN_API_KEY`, `ALIBABA_TOKEN_PLAN_API_KEY` | `https://token-plan.cn-beijing.maas.aliyuncs.com/compatible-mode/v1` (`ALIBABA_TOKEN_PLAN_CN_BASE_URL`) | chat |
| `xiaomi` | Xiaomi MiMo | `XIAOMI_API_KEY` | `https://api.xiaomimimo.com/v1` (`XIAOMI_BASE_URL`) | chat |
| `stepfun` | StepFun Step Plan | `STEPFUN_API_KEY` | `https://api.stepfun.ai/step_plan/v1` (`STEPFUN_BASE_URL`) | chat |
| `arcee` | Arcee AI | `ARCEEAI_API_KEY` | `https://api.arcee.ai/api/v1` (`ARCEE_BASE_URL`) | chat |
| `upstage` | Upstage Solar | `UPSTAGE_API_KEY` | `https://api.upstage.ai/v1` (`UPSTAGE_BASE_URL`) | chat |
| `meta-ai` | Meta Model API | `MODEL_API_KEY`, `META_API_KEY`, `META_MODEL_API_KEY` | `https://api.meta.ai/v1` (`META_BASE_URL`) | responses |
| `nvidia` | NVIDIA NIM | `NVIDIA_API_KEY` | `https://integrate.api.nvidia.com/v1` (`NVIDIA_BASE_URL`) | chat |
| `tencent-tokenhub` | Tencent TokenHub | `TOKENHUB_API_KEY` | `https://tokenhub.tencentmaas.com/v1` (`TOKENHUB_BASE_URL`) | chat |
| `tencent-tokenplan` | Tencent TokenPlan | `TOKENPLAN_API_KEY` | `https://api.lkeap.cloud.tencent.com/plan/anthropic` (`TOKENPLAN_BASE_URL`) | anthropic |

When several key variables are listed, the first one set is used. A Kimi
Code key (`sk-kimi-…`) in `KIMI_API_KEY` is sent to Kimi Code's own
endpoint, `https://api.kimi.com/coding`.

### Aggregators and gateways

| Provider id | Name | Key variable(s) | Default base URL (override) | API |
|---|---|---|---|---|
| `opencode-go` | OpenCode Go | `OPENCODE_GO_API_KEY` | `https://opencode.ai/zen/go/v1` (`OPENCODE_GO_BASE_URL`) | per model |
| `openrouter` | OpenRouter | `OPENROUTER_API_KEY` | `https://openrouter.ai/api/v1` (`OPENROUTER_BASE_URL`) | chat |
| `opencode-zen` | OpenCode Zen | `OPENCODE_ZEN_API_KEY` | `https://opencode.ai/zen/v1` (`OPENCODE_ZEN_BASE_URL`) | per model |
| `ai-gateway` | Vercel AI Gateway | `AI_GATEWAY_API_KEY` | `https://ai-gateway.vercel.sh/v1` (`AI_GATEWAY_BASE_URL`) | chat |
| `kilocode` | Kilo Code | `KILOCODE_API_KEY` | `https://api.kilo.ai/api/gateway` (`KILOCODE_BASE_URL`) | chat |
| `fireworks` | Fireworks AI | `FIREWORKS_API_KEY` | `https://api.fireworks.ai/inference/v1` (`FIREWORKS_BASE_URL`) | chat |
| `deepinfra` | DeepInfra | `DEEPINFRA_API_KEY` | `https://api.deepinfra.com/v1/openai` (`DEEPINFRA_BASE_URL`) | chat |
| `novita` | NovitaAI | `NOVITA_API_KEY` | `https://api.novita.ai/openai/v1` (`NOVITA_BASE_URL`) | chat |
| `huggingface` | Hugging Face | `HF_TOKEN` | `https://router.huggingface.co/v1` (`HF_BASE_URL`) | chat |
| `nebius-token-factory` | Nebius Token Factory | `NEBIUS_API_KEY`, `NEBIUS_TOKEN_FACTORY_API_KEY` | `https://api.tokenfactory.nebius.com/v1` (`NEBIUS_BASE_URL`) | chat |
| `gmi` | GMI Cloud | `GMI_API_KEY` | `https://api.gmi-serving.com/v1` (`GMI_BASE_URL`) | chat |
| `ollama-cloud` | Ollama Cloud | `OLLAMA_API_KEY` | `https://ollama.com/v1` (`OLLAMA_BASE_URL`) | chat |
| `commandcode` | CommandCode | `COMMANDCODE_API_KEY` | `https://api.commandcode.ai/provider/v1` (`COMMANDCODE_BASE_URL`) | chat |
| `commandcode-anthropic` | CommandCode (Anthropic) | `COMMANDCODE_API_KEY` | `https://api.commandcode.ai/provider/v1` (`COMMANDCODE_ANTHROPIC_BASE_URL`) | anthropic |
| `router` | Ramp Router | `RAMP_ROUTER_API_KEY`, `ROUTER_API_KEY` | `https://api.router.com/v1` (`RAMP_ROUTER_BASE_URL`) | responses |
| `actual` | Actual Computer | `ACTUAL_API_KEY` (none on a local daemon) | `https://api.actual.inc/v1` (`ACTUAL_BASE_URL`) | chat |

### Clouds

| Provider id | Name | Credential | Default base URL (override) | API |
|---|---|---|---|---|
| `azure-foundry` | Azure AI Foundry | `AZURE_FOUNDRY_API_KEY` | none: set yours (`AZURE_FOUNDRY_BASE_URL`) | per model |
| `bedrock` | AWS Bedrock | AWS credentials, or a Bedrock API key in `AWS_BEARER_TOKEN_BEDROCK` | `https://bedrock-runtime.us-east-1.amazonaws.com` (`BEDROCK_BASE_URL`) | converse |
| `vertex` | Google Vertex AI | a service account, or application-default credentials | built from project and region (`VERTEX_BASE_URL`) | chat |

### Local and custom endpoints

| Provider id | Name | Key variable | Default base URL (override) | API |
|---|---|---|---|---|
| `lmstudio` | LM Studio | `LM_API_KEY` (optional) | `http://127.0.0.1:1234/v1` (`LM_BASE_URL`) | chat |
| `custom` | Ollama, vLLM, llama.cpp or any OpenAI-compatible server | `CUSTOM_API_KEY` (optional) | none: set yours (`CUSTOM_BASE_URL`) | chat |

## Signing in instead of a key
Three providers use your account rather than an API key (and
[Claude Code](#claude-code-your-claude-subscription) uses your own Claude
Code's sign-in):

```bash
oscar auth login openai-codex          # device code (default)
oscar auth login openai-codex --browser          # browser sign-in, redirects to localhost:1455
oscar auth login openai-codex --import-codex-cli # copy the Codex CLI's login (only read)
oscar auth login qwen-oauth            # uses the Qwen Code CLI's login (`qwen` must be signed in)
oscar auth login minimax-oauth [--region global|cn]
oscar auth status                      # who is signed in, and whether tokens renew
oscar auth logout <provider>
```

`--no-browser` prints the sign-in address instead of opening a browser;
`--timeout <seconds>` (default 600) bounds the wait. Tokens are kept in
`$OSCAR_HOME/auth/<provider>.json` (owner-only) and renewed shortly before
they expire; a request the provider refuses with HTTP 401 renews the token
once and is sent again. `oscar setup` offers the same sign-in. `qwen-oauth`
also takes a plain key in `QWEN_API_KEY`.

The `anthropic` provider is API-key only, on purpose: it uses
`ANTHROPIC_API_KEY`, never signs in with a Claude subscription and never
reads subscription tokens such as `CLAUDE_CODE_OAUTH_TOKEN`. A Claude
subscription is used through your own Claude Code instead
([Claude Code](#claude-code-your-claude-subscription)).

### Context windows on the ChatGPT plan

The ChatGPT plan holds a model to a smaller window than OpenAI's API gives
the same model: 272,000 tokens for most, 500,000 for GPT-6.1 and GPT-6.2
Sol. Oscar reads each model's window from your account's model list and
compresses before it. For some models the list also names a larger window
the plan accepts (872,000 tokens or more); `codex_context = "extended"`
uses it, up to 900,000 tokens, for every model on the plan, or for one model
in its own `[models."openai-codex:<model>"]` table. A larger window keeps
more of the conversation word for word, but every request sends all of it,
so it uses up the plan's limits faster. `oscar doctor` shows the window in
use and the larger one, and the model picker shows both
(`272k window · 900k extended`). When the account's list cannot be read,
Oscar uses the plan's usual windows. Models whose names end in `-900k` in
another agent's settings are imported without the ending, with
`codex_context = "extended"`.

## Claude Code (your Claude subscription)
With `claude-code`, the model is your own Claude Code: the `claude` program,
signed in with your own Claude subscription (Pro, Max, Ultra) through
Anthropic's own sign-in. Oscar never sees, stores or forwards that sign-in,
and does not present itself as Claude Code: it runs the real, unmodified
program. [Anthropic's terms](https://code.claude.com/docs/en/legal-and-compliance)
do not prevent an end user from signing in to that program with their own
subscription. Oscar is not made, endorsed or approved by Anthropic, and
those terms can change.

```bash
claude                                # once: sign in with /login (Anthropic's sign-in)
oscar model set claude-code:sonnet    # or opus, haiku, fable; /model and !model switch
oscar doctor                          # program, sign-in, window
```

**Claude Code's other ways of signing in work too.** Oscar does not
restrict how Claude Code authenticates (Anthropic's terms for products
that run Claude Code ask for that): what the environment Oscar runs in
sets for Claude Code reaches it as it is, so does the sign-in part of your
own Claude Code settings (further down), and Claude Code picks among them
in its own order, exactly as when you run `claude` yourself there.

| In the environment | Claude Code signs in with |
|---|---|
| nothing of these | its own sign-in (`/login`): your Claude subscription |
| `ANTHROPIC_API_KEY` | the Claude API, billed per token |
| `ANTHROPIC_AUTH_TOKEN` (with `ANTHROPIC_BASE_URL`, `ANTHROPIC_CUSTOM_HEADERS`) | a bearer token, for an LLM gateway or proxy |
| `CLAUDE_CODE_USE_GATEWAY=1` with `ANTHROPIC_BASE_URL` and `ANTHROPIC_AUTH_TOKEN` (or `CLAUDE_CODE_GATEWAY_TOKEN_FILE_DESCRIPTOR`) | a cloud gateway (without the address and a token Claude Code ignores the switch) |
| `CLAUDE_CODE_USE_BEDROCK=1` | Amazon Bedrock; your `AWS_*` variables pass with it |
| `CLAUDE_CODE_USE_MANTLE=1` | Amazon Bedrock's Mantle endpoint; your `AWS_*` variables pass with it |
| `CLAUDE_CODE_USE_VERTEX=1` | Google Vertex AI; `GOOGLE_APPLICATION_CREDENTIALS`, `GOOGLE_CLOUD_PROJECT`, `CLOUD_ML_REGION`, `VERTEX_REGION_*`, `CLOUDSDK_*` and the metadata server's address (`GCE_METADATA_HOST` and the like) pass with it |
| `CLAUDE_CODE_USE_FOUNDRY=1` | Microsoft Foundry; `AZURE_CLIENT_ID`, `AZURE_TENANT_ID`, `AZURE_CLIENT_SECRET` and the other Entra ID variables pass with it |
| `CLAUDE_CODE_USE_ANTHROPIC_AWS=1` | Claude Platform on AWS (`ANTHROPIC_AWS_WORKSPACE_ID`, `ANTHROPIC_AWS_API_KEY` or AWS credentials); your `AWS_*` variables pass with it |
| `CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD=1` | Claude Platform on Google Cloud (`ANTHROPIC_GOOGLE_CLOUD_PROJECT`, `_LOCATION`, `_WORKSPACE_ID`); the Google variables pass with it as for Vertex AI |
| `CLAUDE_CODE_OAUTH_TOKEN` | your subscription, through a token from `claude setup-token` |
| `CLAUDE_CODE_OAUTH_TOKEN_FILE_DESCRIPTOR=<n>`, `CLAUDE_CODE_API_KEY_FILE_DESCRIPTOR=<n>` | the same token, or an API key, read from file descriptor `<n>` (see below) |
| `ANTHROPIC_PROFILE=<name>` | a profile of Anthropic's command-line tools (`~/.config/anthropic`, or `ANTHROPIC_CONFIG_DIR`) |
| `ANTHROPIC_FEDERATION_RULE_ID` with `ANTHROPIC_ORGANIZATION_ID` | workload identity federation (the identity token from `ANTHROPIC_IDENTITY_TOKEN` or `ANTHROPIC_IDENTITY_TOKEN_FILE`) |

Every other `ANTHROPIC_*` variable passes as well (the model names a cloud
needs, `ANTHROPIC_DEFAULT_SONNET_MODEL` and the like; `ANTHROPIC_VERTEX_PROJECT_ID`;
`ANTHROPIC_FOUNDRY_API_KEY`; a cloud's workspace; an identity token for
workload federation), and so do the switches that skip a cloud's own
sign-in (`CLAUDE_CODE_SKIP_BEDROCK_AUTH`, `CLAUDE_CODE_SKIP_MANTLE_AUTH`,
`CLAUDE_CODE_SKIP_VERTEX_AUTH`, `CLAUDE_CODE_SKIP_FOUNDRY_AUTH`,
`CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH`,
`CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH`) and a client
certificate (`CLAUDE_CODE_CLIENT_CERT`, `CLAUDE_CODE_CLIENT_KEY`,
`CLAUDE_CODE_CLIENT_KEY_PASSPHRASE`). `oscar doctor` says which sign-in is
in play, by the variable's name, and when it is not your subscription the
chats, `oscar run` on a terminal and a gateway say so once as they start
("claude-code: Claude Code signs in with the Claude API, with
ANTHROPIC_API_KEY from the environment here, not your Claude
subscription"); a chat that starts on another model says it when `/model`
(`!model` in a gateway's chat) switches it to Claude Code. Oscar never
reads, stores or shows the value. When several switches are on, Claude
Code picks in its own order (the gateway, Bedrock, Foundry, Claude
Platform on AWS, on Google Cloud, Mantle, Vertex AI), and Oscar names the
one it picks; after the clouds come a bearer token, a key, a key helper, a
subscription token, a profile or federation, and last Claude Code's own
`/login`. These are the methods of Claude Code 2.1.323.

An organisation's own OAuth address and client (`CLAUDE_CODE_CUSTOM_OAUTH_URL`,
`CLAUDE_CODE_OAUTH_CLIENT_ID`) pass too: that is still Claude Code's
`/login`. A token or key on a file descriptor works when the descriptor is
open (and not close-on-exec) in the process that starts Oscar. Oscar never
opens, reads or closes it: as it starts it marks the descriptor so that
nothing it runs inherits it (a tool's shell command, an MCP server, a
hook), and only the `claude` it starts gets it back. Only a descriptor
Oscar was started with counts, and only a pipe, a socket or a regular
file: a variable left over from another session, whose number names
nothing open, is ignored. Claude Code reads a
regular file from its start each time; a pipe or socket gives its token
once, to the first `claude` only, so with those only one conversation
signs in. The variables Claude's desktop apps use to
hand their own sign-in to the Claude Code they start
(`CLAUDE_CODE_PROVIDER_MANAGED_BY_HOST`, `CLAUDE_CODE_HOST_AUTH_ENV_VAR`,
`CLAUDE_CODE_HOST_CREDS_FILE`) are not passed: under Oscar there is no
such app to answer.

`oscar doctor` reads the environment it is run in, and says so: a gateway
or a service started elsewhere goes by its own environment. What a
session's turns were billed to is kept with the session when Claude Code
runs them (the sign-in's name, such as "ANTHROPIC_API_KEY from the
environment"; never a value), so `oscar usage` and `/usage` tell it the
same from any shell: "included in your Claude plan" for the subscription,
"Claude Code signed in with … for this session, not your Claude plan"
otherwise. A session from before this was recorded says that it is
unknown which of the two paid.

Two things to know:

- **The environment, not `credentials.env`.** Oscar reads
  `credentials.env` itself and never puts it into its environment, so a key
  kept there is Oscar's alone: an `ANTHROPIC_API_KEY` saved for Oscar's own
  `anthropic` provider does not reach Claude Code, and a run on your
  subscription stays on your subscription. To have Claude Code use a key,
  set it where Claude Code itself would find it: in the shell you start
  Oscar from, in the environment of the gateway's service (`oscar gateway
  install --env-file <file>`, or `Environment=` in the unit), or with
  `docker run -e`. To keep using the subscription while a key is exported
  for other tools, unset it for Oscar (`env -u ANTHROPIC_API_KEY oscar
  …`). A value written as one of Oscar's secret-manager references
  (`op://…`, `cmd:…`) is not passed: Claude Code could not use it.
- **Unattended use suits an API key.** A subscription's limits assume
  ordinary individual use. Where nobody is at the keyboard (a chat gateway
  that runs all day, scheduled jobs, `oscar run` from a script or cron),
  set `ANTHROPIC_API_KEY` (or Bedrock or Vertex) in that environment
  instead; the gateway says so once when it starts on a subscription, `oscar
  run` without a terminal says so on standard error, and `oscar doctor`
  under "sign-in".

**The sign-in in your Claude Code settings applies too.** Oscar does not
load your Claude Code settings (no hooks, permissions, plugins, MCP
servers or model of yours run here), but the sign-in you set up there is
not left behind. From `~/.claude/settings.json` (or `settings.json` in
`CLAUDE_CONFIG_DIR`, when that is an absolute path; a relative one is not
read) Oscar takes these, and only these, and hands them to Claude Code as
they are written:

| In your Claude Code settings | What it does |
|---|---|
| `apiKeyHelper` | a command that prints the API key; Claude Code runs it |
| `awsAuthRefresh`, `awsCredentialExport` | commands that renew or print AWS credentials, for Bedrock |
| `gcpAuthRefresh` | a command that renews Google credentials, for Vertex AI |
| `env` | of the block: the sign-in variables of the table above (a cloud's credentials only with its switch, which the block itself may set) and the proxy and certificate ones; a number or `true`/`false` counts as Claude Code reads it (`"CLAUDE_CODE_USE_BEDROCK": 1` switches Bedrock on) |

They go to Claude Code in a file of its own (`--settings`, mode 0600 in
the conversation's private folder in Oscar's home, see "Private" below),
so no value is ever on a command line, and a tool call that reads the
file is refused. Claude Code reads that file once, when it starts, so Oscar deletes
it as soon as Claude Code has started (a key helper named in it still
runs each time Claude Code needs a key); what a stopped run could leave
goes with the private folder when Oscar exits, also while a turn is still
running. Oscar does not show, log or keep the values: when Claude Code
stops with an error, the helper commands, the keys, tokens and headers of
the sign-in and anything shaped like a key are masked in what Oscar quotes
of it. `oscar doctor` names the setting in play ("the apiKeyHelper in
Claude Code's settings.json"), nothing more. Since these settings decide
which command runs and where Claude Code's traffic goes, Oscar's own tools
never write `~/.claude/settings.json` and a command that reads it asks
you first (see [approvals](approvals-and-sandbox.md)). Everything else in the file stays out, as
before. Admin-managed settings (`managed-settings.json`) need nothing from
Oscar: Claude Code reads those itself, always. A `.claude/settings.json`
in the workspace is not read: a repository does not choose how you sign
in.

A helper runs inside Claude Code, so it starts with the environment
Claude Code gets from Oscar (`HOME`, `PATH`, the sign-in variables), not
with the rest of yours. When a helper needs a variable of its own
(`VAULT_ADDR`, `OP_SERVICE_ACCOUNT_TOKEN`), name it in
`OSCAR_CLAUDE_CODE_ENV` in the environment Oscar runs in (names, with
commas or blanks between them), and it passes too: to Claude Code from
the environment, and from the settings' `env` block.

How it works: Oscar starts `claude` in print mode (stream-json in and out)
with Claude Code's own tools switched off, no settings, hooks, plugins or
slash commands, no saved Claude Code sessions, and one MCP server: Oscar
itself, over a Unix socket in a private folder. When Claude calls a tool,
the call is held and goes to Oscar's loop like any model's: **Oscar's
approval gate, sandbox, workspace guard and redaction apply as with every
other provider**, and the result goes back to Claude. Memory, skills,
steering (`/steer`, a message mid-turn), `/stop`, redirects, pictures,
helpers (`task`), scheduled jobs, compaction and the chat gateways work as
with any model.

- **One process per conversation**, which keeps Claude's context between
  turns. It ends after an hour without use (a tool still at work counts as
  use for up to an hour), and when Oscar exits. While the machine is short
  of memory, one nobody writes to ends after 15 minutes; a helper's ends
  two minutes after its last step. A model switch, a compaction or a
  resumed session starts a new one with the conversation so far as a
  transcript.
- **Private:** the system prompt is passed in a file (mode 0600, in a 0700
  folder) and deleted as soon as Claude Code has read it, so it never shows
  in the process list or stays on disk. That folder is the conversation's
  own in Oscar's home (`$OSCAR_HOME/run/claude-code/<pid>-<random>`, with
  the MCP settings and, until they are read, the sign-in settings beside
  the prompt). Every file in `run/claude-code/` is Oscar's own to the
  approval gate, like its keys: a tool call that reads, writes or deletes
  one is refused, by the shell and by the file tools (their names can be
  listed, like any names; see
  [approvals](approvals-and-sandbox.md#secret-stores-reading-keys-always-asks)),
  where a folder among the temporary files (up to 0.1.33) was read by
  any search of `/tmp`. `run` and `run/claude-code` are used only as
  folders of your own that nobody else can enter. Each is looked at
  before anything is made in it, `run` first, and made by itself where it
  is missing; one that is open to others is closed (mode 0700); with a
  symbolic link or a file in their place, or a folder of another user's,
  the conversation does not start and says where and why, and nothing is
  made or written, there or through the link. Claude Code itself runs in
  a second private folder, which is among the temporary files
  (`oscar-claude-code-<pid>-<random>`) and holds nothing but the socket
  and an empty lock file.
  Both go when the conversation ends and when Oscar exits; what an Oscar
  that was killed left behind goes when Oscar next starts, and when the
  next conversation does: in both places, every folder whose lock nobody
  holds, however lately it was in use and whatever process has its
  number now (a folder of 0.1.33 among the temporary files has no lock,
  and goes when its process is gone). The environment `claude` starts
  with is built, not inherited: where it lives (`HOME`, `PATH`,
  `CLAUDE_CONFIG_DIR`), the proxy and certificate settings, its own
  sign-in variables listed above, and what `OSCAR_CLAUDE_CODE_ENV` names.
  Nothing else of yours reaches it: no
  other provider's key, no chat token, nothing from `credentials.env`,
  and a cloud's credentials only while that cloud is switched on for
  Claude Code.
- **For your own use only.** Anthropic's plans are for individual use: in
  the chat gateways it answers only you (the platform's admins,
  `<PLATFORM>_ADMINS`, or the only allowed user when there is one); anyone
  else is told it runs on its owner's subscription. With several allowed
  users and no admins it asks you to set `<PLATFORM>_ADMINS`. `oscar api
  serve`, which can serve other programs and people, refuses it, and
  never uses it for anything: not as the served model or one a client
  names, and not as a fallback, a side task's model (`compression_model`,
  `title_model`, `approval_model`, `vision_model`, `aux_model`), a
  helper's (`helper_model`) or a mixture's reference either. Such a
  setting is left out there with one warning in the server's log, and
  what it was for goes on as with any model that cannot be used: the
  conversation's own model writes the summary, smart approvals have no
  judge (so a person decides, and with nobody there the call is
  refused), a helper asked for on it is refused with the reason. Both
  hold whichever way Claude Code signs in, with an API key too. An editor
  over ACP (`oscar acp`) is started by your own editor, on your machine,
  for you: Claude Code works there as in the terminal chats.
- **Plan limits, not prices.** On your subscription, costs show no
  per-token price; your plan's usage limits apply. A reached limit is not
  retried (it resets in hours): with a [fallback](#fallback-providers)
  set, the next model takes over. With an API key or a cloud from the
  environment the use is billed there; Oscar shows the tokens and, having
  no price for Claude Code's model names, "cost unknown".
- **Models:** `sonnet`, `opus`, `haiku`, `fable` (Claude Code's aliases for
  the current models) or a full id; `reasoning_effort` becomes Claude
  Code's `--effort`. `OSCAR_CLAUDE_CODE` names the program when it is not
  `claude` on `PATH`.
- **Delegating to Claude Code is separate.** Chatting with another model
  and handing coding work to Claude Code with `claude -p` (the
  `claude-code` skill) works as before and is not affected.

**An OpenRouter key from your browser.** `oscar auth login openrouter` (or
`oscar auth keys add openrouter --oauth`) uses OpenRouter's documented PKCE
flow: you sign in at openrouter.ai, the browser comes back to a short-lived
address on this machine, and the code it carries is exchanged for an API key
that belongs to you (revoke it any time at openrouter.ai/keys). The key goes
to `credentials.env` as `OPENROUTER_API_KEY`, or the next free pool slot
(`OPENROUTER_API_KEY_2` …) when there is one already. On a machine without a
browser, open the printed address anywhere and paste the address the browser
ends on (or the code the page shows) back into the terminal.

**xAI (SuperGrok, X Premium+)** has no sign-in in Oscar. xAI publishes no
OAuth client for third-party applications; the only sign-in flow known
works with the client registration of xAI's own Grok CLI, and Oscar does
not present itself as another vendor's program. Use an API key from
console.x.ai in `XAI_API_KEY`.

## Azure AI Foundry
Point `AZURE_FOUNDRY_BASE_URL` (or `base_url`) at your deployment's endpoint
and put the key in `AZURE_FOUNDRY_API_KEY`; Oscar sends it as an `api-key`
header. The model id is your deployment name. Per model:

- an endpoint ending in `/anthropic` speaks Anthropic messages (with a
  bearer token, `api-version=2025-04-15` unless you set one);
- deployments named `gpt-5…`, `codex…`, `o1…`, `o3…`, `o4…` use the
  Responses API, which is all they accept;
- everything else uses chat completions. A pre-v1
  `/openai/deployments/…` path gets `api-version=2024-10-21` unless the URL
  carries its own; the v1 endpoint needs none.

## AWS Bedrock
Requests go to the Converse API, signed with AWS Signature Version 4, or
sent with a Bedrock API key (`AWS_BEARER_TOKEN_BEDROCK`) as a bearer token.
AWS credentials are read from `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`
and `AWS_SESSION_TOKEN`, or from a profile in the shared files
(`AWS_PROFILE`, `~/.aws/credentials`, `~/.aws/config`; `AWS_SHARED_CREDENTIALS_FILE`
and `AWS_CONFIG_FILE` move them). Single sign-on, `credential_process` and
instance roles are not read: export the keys they produce. The region
(`AWS_REGION`, then `AWS_DEFAULT_REGION`, default `us-east-1`) picks the
endpoint. Model ids are Bedrock's (`us.anthropic.claude-sonnet-4-6`,
`us.amazon.nova-pro-v1:0`); `oscar model list` reads them from
`ListFoundationModels`. Claude and Nova get prompt-cache points, and Claude
its thinking (see [Prompt caching](#prompt-caching) and
[Reasoning](#reasoning)).

## Google Vertex AI
Gemini through Vertex's OpenAI-compatible endpoint, with a short-lived
Google token. The token comes from a service-account key file
(`VERTEX_CREDENTIALS_PATH` or `GOOGLE_APPLICATION_CREDENTIALS`), or from
application-default credentials (`gcloud auth application-default login`).
The project is `VERTEX_PROJECT_ID`, `GOOGLE_CLOUD_PROJECT`, or the one in
the credentials file; the region is `VERTEX_REGION` (default `global`).
Model ids look like `google/gemini-3.6-flash`. Gemini caches prompt prefixes
on its own, and takes `reasoning_effort`.

## Local servers
- **LM Studio**: start its server; `lmstudio` uses `http://127.0.0.1:1234/v1`
  by default and needs no key.
- **Ollama, vLLM, llama.cpp** and any other OpenAI-compatible server: use
  `custom` and set the base URL, for example
  `CUSTOM_BASE_URL=http://127.0.0.1:11434/v1` for Ollama. A key is sent only
  when `CUSTOM_API_KEY` is set.
- **Actual Computer**'s local daemon needs no key on a loopback address.

The model must accept tool definitions: Oscar works through tool calls.

## Routing
Some providers serve model families through different protocols; Oscar picks
one per model and never falls back to another protocol silently:

- **OpenCode Go**: Anthropic messages for `claude-`, `minimax-`, `qwen` and
  `union-alpha` models; the Responses API for `gpt-`, `grok-` and
  `muse-spark` models (their reasoning is carried from turn to turn, and
  only back to the model that produced it); chat completions for the rest.
  Model ids are the bare slug (`glm-5.3`, not `opencode-go/glm-5.3`), and
  requests carry the per-conversation session header the relay requires.
- **OpenCode Zen**: Anthropic messages for `claude-`, `union-alpha` and
  `qwen` models, the Responses API for `gpt-`, `grok-` and `muse-spark`,
  chat completions for the rest.
- Both OpenCode lists also say which APIs serve each model. When the
  family's API is not one of them, Oscar uses the one the list recommends
  (the Responses API for `subq-savant-1.4-free`, chat completions for
  `minimax-m3.1-flash`), from the list it reads once a day.
- **Azure AI Foundry**: see above.
- For the model APIs, most aggregators and `custom`, a base URL ending in
  `/anthropic` (or Kimi Code's `/coding`) switches to Anthropic messages.

A model that needs a protocol Oscar does not implement is refused with that
reason; `oscar model list` marks such models.

## OpenRouter provider routing
OpenRouter serves most models through several providers. These settings say
which may serve your requests and in what order; they are sent as the
`provider` object of every request to OpenRouter, and to no other provider:

```toml
# config.toml (or OSCAR_OPENROUTER_SORT, OSCAR_OPENROUTER_ONLY, … in the environment)
openrouter_sort = "price"                    # price | throughput | latency
openrouter_only = ["anthropic", "google"]    # only these providers
openrouter_ignore = ["deepinfra"]            # never these
openrouter_order = ["anthropic", "google"]   # try these first, in order
openrouter_data_collection = "deny"          # deny: only providers that do not keep or train on prompts
openrouter_allow_fallbacks = "off"           # off: no provider outside order/only when those fail
```

Lists take OpenRouter's provider slugs, as an array or comma-separated. Leave
a setting out and OpenRouter decides as usual; with none set nothing is sent.
They also apply to an OpenRouter entry in the fallback chain. `oscar doctor`
shows them in words ("OpenRouter: sorted by price; only anthropic, google"),
says when they are set but the provider is not OpenRouter (and so not sent),
and names values it could not use.

## The model catalogue: windows, output limits and prices
Oscar keeps a copy of the public catalogue at models.dev — every provider's
models with their context windows, output limits and prices (input, output,
cached input, cache writes) — in `$OSCAR_HOME/cache/models-dev.json`.

- **Refreshed daily, in the background.** When the copy is older than a day
  (or missing), a refresh starts as a chat, `oscar run`, a gateway, the HTTP
  API, an editor session or a scheduled job builds its agent; no turn ever
  waits for it, and a long-running gateway or API server refreshes as the
  days pass. A failed refresh keeps the old copy and is not tried
  again for an hour; with no copy at all, Oscar's built-in tables are used.
  The request carries `User-Agent: Oscar-Agent/<version>` and nothing else.
- **Only for hosted providers.** A setup whose provider runs on this machine
  (a local server) never fetches it, so a fully local Oscar stays offline.
- **`oscar model catalogue [--refresh] [model]`** shows the copy's age and
  what it says about a model (default: the configured one); `--refresh`
  fetches it now, also for a local setup.
- **`models_dev = "off"`** in config.toml (or `OSCAR_MODELS_DEV=off`) uses
  the built-in tables only. `OSCAR_MODELS_DEV_URL` fetches from elsewhere (a
  mirror).

Entries are matched to the provider you use first (OpenRouter's own prices
for an OpenRouter model, Bedrock's for a Bedrock id), then to the model's
vendor (`anthropic/claude-sonnet-4.5` → Anthropic's entry), then to the
first-party providers by the bare id (so a custom OpenAI-compatible endpoint
serving `gpt-5` finds OpenAI's entry).

**Windows and output limits.** The context window and output cap come from,
in order: your setting (`context_window`, `max_output_tokens`), a window
the provider taught by answering "too long" (kept 30 days per provider,
endpoint and model), the provider's own model list (`oscar model list`),
the catalogue, what Oscar knows of the model family, then a default. `oscar doctor` says which one
each came from ("200000 tokens (models.dev: anthropic)"). On the ChatGPT
plan, the plan's own windows come before the catalogue, which gives the
API's (see [Context windows on the ChatGPT plan](#context-windows-on-the-chatgpt-plan)).

**Prices and costs.** Each turn's cost is computed from the catalogue's
price for the model, or from Oscar's built-in table for the main families
(Claude by generation — Opus 4.5 and later at $5/$25 per million input/output
tokens, Opus 5.5 at $4/$20, Sonnet 5 and 5.5 at $2/$10, Haiku 4.5 at $1/$5 —
GPT-5 and GPT-4.1, the o-series, Gemini 2.5, DeepSeek and Grok). Cached
input is priced at the cache-read price and Claude's cache writes at 1.25 ×
input, or at 2 × input for what went to the one-hour cache (see
[Prompt caching](#prompt-caching)). A model neither knows has an unknown
cost, never a cost of zero: `/cost`, `/usage`, `!usage` and the footer after
each reply say so. `oscar doctor` prints the configured model's prices and
where they came from.

## Choosing and switching models
- `oscar model`: on a terminal, a picker for the provider (custom providers
  first, each with whether it has a key or sign-in), its key or sign-in, and
  the model; `oscar model <provider:model>` (or an alias) sets one directly.
- `oscar model list [--refresh]`: the provider's live list, cached for an
  hour in `$OSCAR_HOME/cache/`; when it cannot be fetched, the cached list
  and then a built-in list are used, and the output says which. Models Oscar
  cannot use (no tool support, an unsupported protocol) are marked.
- `oscar model set <id>`: check the id against the list and save it
  (`provider:model` and aliases name the provider too).
- `oscar model catalogue [--refresh] [model]`: the model's window, output
  limit and prices from the catalogue (see above).
- `oscar model alias add|remove|list`: see [Model aliases](#model-aliases).

In every chat — the full-screen chat, the line chat, and Matrix, Telegram,
Discord and Slack — `/model` (`!model` in Matrix, Discord and Slack) switches the model:

```
/model glm-5.3                          a model of the chat's provider
/model openrouter:anthropic/claude-sonnet-5
/model mylab:qwen3-coder                a custom provider's model
/model fav                              an alias
/model gpt-5.6-sol --provider openai-codex
/model reset                            back to the configured model
/model fav --global                     also write it to config.toml
/model fav --reasoning high             and the reasoning effort, in one step
```

Without `--global` the switch holds for this conversation (in a chat
gateway: this room) only. `/model` alone lists models to pick from: the
current one, your aliases, the provider's catalogue, your custom providers'
`models` and the fallback chain. Each catalogue model shows the lab that
makes it and its context window where known (`Z.ai · 1000k window`), which
matters on routers like OpenCode Go and OpenRouter that serve many labs'
models; typing a lab's name (`moonshot`) narrows the list to its models. The full-screen chat opens a list you
narrow by typing; the line chat prints a numbered list (`/model 3` picks
from it); Telegram, Discord and Slack put buttons under the list; Matrix adds
number reactions to it (react, or reply with the number). Switching a room's
model in a chat gateway is for admins. A model on another provider brings
that provider's key, base URL, limits and defaults; the fallback chain stays
in place after a switch.

A running chat gateway follows config.toml: after `oscar model set`, a
`--global` switch or an edit of `provider`, `model` or `base_url`, the next
message in every room runs on the new main model, no restart needed. A room
that chose its own model (`!model <id>`) keeps it until `!model reset`,
which makes it follow config.toml again. A model given at start by
`--model` or `OSCAR_MODEL` stays for the life of the process. If the new
setting cannot be used (an unknown provider, a missing key), the gateway
keeps the model it had and says why in its log.

## Model aliases
Short names for models you use often:

```toml
[model_aliases]
fav = "openrouter:anthropic/claude-sonnet-5"
lab = "mylab:qwen3-coder"
cheap = "deepseek:deepseek-flash"
```

`oscar model alias add fav openrouter:anthropic/claude-sonnet-5`, `oscar
model alias remove fav` and `oscar model alias list` edit the table. An
alias works with `-m`, `/model`, `oscar model set`, in `fallback`, in
`helper_model` / `helper_model_map` / `helper_models` and in the side-task
models (`aux_model`, `compression_model`, …). Alias names are lowercase
letters, digits, `-` and `_`, and may not be a provider's name.

## Named custom providers
An endpoint you run or rent — vLLM, a company proxy, a second OpenAI-style
account — gets a name of its own and then works wherever a provider id
does (`<name>:<model>`, `provider = "<name>"`, fallbacks, aliases, side
tasks, helpers):

```toml
[providers.mylab]
api = "openai"                         # openai (chat completions), anthropic or responses
base_url = "http://127.0.0.1:8000/v1"
key_env = "MYLAB_API_KEY"              # the variable holding the key (environment or credentials.env)
extra_headers = { "X-Team" = "research" }
extra_body = { top_k = 20 }            # or a JSON object in a string, for nested values
context_length = 65536
max_output_tokens = 8192
models = ["qwen3-coder", "qwen3-32b"]  # offered in /model and `oscar model`
streaming = true                       # false: whole replies (api = "openai" only)
request_timeout = 300                  # seconds a reply may take to start
ca_bundle = "/etc/ssl/mylab-ca.pem"    # this endpoint's own CA (adds trust; checks stay on)

[providers.claude-proxy]
api = "anthropic"
base_url = "https://llm-proxy.example.com/anthropic"
key_cmd = ["pass", "show", "llm/proxy"]  # prints the key; run without a shell
```

- **The key** comes from `key_env` (with a pool in `KEY_2` … `KEY_16`, like
  every key variable) or from `key_cmd`: a program and its arguments, run
  once per process without a shell; the first line it prints is the key,
  kept in memory only. With neither, no key is sent (local servers). A key
  never goes in `config.toml`, and `extra_headers` may not carry one.
- **`context_length` and `max_output_tokens`** stand in for a catalogue
  (a `[models."<name>:<model>"]` table still wins for one model).
- **`api`** picks the protocol for every model of the provider; Oscar does
  not guess from the URL.
- A name may not be a built-in provider's id or alias. `oscar doctor` lists
  each custom provider with its API, address, where its key comes from and
  what it adds.

## Mixture of agents
Several models on one turn: reference models write their analysis first,
then an aggregator model answers with their analyses in view. Name a preset
in `config.toml`:

```toml
[moa.deep]
aggregator = "anthropic:claude-opus-4-6"                       # answers, and calls the tools
references = ["openrouter:openai/gpt-5.1", "deepseek:deepseek-chat"]  # advise
reference_max_tokens = 2048   # optional: the cap on each analysis
reference_timeout = 180       # optional: seconds a reference may take
```

Run on it with `-m moa:deep`, `/model moa:deep` (`--global` saves it as
`provider = "moa"`, `model = "deep"`), or in a fallback list. Each entry is a
model choice like any other — `provider:model`, a custom provider's
`<name>:<model>`, an alias — with its key and base URL found the usual way.

- **Once per user turn** every reference reads the conversation (as text:
  the start of the system prompt and the newest messages) and writes what
  it thinks: what is asked, the facts that matter, risks, the answer or
  approach it recommends. The calls run side by side.
- **References only advise.** They are given no tools, and a tool call one
  makes anyway is dropped. The aggregator alone sees the tools and calls
  them; its later requests in the same turn (after tool results) reuse the
  same analyses instead of asking again.
- **The aggregator's model** decides the context window, the output cap,
  the reasoning setting and the fallback chain; its requests carry the
  references' analyses after your message, marked as advice to weigh and
  check.
- **Costs per model.** Every reference's tokens and cost are recorded under
  its own model name (`oscar usage`, `/usage`, `oscar insights`); the
  footer's cost adds them up.
- A reference that fails or takes too long is left out of that turn (the
  chat says which); when none answers, the aggregator answers alone. A
  reference that cannot be built at all (no key) is left out with a warning,
  and when none can be built the choice is refused. `oscar doctor` lists the
  preset's references and whether each can be used.
- Helper calls of the conversation (summaries, titles) go to the aggregator
  alone. A preset may not name another `moa:` preset.

## Side-task models
Some work is done off the conversation's path: summaries when the context
is compressed, session titles, the `approve = "smart"` judge, background
reviews and image descriptions for a model that cannot see. Each can run on
any provider:

```toml
aux_model = "openrouter:google/gemini-3-flash-preview"   # the default for every side task but vision
compression_model = "cheap"                      # an alias works too
title_model = "deepseek:deepseek-flash"
approval_model = "anthropic:claude-haiku-4-5-20251001"
review_model = "mylab:qwen3-32b"
vision_model = "gemini:gemini-3.6-flash"
```

A bare model id stays on the main provider, also while a conversation
runs on a model of another one (a chat after `/model other:…`, a model an
API client names or an editor's picker chooses, a job's own model): the
main provider is the one configured, until `/model … --global` makes
another the main one. `helper_model` and `helper_model_map` follow the same
rule. A `provider:model` finds its key,
sign-in, base URL and key pool the way the main model does. Summaries and
titles fall back along the main chain when their model fails; the judge and
the vision model do not (a judge that cannot answer means a person is
asked). Unset, a task uses `aux_model`, then the provider's documented cheap
model (titles, the judge, reviews), then the main model. Providers retire
models: Oscar reads the provider's model list once a day in the
background, and when it no longer has the cheap model, the main model does
these tasks (an auto-detected provider likewise starts on the first
suggested model it still has). `oscar doctor` shows which model each task
uses, and Oscar can set these models itself
(`oscar config set aux_model …`, see
[approvals](approvals-and-sandbox.md#oscars-own-settings)). `oscar import` sets them from the side-task models of
your previous agent where they are not set yet (see
[getting started](getting-started.md#coming-from-another-agent)).

## Per-model settings
Settings for one model, read before any catalogue and before the settings
for every model:

```toml
[models."openrouter:anthropic/claude-sonnet-5"]
context_window = 200000
max_output_tokens = 32000
compression_threshold = "70%"
reasoning_effort = "high"
supports_vision = true
prompt_cache_ttl = "1h"
```

The table's name is `provider:model` as you would write it in `/model` (a
custom provider's name works). `--reasoning` on the command line still wins
over `reasoning_effort` here. `oscar doctor` shows when a value came from
the model's table.

## Fallback providers
When the provider fails in a way another provider could fix, Oscar can send
the request to the next provider in a chain:

```toml
# config.toml (or OSCAR_FALLBACK in the environment)
fallback = "openrouter:moonshotai/kimi-k3, anthropic:claude-sonnet-5"
```

Each entry is `provider:model` (split at the first colon, so model ids may
contain more colons). A fallback finds its key, sign-in and base URL exactly
as it would as the main provider; with the same provider as the main one, it
uses the same endpoint. An entry that cannot be used (unknown provider, no
key) is left out and `oscar doctor` says why. Oscar can set the chain itself
when you ask it to (`oscar config set fallback …`, `oscar fallback add …`).

- **What falls back**: rate limits (HTTP 429) after the retries, used-up
  quota or credit (402), a refused or expired key or sign-in (401, 403),
  server errors (5xx, 408), network errors and timeouts.
- **What never falls back**: errors that would fail the same way anywhere —
  a bad request (400, 422), an unknown model (404), an unparseable answer.
- **You are told once per turn**: "openrouter · glm-5.3 failed (HTTP 503);
  answering with fallback anthropic · claude-sonnet-5 — your next message
  tries openrouter again". The rest of that turn stays on the fallback; the
  next turn starts with the main provider again.
- **A conversation too long for the model**: it goes to the first fallback
  whose context window is known to be larger (windows come from the
  providers' model lists, as `oscar model list` caches them, or from the
  error message itself). With no such fallback, Oscar learns the window from
  the error, compresses the conversation and sends it again once.
- Nothing is sent twice once part of a reply has streamed.

## Output limits
Each reply may be as long as the model allows: `max_output_tokens` when you
set it, else the cap the provider's model list states (OpenRouter's
`max_completion_tokens`, Anthropic's `max_tokens`), else the catalogue's
output limit, else what Oscar knows of the family (Claude 4.6 and later and the 5 family: 128,000; Claude 4.5:
64,000; GPT-5: 128,000; Gemini 2.5 and later: 65,536), else 16,384 — 4,096
for local servers and for non-Claude models on Bedrock, which is called
without streaming (and capped at 32,000 there for the same reason). The cap
never takes more than half of the context window. When a provider refuses
the cap ("max_tokens: … > 32000", "the valid range is [1, 8192]", "exceed
context limit"), Oscar reads the allowed value from the error, sends the
request again and keeps that value.

A reply that reaches the cap is not lost: text is continued — Oscar asks the
model to go on exactly where it stopped, up to three times, and joins the
pieces into one reply — and a tool call cut off mid-way is never run with
half its arguments: the model is told its call was cut off and to split the
work (write a large file in parts, make smaller edits). Both are shown as
notes in the chats.

## Prompt caching
Every request re-sends the conversation, so the provider's prompt cache is
what keeps long sessions fast and cheap. Oscar keeps the start of every
request stable — the system prompt does not change during a session, and
recalled memory and attached files ride on your message instead — and marks
it where the API needs marking:

- **Anthropic** (and Anthropic-compatible endpoints): `cache_control`
  breakpoints on the system prompt, which covers the tools before it, and on
  the last three messages — four, the API's maximum. The stable start is read
  from the cache; the rolling breakpoints keep the growing conversation
  cached as it moves. In the chats (full-screen, line, dashboard, chat
  gateways, editors) the breakpoints ask for the **one-hour** cache, since
  minutes pass between your messages; one-shot runs (`oscar run`, scheduled
  jobs, the API, helpers) keep the five-minute default. Writing an hour
  costs more than five minutes (2 × input instead of 1.25 ×); reading is the
  same. `prompt_cache_ttl = "5m"`, `"1h"` or `"auto"` (the default) decides;
  every breakpoint of a request gets the same lifetime.
- **Bedrock**: cache points in the same places, for Claude 3.5 and later and
  Amazon Nova models.
- **OpenRouter**: the same `cache_control` markers (and lifetime) for
  Anthropic models, which OpenRouter passes on.
- **OpenAI, Gemini, DeepSeek and the others** cache prompt prefixes on their
  own; the stable start is all they need.

Cached tokens are counted where the API reports them: `/cost`, `usage` and
the footer show them, and the cost uses the cache prices (Anthropic and
Bedrock report cache writes too, priced at 1.25 × input for Claude). What a
request wrote to the one-hour cache is priced at 2 × input for Claude.
Anthropic's reply says how much it wrote for each lifetime, and that is
what counts. Where a reply does not say (OpenRouter, some
Anthropic-compatible endpoints), the writes of a request whose breakpoints
asked for an hour count as an hour's. Elsewhere (Bedrock's cache points,
Claude Code) Oscar asks for no lifetime and the writes stay at 1.25 ×.
`prompt_caching = "off"` sends no markers; a provider that refuses them gets
the request again without, for the rest of the session. `oscar doctor`
shows how the configured model is cached.

### Keeping the cache warm

A cached prompt lives for its TTL after it was last read. If you think longer
than that between two messages, the next request pays the full input price
again. `cache_keep_warm = "<minutes>"` (off by default) keeps it alive while
a terminal chat (full-screen or line) is idle: shortly before the cache would
expire, Oscar sends the conversation as it stands (the same system prompt,
tools and history, so it reads the cache) and asks for a one-token answer.
It stops when you send the next message, after that many minutes of
idleness, or after 10 pings in the session.

- Only Anthropic's own API (`provider = "anthropic"`) with `prompt_caching`
  on; elsewhere the setting does nothing.
- With the one-hour cache (the default in chats) a ping is needed only for
  stretches longer than an hour; it is mostly useful with
  `prompt_cache_ttl = "5m"`, whose writes cost less (1.25 × input instead
  of 2 ×).
- Each ping costs a cache read of the conversation (0.1 × input for Claude)
  plus a few tokens. It is recorded with the session (`/cost`, `oscar
  usage`) and a line says what it read and cost ("kept the prompt cache warm
  (2/10): 41200 cached tokens read, $0.0124").
- Chat gateways, editors and the API do not keep warm.

## Reasoning
`reasoning_effort` — `none`, `minimal`, `low`, `medium`, `high`, `xhigh` or
`max` — sets how hard the model thinks, where the provider has such a
setting. Unset, nothing is sent and the provider's default applies. A
level a model does not have is sent as the nearest it has, and `oscar
doctor` says so ("this model has no `max`; sent as high"); `oscar config set
reasoning_effort <level>` says it too, and says when the configured model
has no reasoning setting at all and ignores it.

| Provider and model | What Oscar sends |
|---|---|
| OpenAI Responses API (OpenAI, Codex, xAI, Meta, the OpenCode relays' `gpt-`/`grok-` models) | `reasoning.effort` (`none` … `xhigh`; `max` goes as `xhigh`; on OpenCode Go, the levels Go lists for the model), with a summary of the reasoning to show |
| Claude 4.6 and later, and the 5 family (Anthropic, Anthropic-compatible, Bedrock) | adaptive thinking with that effort: `max` as `max`, `xhigh` as `high` where the model has no `xhigh`, `minimal` as `low`; `none` turns thinking off, or to the lowest effort on models that always think |
| Claude 3.7 to 4.5 | extended thinking with a token budget: 1,024 / 2,048 / 8,000 / 16,000 / 32,000 / 64,000 tokens for minimal to max, always below the output cap |
| OpenRouter | its `reasoning` parameter (`minimal` … `high`; `xhigh` and `max` go as `high`) |
| OpenAI chat completions at api.openai.com, Gemini, Vertex | `reasoning_effort` (`minimal` … `high`; `xhigh` and `max` go as `high`) |
| Z.ai (GLM) | its `thinking` switch: on, keeping earlier turns' thinking (`clear_thinking: false`), for any level; `none` turns it off |
| OpenCode Go | the levels Go's model list gives each model, the nearest one when a level is not among them (GLM-5.3 has low, high and max, so `medium` goes as `high`; Kimi K3 has only max): `reasoning_effort` for its chat models (GLM, Kimi, DeepSeek, Hunyuan), `output_config.effort` for MiniMax M4 and Qwen 3.8 (`none` turns Qwen's thinking off). MiniMax M3 has a switch and no levels: it thinks only when asked, so any level turns thinking on and `none` off. Models with neither (MiMo, Step) get nothing; Claude keeps Claude's thinking |
| anything else | nothing: `oscar doctor` says the setting is ignored |

`/reasoning <level>` changes it for the conversation; `/reasoning <level>
save` also writes it to `config.toml`; `/model <model> --reasoning <level>`
switches both at once. A model can have its own level in its
[`[models."<provider>:<model>"]`](#per-model-settings) table.

A model that refuses the setting gets the request again without it, with a
note, for the rest of the session. With thinking on, Claude takes no
temperature, so none is sent.

**Thinking across tool calls.** Claude's thinking blocks come back signed;
Oscar keeps them with the reply, in the order they came, and sends them back
unchanged to the same endpoint and model on the following requests, as tool
use with thinking requires. They are not sent to another model or endpoint,
and they are left out once the conversation before them has changed (after a
compression, or when a stored session is loaded, since the stored messages
are what you typed rather than the context the model got with them). The
Responses API's encrypted reasoning is carried the same way.

Chat-completions models that think aloud (GLM, DeepSeek, Kimi, Qwen,
MiniMax … streaming `reasoning_content`, and OpenRouter's `reasoning`) get
each reply's reasoning back with it, in the field it came in, for the whole
conversation; it is stored with the session, so a continued session keeps
it. Without it a model loses its plan between tool calls and repeats what it
just did. DeepSeek, Kimi and MiMo get the field on every assistant message
(a space where none is stored), as their APIs require. An endpoint that
refuses it gets the request again without it, and none after; Mistral, Groq,
Cerebras and SambaNova never get it; `OSCAR_REASONING_REPLAY=off` stops it
everywhere. Gemini's thought signatures, which Gemini 3 requires back on
each tool call, always go back to the endpoint and model that made them.

**Seeing it.** What the model shares of its reasoning appears dimmed in the
full-screen chat by default, apart from the reply (`show_reasoning = "off"`
or `/reasoning hide` hides it); the line chat shows it with
`show_reasoning = "on"` or `/reasoning show`. It is never sent to chat
gateways.

## Priority processing (`/fast`)
`/fast on` (and `fast_mode = "on"` in `config.toml`, from the start) asks
for faster processing where the provider sells it, billed at its higher
rates:

| Provider | What Oscar sends |
|---|---|
| OpenAI's own API (`openai-compatible` at api.openai.com), chat completions and Responses | `service_tier: "priority"` |
| Anthropic's own API, Claude Opus 5.5, Fable 5.2 and Mythos 5.2 | `speed: "fast"` |
| Anthropic's own API, Claude Opus 5 (research preview, needs access) | `speed: "fast"` with the `fast-mode-2026-02-01` beta flag |

Anywhere else `/fast on` is refused with the reason, and `fast_mode` is
ignored with a note in `oscar doctor`. The full-screen chat's status line
shows `fast` while it is on; `/fast off` turns it off, `/fast` alone says
how it stands. A provider that refuses the field gets the request again at
normal speed, with a note, for the rest of the conversation. In the chat
gateways `/fast on|off` is for admins and holds for the room.

`fast_mode` holds wherever an agent runs: the chats, `oscar run`, the chat
gateways, the HTTP API, editors, scheduled jobs, the board worker and
webhooks. A scheduled job can set its own (`oscar cron edit <job> --fast
off`, see [scheduling](scheduling.md#what-a-job-runs-with)), so jobs
nobody waits for need not be billed at priority rates because the chats
are.

## Usage and limits
`/usage` (or `/cost`; `!usage` in Matrix, Discord and Slack) and `oscar usage
[--session <name>] [--offline]` show:

- **this session**: how long it has run, how full the context window is
  (about N of M tokens), tokens in and out, and the cost split into input,
  output and cache reads at the prices Oscar knows ("unknown" for a model
  without a price, never zero);
- **the provider account**, where an API tells: OpenRouter's credits
  (`/credits`) and the key's spending limit (`/key`), asked when you run the
  command; and the rate limits the last responses reported — OpenAI's and
  compatible servers' `x-ratelimit-*` (requests and tokens per minute),
  Anthropic's `anthropic-ratelimit-*` (and fast-mode limits), the ChatGPT
  Codex backend's five-hour and weekly windows (`x-codex-*`). Only those
  headers are kept (in `$OSCAR_HOME/cache/ratelimits.json`, so `oscar
  usage` sees what the chats saw), never anything else of a response.

A provider that reports none of these is shown as "unknown".

## Retries
A rate limit or a server error is retried after a short pause (1 s, then
4 s, then 16 s) before anything falls back. `provider_retries = "0"` in
`config.toml` (or `OSCAR_PROVIDER_RETRIES`, 0 to 5, default 3) sets how
many times. When the provider says how long to wait (`Retry-After`), Oscar
waits that long instead when it is longer, up to two minutes.

## When a provider fails
A provider that stops answering cannot hold a turn:

- **Connecting** gives up after 30 seconds.
- **The reply** must start within `request_timeout` (default 120 s), and a
  stream must keep sending bytes within it.
- **A stream that stalls** — it keeps sending keep-alives but no events —
  is given up after `stream_idle_timeout` (default 180 s).
- A **local server** (a `localhost` base URL) may think for minutes before
  its first token, so it gets 1800 s and 900 s unless you set them.
- **The turn watchdog** (`turn_watchdog`, default 600 s, `0` off) gives up a
  model request that shows no progress at all (no text, reasoning or notice)
  for that long.

Each of these is retried like a dropped connection: `provider_retries`
times, then through the [fallback chain](#fallback-providers). When all of
that is spent on a failure that may pass — a server error, an overloaded
provider, a timeout, a rate limit — the turn waits and tries again, up to
`auto_recovery_cycles` times (default 5; 15 s, 30 s, then a minute apart, a
`Retry-After` of up to two minutes wins), with a notice in the chat:
"… failed (HTTP 503); retrying automatically in 30s (attempt 2 of 5); stop
the turn to cancel". `Ctrl-C`, `/stop` or `!stop` ends the wait. A refused
key, a used-up quota, a bad request or a conversation too long never waits:
another try would fail the same way. `oscar doctor` shows the limits in
force.

A model that does not exist (HTTP 404, or a reply saying the model is not
found or not valid: retired, misspelt, or a wrong endpoint) is not retried
with the same provider: the request moves to the next
[fallback](#fallback-providers) at once, with a notice ("… failed (model
not found (HTTP 404)); answering with fallback …").

## Several keys for one provider
Give a provider more keys and Oscar spreads the load across them:

```
# credentials.env (or the environment)
OPENROUTER_API_KEY=sk-or-...
OPENROUTER_API_KEY_2=sk-or-...
OPENROUTER_API_KEY_3=sk-or-...
# or, all at once:
OPENROUTER_API_KEYS=sk-or-...,sk-or-...
```

Any provider's key variable works this way (`_2` up to `_16`, and the plural
form with a comma-separated list), and so does a custom provider's
`key_env`. Which key a request starts with is `pool_strategy`:

- `fill_first` (the default): stay on one key while it works;
- `round_robin`: each request starts with the next key in turn;
- `least_used`: each request starts with the key that served the fewest
  requests in this process.

A key that is rate-limited sits out for a minute; one whose quota is used up
or that is refused sits out for an hour; the request moves to the next key at
once. When every key is resting, the one free soonest is tried. The rests are
shared by every Oscar process on the machine (`$OSCAR_HOME/auth/key-pool.json`,
owner-only, holding a one-way fingerprint per key, never the key).
`oscar doctor` shows how many keys there are, the strategy, and which are
resting, by number and variable name only.

`oscar auth keys` manages a pool in `credentials.env` without ever showing
a key — only its place, its variable and a short fingerprint:

```bash
oscar auth keys list openrouter            # #1 OPENROUTER_API_KEY 3f2a…, cooling down 12m: rate limited
oscar auth keys add openrouter < key.txt   # the next free slot; hidden prompt on a terminal, never argv
oscar auth keys add openrouter --oauth     # mint one in the browser (OpenRouter only)
oscar auth keys remove openrouter 2        # the rest move up
oscar auth keys priority openrouter 3 1    # key #3 is tried first
oscar auth keys reset openrouter [n]       # put resting keys back in service now
```

Keys in the environment are listed (marked) but changed there, not here.

## Keys from a password manager
A value in `credentials.env` (or the environment) may name where the key is
kept instead of holding it:

```
# credentials.env
OPENROUTER_API_KEY=op://Private/OpenRouter/credential   # 1Password CLI: op read
ANTHROPIC_API_KEY=bw://anthropic/password                # Bitwarden CLI: bw get password anthropic
TAVILY_API_KEY=bw://tavily/api key                       # a custom field of the item
EXA_API_KEY=bws://be8e0ad8-d545-4017-a55a-b02f014d4158     # Bitwarden Secrets Manager: bws secret get
GITHUB_TOKEN=cmd:pass show api/github                    # any command; its output is the key
MISTRAL_API_KEY=kp://API/Mistral/password                # KeePass (KeePassXC CLI): keepassxc-cli show
```

- `op://vault/item/field` is read with `op read` (with `--account` when
  `vault_op_account` is set); `bw://item/field` with `bw get <field> <item>`
  for `password`, `username`, `totp`, `notes` and `uri`, and from the item's
  custom fields for any other name; `bws://<secret id>` with `bws secret get
  <id> --output json` (the secret's value); `cmd:<command>` runs the command without
  a shell (quotes group words, `$VAR` stays literal) and takes its output,
  without the trailing newline; `kp://<entry path>/<field>` with
  `keepassxc-cli show` from the KeePass database `vault_keepass_db` (see
  KeePass below).
- The programs are the vault's: `vault_op`, `vault_bw` and `vault_bws` may
  name a path, otherwise `op`, `bw` and `bws` on the `PATH` (see
  [vault](vault.md)). Their sessions are yours: `op` needs to be signed in
  (or `OP_SERVICE_ACCOUNT_TOKEN` set), `bw` unlocked (`BW_SESSION`), `bws`
  an access token (`BWS_ACCESS_TOKEN`; from `credentials.env` it is passed
  to `bws` alone, in its environment).
- Each value is resolved once when Oscar starts, with a 30-second limit, and
  kept in memory only: `credentials.env` keeps the reference, nothing is
  written back, and the value is never logged (tool output and logs are
  redacted of it). A run gets no input and never sees
  `OSCAR_VAULT_PASSPHRASE`. What it prints is never shown (it can name the
  reference); when it fails, a common reason is named in Oscar's words with
  the way out: the vault is locked (`bw unlock`), not logged in or signed
  in, no such item, an access token refused.
- A reference that cannot be read leaves the variable unset, and the error
  says so: which variable, which manager and why ("ANTHROPIC_API_KEY in
  credentials.env refers to Bitwarden, and it could not be read: … the
  vault is locked (unlock it with `bw unlock` …)"). `oscar doctor` lists the variables read from secret managers
  and the ones that failed, by name and failure only, never the reference
  or a value.
- **Vaultwarden** (a self-hosted Bitwarden server) works through `bw://`:
  the Bitwarden CLI talks to it once you point it there. `bw config server
  https://vault.example.com`, then `bw login` and `bw unlock` (export the
  `BW_SESSION` it prints). The CLI only connects over HTTPS; for a
  certificate from your own CA, give it `NODE_EXTRA_CA_CERTS=/path/ca.pem`.
  The browser vault (`vault_bw`) lists and fills Vaultwarden logins the same
  way. Tested with Vaultwarden 2026.6 and the Bitwarden CLI 2026.11.
- **KeePass** (KeePassXC, or any `.kdbx` database) works through `kp://`
  with KeePassXC's own CLI, `keepassxc-cli` (in the `keepassxc` package;
  nothing to install if you do not use it). Name the database with
  `vault_keepass_db` (`oscar config set vault_keepass_db
  ~/Passwords.kdbx`), then open it with a key file (`vault_keepass_key_file`),
  a password (`OSCAR_KEEPASS_PASSWORD` in `credentials.env`, handed to the
  CLI on its input, never its command line), or both. In `kp://API/OpenAI/password`
  the last part is the field: `password`, `username`, `url`, `notes`,
  `title`, `totp` (the current code), or a custom attribute by its name;
  the rest is the entry's path, groups included. `vault_keepassxc` names the
  CLI when it is not on the `PATH`. For the gateway service and scheduled
  jobs, which run with nobody to type a password, a key file (on its own or
  with the password) is the clean way. Failures are named without the entry:
  the password or key file was not accepted, no such entry, no such field,
  the database could not be opened. Tested with KeePassXC 2.7.
- **The gateway service** (`oscar gateway install`) runs without your login
  session, so a manager that needs one cannot answer there. Give the service
  what it needs: the unit loads every `*.env` file in `$OSCAR_HOME` (and
  `--env-file <path>`), so put `OP_SERVICE_ACCOUNT_TOKEN=…` (a 1Password
  service account), `BW_SESSION=…` (an unlocked Bitwarden session, which
  ends when the vault locks) or `BWS_ACCESS_TOKEN=…` (a Bitwarden Secrets
  Manager machine account) in, say, `$OSCAR_HOME/manager.env` (mode 0600),
  then run `oscar gateway install` again (the unit names the files it loads)
  and `oscar gateway restart`. The unit's `PATH` is the one `install` saw;
  `vault_op` / `vault_bw` can name the programs' full paths. A `cmd:` helper
  must work without a terminal or a desktop prompt. Commands Oscar runs never
  see those variables (`*_TOKEN`, `BW_SESSION` and `OP_SESSION_*` are kept
  out of their environment). A key that could not be read is in the service
  log and in `oscar doctor`; or keep plain keys in `credentials.env` for the
  service.

## Common provider errors
- `HTTP 401` / `key refused` — a wrong, revoked or missing key, or an
  expired sign-in; `oscar model` shows where the key comes from; for
  sign-in providers run `oscar auth login <provider>`.
- `HTTP 429` / `rate limited` — wait, add a second key, or configure a
  fallback.
- "requires the … API, an API surface Oscar does not support yet" — pick
  another model (`oscar model list`).
- "no provider configured" — run `oscar setup`, or set `OSCAR_PROVIDER`,
  `OSCAR_MODEL` and the provider's key.
- "<provider> is not signed in" — `oscar auth login <provider>`.

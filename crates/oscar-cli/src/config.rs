//! Oscar configuration.
//!
//! - `$OSCAR_HOME/config.toml`: provider, model, base URL, workspace and
//!   approval mode. No secrets. Flat `key = "value"` lines, then any number
//!   of `[[hooks]]` tables (user scripts run on events, see `hooks.rs`).
//! - `$OSCAR_HOME/credentials.env`: `NAME=value` API keys, always mode 0600.
//!   Values are never printed; reports say only where a key came from.
//!
//! Precedence for every setting: explicit flag > environment > config file >
//! built-in default. There is no default provider and no default model: a
//! missing choice is an error that says how to make it.

use oscar_providers::{Auth, Credential, ProviderId, Target};
use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

pub const CONFIG_FILE: &str = "config.toml";
pub const CREDENTIALS_FILE: &str = "credentials.env";

pub(crate) const KEYS: [&str; 6] = [
    "provider",
    "model",
    "base_url",
    "workspace",
    "approve",
    "sandbox",
];

/// Settings for optional components (connectors) and agent limits, each with
/// the variable it stands for. The environment wins over the file; secrets
/// never go here.
pub const CONNECTOR_KEYS: &[(&str, &str)] = &[
    ("web_backend", "OSCAR_WEB_BACKEND"),
    ("web_keyless", "OSCAR_WEB_KEYLESS"),
    // The provider's own web search (openai-codex, Anthropic), on/off.
    ("web_search_native", "OSCAR_WEB_SEARCH_NATIVE"),
    // `web_fetch`: addresses on this machine and the local network (never
    // link-local or cloud metadata), `render: true` through the browser, and
    // who reads pages: auto (Firecrawl when FIRECRAWL_API_URL or
    // FIRECRAWL_API_KEY is set), builtin or firecrawl.
    ("web_fetch_allow_private", "OSCAR_WEB_FETCH_ALLOW_PRIVATE"),
    ("web_fetch_render", "OSCAR_WEB_FETCH_RENDER"),
    ("web_fetch_backend", "OSCAR_WEB_FETCH_BACKEND"),
    // `video_analyze` (opt-in; needs ffmpeg): on/off, the largest file in
    // MB, the longest video in seconds, frames sampled.
    ("video_analyze", "OSCAR_VIDEO_ANALYZE"),
    ("video_max_mb", "OSCAR_VIDEO_MAX_MB"),
    ("video_max_seconds", "OSCAR_VIDEO_MAX_SECONDS"),
    ("video_frames", "OSCAR_VIDEO_FRAMES"),
    ("ffmpeg_path", "OSCAR_FFMPEG"),
    // `x_search` (only with XAI_API_KEY): the Grok model that searches.
    ("x_search_model", "OSCAR_X_SEARCH_MODEL"),
    ("browser", "BROWSER_MODE"),
    ("browser_executable", "BROWSER_EXECUTABLE"),
    ("browser_cdp_url", "BROWSER_CDP_URL"),
    ("browser_user_data_dir", "BROWSER_USER_DATA_DIR"),
    ("browser_headed", "BROWSER_HEADED"),
    // JavaScript dialogs (alert/confirm/prompt/beforeunload): ask (the model
    // answers; dismissed after the timeout), accept or dismiss.
    ("browser_dialogs", "BROWSER_DIALOGS"),
    ("browser_dialog_timeout", "BROWSER_DIALOG_TIMEOUT"),
    // A local browser on a private copy of your own Chrome profile (temp,
    // the default, or real), where that profile is (the browser's user data
    // folder, and the profile inside it), and how long an unused browser
    // session stays open (seconds; 0 = until the chat ends).
    ("browser_profile", "BROWSER_PROFILE"),
    ("browser_profile_path", "BROWSER_PROFILE_PATH"),
    ("browser_profile_name", "BROWSER_PROFILE_NAME"),
    ("browser_idle_timeout", "BROWSER_IDLE_TIMEOUT"),
    // Automatic checkpoints before file changes (on/off), and how many to keep.
    ("auto_checkpoints", "OSCAR_AUTO_CHECKPOINTS"),
    ("checkpoint_keep", "OSCAR_CHECKPOINT_KEEP"),
    ("memory_provider", "OSCAR_MEMORY_PROVIDER"),
    // With a memory provider: the built-in memory tool's changes go to it
    // too (on/off, default on). The `local` provider: the model that
    // extracts facts (`model` or `provider:model`; default
    // compression_model, else the main model), extraction on/off (off:
    // notes only, no model call), facts recalled per message (default 8),
    // and the half-life of a fact's weight in days (default 30).
    ("memory_mirror", "OSCAR_MEMORY_MIRROR"),
    ("local_memory_model", "OSCAR_LOCAL_MEMORY_MODEL"),
    ("local_memory_extract", "OSCAR_LOCAL_MEMORY_EXTRACT"),
    ("local_memory_recall", "OSCAR_LOCAL_MEMORY_RECALL"),
    (
        "local_memory_half_life_days",
        "OSCAR_LOCAL_MEMORY_HALF_LIFE_DAYS",
    ),
    // How many levels of helpers may delegate again: 1 (default) to 3.
    ("max_spawn_depth", "OSCAR_MAX_SPAWN_DEPTH"),
    // Helpers one chat conversation may run in the background at once
    // (`task` with `background: true`): 4 by default, 1 to 16.
    ("max_background_helpers", "OSCAR_MAX_BACKGROUND_HELPERS"),
    // Colour theme of the chats: oscar, tokyo-night, gruvbox, catppuccin, nord,
    // dracula, one-dark, monokai, rose-pine, kanagawa, everforest,
    // solarized-dark, ayu-dark, nightfox, light.
    ("theme", "OSCAR_THEME"),
    // The mouse wheel scrolls the full-screen chat (on/off; off keeps the
    // terminal's own text selection), and dragging over its transcript
    // selects text and copies it (on/off; off: the mouse only scrolls).
    ("mouse", "OSCAR_MOUSE"),
    ("copy_on_select", "OSCAR_COPY_ON_SELECT"),
    // How the chats' input box edits: emacs (default) or vim (normal and
    // insert modes); and how many sent lines `$OSCAR_HOME/history` keeps
    // (5000 by default; 0 keeps none).
    ("editor_mode", "OSCAR_EDITOR_MODE"),
    ("history_size", "OSCAR_HISTORY_SIZE"),
    // The terminal chats: the footer under each turn (on/off), a bell or a
    // desktop notification when a long turn ends or a question waits while
    // you look elsewhere (off, bell, osc, both; after how many seconds),
    // the status line's fields (in order), times beside messages (off,
    // time, full), and how many exchanges stay in the scrollback when the
    // full screen closes (0: none).
    ("footer", "OSCAR_FOOTER"),
    ("notify", "OSCAR_NOTIFY"),
    ("notify_after", "OSCAR_NOTIFY_AFTER"),
    ("status_fields", "OSCAR_STATUS_FIELDS"),
    ("timestamps", "OSCAR_TIMESTAMPS"),
    ("exit_transcript", "OSCAR_EXIT_TRANSCRIPT"),
    // The full-screen chat: a pixel pet above the input box that shows
    // what Oscar is doing (off, on, still) and its kind (blob, cat, bot,
    // ghost); web addresses in the transcript clickable (OSC 8: auto/on,
    // off).
    ("pet", "OSCAR_PET"),
    ("pet_kind", "OSCAR_PET_KIND"),
    ("hyperlinks", "OSCAR_HYPERLINKS"),
    // The terminal chats tell a status-aware terminal what Oscar is doing
    // (OSC 7501): auto (in Herdr, where HC_TERMINAL_ID is set), on, off.
    ("terminal_status", "OSCAR_TERMINAL_STATUS"),
    // `oscar update`: stable (releases) or beta (pre-releases too); where
    // releases come from: manifest (the signed latest.json at
    // update_manifest, files in the public repository update_releases) or
    // forge (the old route: a forge's API base such as
    // https://forge.example/api/v1 and an owner/repo; a token for a private
    // repository is a secret: OSCAR_UPDATE_TOKEN in the environment or
    // credentials.env).
    ("update_channel", "OSCAR_UPDATE_CHANNEL"),
    ("update_source", "OSCAR_UPDATE_SOURCE"),
    ("update_manifest", "OSCAR_UPDATE_MANIFEST"),
    ("update_releases", "OSCAR_UPDATE_RELEASES"),
    ("update_url", "OSCAR_UPDATE_URL"),
    ("update_repo", "OSCAR_UPDATE_REPO"),
    // HTTPS: a PEM file of extra certificates to trust (a company or local
    // CA) for every connection, besides the bundled roots, the system store
    // and SSL_CERT_FILE / SSL_CERT_DIR. Adds trust only; checks stay on.
    ("ca_bundle", "OSCAR_CA_BUNDLE"),
    // The shell's sudo password, asked in the terminal chats when a command
    // needs it: kept in memory for the session (session, the default) or
    // asked every time (never). Gateways and unattended runs never ask.
    ("sudo_password_cache", "OSCAR_SUDO_PASSWORD_CACHE"),
    // SUDO_PASSWORD is used only in the terminal chats; on: also by
    // gateways, scheduled jobs and other unattended runs, which can then
    // act as root after the approval check (off by default).
    ("sudo_unattended", "OSCAR_SUDO_UNATTENDED"),
    // Chat gateways: who may talk and where. The bot tokens are secrets and
    // live in credentials.env or the environment, never here.
    ("telegram_allowed_users", "TELEGRAM_ALLOWED_USERS"),
    ("telegram_require_mention", "TELEGRAM_REQUIRE_MENTION"),
    (
        "telegram_free_response_chats",
        "TELEGRAM_FREE_RESPONSE_CHATS",
    ),
    ("telegram_allowed_chats", "TELEGRAM_ALLOWED_CHATS"),
    ("discord_allowed_users", "DISCORD_ALLOWED_USERS"),
    ("discord_require_mention", "DISCORD_REQUIRE_MENTION"),
    (
        "discord_free_response_channels",
        "DISCORD_FREE_RESPONSE_CHANNELS",
    ),
    ("discord_allowed_channels", "DISCORD_ALLOWED_CHANNELS"),
    ("discord_message_content", "DISCORD_MESSAGE_CONTENT"),
    // Servers with boosts take uploads above the default 10 MB.
    ("discord_upload_limit_mb", "DISCORD_UPLOAD_LIMIT_MB"),
    // Slack (the bot and app-level tokens are secrets: environment or
    // credentials.env): who may talk (member ids), channels answered
    // without a mention, the only channels answered in, channels never
    // answered in, a thread per mention (on/off) and channels without, and
    // the largest file uploaded (MB, default 100).
    ("slack_allowed_users", "SLACK_ALLOWED_USERS"),
    ("slack_require_mention", "SLACK_REQUIRE_MENTION"),
    (
        "slack_free_response_channels",
        "SLACK_FREE_RESPONSE_CHANNELS",
    ),
    ("slack_allowed_channels", "SLACK_ALLOWED_CHANNELS"),
    ("slack_ignored_channels", "SLACK_IGNORED_CHANNELS"),
    ("slack_auto_thread", "SLACK_AUTO_THREAD"),
    ("slack_no_thread_channels", "SLACK_NO_THREAD_CHANNELS"),
    ("slack_upload_limit_mb", "SLACK_UPLOAD_LIMIT_MB"),
    // Matrix (the homeserver and token are secrets: environment or
    // credentials.env).
    ("matrix_allowed_users", "MATRIX_ALLOWED_USERS"),
    ("matrix_require_mention", "MATRIX_REQUIRE_MENTION"),
    // A mention at the top of a group room starts a thread on it, where the
    // conversation continues (on/off, off by default), and rooms answered
    // in place anyway.
    ("matrix_auto_thread", "MATRIX_AUTO_THREAD"),
    ("matrix_no_thread_rooms", "MATRIX_NO_THREAD_ROOMS"),
    // Vision: whether the main model sees (auto/yes/no), and a model that
    // looks at images for one that does not.
    ("model_vision", "OSCAR_MODEL_VISION"),
    ("vision_model", "OSCAR_VISION_MODEL"),
    ("vision_provider", "OSCAR_VISION_PROVIDER"),
    // Text to speech (keys: OSCAR_TTS_API_KEY, OPENAI_API_KEY, ELEVENLABS_API_KEY).
    ("tts_backend", "OSCAR_TTS_BACKEND"),
    ("tts_base_url", "OSCAR_TTS_BASE_URL"),
    ("tts_model", "OSCAR_TTS_MODEL"),
    ("tts_voice", "OSCAR_TTS_VOICE"),
    ("tts_format", "OSCAR_TTS_FORMAT"),
    ("tts_command", "OSCAR_TTS_COMMAND"),
    // Speech to text (keys: OSCAR_STT_API_KEY, GROQ_API_KEY, OPENAI_API_KEY).
    ("stt_backend", "OSCAR_STT_BACKEND"),
    ("stt_base_url", "OSCAR_STT_BASE_URL"),
    ("stt_model", "OSCAR_STT_MODEL"),
    ("stt_language", "OSCAR_STT_LANGUAGE"),
    ("stt_command", "OSCAR_STT_COMMAND"),
    // Speech speed (1 is normal), the language xAI speaks in, and the Edge
    // read-aloud websocket (the free default voice; for a relay).
    ("tts_speed", "OSCAR_TTS_SPEED"),
    ("tts_language", "OSCAR_TTS_LANGUAGE"),
    ("edge_tts_url", "OSCAR_EDGE_TTS_URL"),
    // Voice mode in the full-screen chat: Ctrl+B records (on/off), replies
    // spoken (off, voice, always), and the recorder and player commands
    // when the ones found on PATH will not do.
    ("voice_mode", "OSCAR_VOICE_MODE"),
    ("voice_reply", "OSCAR_VOICE_REPLY"),
    ("voice_recorder", "OSCAR_VOICE_RECORDER"),
    ("voice_player", "OSCAR_VOICE_PLAYER"),
    // Hands-free voice: a recording ends when you stop talking (on/off),
    // listening again after each spoken reply, talking over a reply stops
    // it, and what counts as silence (loudness 0-1, seconds).
    ("voice_hands_free", "OSCAR_VOICE_HANDS_FREE"),
    ("voice_continuous", "OSCAR_VOICE_CONTINUOUS"),
    ("voice_barge_in", "OSCAR_VOICE_BARGE_IN"),
    ("voice_silence_threshold", "OSCAR_VOICE_SILENCE_THRESHOLD"),
    ("voice_silence_seconds", "OSCAR_VOICE_SILENCE_SECONDS"),
    // Image generation, off unless chosen: openai, provider or fal (keys:
    // OPENAI_API_KEY or OSCAR_IMAGE_API_KEY, the chat provider's, FAL_KEY).
    ("image_backend", "OSCAR_IMAGE_BACKEND"),
    ("image_model", "OSCAR_IMAGE_MODEL"),
    ("image_base_url", "OSCAR_IMAGE_BASE_URL"),
    // Credential vault backends (the passphrase is a secret: environment or
    // credentials.env only, never config.toml).
    ("vault_op", "OSCAR_VAULT_OP"),
    ("vault_op_account", "OSCAR_VAULT_OP_ACCOUNT"),
    ("vault_bw", "OSCAR_VAULT_BW"),
    ("vault_bws", "OSCAR_VAULT_BWS"),
    ("vault_command", "OSCAR_VAULT_COMMAND"),
    // KeePass for `kp://` references: the CLI, the database and its key
    // file (its password is a secret: OSCAR_KEEPASS_PASSWORD).
    ("vault_keepassxc", "OSCAR_VAULT_KEEPASSXC"),
    ("vault_keepass_db", "OSCAR_VAULT_KEEPASS_DB"),
    ("vault_keepass_key_file", "OSCAR_VAULT_KEEPASS_KEY_FILE"),
    // Staying up when the provider fails: fallback providers tried in order
    // (`provider:model, provider:model`), retries after a rate limit or
    // server error before falling back (0-5, default 3), automatic recovery
    // attempts once those are spent (0-10, default 5), and the timeouts of
    // a model request in seconds: the reply starting or the next bytes
    // (default 120), the next stream event (default 180).
    ("fallback", "OSCAR_FALLBACK"),
    // Which key of a pool a request starts with: fill_first (stay on one
    // key until it fails; default), round_robin or least_used.
    ("pool_strategy", "OSCAR_POOL_STRATEGY"),
    ("provider_retries", "OSCAR_PROVIDER_RETRIES"),
    ("auto_recovery_cycles", "OSCAR_AUTO_RECOVERY_CYCLES"),
    ("request_timeout", "OSCAR_REQUEST_TIMEOUT"),
    ("stream_idle_timeout", "OSCAR_STREAM_IDLE_TIMEOUT"),
    // Scheduled jobs: the time zone schedules are read in (an IANA name;
    // default the system's), the scheduler in `oscar gateway serve`
    // (on/off), and its limits.
    ("timezone", "OSCAR_TIMEZONE"),
    ("cron", "OSCAR_CRON"),
    ("cron_max_jobs", "OSCAR_CRON_MAX_JOBS"),
    ("cron_min_interval", "OSCAR_CRON_MIN_INTERVAL"),
    ("cron_timeout", "OSCAR_CRON_TIMEOUT"),
    ("cron_parallel", "OSCAR_CRON_PARALLEL"),
    // Scheduled jobs, continued: the model jobs run on unless they name
    // their own (`model` or `provider:model`; default the main model),
    // results wrapped in a header and footer (on/off, default on), re-runs
    // after an unreachable provider (on/off, default on).
    ("cron_model", "OSCAR_CRON_MODEL"),
    ("cron_wrap", "OSCAR_CRON_WRAP"),
    ("cron_retry_unreachable", "OSCAR_CRON_RETRY_UNREACHABLE"),
    // `/suggestions`: scheduled jobs proposed from recent sessions, read on
    // this machine only (on/off, default off).
    ("automation_suggestions", "OSCAR_AUTOMATION_SUGGESTIONS"),
    // MCP servers an editor offers over ACP, added untrusted (on/off,
    // default on).
    ("acp_mcp", "OSCAR_ACP_MCP"),
    // The board worker: the gateway works through cards assigned to the
    // agent (on/off, default off). Chats told when cards finish, block or
    // fail (comma-separated `platform:room`), and whether that also starts
    // a turn there (on/off, default off).
    ("kanban_worker", "OSCAR_KANBAN_WORKER"),
    ("kanban_notify", "OSCAR_KANBAN_NOTIFY"),
    ("kanban_notify_wake", "OSCAR_KANBAN_NOTIFY_WAKE"),
    // Where job results and messages go when only a platform is named.
    ("matrix_home_channel", "MATRIX_HOME_CHANNEL"),
    ("telegram_home_channel", "TELEGRAM_HOME_CHANNEL"),
    ("discord_home_channel", "DISCORD_HOME_CHANNEL"),
    ("slack_home_channel", "SLACK_HOME_CHANNEL"),
    // The agent loop (see `tuning`): model calls per turn (0: no limit,
    // the default in chats) and per helper, the output cap, the context
    // window, prompt caching (on/off) and how long cached prompts live
    // (5m, 1h or auto), context compression (on/off, at a share of the
    // window, by which model), reasoning (none/low/medium/high/xhigh;
    // shown in the full-screen chat), read-only calls run at once (1-32),
    // the turn watchdog in seconds (0: off), how long `clarify` waits for
    // an answer in seconds (0: no limit), and skills always loaded into
    // the prompt (comma-separated names).
    ("max_turns", "OSCAR_MAX_TURNS"),
    ("helper_max_turns", "OSCAR_HELPER_MAX_TURNS"),
    ("max_output_tokens", "OSCAR_MAX_OUTPUT_TOKENS"),
    ("context_window", "OSCAR_CONTEXT_WINDOW"),
    // The ChatGPT plan's Codex backend: its standard window (default) or
    // the larger one it also accepts (`extended`, at most 900,000 tokens).
    ("codex_context", "OSCAR_CODEX_CONTEXT"),
    ("prompt_caching", "OSCAR_PROMPT_CACHING"),
    ("prompt_cache_ttl", "OSCAR_PROMPT_CACHE_TTL"),
    // Keep Anthropic's prompt cache warm while a terminal chat is idle:
    // off (default) or the minutes of idleness to cover (see keep_warm).
    ("cache_keep_warm", "OSCAR_CACHE_KEEP_WARM"),
    ("parallel_tools", "OSCAR_PARALLEL_TOOLS"),
    ("turn_watchdog", "OSCAR_TURN_WATCHDOG"),
    ("clarify_timeout", "OSCAR_CLARIFY_TIMEOUT"),
    ("skills_auto_load", "OSCAR_SKILLS_AUTO_LOAD"),
    ("compression", "OSCAR_COMPRESSION"),
    ("compression_threshold", "OSCAR_COMPRESSION_THRESHOLD"),
    ("compression_model", "OSCAR_COMPRESSION_MODEL"),
    // Compact a session resumed after this many idle seconds (0 = off).
    (
        "idle_compact_after_seconds",
        "OSCAR_IDLE_COMPACT_AFTER_SECONDS",
    ),
    // Coding guidance in the prompt for code repositories (auto, on, off),
    // and a file whose text replaces the built-in guidance.
    ("coding_instructions", "OSCAR_CODING_INSTRUCTIONS"),
    ("coding_instructions_file", "OSCAR_CODING_INSTRUCTIONS_FILE"),
    // Sent with every request, never saved to the session.
    ("ephemeral_system_prompt", "OSCAR_EPHEMERAL_SYSTEM_PROMPT"),
    // Ask once to run tests or a build when code changed and nothing
    // checked it (off by default).
    ("verify_on_stop", "OSCAR_VERIFY_ON_STOP"),
    // A helper with no progress for this many seconds is stopped (0 = never).
    ("helper_stall_seconds", "OSCAR_HELPER_STALL_SECONDS"),
    // The personality new sessions start with (`/personality` changes it).
    ("personality", "OSCAR_PERSONALITY"),
    ("reasoning_effort", "OSCAR_REASONING_EFFORT"),
    ("show_reasoning", "OSCAR_SHOW_REASONING"),
    // Priority processing (`/fast`) from the start: on/off, where the
    // provider offers it (OpenAI's API, Anthropic's fast-mode models).
    ("fast_mode", "OSCAR_FAST_MODE"),
    ("text_verbosity", "OSCAR_TEXT_VERBOSITY"),
    // Images drawn in the full-screen chat: auto (on) or off.
    ("inline_images", "OSCAR_INLINE_IMAGES"),
    // Side tasks on any provider (`provider:model` or an alias): the default
    // for all of them, and session titles on their own (compression_model,
    // approval_model, vision_model and review_model are elsewhere here).
    ("aux_model", "OSCAR_AUX_MODEL"),
    ("title_model", "OSCAR_TITLE_MODEL"),
    // Sessions: a title written after the first reply (on/off, default
    // on), and housekeeping applied once a day by `oscar gateway serve`
    // and by `oscar sessions tidy`: days idle before a session is archived,
    // and before it is deleted (unset: never; pinned sessions, those a
    // scheduled job or kanban card refers to, and each chat's current
    // conversation are always kept).
    ("session_titles", "OSCAR_SESSION_TITLES"),
    // The full-screen chat proposes your next message on the empty prompt
    // (on/off, default off).
    ("suggest_next_message", "OSCAR_SUGGEST_NEXT_MESSAGE"),
    (
        "session_archive_after_days",
        "OSCAR_SESSION_ARCHIVE_AFTER_DAYS",
    ),
    ("session_retention_days", "OSCAR_SESSION_RETENTION_DAYS"),
    // Typing while Oscar works, in every chat: interrupt (redirect the
    // turn, default), queue (the next turn) or steer (join the turn after
    // its next tool result).
    ("busy_input_mode", "OSCAR_BUSY_INPUT_MODE"),
    // Standing goals (`/goal`): turns and minutes Oscar may work toward one
    // on its own before it stops and asks.
    ("goal_max_turns", "OSCAR_GOAL_MAX_TURNS"),
    ("goal_max_minutes", "OSCAR_GOAL_MAX_MINUTES"),
    // Chat gateways: post the reply early and edit it as it is written
    // (on/off per platform; on by default).
    ("matrix_streaming", "MATRIX_STREAMING"),
    ("telegram_streaming", "TELEGRAM_STREAMING"),
    ("discord_streaming", "DISCORD_STREAMING"),
    ("slack_streaming", "SLACK_STREAMING"),
    // Chat gateways, every platform (a `<PLATFORM>_<NAME>` variable
    // overrides one platform): conversations answered at once per platform
    // (1-64, default 8); how much tool activity a chat sees (off, new, all,
    // verbose; per platform below); "still working" every N minutes (0
    // off); remove the activity messages after the reply; characters of a
    // tool call's preview in the activity (0: 40); where [SILENT]
    // means saying nothing (off, groups, on); replies longer than N
    // messages go as a file (0 never); ⚡/⏳/⏩ when a message arrives
    // during a turn; bot messages answered in a row in one room; and how
    // long a stop or restart lets running turns finish (seconds).
    ("max_concurrent_turns", "OSCAR_MAX_CONCURRENT_TURNS"),
    ("progress", "OSCAR_PROGRESS"),
    ("matrix_progress", "MATRIX_PROGRESS"),
    ("telegram_progress", "TELEGRAM_PROGRESS"),
    ("discord_progress", "DISCORD_PROGRESS"),
    ("slack_progress", "SLACK_PROGRESS"),
    ("still_working_minutes", "OSCAR_STILL_WORKING_MINUTES"),
    ("cleanup_progress", "OSCAR_CLEANUP_PROGRESS"),
    ("tool_preview_length", "OSCAR_TOOL_PREVIEW_LENGTH"),
    ("allow_silence", "OSCAR_ALLOW_SILENCE"),
    ("long_reply_messages", "OSCAR_LONG_REPLY_MESSAGES"),
    ("busy_ack", "OSCAR_BUSY_ACK"),
    ("bot_loop_max", "OSCAR_BOT_LOOP_MAX"),
    ("drain_timeout", "OSCAR_DRAIN_TIMEOUT"),
    // The working marks (read receipt, 👀, ✅/❌; Telegram off by default)
    // and the typing indicator, per platform.
    ("matrix_reactions", "MATRIX_REACTIONS"),
    ("telegram_reactions", "TELEGRAM_REACTIONS"),
    ("discord_reactions", "DISCORD_REACTIONS"),
    ("slack_reactions", "SLACK_REACTIONS"),
    ("matrix_typing", "MATRIX_TYPING"),
    ("telegram_typing", "TELEGRAM_TYPING"),
    ("discord_typing", "DISCORD_TYPING"),
    // Matrix group rooms: the only rooms answered in, rooms answered
    // without a mention, senders never answered (patterns such as
    // `@telegram_*:example.org`), and the largest file taken (MB).
    ("matrix_allowed_rooms", "MATRIX_ALLOWED_ROOMS"),
    ("matrix_free_response_rooms", "MATRIX_FREE_RESPONSE_ROOMS"),
    ("matrix_ignore_user_patterns", "MATRIX_IGNORE_USER_PATTERNS"),
    ("matrix_max_media_mb", "MATRIX_MAX_MEDIA_MB"),
    // Seconds the homeserver gets to answer one request (30).
    ("matrix_request_timeout", "MATRIX_REQUEST_TIMEOUT"),
    // Telegram groups: more allowed group chats, wake words (regular
    // expressions), forum topics (`chat/topic`) allowed, ignored and
    // answered without a mention, and messages from other bots (off,
    // mentions, all).
    (
        "telegram_group_allowed_chats",
        "TELEGRAM_GROUP_ALLOWED_CHATS",
    ),
    ("telegram_mention_patterns", "TELEGRAM_MENTION_PATTERNS"),
    ("telegram_allowed_topics", "TELEGRAM_ALLOWED_TOPICS"),
    ("telegram_ignored_topics", "TELEGRAM_IGNORED_TOPICS"),
    (
        "telegram_free_response_topics",
        "TELEGRAM_FREE_RESPONSE_TOPICS",
    ),
    ("telegram_allow_bots", "TELEGRAM_ALLOW_BOTS"),
    // Discord servers: roles whose members are allowed, channels never
    // answered in, a thread per mention (on/off) and channels without,
    // earlier messages as context on a mention (on/off, how many), replies
    // pointing at the message (off, first, all), who replies may ping
    // (users, roles, everyone, none), and messages from other bots.
    ("discord_allowed_roles", "DISCORD_ALLOWED_ROLES"),
    ("discord_ignored_channels", "DISCORD_IGNORED_CHANNELS"),
    ("discord_auto_thread", "DISCORD_AUTO_THREAD"),
    ("discord_no_thread_channels", "DISCORD_NO_THREAD_CHANNELS"),
    ("discord_history_backfill", "DISCORD_HISTORY_BACKFILL"),
    (
        "discord_history_backfill_limit",
        "DISCORD_HISTORY_BACKFILL_LIMIT",
    ),
    ("discord_reply_to_mode", "DISCORD_REPLY_TO_MODE"),
    ("discord_allowed_mentions", "DISCORD_ALLOWED_MENTIONS"),
    ("discord_allow_bots", "DISCORD_ALLOW_BOTS"),
    // Toolsets: which tools each surface offers (`tools` for all of them,
    // `tools_<surface>` for one). See `toolsets.rs`.
    ("tools", "OSCAR_TOOLS"),
    ("tools_cli", "OSCAR_TOOLS_CLI"),
    ("tools_tui", "OSCAR_TOOLS_TUI"),
    ("tools_matrix", "OSCAR_TOOLS_MATRIX"),
    ("tools_telegram", "OSCAR_TOOLS_TELEGRAM"),
    ("tools_discord", "OSCAR_TOOLS_DISCORD"),
    ("tools_slack", "OSCAR_TOOLS_SLACK"),
    ("tools_api", "OSCAR_TOOLS_API"),
    ("tools_acp", "OSCAR_TOOLS_ACP"),
    ("tools_cron", "OSCAR_TOOLS_CRON"),
    // sandbox = "docker": the image, network on/off, limits, extra mounts
    // (`host:container[:ro]`, comma-separated), who commands run as
    // (host or root), and minutes idle before the container is removed.
    ("docker_image", "OSCAR_DOCKER_IMAGE"),
    ("docker_network", "OSCAR_DOCKER_NETWORK"),
    ("docker_cpus", "OSCAR_DOCKER_CPUS"),
    ("docker_memory", "OSCAR_DOCKER_MEMORY"),
    ("docker_mounts", "OSCAR_DOCKER_MOUNTS"),
    ("docker_user", "OSCAR_DOCKER_USER"),
    ("docker_idle_minutes", "OSCAR_DOCKER_IDLE_MINUTES"),
    // sandbox = "ssh": the host, user, port, key file, the remote
    // workspace, and host key checking (accept-new or yes).
    ("ssh_host", "OSCAR_SSH_HOST"),
    ("ssh_user", "OSCAR_SSH_USER"),
    ("ssh_port", "OSCAR_SSH_PORT"),
    ("ssh_key", "OSCAR_SSH_KEY"),
    ("ssh_workspace", "OSCAR_SSH_WORKSPACE"),
    ("ssh_host_key_check", "OSCAR_SSH_HOST_KEY_CHECK"),
    // A background process that ends (or matches a watch pattern) starts a
    // short turn so the model can react (on/off; on in chats by default).
    ("process_notify_wake", "OSCAR_PROCESS_NOTIFY_WAKE"),
    // Code diagnostics after file edits: on/off, how long to wait for them,
    // and a language server command per language (or "off").
    ("lsp", "OSCAR_LSP"),
    ("lsp_wait_ms", "OSCAR_LSP_WAIT_MS"),
    ("lsp_rust", "OSCAR_LSP_RUST"),
    ("lsp_python", "OSCAR_LSP_PYTHON"),
    ("lsp_typescript", "OSCAR_LSP_TYPESCRIPT"),
    ("lsp_go", "OSCAR_LSP_GO"),
    ("lsp_c", "OSCAR_LSP_C"),
    ("lsp_lua", "OSCAR_LSP_LUA"),
    ("lsp_bash", "OSCAR_LSP_BASH"),
    ("lsp_zig", "OSCAR_LSP_ZIG"),
    // Refuse a write to a file that changed on disk since the model read
    // it (on/off).
    ("stale_file_guard", "OSCAR_STALE_FILE_GUARD"),
    // Large tool outputs: saved in full to a file the model can read
    // (on/off), and the size in bytes above which they are.
    ("tool_output_save", "OSCAR_TOOL_OUTPUT_SAVE"),
    ("tool_output_limit", "OSCAR_TOOL_OUTPUT_LIMIT"),
    // bash: seconds after which a foreground command moves to the
    // background by itself (off by default), and secret variables commands
    // still get (names; loaded skills add the ones they declare).
    (
        "bash_auto_background_secs",
        "OSCAR_BASH_AUTO_BACKGROUND_SECS",
    ),
    ("terminal_env_passthrough", "OSCAR_TERMINAL_ENV_PASSTHROUGH"),
    // What tools may touch: more paths no tool reads or writes, the escape
    // hatch for the built-in credential locations (dangerous), and sites
    // the web tools and the browser never visit.
    ("protected_paths", "OSCAR_PROTECTED_PATHS"),
    ("allow_credential_paths", "OSCAR_ALLOW_CREDENTIAL_PATHS"),
    ("website_blocklist", "OSCAR_WEBSITE_BLOCKLIST"),
    // Built-in memory: budgets per file (characters), each file on/off,
    // and whether writes wait for the user's approval (off, ask).
    ("memory_char_limit", "OSCAR_MEMORY_CHAR_LIMIT"),
    ("user_char_limit", "OSCAR_USER_CHAR_LIMIT"),
    ("memory_enabled", "OSCAR_MEMORY_ENABLED"),
    ("user_profile_enabled", "OSCAR_USER_PROFILE_ENABLED"),
    ("memory_write_approval", "OSCAR_MEMORY_WRITE_APPROVAL"),
    // Background skill reviews and `/learn`: change your skills at once
    // (direct, default) or write proposals for you to accept (propose).
    ("skill_review_apply", "OSCAR_SKILL_REVIEW_APPLY"),
    // After a conversation that read untrusted content (web pages, search
    // results, browser pages, untrusted MCP servers, other people's chat
    // messages), what the background reviews change waits for your yes
    // (propose, default) or is written like any other (direct).
    ("review_untrusted", "OSCAR_REVIEW_UNTRUSTED"),
    // The background skill review runs at the end of a turn once this many
    // tool-calling steps passed since the last review or `skill_manage` use
    // (default 10; 0: never). `review_skill_after` is its older name.
    ("creation_nudge_interval", "OSCAR_CREATION_NUDGE_INTERVAL"),
    // The background reviews (see `learning.rs`): user turns between memory
    // reviews, the older name of `creation_nudge_interval`, the tokens of
    // conversation one review reads at most, the model they run on
    // (`model` or `provider:model`; default: the provider's cheaper model)
    // and what a chat is told when one changed something (off, brief,
    // verbose).
    ("review_memory_every", "OSCAR_REVIEW_MEMORY_EVERY"),
    ("review_skill_after", "OSCAR_REVIEW_SKILL_AFTER"),
    ("review_max_tokens", "OSCAR_REVIEW_MAX_TOKENS"),
    ("review_model", "OSCAR_REVIEW_MODEL"),
    ("review_notice", "OSCAR_REVIEW_NOTICE"),
    // The curator (skill lifecycle, see `curator_cmd.rs`): on/off, hours
    // between runs, hours idle before one, days unused before an
    // agent-managed skill is marked stale and archived, and days in the
    // archive before `oscar curator purge` deletes it (0: never).
    ("curator", "OSCAR_CURATOR"),
    ("curator_interval_hours", "OSCAR_CURATOR_INTERVAL_HOURS"),
    ("curator_min_idle_hours", "OSCAR_CURATOR_MIN_IDLE_HOURS"),
    ("curator_stale_after_days", "OSCAR_CURATOR_STALE_AFTER_DAYS"),
    (
        "curator_archive_after_days",
        "OSCAR_CURATOR_ARCHIVE_AFTER_DAYS",
    ),
    ("curator_purge_after_days", "OSCAR_CURATOR_PURGE_AFTER_DAYS"),
    // Skills: where new skills of yours go (default $OSCAR_HOME/skills),
    // and whether a trusted project's skill replaces one of yours or a
    // bundled one of the same name inside that project (on/off, off).
    ("skills_create_dir", "OSCAR_SKILLS_CREATE_DIR"),
    ("project_skills_override", "OSCAR_PROJECT_SKILLS_OVERRIDE"),
    // Approvals (see `approvals.rs`): the model that judges calls under
    // `approve = "smart"` (default: the provider's cheap model), how long a
    // chat or the terminal waits for an answer (seconds), and what runs with
    // nobody to ask (cron jobs, the board worker, the API server): auto,
    // smart or never.
    ("approval_model", "OSCAR_APPROVAL_MODEL"),
    ("approval_timeout", "OSCAR_APPROVAL_TIMEOUT"),
    // How long a dangerous call allowed "for this session" stays allowed,
    // in minutes (unset or 0: until the session ends).
    (
        "dangerous_session_minutes",
        "OSCAR_DANGEROUS_SESSION_MINUTES",
    ),
    ("unattended_approve", "OSCAR_UNATTENDED_APPROVE"),
    // Helpers (`task`, see `helpers.rs`): another provider and model, models
    // per task kind or parent model (`kind=model, parent-model=model`), the
    // models a call may name, a git worktree per helper (off, auto) and
    // where worktrees go.
    ("helper_provider", "OSCAR_HELPER_PROVIDER"),
    ("helper_model", "OSCAR_HELPER_MODEL"),
    ("helper_model_map", "OSCAR_HELPER_MODEL_MAP"),
    ("helper_models", "OSCAR_HELPER_MODELS"),
    ("helper_worktree", "OSCAR_HELPER_WORKTREE"),
    ("helper_worktree_dir", "OSCAR_HELPER_WORKTREE_DIR"),
    // Seconds a helper may run (wall clock) before it is stopped and its
    // partial work returned (0 or unset: no limit), and which of the tools
    // helpers never get (memory, clarify, send_message, cronjob) they may
    // have after all.
    ("helper_timeout", "OSCAR_HELPER_TIMEOUT"),
    ("helper_allowed_tools", "OSCAR_HELPER_ALLOWED_TOOLS"),
    // Tool search: with many tools (MCP servers), send the core tools and a
    // `tool_search` tool instead of every definition (auto/on/off), and the
    // thresholds for `auto` (tool count, total definition size in chars).
    ("tool_search", "OSCAR_TOOL_SEARCH"),
    ("tool_search_max_tools", "OSCAR_TOOL_SEARCH_MAX_TOOLS"),
    ("tool_search_max_chars", "OSCAR_TOOL_SEARCH_MAX_CHARS"),
    // OpenRouter provider routing, sent only to OpenRouter: sort
    // (price/throughput/latency), only/ignore/order (provider slugs),
    // data_collection (allow/deny), allow_fallbacks (on/off).
    ("openrouter_sort", "OSCAR_OPENROUTER_SORT"),
    ("openrouter_only", "OSCAR_OPENROUTER_ONLY"),
    ("openrouter_ignore", "OSCAR_OPENROUTER_IGNORE"),
    ("openrouter_order", "OSCAR_OPENROUTER_ORDER"),
    (
        "openrouter_data_collection",
        "OSCAR_OPENROUTER_DATA_COLLECTION",
    ),
    (
        "openrouter_allow_fallbacks",
        "OSCAR_OPENROUTER_ALLOW_FALLBACKS",
    ),
    // The models.dev catalogue (prices, context windows, output limits),
    // refreshed daily in the background: on/off.
    ("models_dev", "OSCAR_MODELS_DEV"),
    // More skill folders (comma-separated), used once trusted.
    ("skill_dirs", "OSCAR_SKILL_DIRS"),
    // Chat gateways shared by several people (see `rooms.rs`, `authz.rs`,
    // `pairing.rs`): in group rooms one conversation per person (per_user,
    // default) or one for the room (shared), for every platform or one.
    ("group_sessions", "OSCAR_GROUP_SESSIONS"),
    ("matrix_group_sessions", "MATRIX_GROUP_SESSIONS"),
    ("telegram_group_sessions", "TELEGRAM_GROUP_SESSIONS"),
    ("discord_group_sessions", "DISCORD_GROUP_SESSIONS"),
    ("slack_group_sessions", "SLACK_GROUP_SESSIONS"),
    // Strangers who write to the bot privately get a pairing code an admin
    // can approve (on/off; off by default), for every platform or one.
    ("pairing", "OSCAR_PAIRING"),
    ("matrix_pairing", "MATRIX_PAIRING"),
    ("telegram_pairing", "TELEGRAM_PAIRING"),
    ("discord_pairing", "DISCORD_PAIRING"),
    ("slack_pairing", "SLACK_PAIRING"),
    // Who may use the admin commands (default: the allowed users), and who
    // may answer approval prompts (default: the admins).
    ("matrix_admins", "MATRIX_ADMINS"),
    ("telegram_admins", "TELEGRAM_ADMINS"),
    ("discord_admins", "DISCORD_ADMINS"),
    ("slack_admins", "SLACK_ADMINS"),
    ("approvers", "OSCAR_APPROVERS"),
    ("matrix_approvers", "MATRIX_APPROVERS"),
    ("telegram_approvers", "TELEGRAM_APPROVERS"),
    ("discord_approvers", "DISCORD_APPROVERS"),
    ("slack_approvers", "SLACK_APPROVERS"),
    // Answer voice notes with a voice note (off, voice, always); rooms can
    // differ ([rooms.*] voice_replies, `!voice`).
    ("voice_replies", "OSCAR_VOICE_REPLIES"),
    // Discord: Oscar's commands as native slash commands (on: per server,
    // global, or off).
    ("discord_slash_commands", "DISCORD_SLASH_COMMANDS"),
    // Webhooks in `oscar gateway serve` ([[webhooks]] tables): the address
    // to listen on (off by default; a bare port means 127.0.0.1).
    ("webhook_listen", "OSCAR_WEBHOOK_LISTEN"),
    // A file (e.g. BOOT.md) whose text runs as an unattended turn when
    // `oscar gateway serve` starts, and where its result goes (a target as
    // for jobs; default the first platform's home channel).
    ("boot_prompt", "OSCAR_BOOT_PROMPT"),
    ("boot_deliver", "OSCAR_BOOT_DELIVER"),
    // Plugin catalog indexes (comma-separated https:// URLs or files) for
    // `oscar plugins search | browse | outdated`.
    ("plugin_catalog", "OSCAR_PLUGIN_CATALOG"),
    // Skills turned off (comma-separated names): left out of the index and
    // never loaded.
    ("skills_disabled", "OSCAR_SKILLS_DISABLED"),
    // The same, on one surface only (on top of the list for everywhere).
    ("skills_disabled_cli", "OSCAR_SKILLS_DISABLED_CLI"),
    ("skills_disabled_tui", "OSCAR_SKILLS_DISABLED_TUI"),
    ("skills_disabled_matrix", "OSCAR_SKILLS_DISABLED_MATRIX"),
    ("skills_disabled_telegram", "OSCAR_SKILLS_DISABLED_TELEGRAM"),
    ("skills_disabled_discord", "OSCAR_SKILLS_DISABLED_DISCORD"),
    ("skills_disabled_slack", "OSCAR_SKILLS_DISABLED_SLACK"),
    ("skills_disabled_api", "OSCAR_SKILLS_DISABLED_API"),
    ("skills_disabled_acp", "OSCAR_SKILLS_DISABLED_ACP"),
    ("skills_disabled_cron", "OSCAR_SKILLS_DISABLED_CRON"),
    // Chat gateways: a last line under final replies (model, tokens, time,
    // cost; on/off, default off, `footer` per chat); a notice when the
    // conversation nears compaction and after it ran (on/off, default on);
    // files (documents, pictures, media, archives) a reply names outside code are sent like
    // `MEDIA:` lines (on/off, default on).
    ("chat_footer", "OSCAR_CHAT_FOOTER"),
    ("context_notices", "OSCAR_CONTEXT_NOTICES"),
    ("deliver_named_files", "OSCAR_DELIVER_NAMED_FILES"),
    // Telegram observe mode: in allowed groups, the last N messages per chat
    // (default 30) are kept in memory only and shown to the model when it
    // is mentioned (on/off, default off).
    ("telegram_observe_groups", "TELEGRAM_OBSERVE_GROUPS"),
    ("telegram_observe_messages", "TELEGRAM_OBSERVE_MESSAGES"),
    // Telegram webhook mode (polling by default): the public HTTPS URL
    // Telegram posts to, and the local address that listens (default
    // 127.0.0.1:8443; TLS is the reverse proxy's).
    ("telegram_mode", "TELEGRAM_MODE"),
    ("telegram_webhook_url", "TELEGRAM_WEBHOOK_URL"),
    ("telegram_webhook_listen", "TELEGRAM_WEBHOOK_LISTEN"),
];

/// The keys a `[platform_hints.<platform>]` table may hold: text added to
/// the built-in hint, or text used instead of it.
pub const HINT_KEYS: [&str; 2] = ["append", "replace"];

/// `[platform_hints.<platform>]`: the platform's name.
fn hint_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    let name = inner
        .strip_prefix("platform_hints.")?
        .trim()
        .trim_matches('"');
    crate::chat_extras::HINT_PLATFORMS
        .contains(&name)
        .then(|| name.to_string())
}

/// The settings a `[rooms."<platform>:<room>"]` table may hold.
pub const ROOM_KEYS: [&str; 8] = [
    "model",
    "system_prompt",
    "tools",
    "busy_input_mode",
    "require_mention",
    "voice_replies",
    "group_sessions",
    "skills",
];

/// `[rooms."<platform>:<room>"]`, `[rooms."<platform>:default"]` or
/// `[rooms.default]`: the table's name.
fn room_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.starts_with('[') {
        return None;
    }
    let name = inner.strip_prefix("rooms.")?.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(name);
    let valid = !name.is_empty()
        && name.len() <= 300
        && !name.chars().any(|c| c.is_control() || c == '"')
        && (name == "default"
            || name
                .split_once(':')
                .is_some_and(|(p, r)| !p.is_empty() && !r.is_empty()));
    valid.then(|| name.to_string())
}

/// Whether `header` (a `[…]` line, comment removed) starts a table
/// config.toml has: `[[hooks]]`, `[[webhooks]]`, `[skills.<name>]` or
/// `[rooms.<name>]`.
pub(crate) fn known_table(header: &str) -> bool {
    header == "[[hooks]]"
        || header == "[[webhooks]]"
        || header == "[[quick_commands]]"
        || header == "[[event_webhooks]]"
        || skill_table(header).is_some()
        || bundle_table(header).is_some()
        || room_table(header).is_some()
        || hint_table(header).is_some()
        || crate::model_config::Table::known(header)
        || crate::personality::table(header).is_some()
}

/// One `[[webhooks]]` table: an HTTP endpoint in `oscar gateway serve` that
/// starts an unattended turn (see `webhooks.rs`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WebhookEntry {
    /// Short name (`oscar webhooks test <name>`), letters, digits, `-`, `_`.
    pub name: String,
    /// Where it listens, e.g. `/hooks/github` (default `/hooks/<name>`).
    pub path: Option<String>,
    /// How requests are signed: `github` (X-Hub-Signature-256), `gitlab`
    /// (X-Gitlab-Token) or `hmac` (a hex HMAC-SHA256 in `header`).
    pub signature: String,
    /// The variable (environment or credentials.env) holding the secret.
    pub secret_env: String,
    /// `hmac` only: the header carrying the signature.
    pub header: Option<String>,
    /// The events accepted (GitHub `X-GitHub-Event`, GitLab
    /// `X-Gitlab-Event`, or `event` in the payload); empty = all.
    pub events: Vec<String>,
    /// What the turn is asked; `{{field.path}}` is filled from the payload.
    pub prompt: String,
    /// Where the result goes: `platform:chat`, a platform (its home
    /// channel), or `none` (stored only, the default).
    pub deliver: Option<String>,
    /// Approvals for the run: `never`, `auto` or `smart`. Default: the
    /// unattended policy (`unattended_approve`, see `approvals::unattended_mode`).
    pub approve: Option<String>,
}

impl WebhookEntry {
    fn check(&self) -> Result<(), String> {
        let valid = !self.name.is_empty()
            && self.name.len() <= 64
            && self
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(format!(
                "[[webhooks]] needs a `name` of letters, digits, - and _ (got `{}`)",
                self.name
            ));
        }
        if !matches!(self.signature.as_str(), "github" | "gitlab" | "hmac") {
            return Err(format!(
                "[[webhooks]] {}: `signature` must be \"github\", \"gitlab\" or \"hmac\"",
                self.name
            ));
        }
        if self.secret_env.trim().is_empty() {
            return Err(format!(
                "[[webhooks]] {}: `secret_env` must name the variable holding the secret \
                 (environment or credentials.env); secrets never go in config.toml",
                self.name
            ));
        }
        if self.signature == "hmac" && self.header.as_deref().is_none_or(str::is_empty) {
            return Err(format!(
                "[[webhooks]] {}: signature \"hmac\" needs `header` (the header carrying it)",
                self.name
            ));
        }
        if let Some(path) = &self.path
            && (!path.starts_with('/') || path.contains(char::is_whitespace))
        {
            return Err(format!(
                "[[webhooks]] {}: `path` must start with / (got `{path}`)",
                self.name
            ));
        }
        if self.prompt.trim().is_empty() {
            return Err(format!("[[webhooks]] {} needs a `prompt`", self.name));
        }
        if let Some(mode) = &self.approve
            && !matches!(mode.as_str(), "never" | "auto" | "smart")
        {
            return Err(format!(
                "[[webhooks]] {}: `approve` must be \"never\", \"auto\" or \"smart\" (nobody is there to ask)",
                self.name
            ));
        }
        Ok(())
    }

    fn set(&mut self, key: &str, rest: &str) -> Result<(), String> {
        match key {
            "name" => self.name = parse_string(rest)?,
            "path" => self.path = Some(parse_string(rest)?),
            "signature" => self.signature = parse_string(rest)?,
            "secret_env" => self.secret_env = parse_string(rest)?,
            "header" => self.header = Some(parse_string(rest)?),
            "events" => self.events = parse_string_array(rest)?,
            "prompt" => self.prompt = parse_string(rest)?,
            "deliver" => self.deliver = Some(parse_string(rest)?),
            "approve" => self.approve = Some(parse_string(rest)?),
            other => {
                return Err(format!(
                    "unknown key `{other}` in [[webhooks]] (known: name, path, signature, \
                     secret_env, header, events, prompt, deliver, approve)"
                ));
            }
        }
        Ok(())
    }

    fn render(&self) -> String {
        let mut out = format!(
            "\n[[webhooks]]\nname = {}\nsignature = {}\nsecret_env = {}\n",
            quote(&self.name),
            quote(&self.signature),
            quote(&self.secret_env)
        );
        for (key, value) in [
            ("path", &self.path),
            ("header", &self.header),
            ("deliver", &self.deliver),
            ("approve", &self.approve),
        ] {
            if let Some(value) = value {
                out.push_str(&format!("{key} = {}\n", quote(value)));
            }
        }
        if !self.events.is_empty() {
            let events: Vec<String> = self.events.iter().map(|e| quote(e)).collect();
            out.push_str(&format!("events = [{}]\n", events.join(", ")));
        }
        out.push_str(&format!("prompt = {}\n", quote(&self.prompt)));
        out
    }
}
/// One `[[event_webhooks]]` table: Oscar's events POSTed as JSON to a URL
/// (see `hooks.rs`), signed with HMAC-SHA256.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventWebhookEntry {
    /// Where to POST: `https://…` (plain `http://` only to this machine).
    pub url: String,
    /// The events sent (names as for `[[hooks]]`); empty = every event.
    pub events: Vec<String>,
    /// The variable (environment or credentials.env) holding the signing
    /// secret. Required: an unsigned event cannot be trusted by the
    /// receiver.
    pub secret_env: String,
    /// Further attempts after a failure (0-10; default 3), with a growing
    /// pause between them.
    pub retries: Option<u64>,
    /// Seconds one attempt may take (1-120; default 10).
    pub timeout: Option<u64>,
}

impl EventWebhookEntry {
    fn check(&self) -> Result<(), String> {
        let url = self.url.trim();
        let loopback = ["http://127.0.0.1", "http://localhost", "http://[::1]"]
            .iter()
            .any(|p| {
                url.strip_prefix(p)
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
            });
        if !(url.starts_with("https://") || loopback) || url.contains(char::is_whitespace) {
            return Err(format!(
                "[[event_webhooks]] `url` must be https:// (plain http:// only to 127.0.0.1 or \
                 localhost), got `{url}`"
            ));
        }
        if url.contains('@') {
            return Err(
                "[[event_webhooks]] `url` must not hold a user or password; the secret goes in \
                 `secret_env`"
                    .into(),
            );
        }
        for event in &self.events {
            if !HOOK_EVENTS.contains(&event.as_str()) {
                return Err(format!(
                    "[[event_webhooks]] event `{event}` is not one of {}",
                    HOOK_EVENTS.join(", ")
                ));
            }
        }
        let valid_var = !self.secret_env.is_empty()
            && self
                .secret_env
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !valid_var {
            return Err(
                "[[event_webhooks]] needs `secret_env`: the name of the variable (environment or \
                 credentials.env) holding the signing secret; secrets never go in config.toml"
                    .into(),
            );
        }
        if let Some(r) = self.retries
            && r > 10
        {
            return Err(format!(
                "[[event_webhooks]] retries must be 0 to 10 (got {r})"
            ));
        }
        if let Some(t) = self.timeout
            && !(1..=120).contains(&t)
        {
            return Err(format!(
                "[[event_webhooks]] timeout must be 1 to 120 seconds (got {t})"
            ));
        }
        Ok(())
    }

    fn set(&mut self, key: &str, rest: &str) -> Result<(), String> {
        match key {
            "url" => self.url = parse_string(rest)?,
            "events" => self.events = parse_string_array(rest)?,
            "secret_env" => self.secret_env = parse_string(rest)?,
            "retries" => self.retries = Some(parse_integer(rest)?),
            "timeout" => self.timeout = Some(parse_integer(rest)?),
            other => {
                return Err(format!(
                    "unknown key `{other}` in [[event_webhooks]] (known: url, events, \
                     secret_env, retries, timeout)"
                ));
            }
        }
        Ok(())
    }

    fn render(&self) -> String {
        let mut out = format!(
            "\n[[event_webhooks]]\nurl = {}\nsecret_env = {}\n",
            quote(&self.url),
            quote(&self.secret_env)
        );
        if !self.events.is_empty() {
            let events: Vec<String> = self.events.iter().map(|e| quote(e)).collect();
            out.push_str(&format!("events = [{}]\n", events.join(", ")));
        }
        if let Some(r) = self.retries {
            out.push_str(&format!("retries = {r}\n"));
        }
        if let Some(t) = self.timeout {
            out.push_str(&format!("timeout = {t}\n"));
        }
        out
    }
}

/// Keys that hold a list of patterns (`allow = ["git status", "cargo *"]`):
/// the approval rules (see `oscar_approval::rules`).
pub(crate) const LIST_KEYS: [&str; 2] = ["allow", "deny"];

/// The contents of `config.toml`. Empty strings mean "unset".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileConfig {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub workspace: Option<String>,
    pub approve: Option<String>,
    /// `host` (default), `workspace`, `docker` or `ssh`.
    pub sandbox: Option<String>,
    /// Connector settings that are set, by config key (see [`CONNECTOR_KEYS`]).
    pub connectors: BTreeMap<String, String>,
    /// `[[hooks]]` tables, in file order.
    pub hooks: Vec<HookEntry>,
    /// `[skills.<name>]` tables: settings handed to that skill when it is
    /// loaded. Not for secrets (those go in credentials.env).
    pub skills: BTreeMap<String, BTreeMap<String, SettingValue>>,
    /// `[rooms."<platform>:<room>"]` tables (and `<platform>:default`,
    /// `default`): per-room chat settings, keys from [`ROOM_KEYS`].
    pub rooms: BTreeMap<String, BTreeMap<String, SettingValue>>,
    /// `[[webhooks]]` tables, in file order.
    pub webhooks: Vec<WebhookEntry>,
    /// `[[quick_commands]]` tables, in file order.
    pub quick_commands: Vec<QuickCommandEntry>,
    /// `[[event_webhooks]]` tables, in file order.
    pub event_webhooks: Vec<EventWebhookEntry>,
    /// `[bundles.<name>]` tables: skills loaded together, keys from
    /// [`BUNDLE_KEYS`].
    pub bundles: BTreeMap<String, BTreeMap<String, SettingValue>>,
    /// `[platform_hints.<platform>]` tables: the platform hint in the
    /// system prompt, added to or replaced (keys from [`HINT_KEYS`]).
    pub platform_hints: BTreeMap<String, BTreeMap<String, SettingValue>>,
    /// Approval rules: patterns that run without asking (`allow`) and that
    /// are always refused (`deny`).
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// Top-level values written with `${VAR}` references, by key: (as
    /// written, as expanded). Saving writes a value that was not changed
    /// back as written, so a reference never turns into its value on disk.
    pub expanded: BTreeMap<String, (String, String)>,
    /// `[model_aliases]`: name → `provider:model` (see `model_config`).
    pub model_aliases: BTreeMap<String, String>,
    /// `[providers.<name>]`: named custom providers.
    pub providers: BTreeMap<String, crate::model_config::CustomProvider>,
    /// `[models."<provider>:<model>"]`: per-model overrides.
    pub models: BTreeMap<String, BTreeMap<String, SettingValue>>,
    /// `[provider_settings.<id>]`: built-in providers' own request settings,
    /// by provider id.
    pub provider_settings: BTreeMap<String, crate::model_config::ProviderSettings>,
    /// `[personalities.<name>]`: tone presets (`text`, `description`), see
    /// `personality`.
    pub personalities: BTreeMap<String, BTreeMap<String, SettingValue>>,
    /// `[moa.<preset>]`: mixture-of-agents presets (see `moa`).
    pub moa: BTreeMap<String, crate::moa::Preset>,
}

/// `text` with every `${NAME}` replaced by `lookup(NAME)`, and the names
/// that had no value (left as written). `$${NAME}` stands for a literal
/// `${NAME}`. Names are letters, digits and `_`, not starting with a digit.
pub fn expand_vars(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> (String, Vec<String>) {
    let mut out = String::with_capacity(text.len());
    let mut missing = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        // `$${` is an escaped reference: one `$` goes, the rest stays.
        if at > 0 && rest[..at].ends_with('$') {
            out.push_str(&rest[..at - 1]);
            out.push_str("${");
            rest = &rest[at + 2..];
            continue;
        }
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let Some(end) = after.find('}') else {
            out.push_str(&rest[at..]);
            return (out, missing);
        };
        let name = &after[..end];
        let valid = !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        match valid.then(|| lookup(name)).flatten() {
            Some(value) => out.push_str(&value),
            None => {
                if valid && !missing.iter().any(|m| m == name) {
                    missing.push(name.to_string());
                }
                out.push_str(&rest[at..at + 3 + end]);
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    (out, missing)
}

/// Where `${VAR}` in config.toml looks: the environment, then the plain
/// values of credentials.env (a secret-manager reference there is not
/// followed here).
pub fn config_var_lookup(home: &Path) -> impl Fn(&str) -> Option<String> + use<> {
    let credentials = Credentials::parse_file(&Credentials::path(home)).unwrap_or_default();
    move |name: &str| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                credentials
                    .get(name)
                    .filter(|v| !crate::secret_refs::is_reference(v))
                    .cloned()
            })
    }
}

/// One value in a `[skills.<name>]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingValue {
    Text(String),
    Number(i64),
    Flag(bool),
    List(Vec<String>),
}

impl SettingValue {
    /// As TOML.
    pub fn render(&self) -> String {
        match self {
            Self::Text(text) => quote(text),
            Self::Number(n) => n.to_string(),
            Self::Flag(b) => b.to_string(),
            Self::List(items) => format!(
                "[{}]",
                items
                    .iter()
                    .map(|i| quote(i))
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }

    /// One value as config.toml writes it (for the other tables).
    pub(crate) fn parse_value(input: &str) -> Result<Self, String> {
        Self::parse(input)
    }

    fn parse(input: &str) -> Result<Self, String> {
        let input = input.trim();
        if input.starts_with('"') || input.starts_with('\'') {
            return parse_string(input).map(Self::Text);
        }
        if input.starts_with('[') {
            return parse_string_array(input).map(Self::List);
        }
        let word = input.split('#').next().unwrap_or("").trim();
        match word {
            "true" => return Ok(Self::Flag(true)),
            "false" => return Ok(Self::Flag(false)),
            _ => {}
        }
        word.replace('_', "")
            .parse::<i64>()
            .map(Self::Number)
            .map_err(|_| {
                format!(
                    "values must be quoted strings, numbers, true/false or arrays, got `{input}`"
                )
            })
    }
}

impl fmt::Display for SettingValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.write_str(text),
            other => f.write_str(&other.render()),
        }
    }
}

/// `[bundles.<name>]`: a bundle of skills loaded together (`/bundle`).
fn bundle_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    let name = inner.strip_prefix("bundles.")?.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(name);
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    valid.then(|| name.to_string())
}

/// The keys a `[bundles.<name>]` table may hold.
pub const BUNDLE_KEYS: [&str; 3] = ["skills", "description", "instruction"];

/// `[skills.<name>]` or `[skills."<name>"]`: the skill's name.
fn skill_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    let name = inner.strip_prefix("skills.")?.trim();
    let name = name
        .strip_prefix('"')
        .and_then(|n| n.strip_suffix('"'))
        .unwrap_or(name);
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    valid.then(|| name.to_string())
}

/// Events a hook can run on.
pub const HOOK_EVENTS: &[&str] = &[
    "session_start",
    "session_end",
    "turn_start",
    "turn_end",
    "before_tool",
    "after_tool",
    "pre_llm_call",
    "post_llm_call",
    "transform_tool_result",
    "approval_requested",
    "approval_decided",
    "message_received",
    "message_sent",
    "gateway_start",
    "gateway_stop",
    "job_start",
    "job_end",
    "transform_llm_output",
    "subagent_start",
    "subagent_stop",
    "post_compaction",
    "pre_command",
    "clarify",
];

/// One `[[quick_commands]]` table: a chat command of your own. Type `exec`
/// runs `command` in a shell through the approval gate and shows its output,
/// with no model turn (see `quick_cmds.rs`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuickCommandEntry {
    /// Typed as `/<name>`: letters, digits, `-` and `_`.
    pub name: String,
    /// `exec` (the only type so far).
    pub kind: String,
    pub command: String,
    /// One line for the palette and `/help`.
    pub description: Option<String>,
}

impl QuickCommandEntry {
    fn check(&self) -> Result<(), String> {
        let valid = !self.name.is_empty()
            && self.name.len() <= 40
            && self
                .name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        if !valid {
            return Err(format!(
                "[[quick_commands]] needs a `name` of letters, digits, - and _ (got `{}`)",
                self.name
            ));
        }
        if self.kind != "exec" {
            return Err(format!(
                "[[quick_commands]] {}: `type` must be \"exec\" (got `{}`)",
                self.name, self.kind
            ));
        }
        if self.command.trim().is_empty() {
            return Err(format!(
                "[[quick_commands]] {} needs a `command`",
                self.name
            ));
        }
        Ok(())
    }

    fn set(&mut self, key: &str, rest: &str) -> Result<(), String> {
        match key {
            "name" => self.name = parse_string(rest)?,
            "type" => self.kind = parse_string(rest)?,
            "command" => self.command = parse_string(rest)?,
            "description" => self.description = Some(parse_string(rest)?),
            other => {
                return Err(format!(
                    "unknown key `{other}` in [[quick_commands]] (known: name, type, command, \
                     description)"
                ));
            }
        }
        Ok(())
    }

    fn render(&self) -> String {
        let mut out = format!(
            "\n[[quick_commands]]\nname = {}\ntype = {}\ncommand = {}\n",
            quote(&self.name),
            quote(&self.kind),
            quote(&self.command)
        );
        if let Some(description) = &self.description {
            out.push_str(&format!("description = {}\n", quote(description)));
        }
        out
    }
}

/// Events whose hooks a `tools` list narrows.
pub const TOOL_EVENTS: [&str; 3] = ["before_tool", "after_tool", "transform_tool_result"];

/// Events whose hooks may block what they are told about (and so may take
/// `on_error = "block"`).
pub const BLOCKING_EVENTS: [&str; 2] = ["before_tool", "pre_llm_call"];

/// Longest a hook may be given to run, in seconds.
pub const HOOK_MAX_TIMEOUT: u64 = 600;

/// One `[[hooks]]` table: a command run on an event.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HookEntry {
    /// One of [`HOOK_EVENTS`].
    pub event: String,
    /// Run with `/bin/sh -c`, in the workspace.
    pub command: String,
    /// `before_tool` / `after_tool` only: run for these tools; empty = all.
    pub tools: Vec<String>,
    /// Seconds, 1 to [`HOOK_MAX_TIMEOUT`]; `None` = the default.
    pub timeout: Option<u64>,
    /// `before_tool` only: `continue` (default) or `block` when the hook
    /// itself fails (crashes, times out, prints nonsense).
    pub on_error: Option<String>,
}

impl HookEntry {
    fn check(&self) -> Result<(), String> {
        if !HOOK_EVENTS.contains(&self.event.as_str()) {
            return Err(if self.event.is_empty() {
                format!(
                    "[[hooks]] needs an `event` (one of {})",
                    HOOK_EVENTS.join(", ")
                )
            } else {
                format!(
                    "[[hooks]] event `{}` is not one of {}",
                    self.event,
                    HOOK_EVENTS.join(", ")
                )
            });
        }
        if self.command.trim().is_empty() {
            return Err(format!("[[hooks]] for {} needs a `command`", self.event));
        }
        let tool_event = TOOL_EVENTS.contains(&self.event.as_str());
        if !self.tools.is_empty() && !tool_event {
            return Err(format!(
                "[[hooks]] `tools` applies to before_tool, after_tool and transform_tool_result, \
                 not {}",
                self.event
            ));
        }
        if let Some(t) = self.timeout
            && !(1..=HOOK_MAX_TIMEOUT).contains(&t)
        {
            return Err(format!(
                "[[hooks]] timeout must be 1 to {HOOK_MAX_TIMEOUT} seconds (got {t})"
            ));
        }
        match self.on_error.as_deref() {
            None | Some("continue") => {}
            Some("block") if BLOCKING_EVENTS.contains(&self.event.as_str()) => {}
            Some("block") => {
                return Err(format!(
                    "[[hooks]] on_error = \"block\" applies to before_tool and pre_llm_call, \
                     not {}",
                    self.event
                ));
            }
            Some(other) => {
                return Err(format!(
                    "[[hooks]] on_error must be \"continue\" or \"block\" (got `{other}`)"
                ));
            }
        }
        Ok(())
    }

    fn set(&mut self, key: &str, rest: &str) -> Result<(), String> {
        match key {
            "event" => self.event = parse_string(rest)?,
            "command" => self.command = parse_string(rest)?,
            "on_error" => self.on_error = Some(parse_string(rest)?),
            "tools" => self.tools = parse_string_array(rest)?,
            "timeout" => self.timeout = Some(parse_integer(rest)?),
            other => {
                return Err(format!(
                    "unknown key `{other}` in [[hooks]] (known: event, command, tools, timeout, \
                     on_error; top-level keys go before the first [[hooks]])"
                ));
            }
        }
        Ok(())
    }

    fn render(&self) -> String {
        let mut out = format!(
            "\n[[hooks]]\nevent = {}\ncommand = {}\n",
            quote(&self.event),
            quote(&self.command)
        );
        if !self.tools.is_empty() {
            let tools: Vec<String> = self.tools.iter().map(|t| quote(t)).collect();
            out.push_str(&format!("tools = [{}]\n", tools.join(", ")));
        }
        if let Some(t) = self.timeout {
            out.push_str(&format!("timeout = {t}\n"));
        }
        if let Some(on_error) = &self.on_error {
            out.push_str(&format!("on_error = {}\n", quote(on_error)));
        }
        out
    }
}

impl FileConfig {
    pub fn path(home: &Path) -> PathBuf {
        home.join(CONFIG_FILE)
    }

    /// `None` when the file does not exist (or `--ignore-user-config` is
    /// given); an error when it cannot be parsed. `${VAR}` references in
    /// the top-level values are expanded (see [`expand_vars`]).
    pub fn load(home: &Path) -> Result<Option<Self>, String> {
        let path = Self::path(home);
        // `--ignore-user-config`: the built-in defaults, except what keeps
        // the approval gate and the sandbox as strict as configured.
        if crate::overrides::ignore_user_config() {
            return match std::fs::read_to_string(&path) {
                Ok(text) => Self::parse(&text)
                    .map(|f| Some(f.safety_only()))
                    .map_err(|e| format!("{}: {e}", path.display())),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(format!("{}: {e}", path.display())),
            };
        }
        match std::fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text)
                .map(|f| {
                    // Only a file with references needs credentials.env read.
                    Some(if text.contains("${") {
                        f.expand(&config_var_lookup(home))
                    } else {
                        f
                    })
                })
                .map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Parse the flat TOML subset Oscar writes: `key = "value"` (or a
    /// single-quoted literal), comments, blank lines. Unknown keys and tables
    /// are errors, so a typo is not silently ignored.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut out = Self::default();
        // The `[[hooks]]` table being read, and the line it started on.
        let mut hook: Option<(HookEntry, usize)> = None;
        // The `[[webhooks]]` table being read, and the line it started on.
        let mut webhook: Option<(WebhookEntry, usize)> = None;
        // The `[[quick_commands]]` table being read, and its first line.
        let mut quick: Option<(QuickCommandEntry, usize)> = None;
        let finish_quick =
            |quick: Option<(QuickCommandEntry, usize)>, out: &mut Self| -> Result<(), String> {
                if let Some((entry, line)) = quick {
                    entry.check().map_err(|e| format!("line {line}: {e}"))?;
                    if out.quick_commands.iter().any(|q| q.name == entry.name) {
                        return Err(format!(
                            "line {line}: a quick command named `{}` is already defined",
                            entry.name
                        ));
                    }
                    out.quick_commands.push(entry);
                }
                Ok(())
            };
        // The `[[event_webhooks]]` table being read, and the line it started on.
        let mut event_webhook: Option<(EventWebhookEntry, usize)> = None;
        // The `[skills.<name>]` table being read.
        let mut skill: Option<String> = None;
        // The `[rooms.<name>]` table being read.
        let mut room: Option<String> = None;
        // A model table (`[model_aliases]`, `[providers.<name>]`,
        // `[models."<provider>:<model>"]`) being read, and its first line.
        let mut model_table = (crate::model_config::Table::None, 0usize);
        // The `[bundles.<name>]` table being read.
        let mut bundle: Option<String> = None;
        // The `[personalities.<name>]` table being read.
        let mut personality: Option<String> = None;
        // The `[platform_hints.<platform>]` table being read.
        let mut hint: Option<String> = None;
        let finish = |hook: Option<(HookEntry, usize)>, out: &mut Self| -> Result<(), String> {
            if let Some((entry, line)) = hook {
                entry.check().map_err(|e| format!("line {line}: {e}"))?;
                out.hooks.push(entry);
            }
            Ok(())
        };
        let finish_webhook =
            |webhook: Option<(WebhookEntry, usize)>, out: &mut Self| -> Result<(), String> {
                if let Some((entry, line)) = webhook {
                    entry.check().map_err(|e| format!("line {line}: {e}"))?;
                    if out.webhooks.iter().any(|w| w.name == entry.name) {
                        return Err(format!(
                            "line {line}: a webhook named `{}` is already defined",
                            entry.name
                        ));
                    }
                    out.webhooks.push(entry);
                }
                Ok(())
            };
        let finish_event_webhook =
            |entry: Option<(EventWebhookEntry, usize)>, out: &mut Self| -> Result<(), String> {
                if let Some((entry, line)) = entry {
                    entry.check().map_err(|e| format!("line {line}: {e}"))?;
                    out.event_webhooks.push(entry);
                }
                Ok(())
            };
        for (number, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let at = |msg: String| format!("line {}: {msg}", number + 1);
            if line.starts_with('[') {
                let header = line.split('#').next().unwrap_or("").trim();
                finish(hook.take(), &mut out)?;
                finish_webhook(webhook.take(), &mut out)?;
                finish_quick(quick.take(), &mut out)?;
                finish_event_webhook(event_webhook.take(), &mut out)?;
                let (left, started) = std::mem::take(&mut model_table);
                left.finish(&out)
                    .map_err(|e| format!("line {started}: {e}"))?;
                skill = None;
                room = None;
                bundle = None;
                personality = None;
                hint = None;
                if let Some(table) =
                    crate::model_config::Table::start(header, &mut out).map_err(at)?
                {
                    model_table = (table, number + 1);
                    continue;
                }
                if header == "[[hooks]]" {
                    hook = Some((HookEntry::default(), number + 1));
                    continue;
                }
                if header == "[[webhooks]]" {
                    webhook = Some((WebhookEntry::default(), number + 1));
                    continue;
                }
                if header == "[[quick_commands]]" {
                    quick = Some((QuickCommandEntry::default(), number + 1));
                    continue;
                }
                if header == "[[event_webhooks]]" {
                    event_webhook = Some((EventWebhookEntry::default(), number + 1));
                    continue;
                }
                if let Some(name) = skill_table(header) {
                    out.skills.entry(name.clone()).or_default();
                    skill = Some(name);
                    continue;
                }
                if let Some(name) = room_table(header) {
                    out.rooms.entry(name.clone()).or_default();
                    room = Some(name);
                    continue;
                }
                if let Some(name) = bundle_table(header) {
                    out.bundles.entry(name.clone()).or_default();
                    bundle = Some(name);
                    continue;
                }
                if let Some(name) = crate::personality::table(header) {
                    out.personalities.entry(name.clone()).or_default();
                    personality = Some(name);
                    continue;
                }
                if let Some(name) = hint_table(header) {
                    out.platform_hints.entry(name.clone()).or_default();
                    hint = Some(name);
                    continue;
                }
                if header.starts_with("[platform_hints.") {
                    return Err(at(format!(
                        "{header}: the platforms with hints are {}",
                        crate::chat_extras::HINT_PLATFORMS.join(", ")
                    )));
                }
                return Err(at(
                    "tables are not supported; use top-level keys (the tables are [[hooks]], \
                     [[webhooks]], [[event_webhooks]], [[quick_commands]], [skills.<name>], \
                     [bundles.<name>], [rooms.\"<platform>:<room>\"], \
                     [platform_hints.<platform>], [model_aliases], [providers.<name>], \
                     [models.\"<provider>:<model>\"], [provider_settings.<id>], \
                     [personalities.<name>] and [moa.<preset>])"
                        .into(),
                ));
            }
            let (key, rest) = line
                .split_once('=')
                .ok_or_else(|| at(format!("expected `key = \"value\"`, got `{line}`")))?;
            let key = key.trim();
            if model_table.0.set(&mut out, key, rest.trim()).map_err(at)? {
                continue;
            }
            if let Some((entry, _)) = hook.as_mut() {
                entry.set(key, rest.trim()).map_err(at)?;
                continue;
            }
            if let Some((entry, _)) = webhook.as_mut() {
                entry.set(key, rest.trim()).map_err(at)?;
                continue;
            }
            if let Some((entry, _)) = quick.as_mut() {
                entry.set(key, rest.trim()).map_err(at)?;
                continue;
            }
            if let Some((entry, _)) = event_webhook.as_mut() {
                entry.set(key, rest.trim()).map_err(at)?;
                continue;
            }
            if let Some(name) = &room {
                let key = key.trim_matches('"');
                if !ROOM_KEYS.contains(&key) {
                    return Err(at(format!(
                        "unknown key `{key}` in [rooms.\"{name}\"] (known: {})",
                        ROOM_KEYS.join(", ")
                    )));
                }
                let value = SettingValue::parse(rest).map_err(at)?;
                let ok = match key {
                    "require_mention" => matches!(value, SettingValue::Flag(_)),
                    "skills" => matches!(value, SettingValue::List(_)),
                    _ => matches!(value, SettingValue::Text(_)),
                };
                if !ok {
                    return Err(at(format!(
                        "`{key}` in [rooms.\"{name}\"] must be {}",
                        match key {
                            "require_mention" => "true or false",
                            "skills" => "a list of skill names, like [\"a\", \"b\"]",
                            _ => "a quoted string",
                        }
                    )));
                }
                out.rooms
                    .entry(name.clone())
                    .or_default()
                    .insert(key.to_string(), value);
                continue;
            }
            if let Some(name) = &hint {
                let key = key.trim_matches('"');
                if !HINT_KEYS.contains(&key) {
                    return Err(at(format!(
                        "unknown key `{key}` in [platform_hints.{name}] (known: {})",
                        HINT_KEYS.join(", ")
                    )));
                }
                let value = SettingValue::parse(rest).map_err(at)?;
                if !matches!(value, SettingValue::Text(_)) {
                    return Err(at(format!(
                        "`{key}` in [platform_hints.{name}] must be a quoted string"
                    )));
                }
                out.platform_hints
                    .entry(name.clone())
                    .or_default()
                    .insert(key.to_string(), value);
                continue;
            }
            if let Some(name) = &bundle {
                let key = key.trim_matches('"');
                if !BUNDLE_KEYS.contains(&key) {
                    return Err(at(format!(
                        "unknown key `{key}` in [bundles.{name}] (known: {})",
                        BUNDLE_KEYS.join(", ")
                    )));
                }
                let value = SettingValue::parse(rest).map_err(at)?;
                let ok = match key {
                    "skills" => matches!(value, SettingValue::List(_)),
                    _ => matches!(value, SettingValue::Text(_)),
                };
                if !ok {
                    return Err(at(format!(
                        "`{key}` in [bundles.{name}] must be {}",
                        if key == "skills" {
                            "a list of skill names, like [\"a\", \"b\"]"
                        } else {
                            "a quoted string"
                        }
                    )));
                }
                out.bundles
                    .entry(name.clone())
                    .or_default()
                    .insert(key.to_string(), value);
                continue;
            }
            if let Some(name) = &personality {
                let key = key.trim_matches('"');
                let value = crate::personality::check_key(name, key, rest).map_err(at)?;
                out.personalities
                    .entry(name.clone())
                    .or_default()
                    .insert(key.to_string(), value);
                continue;
            }
            if let Some(name) = &skill {
                let key = key.trim_matches('"');
                if key.is_empty() {
                    return Err(at("a setting needs a name".into()));
                }
                let value = SettingValue::parse(rest).map_err(at)?;
                out.skills
                    .entry(name.clone())
                    .or_default()
                    .insert(key.to_string(), value);
                continue;
            }
            if LIST_KEYS.contains(&key) {
                let list = if key == "allow" {
                    &mut out.allow
                } else {
                    &mut out.deny
                };
                for item in parse_list(rest.trim()).map_err(at)? {
                    if !list.contains(&item) {
                        list.push(item);
                    }
                }
                continue;
            }
            // A list setting may be written as an array; it is kept joined.
            let value =
                if rest.trim().starts_with('[') && CONNECTOR_KEYS.iter().any(|(k, _)| *k == key) {
                    parse_string_array(rest.trim()).map_err(at)?.join(", ")
                } else {
                    parse_string(rest.trim()).map_err(at)?
                };
            let value = (!value.is_empty()).then_some(value);
            match key {
                "provider" => out.provider = value,
                "model" => out.model = value,
                "base_url" => out.base_url = value,
                "workspace" => out.workspace = value,
                "approve" => out.approve = value,
                "sandbox" => out.sandbox = value,
                other if CONNECTOR_KEYS.iter().any(|(k, _)| *k == other) => {
                    if let Some(value) = value {
                        out.connectors.insert(other.to_string(), value);
                    }
                }
                other => {
                    let known: Vec<&str> = KEYS
                        .iter()
                        .copied()
                        .chain(LIST_KEYS)
                        .chain(CONNECTOR_KEYS.iter().map(|(k, _)| *k))
                        .collect();
                    return Err(at(format!(
                        "unknown key `{other}` (known: {})",
                        known.join(", ")
                    )));
                }
            }
        }
        finish(hook.take(), &mut out)?;
        finish_webhook(webhook.take(), &mut out)?;
        finish_quick(quick.take(), &mut out)?;
        finish_event_webhook(event_webhook.take(), &mut out)?;
        let (left, started) = model_table;
        left.finish(&out)
            .map_err(|e| format!("line {started}: {e}"))?;
        Ok(out)
    }

    /// Only the settings that keep Oscar as strict as configured: the
    /// approval mode, the allow and deny rules, the unattended policy and
    /// the reviewer, and the sandbox with its Docker and SSH settings. What
    /// `--ignore-user-config` keeps, so it can never loosen them.
    pub fn safety_only(self) -> Self {
        let keep = |key: &str| {
            matches!(
                key,
                "unattended_approve"
                    | "approval_timeout"
                    | "approval_model"
                    | "dangerous_session_minutes"
            ) || key.starts_with("docker_")
                || key.starts_with("ssh_")
        };
        Self {
            approve: self.approve,
            sandbox: self.sandbox,
            allow: self.allow,
            deny: self.deny,
            connectors: self
                .connectors
                .into_iter()
                .filter(|(k, _)| keep(k))
                .collect(),
            ..Self::default()
        }
    }

    /// The top-level values with `${VAR}` expanded through `lookup`; what
    /// was written is remembered for [`FileConfig::render`].
    pub fn expand(mut self, lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut expanded = BTreeMap::new();
        let mut one = |key: &str, value: &mut Option<String>| {
            if let Some(raw) = value.as_ref().filter(|v| v.contains("${")) {
                let (out, _) = expand_vars(raw, lookup);
                if &out != raw {
                    expanded.insert(key.to_string(), (raw.clone(), out.clone()));
                    *value = Some(out);
                }
            }
        };
        one("provider", &mut self.provider);
        one("model", &mut self.model);
        one("base_url", &mut self.base_url);
        one("workspace", &mut self.workspace);
        one("approve", &mut self.approve);
        one("sandbox", &mut self.sandbox);
        for (key, value) in self.connectors.iter_mut() {
            let mut slot = Some(std::mem::take(value));
            one(key, &mut slot);
            *value = slot.unwrap_or_default();
        }
        self.expanded = expanded;
        self
    }

    /// `value` of `key` as it goes into the file: as written when it is
    /// still what its `${VAR}` reference expanded to.
    fn written<'a>(&'a self, key: &str, value: &'a str) -> &'a str {
        match self.expanded.get(key) {
            Some((raw, out)) if out == value => raw,
            _ => value,
        }
    }

    /// The whole file, as Oscar writes it from nothing. Writes go through
    /// [`FileConfig::save`], which lays this over the file that is there.
    pub fn render(&self) -> String {
        let mut out = String::from(crate::config_edit::HEADER);
        for (key, value) in [
            ("provider", &self.provider),
            ("model", &self.model),
            ("base_url", &self.base_url),
            ("workspace", &self.workspace),
            ("approve", &self.approve),
            ("sandbox", &self.sandbox),
        ] {
            out.push_str(&format!(
                "{key:<9} = {}\n",
                quote(self.written(key, value.as_deref().unwrap_or("")))
            ));
        }
        // Optional components: only the ones that are set.
        for &(key, _) in CONNECTOR_KEYS {
            if let Some(value) = self.connectors.get(key) {
                out.push_str(&format!("{key} = {}\n", quote(self.written(key, value))));
            }
        }
        // Approval rules, one array each.
        for (key, list) in [("allow", &self.allow), ("deny", &self.deny)] {
            if !list.is_empty() {
                out.push_str(&format!("{key} = {}\n", render_list(list)));
            }
        }
        // Tables come last: every key after a table header belongs to it.
        for (name, settings) in &self.skills {
            out.push_str(&format!("\n[skills.{name}]\n"));
            for (key, value) in settings {
                let key = if key
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    key.clone()
                } else {
                    quote(key)
                };
                out.push_str(&format!("{key} = {}\n", value.render()));
            }
        }
        for (name, settings) in &self.bundles {
            out.push_str(&format!("\n[bundles.{name}]\n"));
            for (key, value) in settings {
                out.push_str(&format!("{key} = {}\n", value.render()));
            }
        }
        for (name, settings) in &self.personalities {
            out.push_str(&format!("\n[personalities.{name}]\n"));
            for (key, value) in settings {
                out.push_str(&format!("{key} = {}\n", value.render()));
            }
        }
        for (name, settings) in &self.rooms {
            let header = if name == "default" {
                "[rooms.default]".to_string()
            } else {
                format!("[rooms.{}]", quote(name))
            };
            out.push_str(&format!("\n{header}\n"));
            for (key, value) in settings {
                out.push_str(&format!("{key} = {}\n", value.render()));
            }
        }
        for (name, settings) in &self.platform_hints {
            out.push_str(&format!("\n[platform_hints.{name}]\n"));
            for (key, value) in settings {
                out.push_str(&format!("{key} = {}\n", value.render()));
            }
        }
        crate::model_config::render(&mut out, self);
        for hook in &self.hooks {
            out.push_str(&hook.render());
        }
        for webhook in &self.webhooks {
            out.push_str(&webhook.render());
        }
        for webhook in &self.event_webhooks {
            out.push_str(&webhook.render());
        }
        for quick in &self.quick_commands {
            out.push_str(&quick.render());
        }
        out
    }

    /// The `config.toml` value standing for variable `name`, if set.
    pub fn connector(&self, name: &str) -> Option<&str> {
        CONNECTOR_KEYS
            .iter()
            .find(|(_, var)| *var == name)
            .and_then(|(key, _)| self.connectors.get(*key))
            .map(String::as_str)
    }

    /// Whether config.toml may be written: not under
    /// `--ignore-user-config`, which must not overwrite the file it did not
    /// read. Every writer of config.toml asks.
    pub fn writable() -> Result<(), String> {
        if crate::overrides::ignore_user_config() {
            return Err(
                "--ignore-user-config: config.toml was not read, so it is not written either"
                    .into(),
            );
        }
        Ok(())
    }

    /// Write atomically (temp file + rename) over the file as it is, its
    /// comments, blank lines and order kept (see `config_edit`). Mode
    /// 0644: no secrets. Refused under `--ignore-user-config` (see
    /// [`FileConfig::writable`]).
    pub fn save(&self, home: &Path) -> Result<PathBuf, String> {
        crate::config_edit::save(home, self)
    }
}

pub(crate) fn quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

/// A TOML basic or literal string, optionally followed by a comment.
pub(crate) fn parse_string(input: &str) -> Result<String, String> {
    let mut chars = input.chars();
    let quote = chars.next().ok_or("missing value")?;
    if quote != '"' && quote != '\'' {
        return Err(format!("values must be quoted strings, got `{input}`"));
    }
    let mut out = String::new();
    let mut escaped = false;
    for c in chars.by_ref() {
        if quote == '"' && escaped {
            out.push(match c {
                'n' => '\n',
                't' => '\t',
                other => other,
            });
            escaped = false;
        } else if quote == '"' && c == '\\' {
            escaped = true;
        } else if c == quote {
            let rest: String = chars.collect();
            let rest = rest.trim();
            if !rest.is_empty() && !rest.starts_with('#') {
                return Err(format!("unexpected text after the value: `{rest}`"));
            }
            return Ok(out);
        } else {
            out.push(c);
        }
    }
    Err("unterminated string".into())
}

/// Text after a value: nothing, or a comment.
fn check_trailing(rest: &str) -> Result<(), String> {
    let rest = rest.trim();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err(format!("unexpected text after the value: `{rest}`"));
    }
    Ok(())
}

/// A non-negative TOML integer, optionally followed by a comment.
fn parse_integer(input: &str) -> Result<u64, String> {
    let digits: String = input.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        return Err(format!("expected a number, got `{input}`"));
    }
    check_trailing(&input[digits.len()..])?;
    digits
        .parse()
        .map_err(|_| format!("number out of range: `{digits}`"))
}

/// A list key's value: a one-line array, or a single string (one item; an
/// empty string is no item).
pub(crate) fn parse_list(input: &str) -> Result<Vec<String>, String> {
    let items = if input.starts_with('[') {
        parse_string_array(input)?
    } else {
        vec![parse_string(input)?]
    };
    Ok(items
        .into_iter()
        .map(|i| i.trim().to_string())
        .filter(|i| !i.is_empty())
        .collect())
}

/// A list as config.toml writes it: `["a", "b"]`.
pub(crate) fn render_list(items: &[String]) -> String {
    let quoted: Vec<String> = items.iter().map(|p| quote(p)).collect();
    format!("[{}]", quoted.join(", "))
}

/// A one-line array of strings (`["a", 'b']`), optionally followed by a
/// comment.
pub(crate) fn parse_string_array(input: &str) -> Result<Vec<String>, String> {
    let mut rest = input
        .strip_prefix('[')
        .ok_or_else(|| format!("expected an array like [\"a\", \"b\"], got `{input}`"))?
        .trim_start();
    let mut items = Vec::new();
    loop {
        if let Some(after) = rest.strip_prefix(']') {
            check_trailing(after)?;
            return Ok(items);
        }
        let quote = rest
            .chars()
            .next()
            .ok_or("unterminated array (arrays must be on one line)")?;
        if quote != '"' && quote != '\'' {
            return Err(format!("array items must be quoted strings, got `{rest}`"));
        }
        // Find the closing quote, honouring escapes in basic strings.
        let mut end = None;
        let mut escaped = false;
        for (i, c) in rest.char_indices().skip(1) {
            if quote == '"' && escaped {
                escaped = false;
            } else if quote == '"' && c == '\\' {
                escaped = true;
            } else if c == quote {
                end = Some(i);
                break;
            }
        }
        let end = end.ok_or("unterminated string")?;
        items.push(parse_string(&rest[..=end])?);
        rest = rest[end + 1..].trim_start();
        if let Some(after) = rest.strip_prefix(',') {
            rest = after.trim_start();
        } else if rest.is_empty() {
            return Err("unterminated array (arrays must be on one line)".into());
        } else if !rest.starts_with(']') {
            return Err(format!("expected `,` or `]` in the array, got `{rest}`"));
        }
    }
}

/// Write `contents` to `path` via a temp file in the same directory, created
/// with `mode` before any byte is written, then renamed into place.
pub(crate) fn write_atomic(path: &Path, contents: &str, mode: u32) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = path.parent().ok_or("path has no parent")?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let tmp = dir.join(format!(
        ".{}.tmp-{}",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("oscar"),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    file.write_all(contents.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("{}: {e}", path.display()))
}

/// `credentials.env`: API keys only, mode 0600. A value may be a
/// secret-manager reference (`op://…`, `bw://…`, `cmd:…`): it is resolved
/// when the file is loaded and kept in memory only (see `secret_refs`); the
/// file keeps the reference.
#[derive(Clone, Default)]
pub struct Credentials {
    path: PathBuf,
    /// As written in the file: what `save` writes back.
    values: BTreeMap<String, String>,
    /// References among `values`, resolved. A reference that failed has no
    /// entry, so its variable reads as unset.
    resolved: BTreeMap<String, String>,
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("path", &self.path)
            .field("names", &self.values.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl Credentials {
    pub fn path(home: &Path) -> PathBuf {
        home.join(CREDENTIALS_FILE)
    }

    pub fn load(home: &Path) -> Result<Self, String> {
        Self::load_file(home, Self::path(home))
    }

    /// The other `*.env` files directly in Oscar's home (e.g. `matrix.env`),
    /// read-only, the first file (by name) winning on a repeated name. They
    /// are consulted after `credentials.env`, so the gateway, `oscar status`
    /// and `oscar doctor` see the same settings without a shell sourcing
    /// them first. Never written: `set`/`save` belong to `credentials.env`.
    pub fn load_extra(home: &Path) -> Self {
        let credentials = Self::path(home);
        let mut files: Vec<PathBuf> = std::fs::read_dir(home)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "env"))
                    .filter(|p| *p != credentials)
                    .collect()
            })
            .unwrap_or_default();
        files.sort();
        let mut values = BTreeMap::new();
        for file in files {
            if let Ok(found) = Self::parse_file(&file) {
                for (name, value) in found {
                    values.entry(name).or_insert(value);
                }
            }
        }
        let resolved = Self::resolve_refs(home, &values);
        Self {
            path: home.to_path_buf(),
            values,
            resolved,
        }
    }

    /// Values written as secret-manager references (`op://`, `bw://`,
    /// `cmd:`), resolved; empty when there are none.
    fn resolve_refs(home: &Path, values: &BTreeMap<String, String>) -> BTreeMap<String, String> {
        if values.values().any(|v| crate::secret_refs::is_reference(v)) {
            crate::secret_refs::resolve_all(values, &crate::secret_refs::programs(home, values))
        } else {
            BTreeMap::new()
        }
    }

    fn load_file(home: &Path, path: PathBuf) -> Result<Self, String> {
        let values = Self::parse_file(&path)?;
        let resolved = Self::resolve_refs(home, &values);
        Ok(Self {
            path,
            values,
            resolved,
        })
    }

    /// `NAME=value` lines (optionally `export`ed, optionally quoted).
    fn parse_file(path: &Path) -> Result<BTreeMap<String, String>, String> {
        let mut values = BTreeMap::new();
        match std::fs::read_to_string(path) {
            Ok(text) => {
                for line in text.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    let line = line.strip_prefix("export ").unwrap_or(line);
                    if let Some((name, value)) = line.split_once('=') {
                        let value = value.trim();
                        let value = value
                            .strip_prefix('"')
                            .and_then(|v| v.strip_suffix('"'))
                            .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                            .unwrap_or(value);
                        if !value.is_empty() {
                            values.insert(name.trim().to_string(), value.to_string());
                        }
                    }
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", path.display())),
        }
        Ok(values)
    }

    pub fn file(&self) -> &Path {
        &self.path
    }

    /// The value to use: a reference resolved (`None` when it could not
    /// be), a plain value as written.
    pub fn get(&self, name: &str) -> Option<&str> {
        match self.values.get(name) {
            Some(value) if crate::secret_refs::is_reference(value) => {
                self.resolved.get(name).map(String::as_str)
            }
            other => other.map(String::as_str),
        }
    }

    /// Whether `name` is in the file (whatever its value resolves to).
    /// The names the file sets (never their values).
    pub fn names(&self) -> Vec<String> {
        self.values.keys().cloned().collect()
    }

    pub fn contains(&self, name: &str) -> bool {
        self.values.contains_key(name)
    }

    pub fn set(&mut self, name: &str, value: &str) {
        self.resolved.remove(name);
        self.values
            .insert(name.to_string(), value.trim().to_string());
    }

    /// Forget `name`; whether it was there.
    pub fn remove(&mut self, name: &str) -> bool {
        self.values.remove(name).is_some()
    }

    /// Write with mode 0600 from the first byte.
    pub fn save(&self) -> Result<(), String> {
        let mut out = String::from("# Oscar API keys. Keep this file private (mode 0600).\n");
        for (name, value) in &self.values {
            out.push_str(&format!("{name}={value}\n"));
        }
        write_atomic(&self.path, &out, 0o600)
    }

    /// Permission bits of the file, if it exists.
    pub fn mode(home: &Path) -> Option<u32> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(Self::path(home))
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    }
}

/// Where a setting came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Flag(&'static str),
    Env(String),
    File(PathBuf),
    /// Chosen because a legacy variable is set (`OPENAI_BASE_URL` →
    /// `openai-compatible`), so existing environments keep working.
    Inferred(String),
    /// Worked out from other settings (a key's prefix, a cloud region).
    Derived(String),
    Default,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flag(name) => write!(f, "flag {name}"),
            Self::Env(name) => write!(f, "env {name}"),
            Self::File(path) => write!(f, "file {}", path.display()),
            Self::Inferred(name) => write!(f, "inferred from env {name}"),
            Self::Derived(why) => write!(f, "from {why}"),
            Self::Default => f.write_str("built-in default"),
        }
    }
}

/// Values given on the command line.
#[derive(Debug, Clone, Default)]
pub struct Flags {
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
}

/// Kimi Code keys only work on Kimi Code's own endpoint.
const KIMI_CODE_BASE: &str = "https://api.kimi.com/coding";

/// The resolved provider settings, each with its source.
#[derive(Debug, Clone)]
pub struct Settings {
    pub home: PathBuf,
    pub provider: Option<(ProviderId, Source)>,
    pub model: Option<(String, Source)>,
    pub base: Option<(String, Source)>,
    /// The key and where it came from. The value is only used to build the
    /// provider; reports print the source, never the value.
    key: Option<(oscar_core::Secret, Source)>,
    /// A sign-in, AWS or Google credential for providers that use one, or
    /// why there is none.
    special: Option<Result<(Credential, Source), String>>,
    /// The saved sign-in's current access token, for model lists (it may
    /// have expired; requests refresh it).
    listing_token: Option<oscar_core::Secret>,
    pub config_exists: bool,
    /// Every key for the provider, the resolved one first, each with the
    /// variable it came from (see `failover::collect_pool`). Values are only
    /// used to build the provider.
    pool: Vec<(oscar_core::Secret, String)>,
    /// Retries after a rate limit or server error, and where that came from.
    retries: (u32, Source),
    /// The fallback chain, in order (empty when none is configured).
    pub fallbacks: Vec<crate::failover::Fallback>,
    /// OpenRouter provider routing (sent only to OpenRouter), and notes on
    /// values that could not be used.
    pub routing: oscar_providers::routing::Routing,
    pub routing_notes: Vec<String>,
    /// The named custom provider (`[providers.<name>]`) when the provider is
    /// one; `provider` is then the `custom` row.
    pub custom: Option<crate::model_config::CustomProvider>,
    /// Which key of a pool a request starts with (`pool_strategy`).
    pub pool_strategy: oscar_providers::Strategy,
    /// Notes on settings that could not be used (`pool_strategy`), for
    /// `oscar doctor`.
    pub notes: Vec<String>,
    /// The built-in provider's own request settings
    /// (`[provider_settings.<id>]`), when it has any.
    pub tuned: Option<crate::model_config::ProviderSettings>,
    /// A mixture-of-agents choice (`moa:<preset>`): these settings are its
    /// aggregator's, and the references are here (see `moa`).
    pub moa: Option<crate::moa::Plan>,
}

/// Providers auto-detection tries when none is configured, in this order:
/// the first whose key is in the environment or credentials.env (or, for a
/// sign-in provider, that is signed in) is used.
pub const AUTO_ORDER: &[&str] = &[
    "openrouter",
    "anthropic",
    "openai-compatible",
    "openai-codex",
    "opencode-go",
    "gemini",
    "deepseek",
    "xai",
    "zai",
    "kimi-coding",
    "minimax",
    "alibaba",
    "nebius-token-factory",
    "fireworks",
    "deepinfra",
    "huggingface",
    "nvidia",
    "opencode-zen",
    "ai-gateway",
    "kilocode",
    "novita",
    "gmi",
    "ollama-cloud",
];

impl Settings {
    /// Resolve from flags, an environment lookup, `config.toml` and
    /// `credentials.env`. `env` is a parameter so precedence is testable.
    /// The fallback chain (`fallback`) is resolved too, each entry like a
    /// primary of its own.
    pub fn resolve(
        home: &Path,
        flags: &Flags,
        env: &dyn Fn(&str) -> Option<String>,
        file: Option<&FileConfig>,
        credentials: &Credentials,
    ) -> Result<Self, String> {
        let mut settings = Self::resolve_one(home, flags, env, file, credentials)?;
        let lookup = |name: &str| {
            env(name)
                .filter(|v| !v.trim().is_empty())
                .or_else(|| credentials.get(name).map(str::to_string))
                .or_else(|| file.and_then(|f| f.connector(name)).map(str::to_string))
        };
        settings.retries = crate::failover::retries(&lookup);
        (settings.routing, settings.routing_notes) =
            oscar_providers::routing::Routing::from_lookup(&lookup);
        if let Some(raw) = lookup("OSCAR_POOL_STRATEGY") {
            match oscar_providers::Strategy::parse(&raw) {
                Some(strategy) => settings.pool_strategy = strategy,
                None => settings.notes.push(format!(
                    "pool_strategy `{raw}` is not fill_first, round_robin or least_used; \
                     using fill_first"
                )),
            }
        }
        if settings.provider_id().is_none() {
            return Ok(settings);
        }
        let primary = settings.provider_label().unwrap_or_default();
        let chain = lookup("OSCAR_FALLBACK").unwrap_or_default();
        for (entry, parsed) in crate::failover::parse_chain_in(&chain, file) {
            let resolved = parsed.and_then(|(provider, model)| {
                let flags = Flags {
                    provider: Some(provider.clone()),
                    model: Some(model),
                    base_url: None,
                };
                let mut fallback = Self::resolve_one(home, &flags, env, file, credentials)?;
                // The same provider with another model: same endpoint.
                if provider == primary {
                    fallback.base = settings.base.clone();
                }
                fallback.retries = settings.retries.clone();
                fallback.routing = settings.routing.clone();
                fallback.pool_strategy = settings.pool_strategy;
                Ok(fallback)
            });
            settings
                .fallbacks
                .push(crate::failover::Fallback { entry, resolved });
        }
        Ok(settings)
    }

    /// Settings for another provider and model, resolved the way the main
    /// ones are: its key (environment, credentials.env or a sign-in), base
    /// URL, key pool, retries and the fallback chain. For helpers that run
    /// on another provider.
    pub fn for_provider(home: &Path, provider: ProviderId, model: &str) -> Result<Self, String> {
        let file = FileConfig::load(home)?;
        let credentials = Credentials::load(home)?;
        let flags = Flags {
            provider: Some(provider.id().to_string()),
            model: Some(model.to_string()),
            base_url: None,
        };
        Self::resolve(
            home,
            &flags,
            &|name| std::env::var(name).ok(),
            file.as_ref(),
            &credentials,
        )
    }

    pub(crate) fn resolve_one(
        home: &Path,
        flags: &Flags,
        env: &dyn Fn(&str) -> Option<String>,
        file: Option<&FileConfig>,
        credentials: &Credentials,
    ) -> Result<Self, String> {
        let env = |name: &str| env(name).filter(|v| !v.trim().is_empty());
        let config_path = FileConfig::path(home);
        use crate::model_config::ProviderChoice;
        // `auto` (or nothing at all): detected from the keys present below.
        let parse =
            |value: &str, source: Source| -> Result<Option<(ProviderChoice, Source)>, String> {
                if value.trim().eq_ignore_ascii_case("auto") {
                    return Ok(None);
                }
                crate::model_config::parse_provider(value, file)
                    .map(|p| Some((p, source.clone())))
                    .ok_or_else(|| {
                        format!(
                            "unknown provider `{value}` ({source}); known: {}",
                            crate::model_config::known_providers(file)
                        )
                    })
            };
        let file_provider = file
            .and_then(|f| f.provider.as_deref())
            .map(|p| parse(p, Source::File(config_path.clone())))
            .transpose()?
            .flatten();

        let chosen = if let Some(p) = &flags.provider {
            parse(p, Source::Flag("--provider"))?
        } else if let Some(p) = env("OSCAR_PROVIDER") {
            parse(&p, Source::Env("OSCAR_PROVIDER".into()))?
        } else {
            file_provider.clone()
        };
        let mut auto_model = false;
        let chosen = match chosen {
            Some(chosen) => Some(chosen),
            None if env("OPENAI_BASE_URL").is_some() => Some((
                ProviderChoice::Builtin(ProviderId::OpenAiCompatible),
                Source::Inferred("OPENAI_BASE_URL".into()),
            )),
            None if env("OPENAI_API_KEY").is_some() => Some((
                ProviderChoice::Builtin(ProviderId::OpenAiCompatible),
                Source::Inferred("OPENAI_API_KEY".into()),
            )),
            None => auto_detect(home, &env, credentials).map(|(p, why)| {
                auto_model = true;
                (
                    ProviderChoice::Builtin(p),
                    Source::Derived(format!("auto-detected: {why}")),
                )
            }),
        };
        // `moa:<preset>`: the aggregator's settings, with the references.
        if let Some((ProviderChoice::Moa, _)) = &chosen {
            let file_is_moa = matches!(&file_provider, Some((ProviderChoice::Moa, _)));
            let preset = flags
                .model
                .clone()
                .or_else(|| env("OSCAR_MODEL"))
                .or_else(|| file.filter(|_| file_is_moa).and_then(|f| f.model.clone()));
            return crate::moa::resolve(home, preset, &env, file, credentials);
        }
        let provider = chosen.as_ref().map(|(c, s)| (c.id(), s.clone()));
        let custom = match &chosen {
            Some((ProviderChoice::Custom(c), _)) => Some(c.as_ref().clone()),
            _ => None,
        };
        let label = chosen.as_ref().map(|(c, _)| c.label());

        // The file's model and base URL belong to the file's provider: if the
        // environment switched provider, they no longer apply.
        let file_applies = |_: ProviderId| match &file_provider {
            Some((fp, _)) => Some(fp.label()) == label,
            None => true,
        };

        let mut settings = Self {
            home: home.to_path_buf(),
            provider: provider.clone(),
            model: None,
            base: None,
            key: None,
            special: None,
            listing_token: None,
            config_exists: file.is_some(),
            pool: Vec::new(),
            retries: (crate::failover::DEFAULT_RETRIES, Source::Default),
            fallbacks: Vec::new(),
            routing: Default::default(),
            routing_notes: Vec::new(),
            custom: custom.clone(),
            pool_strategy: Default::default(),
            notes: Vec::new(),
            tuned: None,
            moa: None,
        };
        let Some((p, _)) = provider else {
            return Ok(settings);
        };
        // A built-in provider's own timeouts, streaming and retries.
        if custom.is_none() {
            settings.tuned = file.and_then(|f| f.provider_settings.get(p.id()).cloned());
        }
        let spec = p.spec();
        settings.model = flags
            .model
            .clone()
            .map(|m| (m, Source::Flag("--model")))
            .or_else(|| env("OSCAR_MODEL").map(|m| (m, Source::Env("OSCAR_MODEL".into()))))
            .or_else(|| {
                spec.model_env
                    .filter(|_| custom.is_none())
                    .and_then(|name| env(name).map(|m| (m, Source::Env(name.into()))))
            })
            .or_else(|| {
                file.filter(|_| file_applies(p))
                    .and_then(|f| f.model.clone())
                    .map(|m| (m, Source::File(config_path.clone())))
            })
            .or_else(|| {
                // An auto-detected provider with no model chosen: the first
                // model its table row suggests that the provider still
                // lists (as last fetched; providers retire models), else
                // the first.
                if !auto_model {
                    return None;
                }
                let base = env(spec.base_env);
                let cache = home.join("cache");
                spec.fallback_models
                    .iter()
                    .find(|m| !oscar_providers::retired(p, base.as_deref(), m, &cache))
                    .or(spec.fallback_models.first())
                    .map(|m| {
                        (
                            m.to_string(),
                            Source::Derived("the auto-detected provider's suggested model".into()),
                        )
                    })
            })
            .map(|(m, s)| {
                // A model named by an alias of this provider's own.
                let (named, model) = crate::model_config::split_spec(&m, file);
                let model = match named {
                    Some(n) if Some(n.label()) == label => model,
                    Some(_) => m,
                    None => model,
                };
                (oscar_providers::normalize_model(p, &model), s)
            });
        if let Some(custom) = &custom {
            // A custom provider: its base URL (a flag may still point it
            // elsewhere) and its own key.
            settings.base = flags
                .base_url
                .clone()
                .map(|b| (b, Source::Flag("--base-url")))
                .or_else(|| {
                    custom.base_url.clone().map(|b| {
                        (
                            b,
                            Source::Derived(format!("[providers.{}] in config.toml", custom.name)),
                        )
                    })
                });
            if let Some(var) = &custom.key_env {
                settings.key = env(var)
                    .map(|k| (oscar_core::Secret::new(k), Source::Env(var.clone())))
                    .or_else(|| {
                        credentials.get(var).map(|k| {
                            (
                                oscar_core::Secret::new(k),
                                Source::File(credentials.file().to_path_buf()),
                            )
                        })
                    });
                if settings.key.is_none() {
                    settings.special = Some(Err(format!(
                        "{var} is not set (key_env of [providers.{}]): export it, or add \
                         `{var}=...` to {} (mode 0600)",
                        custom.name,
                        Credentials::path(home).display()
                    )));
                }
                let names = crate::failover::pool_names_for(&[var.as_str()]);
                settings.pool = crate::failover::collect_pool_named(
                    &names,
                    var,
                    settings.key.as_ref(),
                    &|name| env(name).or_else(|| credentials.get(name).map(str::to_string)),
                );
            } else if !custom.key_cmd.is_empty() {
                match crate::model_config::run_key_cmd(&custom.name, &custom.key_cmd) {
                    Ok(key) => {
                        settings.key = Some((
                            oscar_core::Secret::new(key),
                            Source::Derived(format!("key_cmd of [providers.{}]", custom.name)),
                        ))
                    }
                    Err(why) => settings.special = Some(Err(why)),
                }
            }
            return Ok(settings);
        }
        let explicit_base = flags
            .base_url
            .clone()
            .map(|b| (b, Source::Flag("--base-url")))
            .or_else(|| env(spec.base_env).map(|b| (b, Source::Env(spec.base_env.into()))))
            .or_else(|| {
                file.filter(|_| file_applies(p))
                    .and_then(|f| f.base_url.clone())
                    .map(|b| (b, Source::File(config_path.clone())))
            });
        settings.key = spec
            .key_envs()
            .find_map(|name| {
                env(name).map(|k| (oscar_core::Secret::new(k), Source::Env(name.into())))
            })
            .or_else(|| {
                spec.key_envs().find_map(|name| {
                    credentials.get(name).map(|k| {
                        (
                            oscar_core::Secret::new(k),
                            Source::File(credentials.file().to_path_buf()),
                        )
                    })
                })
            });

        settings.pool = crate::failover::collect_pool(p, settings.key.as_ref(), &|name| {
            env(name).or_else(|| credentials.get(name).map(str::to_string))
        });

        // Credentials other than a key, and the base URL they imply.
        let mut implied_base: Option<(String, Source)> = None;
        match spec.auth {
            Auth::OAuth(_) if settings.key.is_none() => {
                let endpoints = oscar_providers::oauth::Endpoints::from_env(&|k| env(k));
                let path = oscar_providers::oauth::token_path(home, p);
                settings.special = Some(match oscar_providers::oauth::load(home, p) {
                    Ok(Some(record)) => {
                        settings.listing_token =
                            Some(oscar_core::Secret::new(record.access_token.clone()));
                        if let Some(base) = record.base_url.clone() {
                            implied_base = Some((base, Source::File(path.clone())));
                        }
                        oscar_providers::oauth::StoreSource::new(home, p, endpoints)
                            .map(|source| {
                                (
                                    Credential::Token(std::sync::Arc::new(source)),
                                    Source::File(path.clone()),
                                )
                            })
                            .ok_or_else(|| format!("{p} has no sign-in flow"))
                    }
                    Ok(None) => Err(not_signed_in(p)),
                    Err(e) => Err(e),
                });
            }
            Auth::Aws => {
                // The region picks the endpoint whether a Bedrock API key or
                // AWS keys authenticate.
                let base = explicit_base.as_ref().map(|(b, _)| b.as_str());
                let region = base
                    .and_then(oscar_providers::bedrock::region_of)
                    .unwrap_or_else(|| oscar_providers::bedrock::region(&|k| env(k)));
                if region != oscar_providers::bedrock::DEFAULT_REGION {
                    implied_base = Some((
                        oscar_providers::bedrock::runtime_url(&region),
                        Source::Derived(format!("AWS region {region}")),
                    ));
                }
                if settings.key.is_none() {
                    settings.special = Some(
                        oscar_providers::bedrock::AwsCredentials::resolve(&|k| env(k), &region)
                            .map(|creds| {
                                let source = Source::Derived(creds.source.clone());
                                (Credential::Aws(creds), source)
                            }),
                    );
                }
            }
            Auth::Google => {
                settings.special = Some(
                    oscar_providers::vertex::GoogleAuth::resolve(&|k| env(k)).map(|auth| {
                        implied_base = Some((
                            auth.endpoint(),
                            Source::Derived(format!(
                                "Vertex project {}, region {}",
                                auth.project, auth.region
                            )),
                        ));
                        let source = Source::File(PathBuf::from(&auth.source));
                        (Credential::Token(std::sync::Arc::new(auth)), source)
                    }),
                );
            }
            _ => {}
        }
        if spec.id == "kimi-coding"
            && settings
                .key
                .as_ref()
                .is_some_and(|(k, _)| k.expose().starts_with("sk-kimi-"))
        {
            implied_base = Some((
                KIMI_CODE_BASE.to_string(),
                Source::Derived("the Kimi Code key (sk-kimi-)".into()),
            ));
        }
        settings.base = Some(
            explicit_base
                .or(implied_base)
                .unwrap_or_else(|| (spec.default_base.to_string(), Source::Default)),
        );
        Ok(settings)
    }

    pub fn provider_id(&self) -> Option<ProviderId> {
        self.provider.as_ref().map(|(p, _)| *p)
    }

    /// The provider as people name it: a custom provider's name, `moa` for
    /// a mixture of agents, else the table id.
    pub fn provider_label(&self) -> Option<String> {
        if self.moa.is_some() {
            return Some("moa".into());
        }
        match (&self.custom, self.provider_id()) {
            (Some(custom), _) => Some(custom.name.clone()),
            (None, Some(p)) => Some(p.id().to_string()),
            _ => None,
        }
    }

    /// `provider:model` as written in `/model`, fallback lists and pickers
    /// (`moa:<preset>` for a mixture of agents).
    pub fn spec_label(&self) -> Option<String> {
        if let Some(plan) = &self.moa {
            return Some(format!("moa:{}", plan.preset));
        }
        Some(format!("{}:{}", self.provider_label()?, self.model_id()?))
    }

    pub fn model_id(&self) -> Option<&str> {
        self.model.as_ref().map(|(m, _)| m.as_str())
    }

    /// Where the key comes from, never the key.
    pub fn key_source(&self) -> Option<&Source> {
        self.key.as_ref().map(|(_, s)| s)
    }

    /// The API key, or a saved sign-in's current access token (for model
    /// lists; requests refresh it as needed).
    pub fn key(&self) -> Option<&str> {
        self.key
            .as_ref()
            .map(|(k, _)| k.expose())
            .or_else(|| self.listing_token.as_ref().map(|t| t.expose()))
    }

    /// The API key only.
    pub fn api_key(&self) -> Option<&str> {
        self.key.as_ref().map(|(k, _)| k.expose())
    }

    /// Every key for the provider, the resolved one first, with the
    /// variable each came from.
    pub fn pool(&self) -> &[(oscar_core::Secret, String)] {
        &self.pool
    }

    /// Retries after a rate limit or server error, and their source.
    pub fn retries(&self) -> (u32, Source) {
        self.retries.clone()
    }

    /// The same settings without the fallback chain (side models, such as
    /// a vision helper, must not fall back to unrelated models).
    pub fn without_fallback(&self) -> Self {
        let mut out = self.clone();
        out.fallbacks.clear();
        out
    }

    /// The sign-in / AWS / Google credential and its source, or why it is
    /// missing; `None` for providers that take a plain key.
    pub fn special(&self) -> Option<&Result<(Credential, Source), String>> {
        self.special.as_ref()
    }

    /// A token for the model list: the key, or a sign-in token refreshed if
    /// it has expired.
    pub async fn listing_key(&self) -> Option<String> {
        if let Some(key) = self.api_key() {
            return Some(key.to_string());
        }
        match &self.special {
            Some(Ok((Credential::Token(source), _))) => source
                .token(false)
                .await
                .ok()
                .map(|t| t.expose().to_string()),
            _ => None,
        }
    }

    /// What is missing, phrased so the user knows exactly what to set.
    pub fn missing_provider_message(&self) -> String {
        format!(
            "no provider configured. Run `oscar setup` on a terminal to write {} and {}, \
             or set OSCAR_PROVIDER (see `oscar setup` for the list, e.g. {}), OSCAR_MODEL and \
             the provider's key (OPENCODE_GO_API_KEY, OPENROUTER_API_KEY, OPENAI_API_KEY, \
             ANTHROPIC_API_KEY, ...), or sign in with `oscar auth login <provider>`.",
            FileConfig::path(&self.home).display(),
            Credentials::path(&self.home).display(),
            "opencode-go, openrouter, openai-compatible, anthropic, openai-codex"
        )
    }

    /// The `doctor` lines for OpenRouter provider routing: shown when the
    /// provider (or a fallback) is OpenRouter, or routing is configured.
    pub fn routing_report(&self) -> Vec<(&'static str, String)> {
        let openrouter = self.provider_id() == Some(ProviderId::OpenRouter)
            || self.fallbacks.iter().any(|f| {
                f.resolved
                    .as_ref()
                    .is_ok_and(|s| s.provider_id() == Some(ProviderId::OpenRouter))
            });
        if !openrouter && self.routing.is_empty() && self.routing_notes.is_empty() {
            return Vec::new();
        }
        let mut lines = vec![(
            "routing",
            if openrouter {
                format!("OpenRouter: {}", self.routing.describe())
            } else {
                format!(
                    "{} (not sent: only OpenRouter takes provider routing)",
                    self.routing.describe()
                )
            },
        )];
        for note in &self.routing_notes {
            lines.push(("  note", note.clone()));
        }
        lines
    }

    /// The provider/model/base target, or a precise error.
    pub fn target(&self) -> Result<Target, String> {
        let (provider, _) = self
            .provider
            .as_ref()
            .ok_or_else(|| self.missing_provider_message())?;
        let (model, _) = self.model.as_ref().ok_or_else(|| {
            format!(
                "no model selected for {provider}: run `oscar model set <id>` (see `oscar model list`), \
                 set OSCAR_MODEL, or pass --model"
            )
        })?;
        let base = self.base.as_ref().map(|(b, _)| b.as_str());
        // The APIs the provider's model list (as last fetched) says serve
        // the model: a model whose family's usual API does not serve it
        // goes to one that does.
        let listed = self
            .custom
            .is_none()
            .then(|| oscar_providers::cached_catalog(*provider, base, &self.home.join("cache")))
            .flatten()
            .and_then(|list| list.find(model).map(|e| e.apis.clone()))
            .unwrap_or_default();
        Ok(Target::new(*provider, model, base)
            .with_listed_apis(listed)
            .with_routing(self.routing.to_json())
            .with_custom(self.custom.as_ref().map(|c| c.wire()))
            .with_streaming(self.tuned.as_ref().and_then(|t| t.streaming))
            .with_native_search(native_search_on(&self.home)))
    }

    /// The error for a missing credential: names the variable and the file,
    /// or the sign-in command.
    pub fn missing_key_message(&self, provider: ProviderId) -> String {
        let spec = provider.spec();
        if let Some(Err(why)) = &self.special {
            return why.clone();
        }
        // Set, as a reference that could not be read: say that, not "unset".
        if let Some((kind, why)) = crate::secret_refs::failure(spec.key_env) {
            return format!(
                "{} in {} refers to {kind}, and it could not be read: {why}",
                spec.key_env,
                Credentials::path(&self.home).display()
            );
        }
        match spec.auth {
            Auth::OAuth(_) => not_signed_in(provider),
            _ => format!(
                "{} is not set: export it, or add `{}=...` to {} (mode 0600; `oscar setup` writes it)",
                spec.key_env,
                spec.key_env,
                Credentials::path(&self.home).display()
            ),
        }
    }

    /// Whether this provider may be used without any credential (local
    /// servers; Claude Code, whose own program holds its sign-in).
    pub fn keyless(&self, provider: ProviderId) -> bool {
        let spec = provider.spec();
        spec.auth == Auth::OptionalKey
            || spec.auth == Auth::Program
            || (spec.id == "actual"
                && self
                    .base
                    .as_ref()
                    .is_some_and(|(b, _)| oscar_providers::registry::is_loopback(b)))
    }

    /// The credential to build the provider with, or a precise error.
    pub fn credential(&self, provider: ProviderId) -> Result<Credential, String> {
        if let Some((key, _)) = &self.key {
            return Ok(Credential::Key(key.clone()));
        }
        match &self.special {
            Some(Ok((credential, _))) => Ok(credential.clone()),
            Some(Err(why)) => Err(why.clone()),
            None if self.keyless(provider) => Ok(Credential::None),
            None => Err(self.missing_key_message(provider)),
        }
    }

    /// A ready provider and the model id to send, or a precise error: the
    /// configured provider (with its key pool and retries) and, when a
    /// fallback chain is configured, the fallbacks behind it. A fallback
    /// that cannot be built is left out with a warning (`oscar doctor`
    /// says why). A mixture of agents wraps the aggregator so built with its
    /// references.
    pub fn build(&self) -> Result<(Box<dyn oscar_core::Provider>, String), String> {
        let (provider, model) = self.build_primary()?;
        match &self.moa {
            Some(plan) => Ok((crate::moa::wrap(plan, provider)?, model)),
            None => Ok((provider, model)),
        }
    }

    /// [`Settings::build`] without the mixture.
    fn build_primary(&self) -> Result<(Box<dyn oscar_core::Provider>, String), String> {
        let target = self.target()?;
        let primary = self.build_target(&target)?;
        let mut fallbacks = Vec::new();
        for fallback in &self.fallbacks {
            let built = fallback.resolved.clone().and_then(|settings| {
                let target = settings.target()?;
                let provider = settings.build_target(&target)?;
                Ok(oscar_providers::Candidate {
                    label: target.label().to_string(),
                    context: crate::failover::context_window(&settings, &target),
                    model: target.model,
                    provider,
                })
            });
            match built {
                Ok(candidate) => fallbacks.push(candidate),
                // Once: a chain is built again for every model switch, and
                // for every turn of a surface that builds per turn.
                Err(why) => {
                    crate::notes::warn_once(&format!(
                        "fallback {} left out: {why}",
                        fallback.entry
                    ));
                }
            }
        }
        if fallbacks.is_empty() {
            return Ok((Box::new(primary), target.model));
        }
        let primary = oscar_providers::Candidate {
            label: target.label().to_string(),
            context: crate::failover::context_window(self, &target),
            model: target.model.clone(),
            provider: primary,
        };
        Ok((
            Box::new(oscar_providers::Failover::new(primary, fallbacks)),
            target.model,
        ))
    }

    /// One provider for `target`: a key pool when there are several keys,
    /// wrapped in retries when they are on.
    pub(crate) fn build_target(
        &self,
        target: &Target,
    ) -> Result<std::sync::Arc<dyn oscar_core::Provider>, String> {
        use oscar_providers::failover::{Cooldowns, PoolKey, Pooled, Retrying, backoff};
        use std::sync::Arc;
        // Every provider is built here (a model, a fallback behind it, a
        // side task's, a helper's, a mixture's reference).
        if target.provider.id() == oscar_providers::claude_code::ID
            && let Some(why) = claude_code_refused()
        {
            return Err(why.to_string());
        }
        let credential = self.credential(target.provider)?;
        // A custom provider's own read limit.
        if let Some(secs) = self.custom.as_ref().and_then(|c| c.request_timeout) {
            let limit = std::time::Duration::from_secs(secs.clamp(5, 86_400));
            oscar_providers::http::set_base_timeout(&target.base, limit);
            oscar_providers::http::set_base_timeout(&target.effective_base(), limit);
        }
        // A custom provider's own CA (its `ca_bundle`), besides the usual roots.
        if let Some(raw) = self.custom.as_ref().and_then(|c| c.ca_bundle.as_deref()) {
            let bundle = crate::net_trust::resolve(&self.home, raw);
            oscar_providers::http::set_base_ca_bundle(&target.base, &bundle);
            oscar_providers::http::set_base_ca_bundle(&target.effective_base(), &bundle);
        }
        // A built-in provider's own read and connect limits.
        if let Some(tuned) = &self.tuned {
            tuned.apply_to(target);
        }
        let provider: Arc<dyn oscar_core::Provider> = match credential {
            Credential::Key(_) if self.pool.len() > 1 => {
                let mut keys = Vec::new();
                for (i, (key, _)) in self.pool.iter().enumerate() {
                    let adapter =
                        oscar_providers::build(target, key.expose()).map_err(|e| e.to_string())?;
                    keys.push(PoolKey {
                        index: i + 1,
                        print: oscar_providers::failover::fingerprint(
                            target.provider,
                            key.expose(),
                        ),
                        adapter: Arc::from(adapter),
                    });
                }
                Arc::new(
                    Pooled::new(
                        target.provider,
                        keys,
                        Cooldowns::at(Cooldowns::file(&self.home)),
                    )
                    .with_strategy(self.pool_strategy),
                )
            }
            credential => Arc::from(
                oscar_providers::build_with(target, credential).map_err(|e| e.to_string())?,
            ),
        };
        let retries = self
            .tuned
            .as_ref()
            .and_then(|t| t.max_retries)
            .unwrap_or(self.retries.0);
        let delays = backoff(retries);
        Ok(if delays.is_empty() {
            provider
        } else {
            Arc::new(Retrying::new(provider, delays))
        })
    }
}

/// Why nothing in this process may run on Claude Code, once
/// [`refuse_claude_code`] said so.
static CLAUDE_CODE_REFUSED: std::sync::OnceLock<&'static str> = std::sync::OnceLock::new();

/// From now on nothing in this process is built on Claude Code (`why` is
/// the error): no model, no fallback behind one, no side task's model, no
/// helper's, no mixture's reference. For `oscar api serve`, which can
/// serve other programs and people, while Claude Code runs on one person's
/// own subscription.
pub fn refuse_claude_code(why: &'static str) {
    let _ = CLAUDE_CODE_REFUSED.set(why);
}

/// Why Claude Code may not be used in this process, if it may not.
pub fn claude_code_refused() -> Option<&'static str> {
    CLAUDE_CODE_REFUSED.get().copied()
}

/// The error for a sign-in provider without a saved sign-in.
pub fn not_signed_in(provider: ProviderId) -> String {
    let spec = provider.spec();
    let alternative = if spec.key_env.is_empty() {
        String::new()
    } else {
        format!(", or set {}", spec.key_env)
    };
    format!("{provider} is not signed in: run `oscar auth login {provider}`{alternative}")
}

/// The provider auto-detection picks when none is configured (see
/// [`AUTO_ORDER`]), and why: the first with a key in the environment or
/// credentials.env, or a saved sign-in.
pub fn auto_detect(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    credentials: &Credentials,
) -> Option<(ProviderId, String)> {
    AUTO_ORDER
        .iter()
        .filter_map(|id| ProviderId::parse(id))
        .find_map(|provider| {
            has_credential(home, env, credentials, provider).map(|why| (provider, why))
        })
}

/// Why `provider` has a credential here (a key in the environment or
/// credentials.env, or a saved sign-in), never the value; `None` if it
/// has none.
pub fn has_credential(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    credentials: &Credentials,
    provider: ProviderId,
) -> Option<String> {
    use oscar_providers::oauth::LoginState;
    let spec = provider.spec();
    for var in spec.key_envs() {
        if env(var).is_some_and(|v| !v.trim().is_empty()) {
            return Some(format!("{var} is set"));
        }
        if credentials.get(var).is_some() {
            return Some(format!("{var} is in credentials.env"));
        }
    }
    if spec.is_oauth()
        && matches!(
            oscar_providers::oauth::login_state(home, provider),
            LoginState::SignedIn { .. }
                | LoginState::Expired {
                    refreshable: true,
                    ..
                }
        )
    {
        return Some(format!("signed in to {provider}"));
    }
    None
}

/// Every built-in provider with a credential here ([`has_credential`]):
/// those of [`AUTO_ORDER`] first, in that order, then the rest. Local,
/// keyless providers are not listed (nothing says they are running).
pub fn usable_providers(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    credentials: &Credentials,
) -> Vec<ProviderId> {
    let rank = |p: &ProviderId| {
        AUTO_ORDER
            .iter()
            .position(|id| *id == p.id())
            .unwrap_or(AUTO_ORDER.len())
    };
    let mut out: Vec<ProviderId> = ProviderId::ALL
        .into_iter()
        .filter(|p| has_credential(home, env, credentials, *p).is_some())
        .collect();
    out.sort_by_key(rank);
    out
}

impl Settings {
    /// Settings for a model choice (`provider:model`, a custom provider's
    /// `<name>:<model>`, an alias, or a model of the configured provider),
    /// resolved the way the main ones are, with the fallback chain.
    pub fn for_spec(home: &Path, spec: &str) -> Result<Self, String> {
        let file = FileConfig::load(home)?;
        let credentials = Credentials::load(home)?;
        let (provider, model) = crate::model_config::split_spec(spec, file.as_ref());
        let flags = Flags {
            provider: provider.map(|p| p.label()),
            model: Some(model),
            base_url: None,
        };
        Self::resolve(
            home,
            &flags,
            &|name| crate::secret_refs::env_var(home, name),
            file.as_ref(),
            &credentials,
        )
    }
}

/// `web_search_native` (off unless set): the provider's own web search,
/// where it has one, instead of Oscar's `web_search` tool.
pub(crate) fn native_search_on(home: &Path) -> bool {
    oscar_tools::search::switch(
        crate::connectors::Lookup::load(home).get("OSCAR_WEB_SEARCH_NATIVE"),
        false,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_expand_and_unknown_ones_stay_as_written() {
        let env = env_of(&[("HOST", "example.org"), ("PORT", "8443")]);
        assert_eq!(
            expand_vars("https://${HOST}:${PORT}/v1", &env),
            ("https://example.org:8443/v1".to_string(), Vec::new())
        );
        let (out, missing) = expand_vars("${NOPE}-${HOST}-${NOPE}", &env);
        assert_eq!(out, "${NOPE}-example.org-${NOPE}");
        assert_eq!(missing, ["NOPE"]);
        // Escaped, unterminated and malformed references are left alone.
        assert_eq!(expand_vars("$${HOST}", &env).0, "${HOST}");
        assert_eq!(expand_vars("a ${HOST", &env).0, "a ${HOST");
        assert_eq!(expand_vars("${1X} ${a-b}", &env).0, "${1X} ${a-b}");
        assert_eq!(expand_vars("no references", &env).0, "no references");
    }

    #[test]
    fn expanded_values_are_written_back_as_references() {
        let env = env_of(&[("MODEL_ID", "glm-5.3"), ("THEME", "gruvbox")]);
        let file = FileConfig::parse(
            "provider = \"openrouter\"\nmodel = \"${MODEL_ID}\"\ntheme = \"${THEME}\"\n",
        )
        .unwrap()
        .expand(&env);
        assert_eq!(file.model.as_deref(), Some("glm-5.3"));
        assert_eq!(file.connectors["theme"], "gruvbox");
        let text = file.render();
        assert!(
            text.contains("\"${MODEL_ID}\"") && text.contains("\"${THEME}\""),
            "{text}"
        );
        assert!(!text.contains("glm-5.3"), "{text}");
        // A value changed since is written as it is now.
        let mut changed = file.clone();
        changed.model = Some("other".into());
        let text = changed.render();
        assert!(
            text.contains("\"other\"") && !text.contains("${MODEL_ID}"),
            "{text}"
        );
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    fn file() -> FileConfig {
        FileConfig::parse(
            r#"
            # comment
            provider  = "opencode-go"
            model     = "deepseek-v4.1-flash"
            base_url  = ""            # optional override
            workspace = "/root/oscar-test-ws"
            approve   = "ask"
            "#,
        )
        .unwrap()
    }

    #[test]
    fn the_documented_config_parses() {
        let f = file();
        assert_eq!(f.provider.as_deref(), Some("opencode-go"));
        assert_eq!(f.model.as_deref(), Some("deepseek-v4.1-flash"));
        assert_eq!(f.base_url, None, "empty string means unset");
        assert_eq!(f.workspace.as_deref(), Some("/root/oscar-test-ws"));
        assert_eq!(
            FileConfig::parse(&f.render()).unwrap(),
            f,
            "render round-trips"
        );
    }

    #[test]
    fn typos_and_unquoted_values_are_errors() {
        assert!(
            FileConfig::parse("modle = \"x\"")
                .unwrap_err()
                .contains("unknown key")
        );
        assert!(
            FileConfig::parse("model = x")
                .unwrap_err()
                .contains("quoted")
        );
        assert!(FileConfig::parse("[model]").unwrap_err().contains("tables"));
        assert!(
            FileConfig::parse("model = \"x")
                .unwrap_err()
                .contains("unterminated")
        );
    }

    #[test]
    fn hooks_tables_parse_render_and_round_trip() {
        let f = FileConfig::parse(
            r#"
            model = "m"
            [[hooks]]
            event = "before_tool"
            command = "~/bin/guard.sh"   # checks commands
            tools = ["bash", 'write_file',]
            timeout = 5
            on_error = "block"

            [[hooks]]  # a second one
            event = "turn_end"
            command = "notify-send \"done\""
            "#,
        )
        .unwrap();
        assert_eq!(f.model.as_deref(), Some("m"));
        assert_eq!(f.hooks.len(), 2);
        assert_eq!(f.hooks[0].event, "before_tool");
        assert_eq!(f.hooks[0].tools, vec!["bash", "write_file"]);
        assert_eq!(f.hooks[0].timeout, Some(5));
        assert_eq!(f.hooks[0].on_error.as_deref(), Some("block"));
        assert_eq!(f.hooks[1].command, "notify-send \"done\"");
        assert_eq!(f.hooks[1].tools, Vec::<String>::new());
        assert_eq!(FileConfig::parse(&f.render()).unwrap(), f, "round trip");
        // A save from another command keeps the hooks.
        let mut g = f.clone();
        g.connectors.insert("theme".into(), "gruvbox".into());
        assert_eq!(FileConfig::parse(&g.render()).unwrap().hooks, f.hooks);
    }

    #[test]
    fn hooks_mistakes_are_errors() {
        let bad = |text: &str| FileConfig::parse(text).unwrap_err();
        assert!(bad("[[hooks]]\ncommand = \"x\"").contains("needs an `event`"));
        assert!(bad("[[hooks]]\nevent = \"before_tol\"\ncommand = \"x\"").contains("not one of"));
        assert!(bad("[[hooks]]\nevent = \"turn_end\"").contains("needs a `command`"));
        assert!(
            bad("[[hooks]]\nevent = \"turn_end\"\ncommand = \"x\"\ntools = [\"bash\"]")
                .contains("applies to before_tool")
        );
        assert!(
            bad("[[hooks]]\nevent = \"before_tool\"\ncommand = \"x\"\ntimeout = 0")
                .contains("timeout")
        );
        assert!(
            bad("[[hooks]]\nevent = \"before_tool\"\ncommand = \"x\"\ntimeout = 9999")
                .contains("timeout")
        );
        assert!(
            bad("[[hooks]]\nevent = \"turn_end\"\ncommand = \"x\"\non_error = \"block\"")
                .contains("on_error")
        );
        assert!(
            bad("[[hooks]]\nevent = \"before_tool\"\ncommand = \"x\"\ntools = [bash]")
                .contains("quoted")
        );
        assert!(
            bad("[[hooks]]\nevent = \"before_tool\"\ncommand = \"x\"\ntools = [\"bash\"")
                .contains("one line")
        );
        // A top-level key after a table belongs to the table, as in TOML.
        assert!(
            bad("[[hooks]]\nevent = \"turn_end\"\ncommand = \"x\"\nmodel = \"m\"")
                .contains("top-level keys go before")
        );
        assert!(bad("[hooks]").contains("tables"));
        assert!(bad("[[other]]").contains("tables"));
    }

    #[test]
    fn room_and_webhook_tables_parse_render_and_round_trip() {
        let f = FileConfig::parse(
            r#"
            group_sessions = "per_user"
            webhook_listen = "8644"
            [rooms.default]
            voice_replies = "voice"
            [rooms."telegram:-1001"]
            model = "big"
            require_mention = false
            [rooms."matrix:!abc:example.org"]
            system_prompt = "Be brief."
            [[webhooks]]
            name = "gh"
            signature = "github"
            secret_env = "GH_SECRET"
            events = ["push", "pull_request"]
            deliver = "telegram:5"
            prompt = "Push to {{repository.full_name}}"
            [[webhooks]]
            name = "ci"
            path = "/ci"
            signature = "hmac"
            header = "X-Signature"
            secret_env = "CI_SECRET"
            approve = "auto"
            prompt = "CI: {{status}}"
            "#,
        )
        .unwrap();
        assert_eq!(f.rooms.len(), 3);
        assert_eq!(
            f.rooms["telegram:-1001"]["require_mention"],
            SettingValue::Flag(false)
        );
        assert_eq!(
            f.rooms["matrix:!abc:example.org"]["system_prompt"],
            SettingValue::Text("Be brief.".into())
        );
        assert_eq!(f.webhooks.len(), 2);
        assert_eq!(f.webhooks[0].events, vec!["push", "pull_request"]);
        assert_eq!(f.webhooks[1].approve.as_deref(), Some("auto"));
        assert_eq!(f.connector("OSCAR_WEBHOOK_LISTEN"), Some("8644"));
        assert_eq!(FileConfig::parse(&f.render()).unwrap(), f, "round trip");
    }

    #[test]
    fn room_and_webhook_mistakes_are_errors() {
        for (text, needle) in [
            (
                "[rooms.\"telegram:-1\"]\ncolour = \"red\"\n",
                "unknown key `colour`",
            ),
            (
                "[rooms.\"telegram:-1\"]\nrequire_mention = \"no\"\n",
                "true or false",
            ),
            ("[rooms.\"telegram:-1\"]\nmodel = true\n", "quoted string"),
            (
                "[rooms.nonsense]\nmodel = \"x\"\n",
                "tables are not supported",
            ),
            (
                "[[webhooks]]\nname = \"x\"\nsignature = \"github\"\nprompt = \"p\"\n",
                "secret_env",
            ),
            (
                "[[webhooks]]\nname = \"x\"\nsignature = \"none\"\nsecret_env = \"S\"\nprompt = \"p\"\n",
                "`signature` must be",
            ),
            (
                "[[webhooks]]\nname = \"x\"\nsignature = \"hmac\"\nsecret_env = \"S\"\nprompt = \"p\"\n",
                "needs `header`",
            ),
            (
                "[[webhooks]]\nname = \"x\"\nsignature = \"gitlab\"\nsecret_env = \"S\"\nprompt = \"p\"\napprove = \"ask\"\n",
                "nobody is there to ask",
            ),
            (
                "[[webhooks]]\nname = \"x\"\nsignature = \"gitlab\"\nsecret_env = \"S\"\n",
                "needs a `prompt`",
            ),
            (
                "[[webhooks]]\nname = \"a\"\nsignature = \"gitlab\"\nsecret_env = \"S\"\nprompt = \"p\"\n\
                 [[webhooks]]\nname = \"a\"\nsignature = \"gitlab\"\nsecret_env = \"S\"\nprompt = \"p\"\n",
                "already defined",
            ),
            (
                "[[webhooks]]\nname = \"a\"\nsignature = \"gitlab\"\nsecret = \"plain\"\n",
                "unknown key `secret`",
            ),
        ] {
            let err = FileConfig::parse(text).unwrap_err();
            assert!(err.contains(needle), "{text}: {err}");
        }
    }

    #[test]
    fn skill_tables_and_list_arrays_parse_and_round_trip() {
        let f = FileConfig::parse(
            r#"
            model = "m"
            openrouter_only = ["anthropic", 'google']   # an array, kept joined
            [skills.deploy]
            region = "eu-west-1"
            replicas = 3
            dry_run = true
            hosts = ["a", "b"]
            [skills."db-tools"]
            "database name" = "orders"
            [[hooks]]
            event = "turn_end"
            command = "true"
            "#,
        )
        .unwrap();
        assert_eq!(
            f.connector("OSCAR_OPENROUTER_ONLY"),
            Some("anthropic, google")
        );
        let deploy = &f.skills["deploy"];
        assert_eq!(deploy["region"], SettingValue::Text("eu-west-1".into()));
        assert_eq!(deploy["replicas"], SettingValue::Number(3));
        assert_eq!(deploy["dry_run"], SettingValue::Flag(true));
        assert_eq!(
            deploy["hosts"],
            SettingValue::List(vec!["a".into(), "b".into()])
        );
        assert_eq!(f.skills["db-tools"]["database name"].to_string(), "orders");
        assert_eq!(f.hooks.len(), 1, "a table ends at the next header");
        assert_eq!(FileConfig::parse(&f.render()).unwrap(), f, "round trip");

        let bad = |text: &str| FileConfig::parse(text).unwrap_err();
        assert!(bad("[skills.Bad Name]").contains("tables"));
        assert!(bad("[skills.deploy]\nmode = maybe").contains("quoted strings, numbers"));
        assert!(bad("[skills]").contains("tables"));
    }

    #[test]
    fn credentials_keep_references_and_debug_shows_names_only() {
        let dir = oscar_testkit::TempDir::new("creds-ref");
        std::fs::write(
            dir.join(CREDENTIALS_FILE),
            "PLAIN_TEST_KEY=plain-value\nREF_TEST_KEY=cmd:printf from-a-command\nBROKEN_TEST_KEY=cmd:false\n",
        )
        .unwrap();
        let mut creds = Credentials::load(&dir).unwrap();
        assert_eq!(creds.get("PLAIN_TEST_KEY"), Some("plain-value"));
        assert_eq!(creds.get("REF_TEST_KEY"), Some("from-a-command"));
        assert_eq!(creds.get("BROKEN_TEST_KEY"), None, "unset when it fails");
        assert!(creds.contains("BROKEN_TEST_KEY"));
        let debug = format!("{creds:?}");
        assert!(debug.contains("REF_TEST_KEY") && !debug.contains("from-a-command"));
        assert!(!debug.contains("plain-value"));
        creds.set("NEW_TEST_KEY", "n");
        creds.save().unwrap();
        let text = std::fs::read_to_string(dir.join(CREDENTIALS_FILE)).unwrap();
        assert!(text.contains("REF_TEST_KEY=cmd:printf from-a-command"));
        assert!(
            !text.contains("REF_TEST_KEY=from-a-command"),
            "never written back"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn flag_beats_env_beats_file_beats_default() {
        let home = Path::new("/h");
        let creds = Credentials::default();
        let f = file();

        let s = Settings::resolve(home, &Flags::default(), &env_of(&[]), Some(&f), &creds).unwrap();
        assert_eq!(
            s.provider,
            Some((
                ProviderId::OpenCodeGo,
                Source::File(home.join("config.toml"))
            ))
        );
        assert_eq!(s.model_id(), Some("deepseek-v4.1-flash"));
        assert_eq!(s.base.as_ref().unwrap().1, Source::Default);

        let env = env_of(&[
            ("OSCAR_MODEL", "glm-5.3"),
            ("OPENCODE_GO_BASE_URL", "http://proxy/v1"),
        ]);
        let s = Settings::resolve(home, &Flags::default(), &env, Some(&f), &creds).unwrap();
        assert_eq!(
            s.model.as_ref().unwrap(),
            &("glm-5.3".to_string(), Source::Env("OSCAR_MODEL".into()))
        );
        assert_eq!(s.base.as_ref().unwrap().0, "http://proxy/v1");

        let flags = Flags {
            model: Some("opencode-go/kimi-k3".into()),
            ..Default::default()
        };
        let s = Settings::resolve(home, &flags, &env, Some(&f), &creds).unwrap();
        assert_eq!(
            s.model.as_ref().unwrap(),
            &("kimi-k3".to_string(), Source::Flag("--model"))
        );
    }

    #[test]
    fn an_env_provider_switch_drops_the_file_model() {
        let home = Path::new("/h");
        let env = env_of(&[("OSCAR_PROVIDER", "openrouter")]);
        let s = Settings::resolve(
            home,
            &Flags::default(),
            &env,
            Some(&file()),
            &Credentials::default(),
        )
        .unwrap();
        assert_eq!(s.provider_id(), Some(ProviderId::OpenRouter));
        assert_eq!(
            s.model_id(),
            None,
            "an opencode model must not leak into openrouter"
        );
        assert!(
            s.target()
                .unwrap_err()
                .contains("no model selected for openrouter")
        );
    }

    #[test]
    fn there_is_no_default_provider_or_openai_fallback() {
        let home = Path::new("/h");
        let s = Settings::resolve(
            home,
            &Flags::default(),
            &env_of(&[]),
            None,
            &Credentials::default(),
        )
        .unwrap();
        assert!(s.provider.is_none());
        let err = s.target().unwrap_err();
        assert!(err.contains("oscar setup"), "{err}");
        assert!(err.contains("OPENCODE_GO_API_KEY"), "{err}");
    }

    #[test]
    fn legacy_openai_variables_still_select_openai_compatible() {
        let env = env_of(&[
            ("OPENAI_BASE_URL", "http://127.0.0.1:1"),
            ("OPENAI_API_KEY", "k"),
            ("OPENAI_MODEL", "fake"),
        ]);
        let s = Settings::resolve(
            Path::new("/h"),
            &Flags::default(),
            &env,
            None,
            &Credentials::default(),
        )
        .unwrap();
        assert_eq!(s.provider_id(), Some(ProviderId::OpenAiCompatible));
        assert_eq!(s.model_id(), Some("fake"));
        assert_eq!(s.base.as_ref().unwrap().0, "http://127.0.0.1:1");
        assert_eq!(s.key_source(), Some(&Source::Env("OPENAI_API_KEY".into())));
    }

    #[test]
    fn env_key_beats_the_credentials_file_and_a_missing_key_names_both() {
        let mut creds = Credentials {
            path: PathBuf::from("/h/credentials.env"),
            ..Default::default()
        };
        creds.set("OPENCODE_GO_API_KEY", "from-file");
        let f = file();
        let s = Settings::resolve(
            Path::new("/h"),
            &Flags::default(),
            &env_of(&[]),
            Some(&f),
            &creds,
        )
        .unwrap();
        assert_eq!(s.key(), Some("from-file"));
        assert_eq!(
            s.key_source(),
            Some(&Source::File("/h/credentials.env".into()))
        );

        let env = env_of(&[("OPENCODE_GO_API_KEY", "from-env")]);
        let s =
            Settings::resolve(Path::new("/h"), &Flags::default(), &env, Some(&f), &creds).unwrap();
        assert_eq!(s.key(), Some("from-env"));

        let s = Settings::resolve(
            Path::new("/h"),
            &Flags::default(),
            &env_of(&[]),
            Some(&f),
            &Credentials::default(),
        )
        .unwrap();
        let err = s.build().err().unwrap();
        assert!(err.contains("OPENCODE_GO_API_KEY"), "{err}");
        assert!(err.contains("/h/credentials.env"), "{err}");
    }

    #[test]
    fn credentials_are_written_0600_and_read_back() {
        let dir = oscar_testkit::TempPath::new("creds", "dir");
        let mut c = Credentials::load(&dir).unwrap();
        c.set("OPENROUTER_API_KEY", "sk-or-test");
        c.save().unwrap();
        assert_eq!(Credentials::mode(&dir), Some(0o600));
        let back = Credentials::load(&dir).unwrap();
        assert_eq!(back.get("OPENROUTER_API_KEY"), Some("sk-or-test"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn platform_hint_tables_parse_render_and_refuse_typos() {
        let text = "approve = \"off\"\n\n[platform_hints.telegram]\nappend = \"Short paragraphs.\"\n\n[platform_hints.cli]\nreplace = \"\"\n";
        let file = FileConfig::parse(text).unwrap();
        assert_eq!(file.approve.as_deref(), Some("off"));
        assert_eq!(
            file.platform_hints["telegram"]["append"],
            SettingValue::Text("Short paragraphs.".into())
        );
        assert_eq!(
            file.platform_hints["cli"]["replace"],
            SettingValue::Text(String::new())
        );
        // Written back as read.
        let again = FileConfig::parse(&file.render()).unwrap();
        assert_eq!(again.platform_hints, file.platform_hints);
        assert!(known_table("[platform_hints.matrix]"));
        let err = FileConfig::parse("[platform_hints.irc]\nappend = \"x\"\n").unwrap_err();
        assert!(
            err.contains("matrix, telegram, discord, slack, cli, tui"),
            "{err}"
        );
        let err = FileConfig::parse("[platform_hints.discord]\nprepend = \"x\"\n").unwrap_err();
        assert!(err.contains("unknown key `prepend`"), "{err}");
        let err = FileConfig::parse("[platform_hints.discord]\nappend = true\n").unwrap_err();
        assert!(err.contains("quoted string"), "{err}");
        // The new chat settings are known keys.
        for key in [
            "chat_footer",
            "context_notices",
            "deliver_named_files",
            "telegram_observe_groups",
            "telegram_observe_messages",
            "telegram_mode",
            "telegram_webhook_url",
            "telegram_webhook_listen",
        ] {
            assert!(
                FileConfig::parse(&format!("{key} = \"on\"\n")).is_ok(),
                "{key}"
            );
        }
    }
}

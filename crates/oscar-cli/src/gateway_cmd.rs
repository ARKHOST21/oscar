//! `oscar gateway`: every configured chat platform in one process, and the
//! system service that keeps it running.
//!
//! - `serve` runs Matrix (when `MATRIX_HOMESERVER` and `MATRIX_ACCESS_TOKEN`
//!   are set), Telegram (`TELEGRAM_BOT_TOKEN`), Discord
//!   (`DISCORD_BOT_TOKEN`) and Slack (`SLACK_BOT_TOKEN`) side by side, sharing the model, the session
//!   store, approvals policy and browsers. Each platform runs in its own task
//!   under a supervisor: one that fails or crashes is logged and restarted
//!   with a growing delay, and the others keep answering. The scheduler for
//!   scheduled jobs runs beside them (see [`crate::cron_cmd`]).
//! - `oscar matrix serve`, `oscar telegram serve`, `oscar discord serve` and
//!   `oscar slack serve` run one platform the same way, without the supervisor: a failure ends
//!   the process with its error, as before.
//! - `install`, `uninstall`, `status`, `start`, `stop`, `restart` manage the
//!   systemd service (see [`crate::service`]).
//!
//! Settings come from the environment, then `credentials.env`, then
//! `config.toml` (see [`crate::connectors::Lookup`]); tokens are never
//! printed.

use crate::Cfg;
use crate::chat_cmd::{
    discord_settings, discord_users, flag, list, matrix_settings, slack_settings, slack_users,
    telegram_settings, telegram_users,
};
use crate::chat_gateway::{ChatGateway, ChatOptions, Shared, serve};
use crate::connectors::Lookup;
use crate::service;
use anyhow::{Result, anyhow};
use clap::Subcommand;
use futures_util::future::BoxFuture;
use oscar_gateway::outbox::Outbox;
use oscar_gateway::{Access, Transport};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Subcommand)]
pub(crate) enum GatewayCmd {
    /// Serve every configured chat platform in this one process: Matrix
    /// (MATRIX_HOMESERVER and MATRIX_ACCESS_TOKEN), Telegram
    /// (TELEGRAM_BOT_TOKEN), Discord (DISCORD_BOT_TOKEN) and Slack
    /// (SLACK_BOT_TOKEN and SLACK_APP_TOKEN). A platform that fails is
    /// restarted; the others keep running.
    Serve,
    /// Install `oscar gateway serve` as a systemd service (a system unit when
    /// run as root, a user unit otherwise) and enable it. Secrets stay in
    /// their files: the unit only names them.
    Install {
        #[command(flatten)]
        scope: service::ScopeFlags,
        /// Print the unit and the commands instead of doing anything.
        #[arg(long)]
        dry_run: bool,
        /// Start (or restart) the service now as well.
        #[arg(long)]
        start: bool,
        /// Another environment file for the unit (repeatable). Every `*.env`
        /// file in Oscar's home is included anyway.
        #[arg(long = "env-file", value_name = "PATH")]
        env_files: Vec<std::path::PathBuf>,
    },
    /// Stop and disable the service and remove its unit.
    Uninstall {
        #[command(flatten)]
        scope: service::ScopeFlags,
        /// Print the commands instead of doing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Show the service's state (`systemctl status`).
    Status {
        #[command(flatten)]
        scope: service::ScopeFlags,
    },
    /// Start the service.
    Start {
        #[command(flatten)]
        scope: service::ScopeFlags,
    },
    /// Stop the service.
    Stop {
        #[command(flatten)]
        scope: service::ScopeFlags,
    },
    /// Restart the service (after changing its settings).
    Restart {
        #[command(flatten)]
        scope: service::ScopeFlags,
    },
    /// The gateways of every profile: service, state, running processes
    /// and the platforms each one serves.
    #[command(visible_alias = "ls")]
    List {
        /// Also profiles with no gateway (no service, nothing running, no
        /// platform configured).
        #[arg(long)]
        all: bool,
    },
}

pub(crate) async fn run(cfg: &Cfg, cmd: GatewayCmd) -> Result<()> {
    match cmd {
        GatewayCmd::Serve => serve_all(cfg).await,
        GatewayCmd::Install {
            scope,
            dry_run,
            start,
            env_files,
        } => service::install(cfg, scope, dry_run, start, &env_files),
        GatewayCmd::Uninstall { scope, dry_run } => service::uninstall(&cfg.home, scope, dry_run),
        GatewayCmd::Status { scope } => service::control(&cfg.home, scope, "status"),
        GatewayCmd::Start { scope } => service::control(&cfg.home, scope, "start"),
        GatewayCmd::Stop { scope } => service::control(&cfg.home, scope, "stop"),
        GatewayCmd::Restart { scope } => service::control(&cfg.home, scope, "restart"),
        GatewayCmd::List { all } => {
            print!("{}", list_gateways(&cfg.home, all));
            Ok(())
        }
    }
}

/// One profile's gateway, as `oscar gateway list` shows it.
pub(crate) struct GatewayRow {
    pub profile: String,
    pub home: std::path::PathBuf,
    pub current: bool,
    pub unit: String,
    /// The unit's state (`active`, `failed`, …) when installed.
    pub service: Option<String>,
    pub running: Vec<(u32, String)>,
    pub platforms: Vec<&'static str>,
}

impl GatewayRow {
    /// Whether there is anything to show: a service, a process, a platform.
    pub fn has_gateway(&self) -> bool {
        self.service.is_some() || !self.running.is_empty() || !self.platforms.is_empty()
    }

    /// `running`, `stopped`, `failed`, …, in one word.
    pub fn state(&self) -> String {
        match (&self.service, self.running.is_empty()) {
            (_, false) => "running".into(),
            (Some(state), true) => state.clone(),
            (None, true) if self.platforms.is_empty() => "no gateway".into(),
            (None, true) => "not running".into(),
        }
    }
}

/// The gateway of every profile (the default one first). `current` marks
/// the home this command runs for.
pub(crate) fn gateway_rows(current: &std::path::Path) -> Vec<GatewayRow> {
    let homes: Vec<(String, std::path::PathBuf)> = match crate::profile_cmd::user_home() {
        Some(user) => crate::profile_cmd::all(&user),
        None => vec![("(this home)".into(), current.to_path_buf())],
    };
    let mut homes = homes;
    if !homes.iter().any(|(_, h)| h == current) {
        homes.insert(0, ("(custom home)".into(), current.to_path_buf()));
    }
    homes
        .into_iter()
        .map(|(profile, home)| {
            let lookup = Lookup::load(&home);
            let service = service::installed(&home).map(|(_, scope)| {
                service::state(&home, scope).unwrap_or_else(|| "installed".into())
            });
            GatewayRow {
                current: home == current,
                unit: service::unit(&home),
                running: crate::ops::running_gateways(&home),
                platforms: Which::ALL
                    .into_iter()
                    .filter(|w| home.is_dir() && w.configured(&lookup))
                    .map(|w| w.name())
                    .collect(),
                service,
                profile,
                home,
            }
        })
        .collect()
}

/// `oscar gateway list [--all]`.
pub(crate) fn list_gateways(current: &std::path::Path, all: bool) -> String {
    let rows = gateway_rows(current);
    let mut out = String::new();
    let mut shown = 0;
    for row in &rows {
        if !all && !row.has_gateway() {
            continue;
        }
        shown += 1;
        let mark = if row.current { "*" } else { " " };
        let pids: Vec<String> = row
            .running
            .iter()
            .map(|(pid, what)| format!("pid {pid} ({what})"))
            .collect();
        out.push_str(&format!(
            "{mark} {:<12} {:<12} {}{}{}\n",
            row.profile,
            row.state(),
            match &row.service {
                Some(state) => format!("service {} ({state})", row.unit),
                None => format!("no service ({})", row.unit),
            },
            if pids.is_empty() {
                String::new()
            } else {
                format!("; {}", pids.join(", "))
            },
            if row.platforms.is_empty() {
                "; no platform configured".to_string()
            } else {
                format!("; {}", row.platforms.join(", "))
            },
        ));
        out.push_str(&format!("               {}\n", row.home.display()));
    }
    if shown == 0 {
        out.push_str(
            "no gateways: no profile has a service, a running gateway or a platform configured \
             (`oscar gateway list --all` shows every profile)\n",
        );
    }
    out
}

/// The chat platforms Oscar serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Which {
    Matrix,
    Telegram,
    Discord,
    Slack,
}

impl Which {
    pub const ALL: [Which; 4] = [Which::Matrix, Which::Telegram, Which::Discord, Which::Slack];

    pub fn name(self) -> &'static str {
        match self {
            Which::Matrix => oscar_matrix::platform::PLATFORM,
            Which::Telegram => oscar_telegram::PLATFORM,
            Which::Discord => oscar_discord::PLATFORM,
            Which::Slack => oscar_slack::PLATFORM,
        }
    }

    /// Whether its credentials are set (environment or `credentials.env`).
    pub fn configured(self, lookup: &Lookup) -> bool {
        match self {
            Which::Matrix => {
                lookup.get("MATRIX_HOMESERVER").is_some()
                    && lookup.get("MATRIX_ACCESS_TOKEN").is_some()
            }
            Which::Telegram => lookup.get("TELEGRAM_BOT_TOKEN").is_some(),
            Which::Discord => lookup.get("DISCORD_BOT_TOKEN").is_some(),
            // The app-level token is checked when it starts, with what to
            // do when it is missing.
            Which::Slack => lookup.get("SLACK_BOT_TOKEN").is_some(),
        }
    }
}

/// Whether any chat platform has its credentials in `home` (or the
/// environment): without one, `oscar gateway serve` stops at once.
pub(crate) fn any_platform(home: &std::path::Path) -> bool {
    let lookup = Lookup::load(home);
    Which::ALL.into_iter().any(|w| w.configured(&lookup))
}

/// What a single-platform command adds on its command line.
#[derive(Debug, Clone, Default)]
pub(crate) struct Overrides {
    /// Allowed users, instead of `<PLATFORM>_ALLOWED_USERS`.
    pub allowed: Option<String>,
    /// Matrix: answer in rooms only when mentioned.
    pub require_mention: bool,
}

/// Why a platform did not start.
#[derive(Debug)]
pub(crate) enum StartError {
    /// The settings are wrong or missing (no allowed users, a refused
    /// token): retrying soon cannot help.
    Config(anyhow::Error),
    /// Anything else (the network, the homeserver): worth retrying.
    Failed(anyhow::Error),
}

impl StartError {
    fn into_error(self) -> anyhow::Error {
        match self {
            StartError::Config(e) | StartError::Failed(e) => e,
        }
    }
}

/// State kept across a platform's restarts.
#[derive(Default)]
pub(crate) struct Cache {
    /// The Matrix E2EE layer is opened once per process: its store holds
    /// the device's keys and must not be opened twice.
    matrix_crypto: tokio::sync::OnceCell<Option<Arc<oscar_matrix::crypto::Crypto>>>,
}

/// The largest file fetched through a local Telegram Bot API server (the
/// same cap as other chat files).
const LOCAL_BOT_API_LIMIT: u64 = 50 * 1024 * 1024;

/// `<PLATFORM>_REACTIONS=false` turns the working marks off.
fn reactions_on(lookup: &Lookup, prefix: &str) -> bool {
    !lookup
        .get(&format!("{prefix}_REACTIONS"))
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "false" | "off" | "0"))
}

/// `<PLATFORM>_STREAMING`: post replies early and edit them as they are
/// written (on unless set to off).
fn streaming_on(lookup: &Lookup, prefix: &str) -> bool {
    lookup.get(&format!("{prefix}_STREAMING")).is_none_or(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "off" | "0" | "false" | "no"
        )
    })
}

fn detailed(lookup: &Lookup, prefix: &str) -> bool {
    lookup
        .get(&format!("{prefix}_PROGRESS"))
        .is_some_and(|v| v == "detailed")
}

/// A chat setting for one platform: `<PLATFORM>_<NAME>` first, then the
/// one for every platform, `OSCAR_<NAME>`.
fn setting(lookup: &Lookup, prefix: &str, name: &str) -> Option<String> {
    lookup
        .get(&format!("{prefix}_{name}"))
        .or_else(|| lookup.get(&format!("OSCAR_{name}")))
}

/// [`setting`] as on/off.
fn setting_on(lookup: &Lookup, prefix: &str, name: &str, default: bool) -> bool {
    match setting(lookup, prefix, name).map(|v| v.to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
        Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

/// [`setting`] as a number within `range`.
fn setting_number(
    lookup: &Lookup,
    prefix: &str,
    name: &str,
    range: std::ops::RangeInclusive<u64>,
) -> Option<u64> {
    setting(lookup, prefix, name)
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|n| n.clamp(*range.start(), *range.end()))
}

/// How one platform's chats are served, from the settings. Telegram shows
/// less by default: tool lines only for new tools, and no reactions (its
/// reaction set is small and a 👀 on every message is noisy there).
pub(crate) fn chat_options(
    cfg: &Cfg,
    lookup: &Lookup,
    prefix: &str,
    platform: &str,
) -> ChatOptions {
    let telegram = prefix == "TELEGRAM";
    let defaults = ChatOptions::default();
    let progress = setting(lookup, prefix, "PROGRESS")
        .and_then(|v| oscar_gateway::ProgressMode::parse(&v))
        // `detailed`, the older word for verbose.
        .map(|mode| {
            if detailed(lookup, prefix) {
                oscar_gateway::ProgressMode::Verbose
            } else {
                mode
            }
        })
        .unwrap_or(if telegram {
            oscar_gateway::ProgressMode::New
        } else {
            defaults.progress
        });
    let rules = oscar_gateway::Ledger::open(cfg.home.join("gateway.db"))
        .map(|ledger| oscar_gateway::RoomRules::load(&ledger, platform))
        .unwrap_or_default();
    ChatOptions {
        progress,
        reactions: if telegram {
            flag(lookup, "TELEGRAM_REACTIONS", false)
        } else {
            reactions_on(lookup, prefix)
        },
        typing: flag(lookup, &format!("{prefix}_TYPING"), true),
        streaming: streaming_on(lookup, prefix),
        still_working: Duration::from_secs(
            60 * setting_number(lookup, prefix, "STILL_WORKING_MINUTES", 0..=120).unwrap_or(3),
        ),
        cleanup_progress: setting_on(lookup, prefix, "CLEANUP_PROGRESS", false),
        tool_preview_length: setting_number(lookup, prefix, "TOOL_PREVIEW_LENGTH", 0..=1000)
            .map(|n| n as usize)
            .unwrap_or(0),
        silence: setting(lookup, prefix, "ALLOW_SILENCE")
            .and_then(|v| oscar_gateway::Silence::parse(&v))
            .unwrap_or_default(),
        long_reply: setting_number(lookup, prefix, "LONG_REPLY_MESSAGES", 0..=1000)
            .map(|n| n as usize)
            .unwrap_or(defaults.long_reply),
        busy_ack: setting_on(lookup, prefix, "BUSY_ACK", true),
        max_turns: setting_number(lookup, prefix, "MAX_CONCURRENT_TURNS", 1..=64)
            .map(|n| n as usize)
            .unwrap_or(defaults.max_turns),
        bot_hops: setting_number(lookup, prefix, "BOT_LOOP_MAX", 0..=100)
            .map(|n| n as usize)
            .unwrap_or(defaults.bot_hops),
        backfill: if prefix == "DISCORD" && flag(lookup, "DISCORD_HISTORY_BACKFILL", true) {
            lookup
                .get("DISCORD_HISTORY_BACKFILL_LIMIT")
                .and_then(|v| v.trim().parse::<usize>().ok())
                .unwrap_or(20)
                .clamp(1, 100)
        } else {
            0
        },
        rules,
    }
}

/// People approved by pairing count as allowed while pairing is on for
/// `platform`.
fn paired(lookup: &Lookup, platform: &'static str) -> oscar_gateway::ExtraUsers {
    if !crate::pairing::enabled(lookup, platform) {
        return oscar_gateway::ExtraUsers::default();
    }
    let book = Arc::new(crate::pairing::Pairing::open(lookup.home()));
    oscar_gateway::ExtraUsers::new(move |user| book.is_approved(platform, user))
}

/// No allowed users is a mistake, unless pairing is on (then only people
/// an admin approved from the command line may talk).
fn check_allowed(
    lookup: &Lookup,
    platform: &'static str,
    users: &std::collections::BTreeSet<String>,
    all: bool,
    hint: &str,
) -> Result<(), StartError> {
    if all || !users.is_empty() {
        return Ok(());
    }
    if crate::pairing::enabled(lookup, platform) {
        eprintln!(
            "{platform}: no allowed users: only people approved by pairing may talk \
             (`oscar pairing approve <code>`)"
        );
        return Ok(());
    }
    Err(StartError::Config(anyhow!("{hint}")))
}

/// The room settings of `platform`, for the adapters' mention rules.
fn room_rules(lookup: &Lookup, platform: &str) -> crate::rooms::RoomSettings {
    crate::rooms::RoomSettings::load(lookup.home(), platform)
}

/// The commands a platform's menu lists: the room commands, then the admin
/// ones.
pub(crate) fn menu() -> Vec<(&'static str, &'static str)> {
    oscar_gateway::commands::MENU
        .iter()
        .chain(crate::chat_admin::MENU.iter())
        .copied()
        .collect()
}

/// The Matrix client for `MATRIX_HOMESERVER` and `MATRIX_ACCESS_TOKEN`.
pub(crate) fn matrix_client(lookup: &Lookup) -> Result<oscar_matrix::MatrixClient> {
    let homeserver = lookup
        .get("MATRIX_HOMESERVER")
        .ok_or_else(|| anyhow!("missing environment variable MATRIX_HOMESERVER"))?;
    let token = lookup
        .get("MATRIX_ACCESS_TOKEN")
        .ok_or_else(|| anyhow!("missing environment variable MATRIX_ACCESS_TOKEN"))?;
    let mut client = oscar_matrix::MatrixClient::new(homeserver, token);
    // MATRIX_REQUEST_TIMEOUT: how many seconds the homeserver gets to
    // answer one request (30 unless set). There is always a limit.
    if let Some(seconds) = lookup
        .get("MATRIX_REQUEST_TIMEOUT")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|s| oscar_matrix::REQUEST_TIMEOUT_RANGE.contains(s))
    {
        client = client.with_request_timeout(Duration::from_secs(seconds));
    }
    match lookup.get("MATRIX_PROXY") {
        Some(proxy) => client.with_proxy(&proxy).map_err(|e| anyhow!("{e}")),
        None => Ok(client),
    }
}

/// Build one platform, ready for [`serve`].
pub(crate) async fn build(
    which: Which,
    cfg: &Cfg,
    over: &Overrides,
    cache: &Cache,
) -> Result<ChatGateway, StartError> {
    let lookup = Lookup::load(&cfg.home);
    // One token, one gateway: another profile's gateway may hold it.
    if let Some(token) = crate::token_lock::token_var(which.name()).and_then(|v| lookup.get(v)) {
        crate::token_lock::claim(which.name(), &token, &cfg.home)
            .map_err(|e| StartError::Config(anyhow!(e)))?;
    }
    match which {
        Which::Matrix => matrix(cfg, &lookup, over, cache).await,
        Which::Telegram => telegram(cfg, &lookup, over).await,
        Which::Discord => discord(cfg, &lookup, over).await,
        Which::Slack => slack(cfg, &lookup, over).await,
    }
}

async fn matrix(
    cfg: &Cfg,
    lookup: &Lookup,
    over: &Overrides,
    cache: &Cache,
) -> Result<ChatGateway, StartError> {
    let client = matrix_client(lookup).map_err(StartError::Config)?;
    let bot = client.whoami().await.map_err(|e| match e {
        oscar_matrix::MatrixError::Status { status: 401, .. } => {
            StartError::Config(anyhow!("{e}; check MATRIX_ACCESS_TOKEN"))
        }
        other => StartError::Failed(anyhow!(other)),
    })?;
    let allow_all = flag(lookup, "MATRIX_ALLOW_ALL_USERS", false);
    let platform_name = oscar_matrix::platform::PLATFORM;
    // Who is answered where in group rooms is the adapter's to decide
    // (mentions, free-response and allowed rooms); private chats always.
    let mut access = Access {
        allow_all_users: allow_all,
        own_user: Some(bot.clone()),
        extra_users: paired(lookup, platform_name),
        ..Default::default()
    };
    access.allowed_users = list(
        over.allowed
            .clone()
            .or_else(|| lookup.get("MATRIX_ALLOWED_USERS")),
    );
    check_allowed(
        lookup,
        platform_name,
        &access.allowed_users,
        allow_all,
        "no allowed users: pass --allowed @you:server or MATRIX_ALLOWED_USERS",
    )?;
    let crypto = cache
        .matrix_crypto
        .get_or_init(|| open_e2ee(cfg, &client, lookup))
        .await
        .clone();
    // The encrypted path (decrypt into the gateway, encrypt replies, join
    // encrypted DMs) runs only with MATRIX_E2EE=on. Otherwise encrypted
    // rooms stay refused.
    let e2ee = crypto.is_some() && lookup.get("MATRIX_E2EE").as_deref() == Some("on");
    if e2ee {
        eprintln!("e2ee: encrypted rooms enabled (MATRIX_E2EE=on)");
    } else if crypto.is_some() {
        eprintln!("e2ee: keys ready; encrypted rooms refused until MATRIX_E2EE=on");
    }
    // MATRIX_MAX_MEDIA_MB: the largest file taken from a room.
    let max_media = lookup
        .get("MATRIX_MAX_MEDIA_MB")
        .and_then(|v| v.trim().parse::<usize>().ok())
        .filter(|mb| (1..=2048).contains(mb))
        .map(|mb| mb * 1024 * 1024)
        .unwrap_or(oscar_matrix::media::MAX_MEDIA_BYTES);
    let mut transport = oscar_matrix::MatrixTransport::new(
        matrix_client(lookup)
            .map_err(StartError::Config)?
            .with_max_media(max_media),
    );
    if e2ee && let Some(crypto) = &crypto {
        transport = transport.with_crypto(crypto.clone());
    }
    let transport: Arc<dyn Transport> = Arc::new(transport);
    let options = chat_options(cfg, lookup, "MATRIX", "matrix");
    let mut settings = matrix_settings(lookup);
    // [rooms.*] require_mention: rooms answered without a mention; the
    // platform default unless MATRIX_REQUIRE_MENTION says otherwise.
    let rules = room_rules(lookup, platform_name);
    settings.free_response_rooms.extend(rules.mention_rules().0);
    if lookup.get("MATRIX_REQUIRE_MENTION").is_none()
        && let Some(default) = rules.default_mention()
    {
        settings.require_mention = default;
    }
    settings.require_mention |= over.require_mention;
    settings.rules = options.rules.clone();
    let platform = oscar_matrix::MatrixPlatform::new(
        client,
        bot.clone(),
        access.clone(),
        crypto,
        e2ee,
        transport.clone(),
    )
    .with_settings(settings)
    .with_pairing(crate::pairing::enabled(lookup, platform_name));
    Ok(ChatGateway {
        platform: Arc::new(platform),
        transport,
        access,
        chunk: 4000,
        options,
        label: bot,
    })
}

/// The E2EE layer for the gateway's device, or `None` (with the reason on
/// stderr) when it is switched off or cannot start. `None` keeps encrypted
/// rooms refused; it never degrades to plaintext.
async fn open_e2ee(
    cfg: &Cfg,
    client: &oscar_matrix::MatrixClient,
    lookup: &Lookup,
) -> Option<Arc<oscar_matrix::crypto::Crypto>> {
    if lookup.get("MATRIX_E2EE").as_deref() == Some("off") {
        eprintln!("e2ee: off (MATRIX_E2EE=off); encrypted rooms are refused");
        return None;
    }
    let trust = match oscar_matrix::crypto::Trust::from_env() {
        Ok(t) => t,
        Err(e) => {
            eprintln!("e2ee: {e}; encrypted rooms are refused");
            return None;
        }
    };
    match client
        .open_crypto(&cfg.home.join("matrix-crypto"), trust)
        .await
    {
        Ok(crypto) => {
            eprintln!(
                "e2ee: device key {} published; trust {:?}; store {}",
                crypto.ed25519(),
                crypto.trust(),
                crypto.store_path().display()
            );
            use oscar_matrix::crypto::CrossSigning;
            match crypto.ensure_cross_signing().await {
                Ok(CrossSigning::Bootstrapped) => {
                    eprintln!("e2ee: cross-signing identity created; this device is signed by it")
                }
                Ok(CrossSigning::AlreadySet) => eprintln!("e2ee: cross-signing in place"),
                Ok(CrossSigning::ForeignIdentity) => match lookup.get("MATRIX_RECOVERY_KEY") {
                    // The identity another client made: imported from
                    // secret storage with the recovery key, if one is set.
                    Some(key) => match crypto
                        .import_cross_signing(&oscar_core::Secret::new(key))
                        .await
                    {
                        Ok(_) => eprintln!(
                            "e2ee: the account's cross-signing keys were imported with \
                             MATRIX_RECOVERY_KEY; this device is signed by them"
                        ),
                        Err(e) => eprintln!(
                            "e2ee: could not import the cross-signing keys: {e}; verify \
                             Oscar's session from another client instead"
                        ),
                    },
                    None => eprintln!(
                        "e2ee: the account has a cross-signing identity this store does not \
                         hold; set MATRIX_RECOVERY_KEY (the account's recovery key) to import \
                         it, or verify Oscar's session from the client that created it"
                    ),
                },
                Ok(CrossSigning::Imported) => eprintln!("e2ee: cross-signing imported"),
                Ok(CrossSigning::NeedsInteractiveAuth) => eprintln!(
                    "e2ee: the homeserver wants a password to publish cross-signing keys; \
                     Oscar's session stays unsigned and some clients will not share keys with it"
                ),
                Err(e) => eprintln!("e2ee: cross-signing: {e}"),
            }
            Some(Arc::new(crypto))
        }
        Err(e) => {
            eprintln!("e2ee: unavailable: {e}; encrypted rooms are refused");
            None
        }
    }
}

async fn telegram(cfg: &Cfg, lookup: &Lookup, over: &Overrides) -> Result<ChatGateway, StartError> {
    let client = Arc::new(
        oscar_telegram::TelegramClient::from_lookup(&lookup.as_fn()).map_err(|e| {
            StartError::Config(anyhow!(
                "{e}: create a bot with @BotFather and put its token there"
            ))
        })?,
    );
    let me = client.get_me().await.map_err(|e| {
        if e.is_unauthorized() {
            StartError::Config(anyhow!("{e}"))
        } else {
            StartError::Failed(anyhow!("{e}"))
        }
    })?;
    let all = flag(lookup, "TELEGRAM_ALLOW_ALL_USERS", false);
    let raw = over
        .allowed
        .clone()
        .or_else(|| lookup.get("TELEGRAM_ALLOWED_USERS"));
    let (users, names) = telegram_users(raw);
    check_allowed(
        lookup,
        oscar_telegram::PLATFORM,
        &users,
        all,
        "no allowed users: set TELEGRAM_ALLOWED_USERS to your numeric user id \
         (@userinfobot tells you) or @username, or pass --allowed",
    )?;
    let access = Access {
        allowed_users: users,
        allow_all_users: all,
        own_user: Some(me.id.to_string()),
        extra_users: paired(lookup, oscar_telegram::PLATFORM),
        ..Default::default()
    };
    let options = chat_options(cfg, lookup, "TELEGRAM", oscar_telegram::PLATFORM);
    let mut settings = telegram_settings(lookup);
    settings.usernames = names;
    settings.rules = options.rules.clone();
    // [rooms.*] require_mention: rooms answered without a mention; the
    // platform default unless TELEGRAM_REQUIRE_MENTION says otherwise.
    let rules = room_rules(lookup, oscar_telegram::PLATFORM);
    settings.free_response_chats.extend(rules.mention_rules().0);
    if lookup.get("TELEGRAM_REQUIRE_MENTION").is_none()
        && let Some(default) = rules.default_mention()
    {
        settings.require_mention = default;
    }
    // Polling (the default) needs the webhook gone; webhook mode sets it.
    let hook = match telegram_webhook(cfg, lookup)? {
        None => {
            match client.drop_webhook().await {
                Ok(true) => eprintln!("telegram: removed the bot's webhook so polling can run"),
                Ok(false) => {}
                Err(e) => eprintln!("telegram: could not check for a webhook: {e}"),
            }
            None
        }
        Some((url, listen, secret)) => {
            let path = oscar_telegram::webhook::path_of(&url);
            let (updates, bound) = oscar_telegram::webhook::serve(
                listen,
                path.clone(),
                oscar_core::Secret::new(secret.clone()),
            )
            .await
            .map_err(|e| StartError::Config(anyhow!("telegram webhook: {e}")))?;
            client
                .set_webhook(&url, &secret)
                .await
                .map_err(|e| StartError::Failed(anyhow!("telegram: setWebhook: {e}")))?;
            eprintln!(
                "telegram: webhook mode: listening on {bound} for {path} (put TLS in front of it)"
            );
            Some(updates)
        }
    };
    // The commands, then the skills used most, up to Telegram's limit.
    let commands = crate::skill_menu::for_platform(cfg, crate::skill_menu::Spelling::Telegram);
    let commands: Vec<(&str, &str)> = commands
        .iter()
        .map(|(name, description)| (name.as_str(), description.as_str()))
        .collect();
    if let Err(e) = client.set_commands(&commands).await {
        eprintln!("telegram: could not publish the command menu: {e}");
    }
    let label = format!("@{}", me.username);
    // A local Bot API server (TELEGRAM_API_URL) serves large files; the
    // public one 20 MB.
    let download_limit = if client.base() == oscar_telegram::DEFAULT_API {
        oscar_telegram::DOWNLOAD_LIMIT
    } else {
        LOCAL_BOT_API_LIMIT
    };
    let transport =
        oscar_telegram::TelegramTransport::new(client.clone()).with_download_limit(download_limit);
    let platform = oscar_telegram::TelegramPlatform::new(client, me, settings);
    let platform = match hook {
        Some(updates) => platform.with_webhook(updates),
        None => platform,
    };
    Ok(ChatGateway {
        platform: Arc::new(platform),
        transport: Arc::new(transport),
        access,
        chunk: oscar_telegram::CHUNK,
        options,
        label,
    })
}

/// `telegram_mode = webhook`: (the public URL, the local address, the
/// secret token); `None` for polling (the default). The secret is made once
/// and kept in `telegram-webhook-secret` (0600) in Oscar's home, unless
/// `TELEGRAM_WEBHOOK_SECRET` names one.
fn telegram_webhook(
    cfg: &Cfg,
    lookup: &Lookup,
) -> Result<Option<(String, std::net::SocketAddr, String)>, StartError> {
    let mode = lookup
        .get("TELEGRAM_MODE")
        .unwrap_or_else(|| "polling".into())
        .to_ascii_lowercase();
    match mode.as_str() {
        "polling" | "poll" => return Ok(None),
        "webhook" => {}
        other => {
            return Err(StartError::Config(anyhow!(
                "telegram_mode is polling or webhook (got `{other}`)"
            )));
        }
    }
    let url = lookup.get("TELEGRAM_WEBHOOK_URL").ok_or_else(|| {
        StartError::Config(anyhow!(
            "telegram_mode = webhook needs telegram_webhook_url (the public https:// URL your \
             reverse proxy serves)"
        ))
    })?;
    if !url.starts_with("https://") {
        return Err(StartError::Config(anyhow!(
            "telegram_webhook_url must be an https:// URL (Telegram posts only over TLS)"
        )));
    }
    let listen = oscar_telegram::webhook::parse_listen(
        &lookup
            .get("TELEGRAM_WEBHOOK_LISTEN")
            .unwrap_or_else(|| oscar_telegram::webhook::DEFAULT_LISTEN.into()),
    )
    .map_err(|e| StartError::Config(anyhow!("telegram_webhook_listen: {e}")))?;
    let secret = match lookup.get("TELEGRAM_WEBHOOK_SECRET") {
        Some(secret) => secret,
        None => webhook_secret(&cfg.home)
            .map_err(|e| StartError::Config(anyhow!("telegram webhook secret not kept: {e}")))?,
    };
    if !oscar_telegram::webhook::valid_secret(&secret) {
        return Err(StartError::Config(anyhow!(
            "the telegram webhook secret must be 1-256 letters, digits, _ or -"
        )));
    }
    Ok(Some((url, listen, secret)))
}

/// The webhook's secret token: read from `telegram-webhook-secret` in
/// Oscar's home, or made there (random, owner-only).
pub(crate) fn webhook_secret(home: &std::path::Path) -> std::io::Result<String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let path = home.join("telegram-webhook-secret");
    if let Ok(text) = std::fs::read_to_string(&path) {
        let text = text.trim().to_string();
        if !text.is_empty() {
            return Ok(text);
        }
    }
    std::fs::create_dir_all(home)?;
    // Four fresh random tokens: 60 random hex characters.
    let secret: String = (0..4)
        .map(|_| oscar_gateway::chat::new_token('w')[1..].to_string())
        .collect();
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&path)?;
    file.write_all(secret.as_bytes())?;
    Ok(secret)
}

async fn discord(cfg: &Cfg, lookup: &Lookup, over: &Overrides) -> Result<ChatGateway, StartError> {
    let rest = Arc::new(
        oscar_discord::DiscordRest::from_lookup(&lookup.as_fn()).map_err(|e| {
            StartError::Config(anyhow!(
                "{e}: create a bot in the Discord developer portal and put its token there"
            ))
        })?,
    );
    let me = rest.get_me().await.map_err(|e| {
        if e.is_unauthorized() {
            StartError::Config(anyhow!("{e}"))
        } else {
            StartError::Failed(anyhow!("{e}"))
        }
    })?;
    let all = flag(lookup, "DISCORD_ALLOW_ALL_USERS", false);
    let raw = over
        .allowed
        .clone()
        .or_else(|| lookup.get("DISCORD_ALLOWED_USERS"));
    let (users, names) = discord_users(raw);
    let roles = list(lookup.get("DISCORD_ALLOWED_ROLES"));
    if roles.is_empty() {
        check_allowed(
            lookup,
            oscar_discord::PLATFORM,
            &users,
            all,
            "no allowed users: set DISCORD_ALLOWED_USERS to your user id (Developer \
             Mode, then Copy User ID) or username, DISCORD_ALLOWED_ROLES to role ids, or pass \
             --allowed",
        )?;
    }
    let access = Access {
        allowed_users: users,
        allow_all_users: all,
        own_user: Some(me.id.clone()),
        allowed_roles: roles,
        extra_users: paired(lookup, oscar_discord::PLATFORM),
        ..Default::default()
    };
    let options = chat_options(cfg, lookup, "DISCORD", oscar_discord::PLATFORM);
    let mut settings = discord_settings(lookup);
    settings.usernames = names;
    settings.rules = options.rules.clone();
    // The commands, then the skills used most, up to Discord's limit.
    settings.commands = crate::skill_menu::for_platform(cfg, crate::skill_menu::Spelling::Discord);
    // The stored session is resumed, so Discord replays what was missed.
    let cursor = oscar_gateway::Ledger::open(cfg.home.join("gateway.db"))
        .map_err(|e| StartError::Failed(anyhow!(e)))?
        .cursor(oscar_discord::PLATFORM);
    let label = me.username.clone();
    let bot_id = me.id.clone();
    let direct = oscar_discord::DirectChannels::default();
    // [rooms.*] require_mention: channels answered without a mention; the
    // platform default unless DISCORD_REQUIRE_MENTION says otherwise.
    let rules = room_rules(lookup, oscar_discord::PLATFORM);
    settings
        .free_response_channels
        .extend(rules.mention_rules().0);
    if lookup.get("DISCORD_REQUIRE_MENTION").is_none()
        && let Some(default) = rules.default_mention()
    {
        settings.require_mention = default;
    }
    // Slash commands answered by the transport's next reply in their
    // channel.
    let interactions = oscar_discord::Interactions::default();
    let platform = oscar_discord::DiscordPlatform::connect(
        rest.clone(),
        me,
        settings,
        lookup.get("DISCORD_GATEWAY_URL"),
        cursor.as_deref(),
    )
    .await
    .map_err(|e| StartError::Failed(anyhow!("{e}")))?
    .with_direct(direct.clone())
    .with_interactions(interactions.clone());
    // Servers with boosts take bigger uploads: DISCORD_UPLOAD_LIMIT_MB.
    let upload_limit = lookup
        .get("DISCORD_UPLOAD_LIMIT_MB")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|mb| (1..=500).contains(mb))
        .map(|mb| mb * 1024 * 1024)
        .unwrap_or(oscar_discord::UPLOAD_LIMIT);
    let reply_to = lookup
        .get("DISCORD_REPLY_TO_MODE")
        .and_then(|v| oscar_discord::ReplyTo::parse(&v))
        .unwrap_or_default();
    let transport = oscar_discord::DiscordTransport::new(rest)
        .with_upload_limit(upload_limit)
        .with_allowed_mentions(oscar_discord::allowed_mentions(
            lookup.get("DISCORD_ALLOWED_MENTIONS").as_deref(),
        ))
        .with_reply_to(reply_to)
        .with_bot(bot_id)
        .with_direct(direct)
        .with_interactions(interactions);
    Ok(ChatGateway {
        platform: Arc::new(platform),
        transport: Arc::new(transport),
        access,
        chunk: oscar_discord::CHUNK,
        options,
        label,
    })
}

async fn slack(cfg: &Cfg, lookup: &Lookup, over: &Overrides) -> Result<ChatGateway, StartError> {
    let api = Arc::new(crate::chat_cmd::slack_api(lookup).map_err(StartError::Config)?);
    if !api.has_app_token() {
        return Err(StartError::Config(anyhow!(
            "SLACK_APP_TOKEN is not set: Oscar talks to Slack over Socket Mode, which needs \
             the app-level token (Basic Information, App-Level Tokens, scope \
             connections:write); see docs/slack.md"
        )));
    }
    let me = api.auth_test().await.map_err(|e| {
        if e.is_unauthorized() {
            StartError::Config(anyhow!("{e}; check SLACK_BOT_TOKEN"))
        } else {
            StartError::Failed(anyhow!("{e}"))
        }
    })?;
    let all = flag(lookup, "SLACK_ALLOW_ALL_USERS", false);
    let users = slack_users(
        over.allowed
            .clone()
            .or_else(|| lookup.get("SLACK_ALLOWED_USERS")),
    );
    check_allowed(
        lookup,
        oscar_slack::PLATFORM,
        &users,
        all,
        "no allowed users: set SLACK_ALLOWED_USERS to your Slack member id (your profile, \
         the ⋮ menu, Copy member ID), or pass --allowed",
    )?;
    let access = Access {
        allowed_users: users,
        allow_all_users: all,
        own_user: Some(me.user_id.clone()),
        extra_users: paired(lookup, oscar_slack::PLATFORM),
        ..Default::default()
    };
    let options = chat_options(cfg, lookup, "SLACK", oscar_slack::PLATFORM);
    let mut settings = slack_settings(lookup);
    settings.rules = options.rules.clone();
    // [rooms.*] require_mention: channels answered without a mention; the
    // platform default unless SLACK_REQUIRE_MENTION says otherwise.
    let rules = room_rules(lookup, oscar_slack::PLATFORM);
    settings
        .free_response_channels
        .extend(rules.mention_rules().0);
    if lookup.get("SLACK_REQUIRE_MENTION").is_none()
        && let Some(default) = rules.default_mention()
    {
        settings.require_mention = default;
    }
    let label = format!("@{}", me.name);
    let threads = oscar_slack::OwnThreads::default();
    let upload_limit = lookup
        .get("SLACK_UPLOAD_LIMIT_MB")
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|mb| (1..=1000).contains(mb))
        .map(|mb| mb * 1024 * 1024)
        .unwrap_or(oscar_slack::UPLOAD_LIMIT);
    let mut platform = oscar_slack::SlackPlatform::connect(api.clone(), me, settings)
        .with_own_threads(threads.clone());
    // Display names are looked up only for people who may talk: the allowed
    // users and, asked on every message, those approved by pairing (an
    // approval or a revocation counts at once).
    if !all {
        let (users, paired) = (access.allowed_users.clone(), access.extra_users.clone());
        platform = platform.with_named_users(Arc::new(move |user: &str| {
            users.contains(user) || paired.contains(user)
        }));
    }
    let transport = oscar_slack::SlackTransport::new(api)
        .with_upload_limit(upload_limit)
        .with_own_threads(threads);
    Ok(ChatGateway {
        platform: Arc::new(platform),
        transport: Arc::new(transport),
        access,
        chunk: oscar_slack::CHUNK,
        options,
        label,
    })
}

/// `oscar matrix|telegram|discord|slack serve`: only this platform. Any failure
/// ends the process with its error; SIGTERM or Ctrl-C drains it.
pub(crate) async fn serve_one(cfg: &Cfg, which: Which, over: Overrides) -> Result<()> {
    let spec = build(which, cfg, &over, &Cache::default())
        .await
        .map_err(StartError::into_error)?;
    let shared = Shared::new(cfg)?;
    claude_code_note(cfg);
    shared.reap_browsers();
    stop_on_signals(shared.drain.clone());
    serve(shared, Outbox::new(), spec).await
}

/// Said once as a gateway starts on Claude Code (see `claude_code_notes`):
/// which sign-in the environment selects, or that unattended use suits an
/// API key better than a subscription.
fn claude_code_note(cfg: &Cfg) {
    use crate::claude_code_notes::{Unattended, note_for};
    if let Some(note) = note_for(&cfg.settings, Unattended::Gateway) {
        tracing::info!("{note}");
        eprintln!("{note}");
    }
}

/// SIGTERM (what `oscar gateway stop|restart` and the service manager
/// send) or Ctrl-C: drain — no new turns, running ones get `drain_timeout`
/// to finish. A second signal stops at once.
pub(crate) fn stop_on_signals(drain: Arc<crate::chat_gateway::Drain>) {
    tokio::spawn(async move {
        use tokio::signal::unix::{SignalKind, signal};
        let (Ok(mut term), Ok(mut int)) = (
            signal(SignalKind::terminate()),
            signal(SignalKind::interrupt()),
        ) else {
            return;
        };
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        eprintln!(
            "oscar gateway: stopping: no new turns; running ones get up to {}s to finish \
             (signal again to stop now)",
            drain.timeout.as_secs()
        );
        drain.start();
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        eprintln!("oscar gateway: stopping now");
        crate::exit(130);
    });
}

/// `oscar gateway serve`: every configured platform.
async fn serve_all(cfg: &Cfg) -> Result<()> {
    let lookup = Lookup::load(&cfg.home);
    let platforms: Vec<Which> = Which::ALL
        .into_iter()
        .filter(|w| w.configured(&lookup))
        .collect();
    let names: Vec<&str> = platforms.iter().map(|w| w.name()).collect();
    if platforms.is_empty() {
        // Like a chat platform that cannot start: the process stays up for
        // the scheduled jobs (and the board worker, webhooks, the curator).
        let why = "no chat platform is configured: set MATRIX_HOMESERVER and \
             MATRIX_ACCESS_TOKEN, TELEGRAM_BOT_TOKEN, DISCORD_BOT_TOKEN, or SLACK_BOT_TOKEN \
             and SLACK_APP_TOKEN (environment or credentials.env; `oscar setup gateways`)";
        tracing::warn!("{why}; running scheduled jobs only");
        eprintln!("oscar gateway: {why}");
        eprintln!("oscar gateway: running scheduled jobs only");
    } else {
        eprintln!("oscar gateway: serving {}", names.join(", "));
    }
    let host = Host::new(cfg)?;
    claude_code_note(cfg);
    stop_on_signals(host.shared.drain.clone());
    // Under systemd: ready now, and alive while the runtime runs.
    let notify = crate::sd_notify::ready();
    crate::hooks::emit(
        &cfg.home,
        &cfg.workspace,
        crate::hooks::Event::GatewayStart,
        None,
        serde_json::json!({"platforms": names}),
    );
    // Scheduled jobs (and, when switched on, the board worker) run beside
    // the platforms and post through the outbox.
    let services: Vec<Service> = crate::cron_cmd::service(cfg)
        .into_iter()
        .chain(crate::board_worker::service(cfg))
        .chain(crate::webhooks::service(cfg))
        // Session housekeeping once a day, when configured.
        .chain(crate::sessions_cmd::service(cfg))
        // The skill curator, when it is due.
        .chain(crate::curator_cmd::service(cfg))
        // The boot prompt, once per start (not again within ten minutes).
        .chain(crate::boot::service(cfg))
        .collect();
    let result = host.run(&platforms, services).await;
    crate::sd_notify::stopping(notify.as_ref());
    // Told in place (with a limit): the process ends right after.
    if let Some(hooks) = crate::hooks::Hooks::load(cfg)
        && hooks.has(crate::hooks::Event::GatewayStop)
    {
        let reason = match &result {
            Ok(()) => "stopped".to_string(),
            Err(e) => crate::ops::mask_text(&format!("{e:#}")),
        };
        let fields = serde_json::json!({"platforms": names, "reason": reason});
        let _ = tokio::time::timeout(
            Duration::from_secs(15),
            hooks.fire(crate::hooks::Event::GatewayStop, None, fields),
        )
        .await;
    }
    result
}

/// Something that runs inside the gateway process beside the platforms (a
/// scheduler that runs turns and delivers to chats). It gets the outbox, to
/// post into any chat by platform and room while that platform is up, and
/// what the platforms share (model, store, settings) to run turns with.
pub(crate) type Service = Box<dyn FnOnce(Outbox, Arc<Shared>) -> BoxFuture<'static, ()> + Send>;

/// The gateway process: what every platform shares, and where they post.
pub(crate) struct Host {
    shared: Arc<Shared>,
    outbox: Outbox,
    cache: Arc<Cache>,
}

impl Host {
    pub fn new(cfg: &Cfg) -> Result<Self> {
        let shared = Shared::new(cfg)?;
        shared.reap_browsers();
        Ok(Self {
            shared,
            outbox: Outbox::new(),
            cache: Arc::default(),
        })
    }

    /// Run `platforms`, each supervised in its own task, and `services`
    /// beside them, until the process is stopped. Once every platform has
    /// drained (SIGTERM), this returns.
    pub async fn run(&self, platforms: &[Which], services: Vec<Service>) -> Result<()> {
        let mut tasks = tokio::task::JoinSet::new();
        let mut beside = tokio::task::JoinSet::new();
        for &which in platforms {
            let shared = self.shared.clone();
            let outbox = self.outbox.clone();
            let cache = self.cache.clone();
            let drain = self.shared.drain.clone();
            let alert = alert_home_channels(&self.shared.cfg, self.outbox.clone());
            tasks.spawn(supervise_alerting(
                which.name(),
                Backoff::default(),
                drain,
                Some(alert),
                move || {
                    let shared = shared.clone();
                    let outbox = outbox.clone();
                    let cache = cache.clone();
                    async move {
                        let spec = build(which, &shared.cfg, &Overrides::default(), &cache).await?;
                        serve(shared, outbox, spec)
                            .await
                            .map_err(StartError::Failed)
                    }
                },
            ));
        }
        for service in services {
            beside.spawn(service(self.outbox.clone(), self.shared.clone()));
        }
        // No chat platform: the jobs beside run until the process stops.
        if platforms.is_empty() {
            self.shared.drain.started().await;
            eprintln!("oscar gateway: stopped");
            return Ok(());
        }
        while let Some(ended) = tasks.join_next().await {
            if let Err(e) = ended {
                eprintln!("oscar gateway: a task ended: {e}");
            }
        }
        if self.shared.drain.draining() {
            eprintln!("oscar gateway: stopped");
            return Ok(());
        }
        anyhow::bail!("every platform stopped")
    }
}

/// Told when a platform keeps failing: (platform, what to say).
pub(crate) type Alert = Arc<dyn Fn(&'static str, String) + Send + Sync>;

/// Failures in a row (none of them after a settled run) before the
/// supervisor alerts, and again every so many after that.
pub(crate) const ALERT_AFTER: u32 = 5;

/// An alert that goes to the error log and to the home channel of every
/// other platform that is up.
fn alert_home_channels(cfg: &Cfg, outbox: Outbox) -> Alert {
    let home = cfg.home.clone();
    Arc::new(move |failing: &'static str, text: String| {
        tracing::error!("{failing}: {text}");
        let lookup = Lookup::load(&home);
        for which in Which::ALL {
            let name = which.name();
            if name == failing || !which.configured(&lookup) {
                continue;
            }
            let Some(room) = crate::targets::chosen_home(&home, name)
                .or_else(|| lookup.get(&crate::targets::home_var(name)))
            else {
                continue;
            };
            if let Some(sender) = outbox.sender(name, &room) {
                let text = format!("⚠️ Oscar gateway: {text}");
                tokio::spawn(async move {
                    let _ = sender.send(&text).await;
                });
            }
        }
    })
}

/// How long a supervisor waits before starting a platform again.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Backoff {
    /// After the first failure.
    pub first: Duration,
    /// The longest wait; also the wait after a settings problem.
    pub max: Duration,
    /// A platform that ran this long starts over at `first`.
    pub settled: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(5),
            max: Duration::from_secs(300),
            settled: Duration::from_secs(600),
        }
    }
}

/// What a panic carried, for the log.
fn panic_text(e: tokio::task::JoinError) -> String {
    if !e.is_panic() {
        return e.to_string();
    }
    let payload = e.into_panic();
    payload
        .downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic".into())
}

/// Keep one platform running: start it, and when it ends (an error, a
/// crash, or returning at all) log why and start it again after a growing
/// delay. Each run is its own task, so a panic is contained here.
#[cfg(test)]
pub(crate) async fn supervise<F, Fut>(name: &'static str, backoff: Backoff, start: F)
where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), StartError>> + Send + 'static,
{
    supervise_until(
        name,
        backoff,
        crate::chat_gateway::Drain::new(Duration::ZERO),
        start,
    )
    .await
}

/// [`supervise`], ending (instead of starting again) once `drain` is set.
#[cfg(test)]
pub(crate) async fn supervise_until<F, Fut>(
    name: &'static str,
    backoff: Backoff,
    drain: Arc<crate::chat_gateway::Drain>,
    start: F,
) where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), StartError>> + Send + 'static,
{
    supervise_alerting(name, backoff, drain, None, start).await
}

/// [`supervise_until`], telling `alert` when the platform failed
/// [`ALERT_AFTER`] times in a row (and every [`ALERT_AFTER`] failures
/// after that), so a crash loop is noticed instead of quietly retried.
pub(crate) async fn supervise_alerting<F, Fut>(
    name: &'static str,
    backoff: Backoff,
    drain: Arc<crate::chat_gateway::Drain>,
    alert: Option<Alert>,
    start: F,
) where
    F: Fn() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<(), StartError>> + Send + 'static,
{
    let mut wait = backoff.first;
    // Failures since the platform last ran well.
    let mut failures: u32 = 0;
    loop {
        if drain.draining() {
            return;
        }
        let started = Instant::now();
        let ended = tokio::spawn(start()).await;
        if drain.draining() {
            eprintln!("{name}: drained");
            return;
        }
        // It ran well for a while: this failure starts the delays over.
        if started.elapsed() >= backoff.settled {
            wait = backoff.first;
            failures = 0;
        }
        failures += 1;
        let delay = match ended {
            Ok(Ok(())) => {
                eprintln!("{name}: stopped");
                wait
            }
            Ok(Err(StartError::Config(e))) => {
                eprintln!("{name}: not running: {e:#}; fix the settings (they are read again)");
                backoff.max
            }
            Ok(Err(StartError::Failed(e))) => {
                let why = format!("{e:#}");
                let why = why.strip_prefix(&format!("{name}: ")).unwrap_or(&why);
                eprintln!("{name}: stopped: {why}");
                wait
            }
            Err(e) => {
                eprintln!("{name}: crashed: {}", panic_text(e));
                wait
            }
        };
        if failures.is_multiple_of(ALERT_AFTER) {
            let text = format!(
                "{name} failed {failures} times in a row; it keeps being restarted (every {}s at \
                 most now). `oscar logs gateway` says why.",
                backoff.max.as_secs()
            );
            eprintln!("{name}: ALERT: {text}");
            if let Some(alert) = &alert {
                alert(name, text);
            }
            // A crash loop waits the longest between attempts.
            wait = backoff.max;
        }
        eprintln!("{name}: starting again in {}s", delay.as_secs_f32().ceil());
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = drain.started() => return,
        }
        wait = (wait * 2).min(backoff.max);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn a_failing_or_crashing_platform_is_started_again() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let quick = Backoff {
            first: Duration::from_millis(10),
            max: Duration::from_millis(40),
            settled: Duration::from_secs(60),
        };
        let supervisor = tokio::spawn(supervise("test", quick, move || {
            let counter = counter.clone();
            async move {
                match counter.fetch_add(1, Ordering::SeqCst) {
                    0 => Err(StartError::Failed(anyhow!("network down"))),
                    1 => panic!("a bug"),
                    2 => Err(StartError::Config(anyhow!("no allowed users"))),
                    3 => Ok(()),
                    // Then it stays up.
                    _ => std::future::pending().await,
                }
            }
        }));
        let deadline = Instant::now() + Duration::from_secs(10);
        while runs.load(Ordering::SeqCst) < 5 {
            assert!(Instant::now() < deadline, "not restarted");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!supervisor.is_finished(), "the supervisor keeps going");
        supervisor.abort();
    }

    #[tokio::test]
    async fn a_crash_loop_is_alerted_and_backs_off() {
        let alerts: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
        let seen = alerts.clone();
        let alert: Alert = Arc::new(move |platform, text| {
            seen.lock().unwrap().push(format!("{platform}: {text}"));
        });
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = runs.clone();
        let quick = Backoff {
            first: Duration::from_millis(5),
            max: Duration::from_millis(20),
            settled: Duration::from_secs(60),
        };
        let supervisor = tokio::spawn(supervise_alerting(
            "test",
            quick,
            crate::chat_gateway::Drain::new(Duration::ZERO),
            Some(alert),
            move || {
                counter.fetch_add(1, Ordering::SeqCst);
                async move { Err(StartError::Failed(anyhow!("boom"))) }
            },
        ));
        let deadline = Instant::now() + Duration::from_secs(10);
        while alerts.lock().unwrap().len() < 2 {
            assert!(Instant::now() < deadline, "no alert");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        supervisor.abort();
        let alerts = alerts.lock().unwrap();
        assert!(alerts[0].contains("failed 5 times in a row"), "{alerts:?}");
        assert!(alerts[1].contains("failed 10 times"), "{alerts:?}");
        assert!(runs.load(Ordering::SeqCst) >= 10);
    }

    #[test]
    fn gateway_rows_say_what_each_profile_runs() {
        let row = GatewayRow {
            profile: "work".into(),
            home: "/h".into(),
            current: false,
            unit: "oscar-gateway-work.service".into(),
            service: Some("failed".into()),
            running: vec![],
            platforms: vec!["matrix"],
        };
        assert!(row.has_gateway());
        assert_eq!(row.state(), "failed");
        let idle = GatewayRow {
            service: None,
            platforms: vec![],
            ..row
        };
        assert!(!idle.has_gateway());
        assert_eq!(idle.state(), "no gateway");
    }

    #[test]
    fn unset_settings_keep_the_defaults() {
        let lookup = Lookup::load(std::path::Path::new("/nonexistent-oscar-home"));
        assert!(reactions_on(&lookup, "OSCAR_TEST_NOTHING"));
        assert!(!detailed(&lookup, "OSCAR_TEST_NOTHING"));
        let names: Vec<&str> = Which::ALL.iter().map(|w| w.name()).collect();
        assert_eq!(names, vec!["matrix", "telegram", "discord", "slack"]);
    }

    #[test]
    fn the_webhook_secret_is_made_once_and_kept_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let home = oscar_testkit::TempPath::new("hook-secret", "dir");
        let first = webhook_secret(&home).unwrap();
        assert!(oscar_telegram::webhook::valid_secret(&first), "{first}");
        assert!(first.len() >= 48);
        let path = home.join("telegram-webhook-secret");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(webhook_secret(&home).unwrap(), first, "kept");
        let _ = std::fs::remove_dir_all(&home);
    }
}

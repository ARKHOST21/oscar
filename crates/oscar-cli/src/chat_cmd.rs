//! `oscar telegram …` and `oscar discord …`: check a bot token, and run the
//! gateway for one platform through [`crate::gateway_cmd`] (which runs every
//! platform through [`crate::chat_gateway`]).
//!
//! Settings come from the environment, then `credentials.env` (the tokens),
//! then `config.toml` (the non-secret lists, see `CONNECTOR_KEYS`). Tokens
//! are never printed.

use crate::connectors::Lookup;
use crate::gateway_cmd::{Overrides, Which, serve_one};
use anyhow::{Result, anyhow};
use clap::Subcommand;
use std::collections::BTreeSet;
use std::sync::Arc;

#[derive(Subcommand)]
pub(crate) enum TelegramCmd {
    /// Check the bot token and print the bot's identity.
    Probe,
    /// Wait for the first private message to the bot and say who sent it;
    /// with --add, put them on the allowed users.
    Owner {
        /// Seconds to wait.
        #[arg(long, default_value_t = 120)]
        wait: u64,
        /// Add the sender to telegram_allowed_users.
        #[arg(long)]
        add: bool,
    },
    /// Run the Telegram gateway (long polling; no webhook needed).
    Serve {
        /// Comma-separated user ids or @usernames allowed to talk to Oscar
        /// (default: TELEGRAM_ALLOWED_USERS).
        #[arg(long)]
        allowed: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum DiscordCmd {
    /// Check the bot token and print the bot's identity, whether the
    /// Message Content intent is on, and the invite link.
    Probe,
    /// Wait for the first direct message to the bot and say who sent it;
    /// with --add, put them on the allowed users.
    Owner {
        /// Seconds to wait.
        #[arg(long, default_value_t = 120)]
        wait: u64,
        /// Add the sender to discord_allowed_users.
        #[arg(long)]
        add: bool,
    },
    /// Run the Discord gateway.
    Serve {
        /// Comma-separated user ids allowed to talk to Oscar (default:
        /// DISCORD_ALLOWED_USERS).
        #[arg(long)]
        allowed: Option<String>,
    },
}

/// Comma- or space-separated entries.
pub(crate) fn list(raw: Option<String>) -> BTreeSet<String> {
    raw.unwrap_or_default()
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn flag(lookup: &Lookup, name: &str, default: bool) -> bool {
    match lookup.get(name).map(|v| v.to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => true,
        Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off") => false,
        _ => default,
    }
}

/// Telegram's allowed users: numeric ids as they are, `@names` lower-cased
/// (also returned without the `@`, for the adapter).
pub(crate) fn telegram_users(raw: Option<String>) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut users = BTreeSet::new();
    let mut names = BTreeSet::new();
    for entry in list(raw) {
        if entry.chars().all(|c| c.is_ascii_digit()) {
            users.insert(entry);
        } else {
            let name = entry.trim_start_matches('@').to_ascii_lowercase();
            if !name.is_empty() {
                users.insert(format!("@{name}"));
                names.insert(name);
            }
        }
    }
    (users, names)
}

/// Discord's allowed users: ids as they are, names lower-cased as
/// `@name` (also returned without the `@`, for the adapter).
pub(crate) fn discord_users(raw: Option<String>) -> (BTreeSet<String>, BTreeSet<String>) {
    // The same rule as Telegram: digits are ids, the rest are names.
    telegram_users(raw)
}

pub(crate) fn telegram_settings(lookup: &Lookup) -> oscar_telegram::TelegramSettings {
    let (_, usernames) = telegram_users(lookup.get("TELEGRAM_ALLOWED_USERS"));
    let mut allowed_chats = list(lookup.get("TELEGRAM_ALLOWED_CHATS"));
    allowed_chats.extend(list(lookup.get("TELEGRAM_GROUP_ALLOWED_CHATS")));
    let mention_patterns = match oscar_telegram::Patterns::parse(
        &lookup.get("TELEGRAM_MENTION_PATTERNS").unwrap_or_default(),
    ) {
        Ok(patterns) => patterns,
        Err(e) => {
            eprintln!("telegram: {e}; wake words are off");
            Default::default()
        }
    };
    oscar_telegram::TelegramSettings {
        usernames,
        require_mention: flag(lookup, "TELEGRAM_REQUIRE_MENTION", true),
        free_response_chats: list(lookup.get("TELEGRAM_FREE_RESPONSE_CHATS")),
        allowed_chats,
        poll_timeout: lookup
            .get("TELEGRAM_POLL_TIMEOUT")
            .and_then(|v| v.parse().ok())
            .unwrap_or(25)
            .min(50),
        mention_patterns,
        allowed_topics: list(lookup.get("TELEGRAM_ALLOWED_TOPICS")),
        ignored_topics: list(lookup.get("TELEGRAM_IGNORED_TOPICS")),
        free_response_topics: list(lookup.get("TELEGRAM_FREE_RESPONSE_TOPICS")),
        allow_bots: lookup
            .get("TELEGRAM_ALLOW_BOTS")
            .and_then(|v| oscar_telegram::AllowBots::parse(&v))
            .unwrap_or_default(),
        rules: Default::default(),
        observe: crate::chat_extras::observe_limit(lookup) > 0,
    }
}

pub(crate) fn discord_settings(lookup: &Lookup) -> oscar_discord::DiscordSettings {
    let (_, usernames) = discord_users(lookup.get("DISCORD_ALLOWED_USERS"));
    use oscar_discord::SlashCommands;
    let slash_commands = match lookup.get("DISCORD_SLASH_COMMANDS") {
        None => SlashCommands::Guild,
        Some(raw) => SlashCommands::parse(&raw).unwrap_or_else(|| {
            tracing::warn!(
                "discord_slash_commands `{raw}` is not on, global or off; using on (per server)"
            );
            SlashCommands::Guild
        }),
    };
    oscar_discord::DiscordSettings {
        require_mention: flag(lookup, "DISCORD_REQUIRE_MENTION", true),
        free_response_channels: list(lookup.get("DISCORD_FREE_RESPONSE_CHANNELS")),
        allowed_channels: list(lookup.get("DISCORD_ALLOWED_CHANNELS")),
        message_content: flag(lookup, "DISCORD_MESSAGE_CONTENT", true),
        ignored_channels: list(lookup.get("DISCORD_IGNORED_CHANNELS")),
        usernames,
        auto_thread: flag(lookup, "DISCORD_AUTO_THREAD", true),
        no_thread_channels: list(lookup.get("DISCORD_NO_THREAD_CHANNELS")),
        backfill: flag(lookup, "DISCORD_HISTORY_BACKFILL", true),
        allow_bots: lookup
            .get("DISCORD_ALLOW_BOTS")
            .and_then(|v| oscar_discord::AllowBots::parse(&v))
            .unwrap_or_default(),
        slash_commands,
        commands: crate::gateway_cmd::menu()
            .into_iter()
            .map(|(name, description)| (name.to_string(), description.to_string()))
            .collect(),
        rules: Default::default(),
    }
}

/// `matrix_*` settings: where the bot answers in group rooms.
pub(crate) fn matrix_settings(lookup: &Lookup) -> oscar_matrix::platform::MatrixSettings {
    oscar_matrix::platform::MatrixSettings {
        require_mention: flag(lookup, "MATRIX_REQUIRE_MENTION", true),
        free_response_rooms: list(lookup.get("MATRIX_FREE_RESPONSE_ROOMS")),
        allowed_rooms: list(lookup.get("MATRIX_ALLOWED_ROOMS")),
        ignore_users: lookup
            .get("MATRIX_IGNORE_USER_PATTERNS")
            .unwrap_or_default()
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect(),
        rules: Default::default(),
        // Off unless asked for (the owner decides).
        auto_thread: flag(lookup, "MATRIX_AUTO_THREAD", false),
        no_thread_rooms: list(lookup.get("MATRIX_NO_THREAD_ROOMS")),
    }
}

fn shown(users: &BTreeSet<String>, all: bool) -> String {
    if all {
        "everyone (allow-all is on)".to_string()
    } else if users.is_empty() {
        "nobody yet".to_string()
    } else {
        users.iter().cloned().collect::<Vec<_>>().join(", ")
    }
}

pub(crate) async fn telegram(cfg: &crate::Cfg, cmd: TelegramCmd) -> Result<()> {
    if let TelegramCmd::Serve { allowed } = cmd {
        let over = Overrides {
            allowed,
            ..Default::default()
        };
        return serve_one(cfg, Which::Telegram, over).await;
    }
    let lookup = Lookup::load(&cfg.home);
    let client = Arc::new(
        oscar_telegram::TelegramClient::from_lookup(&lookup.as_fn())
            .map_err(|e| anyhow!("{e}: create a bot with @BotFather and put its token there"))?,
    );
    let me = client.get_me().await.map_err(|e| anyhow!("{e}"))?;
    let all = flag(&lookup, "TELEGRAM_ALLOW_ALL_USERS", false);
    match cmd {
        TelegramCmd::Probe => {
            println!("bot        @{} ({}, id {})", me.username, me.name, me.id);
            println!("api        {}", client.base());
            let (users, _) = telegram_users(lookup.get("TELEGRAM_ALLOWED_USERS"));
            println!("allowed    {}", shown(&users, all));
            Ok(())
        }
        TelegramCmd::Owner { wait, add } => {
            eprintln!(
                "send any message to @{} in a private chat (waiting up to {wait}s)…",
                me.username
            );
            match telegram_owner(&client, std::time::Duration::from_secs(wait)).await? {
                None => anyhow::bail!("no private message arrived in {wait}s"),
                Some(owner) => {
                    println!("first message from {} (id {})", owner.name, owner.id);
                    if add {
                        let list = add_allowed(&cfg.home, "telegram_allowed_users", &owner.id)?;
                        println!("allowed    {list}");
                    } else {
                        println!(
                            "add them with: oscar telegram owner --add (or telegram_allowed_users)"
                        );
                    }
                    Ok(())
                }
            }
        }
        TelegramCmd::Serve { .. } => unreachable!("served above"),
    }
}

/// Who wrote to the bot first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Owner {
    /// The id to put on the allowed list.
    pub id: String,
    /// How to say who it is.
    pub name: String,
}

/// The first private message the bot gets within `wait`: its sender. The
/// update is confirmed, so the gateway does not answer it later.
pub(crate) async fn telegram_owner(
    client: &oscar_telegram::TelegramClient,
    wait: std::time::Duration,
) -> Result<Option<Owner>> {
    let deadline = std::time::Instant::now() + wait;
    while std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let updates = client
            .get_updates(None, left.as_secs().clamp(1, 10))
            .await
            .map_err(|e| anyhow!("{e}"))?;
        for update in &updates {
            let message = &update["message"];
            let from = &message["from"];
            if message["chat"]["type"] != "private" || from["is_bot"].as_bool() == Some(true) {
                continue;
            }
            let Some(id) = from["id"].as_i64() else {
                continue;
            };
            if let Some(update_id) = update["update_id"].as_i64() {
                let _ = client.get_updates(Some(update_id + 1), 0).await;
            }
            let first = from["first_name"].as_str().unwrap_or("").trim();
            let name = match from["username"].as_str() {
                Some(user) if !first.is_empty() => format!("{first} (@{user})"),
                Some(user) => format!("@{user}"),
                None => first.to_string(),
            };
            return Ok(Some(Owner {
                id: id.to_string(),
                name,
            }));
        }
    }
    Ok(None)
}

/// Add `entry` to the list setting `key` (once); returns the new list.
pub(crate) fn add_allowed(home: &std::path::Path, key: &str, entry: &str) -> Result<String> {
    let lookup = Lookup::load(home);
    let variable = crate::config_cmd::variable(key).unwrap_or_default();
    let mut users: Vec<String> = list(lookup.get(variable)).into_iter().collect();
    if !users.iter().any(|u| u == entry) {
        users.push(entry.to_string());
    }
    let joined = users.join(",");
    crate::config_cmd::set_key(home, key, &joined)?;
    Ok(joined)
}

/// The Message Content intent as the developer portal has it: `Some(true)`
/// on (or on with limits), `Some(false)` off, `None` when Discord did not
/// say.
pub(crate) async fn discord_message_content(rest: &oscar_discord::DiscordRest) -> Option<bool> {
    let app = rest.application().await.ok()?;
    let flags = app["flags"].as_u64()?;
    Some(flags & ((1 << 19) | (1 << 18)) != 0)
}

/// The line `probe` and setup print about the Message Content intent.
pub(crate) fn intent_line(wanted: bool, on: Option<bool>) -> String {
    match (wanted, on) {
        (false, _) => "not requested (DMs and @mentions only)".into(),
        (true, Some(true)) => "on in the developer portal".into(),
        (true, Some(false)) => "OFF in the developer portal: open the application → Bot → \
             Privileged Gateway Intents and switch on Message Content Intent, or set \
             DISCORD_MESSAGE_CONTENT=off (DMs and @mentions still work)"
            .into(),
        (true, None) => "requested (could not check the portal; enable Message Content Intent \
             there)"
            .into(),
    }
}

/// The link that adds the bot to a server with the permissions it uses.
pub(crate) fn invite_url(app_id: &str) -> String {
    format!(
        "https://discord.com/oauth2/authorize?client_id={app_id}&scope=bot+applications.commands&permissions={DISCORD_PERMISSIONS}"
    )
}

/// The first direct message the bot gets within `wait`: its sender.
pub(crate) async fn discord_owner(
    rest: Arc<oscar_discord::DiscordRest>,
    gateway: Option<String>,
    wait: std::time::Duration,
) -> Result<Option<Owner>> {
    use oscar_gateway::chat::Platform;
    let me = rest.get_me().await.map_err(|e| anyhow!("{e}"))?;
    let settings = oscar_discord::DiscordSettings {
        message_content: false,
        auto_thread: false,
        backfill: false,
        ..Default::default()
    };
    let platform = oscar_discord::DiscordPlatform::connect(rest, me, settings, gateway, None)
        .await
        .map_err(|e| anyhow!("{e}"))?;
    let deadline = std::time::Instant::now() + wait;
    while std::time::Instant::now() < deadline {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        let Ok(batch) = tokio::time::timeout(left, platform.next(None)).await else {
            break;
        };
        let batch = batch.map_err(|e| anyhow!("{e}"))?;
        if let Some(first) = batch.messages.into_iter().find(|m| m.direct) {
            let id = first.inbound.sender.clone();
            let name = first
                .inbound
                .meta
                .sender_name
                .clone()
                .unwrap_or_else(|| id.clone());
            return Ok(Some(Owner { id, name }));
        }
    }
    Ok(None)
}

/// Add Reactions (the 👀/✅ marks), View Channels, Send Messages, Attach
/// Files (pictures, voice replies, documents), Read Message History,
/// Create Public Threads (a thread per mention), Send Messages in Threads.
/// The invite also asks for `applications.commands`, for the slash
/// commands.
const DISCORD_PERMISSIONS: u64 =
    (1 << 6) | (1 << 10) | (1 << 11) | (1 << 15) | (1 << 16) | (1 << 35) | (1 << 38);

pub(crate) async fn discord(cfg: &crate::Cfg, cmd: DiscordCmd) -> Result<()> {
    if let DiscordCmd::Serve { allowed } = cmd {
        let over = Overrides {
            allowed,
            ..Default::default()
        };
        return serve_one(cfg, Which::Discord, over).await;
    }
    let lookup = Lookup::load(&cfg.home);
    let rest = Arc::new(
        oscar_discord::DiscordRest::from_lookup(&lookup.as_fn()).map_err(|e| {
            anyhow!("{e}: create a bot in the Discord developer portal and put its token there")
        })?,
    );
    let me = rest.get_me().await.map_err(|e| anyhow!("{e}"))?;
    let all = flag(&lookup, "DISCORD_ALLOW_ALL_USERS", false);
    let settings = discord_settings(&lookup);
    match cmd {
        DiscordCmd::Probe => {
            println!("bot        {} (id {})", me.username, me.id);
            println!("api        {}", rest.base());
            match rest.gateway_url().await {
                Ok(url) => println!("gateway    {url}"),
                Err(e) => println!("gateway    FAILED: {e}"),
            }
            let on = if settings.message_content {
                discord_message_content(&rest).await
            } else {
                None
            };
            println!(
                "intents    message content {}",
                intent_line(settings.message_content, on)
            );
            println!("invite     {}", invite_url(&me.id));
            let users = list(lookup.get("DISCORD_ALLOWED_USERS"));
            println!("allowed    {}", shown(&users, all));
            Ok(())
        }
        DiscordCmd::Owner { wait, add } => {
            eprintln!(
                "send any direct message to {} on Discord (waiting up to {wait}s)…",
                me.username
            );
            let owner = discord_owner(
                rest.clone(),
                lookup.get("DISCORD_GATEWAY_URL"),
                std::time::Duration::from_secs(wait),
            )
            .await?;
            match owner {
                None => anyhow::bail!("no direct message arrived in {wait}s"),
                Some(owner) => {
                    println!("first message from {} (id {})", owner.name, owner.id);
                    if add {
                        let list = add_allowed(&cfg.home, "discord_allowed_users", &owner.id)?;
                        println!("allowed    {list}");
                    } else {
                        println!(
                            "add them with: oscar discord owner --add (or discord_allowed_users)"
                        );
                    }
                    Ok(())
                }
            }
        }
        DiscordCmd::Serve { .. } => unreachable!("served above"),
    }
}

/// `doctor` lines for both platforms: configured or not, who may talk,
/// where. Never the token.
pub(crate) fn report(lookup: &Lookup) -> Vec<(String, String)> {
    let mut lines = Vec::new();
    let telegram = if lookup.get("TELEGRAM_BOT_TOKEN").is_none() {
        "off: TELEGRAM_BOT_TOKEN not set — create a bot with @BotFather, then \
         `oscar telegram serve`"
            .to_string()
    } else {
        let (users, _) = telegram_users(lookup.get("TELEGRAM_ALLOWED_USERS"));
        let all = flag(lookup, "TELEGRAM_ALLOW_ALL_USERS", false);
        let s = telegram_settings(lookup);
        let mut groups = if s.require_mention {
            "groups: when mentioned, replied to or commanded".to_string()
        } else {
            "groups: every message".to_string()
        };
        if !s.free_response_chats.is_empty() {
            groups.push_str(&format!(
                "; free-response chats {}",
                s.free_response_chats
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !s.allowed_chats.is_empty() {
            groups.push_str(&format!(
                "; only chats {}",
                s.allowed_chats
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        format!(
            "token set; allowed users: {}; {groups}{}",
            shown(&users, all),
            if users.is_empty() && !all {
                " — set TELEGRAM_ALLOWED_USERS before serving"
            } else {
                ""
            }
        )
    };
    lines.push(("telegram".to_string(), telegram));

    let discord = if lookup.get("DISCORD_BOT_TOKEN").is_none() {
        "off: DISCORD_BOT_TOKEN not set — create a bot in the Discord developer portal, then \
         `oscar discord serve`"
            .to_string()
    } else {
        let users = list(lookup.get("DISCORD_ALLOWED_USERS"));
        let all = flag(lookup, "DISCORD_ALLOW_ALL_USERS", false);
        let s = discord_settings(lookup);
        let mut channels = if s.require_mention {
            "server channels: when mentioned".to_string()
        } else {
            "server channels: every message".to_string()
        };
        if !s.free_response_channels.is_empty() {
            channels.push_str(&format!(
                "; free-response {}",
                s.free_response_channels
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !s.allowed_channels.is_empty() {
            channels.push_str(&format!(
                "; only channels {}",
                s.allowed_channels
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        format!(
            "token set; allowed users: {}; {channels}; message content intent {}{}",
            shown(&users, all),
            if s.message_content {
                "requested"
            } else {
                "off"
            },
            if users.is_empty() && !all {
                " — set DISCORD_ALLOWED_USERS before serving"
            } else {
                ""
            }
        )
    };
    lines.push(("discord".to_string(), discord));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn telegram_users_take_ids_and_names() {
        let (users, names) = telegram_users(Some("123, @Alice bob ,,".into()));
        assert_eq!(
            users.into_iter().collect::<Vec<_>>(),
            vec!["123", "@alice", "@bob"]
        );
        assert_eq!(names.into_iter().collect::<Vec<_>>(), vec!["alice", "bob"]);
        assert!(telegram_users(None).0.is_empty());
    }
}

//! The parts of `oscar setup` after the provider: chat gateways (Matrix,
//! Telegram, Discord, Slack), voice, web search, the browser, the memory provider
//! and the gateway service.
//!
//! On a terminal each part shows what is set now (secrets only as "set")
//! and asks whether to change it; Enter keeps a value, `-` removes it, so a
//! second run changes only what you change. Without a terminal the flags
//! say what to set, and secrets come as `NAME=value` lines on stdin
//! (`--secrets-stdin`), never on the command line. Secrets go to
//! credentials.env (0600), everything else to config.toml (through the same
//! checks as `oscar config set`). After the gateways are saved, each
//! configured platform is checked with one live request.

use crate::config::{Credentials, FileConfig};
use crate::connectors::Lookup;
use crate::setup::{ask, confirm, read_hidden, terminal};
use crate::{Cli, visible_inline};
use anyhow::{Context, Result, anyhow, bail};
use std::collections::BTreeMap;
use std::io::BufRead;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum Section {
    Provider,
    Gateways,
    Voice,
    Web,
    Browser,
    Memory,
    /// Where commands and file tools run: host, workspace, docker or ssh.
    #[value(alias = "terminal")]
    Sandbox,
    /// Which tools each surface offers (`tools`, `tools_<surface>`).
    #[value(alias = "toolsets")]
    Tools,
    Service,
}

/// How `oscar setup` (with the provider part) was started.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Start {
    pub key_stdin: bool,
    pub skip_verify: bool,
    /// Only the provider part (`oscar setup provider`, `--quick`).
    pub only_provider: bool,
    /// `--quick`: the provider and the model, nothing else.
    pub quick: bool,
}

#[derive(clap::Args, Debug, Default, Clone)]
pub(crate) struct SectionFlags {
    /// Read secrets as NAME=value lines from stdin (bot tokens, API keys);
    /// they go to credentials.env. Never pass secrets as arguments.
    #[arg(long, conflicts_with = "key_stdin")]
    secrets_stdin: bool,
    /// Matrix homeserver URL (the token comes from --secrets-stdin as
    /// MATRIX_ACCESS_TOKEN).
    #[arg(long, value_name = "URL")]
    matrix_homeserver: Option<String>,
    /// Matrix users allowed to talk to Oscar (comma-separated MXIDs).
    #[arg(long, value_name = "USERS")]
    matrix_allowed: Option<String>,
    /// Telegram users allowed to talk to Oscar (ids or @names).
    #[arg(long, value_name = "USERS")]
    telegram_allowed: Option<String>,
    /// Discord users allowed to talk to Oscar (user ids).
    #[arg(long, value_name = "USERS")]
    discord_allowed: Option<String>,
    /// Slack members allowed to talk to Oscar (member ids, U…).
    #[arg(long, value_name = "USERS")]
    slack_allowed: Option<String>,
    /// Text to speech: openai, elevenlabs, piper, espeak, command or off.
    #[arg(long, value_name = "BACKEND")]
    tts_backend: Option<String>,
    /// Speech to text: openai, groq, whisper-cpp, command or off.
    #[arg(long, value_name = "BACKEND")]
    stt_backend: Option<String>,
    /// Web search: tavily, exa, parallel, firecrawl, brave, searxng,
    /// perplexity, duckduckgo or keyless.
    #[arg(long, value_name = "BACKEND")]
    web_backend: Option<String>,
    /// Browser: auto, local, cdp, browserbase or off.
    #[arg(long = "browser", value_name = "MODE")]
    browser_mode: Option<String>,
    /// A running browser's DevTools URL (browser cdp).
    #[arg(long, value_name = "URL")]
    browser_cdp_url: Option<String>,
    /// External memory: hindsight, honcho, mem0, supermemory, retaindb,
    /// byterover, cognee, mnemosyne, or off.
    #[arg(long, value_name = "NAME")]
    memory_provider: Option<String>,
    /// Do not check the chat platforms after saving.
    #[arg(long)]
    skip_probe: bool,
    /// Where commands run: host, workspace, docker or ssh (the sandbox
    /// part).
    #[arg(long, value_name = "MODE")]
    sandbox_mode: Option<String>,
    /// The Docker image for sandbox docker.
    #[arg(long, value_name = "IMAGE")]
    docker_image: Option<String>,
    /// The host for sandbox ssh (its user, port and key below).
    #[arg(long, value_name = "HOST")]
    ssh_host: Option<String>,
    #[arg(long, value_name = "USER")]
    ssh_user: Option<String>,
    #[arg(long, value_name = "PORT")]
    ssh_port: Option<String>,
    /// The private key file for sandbox ssh (a path; the key stays there).
    #[arg(long, value_name = "PATH")]
    ssh_key: Option<String>,
    /// The workspace folder on the ssh host.
    #[arg(long, value_name = "DIR")]
    ssh_workspace: Option<String>,
    /// Tools every surface offers (the tools part): names and groups,
    /// e.g. `files,shell,web` or `all,-browser`; `-` removes the setting.
    #[arg(long = "toolsets", value_name = "LIST")]
    toolsets: Option<String>,
}

impl SectionFlags {
    pub(crate) fn any(&self) -> bool {
        self.secrets_stdin
            || self.sandbox_mode.is_some()
            || self.docker_image.is_some()
            || self.ssh_host.is_some()
            || self.ssh_user.is_some()
            || self.ssh_port.is_some()
            || self.ssh_key.is_some()
            || self.ssh_workspace.is_some()
            || self.toolsets.is_some()
            || self.matrix_homeserver.is_some()
            || self.matrix_allowed.is_some()
            || self.telegram_allowed.is_some()
            || self.discord_allowed.is_some()
            || self.slack_allowed.is_some()
            || self.tts_backend.is_some()
            || self.stt_backend.is_some()
            || self.web_backend.is_some()
            || self.browser_mode.is_some()
            || self.browser_cdp_url.is_some()
            || self.memory_provider.is_some()
    }
}

/// Names `--secrets-stdin` accepts (all saved to credentials.env).
const STDIN_NAMES: &[&str] = &[
    "MATRIX_HOMESERVER",
    "MATRIX_ACCESS_TOKEN",
    "TELEGRAM_BOT_TOKEN",
    "DISCORD_BOT_TOKEN",
    "SLACK_BOT_TOKEN",
    "SLACK_APP_TOKEN",
    "OPENAI_API_KEY",
    "OSCAR_TTS_API_KEY",
    "OSCAR_STT_API_KEY",
    "ELEVENLABS_API_KEY",
    "GROQ_API_KEY",
    "TAVILY_API_KEY",
    "EXA_API_KEY",
    "PARALLEL_API_KEY",
    "FIRECRAWL_API_KEY",
    "BRAVE_SEARCH_API_KEY",
    "SEARXNG_URL",
    "PERPLEXITY_API_KEY",
    "BROWSERBASE_API_KEY",
    "BROWSERBASE_PROJECT_ID",
    "HINDSIGHT_API_URL",
    "HINDSIGHT_API_KEY",
    "HONCHO_API_KEY",
    "MEM0_API_KEY",
    "SUPERMEMORY_API_KEY",
    "RETAINDB_API_KEY",
    "COGNEE_BASE_URL",
    "COGNEE_API_KEY",
];

/// Edits gathered across the sections, written once.
struct Session<'a> {
    home: &'a Path,
    interactive: bool,
    config: String,
    config_changed: bool,
    creds: Credentials,
    creds_changed: Vec<String>,
    stdin: BTreeMap<String, String>,
    /// Platforms whose settings changed (to check them afterwards).
    touched_platforms: Vec<&'static str>,
}

impl<'a> Session<'a> {
    fn open(home: &'a Path, interactive: bool, flags: &SectionFlags) -> Result<Self> {
        let path = FileConfig::path(home);
        let config = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => bail!("{}: {e}", path.display()),
        };
        FileConfig::parse(&config).map_err(|e| {
            anyhow!(
                "{}: {e} (fix it first: `oscar config check`)",
                path.display()
            )
        })?;
        let mut stdin = BTreeMap::new();
        if flags.secrets_stdin {
            for line in std::io::stdin().lock().lines() {
                let line = line?;
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }
                let (name, value) = line
                    .split_once('=')
                    .ok_or_else(|| anyhow!("--secrets-stdin: expected NAME=value lines"))?;
                let name = name.trim();
                if !STDIN_NAMES.contains(&name) {
                    bail!(
                        "--secrets-stdin: `{name}` is not a setting setup takes (known: {})",
                        STDIN_NAMES.join(", ")
                    );
                }
                stdin.insert(name.to_string(), value.trim().to_string());
            }
        }
        Ok(Self {
            home,
            interactive,
            config,
            config_changed: false,
            creds: Credentials::load(home).map_err(|e| anyhow!(e))?,
            creds_changed: Vec::new(),
            stdin,
            touched_platforms: Vec::new(),
        })
    }

    fn get(&self, key: &str) -> Option<String> {
        let file = FileConfig::parse(&self.config).ok()?;
        match key {
            "approve" => file.approve,
            "sandbox" => file.sandbox,
            other => file.connectors.get(other).cloned(),
        }
    }

    fn set(&mut self, key: &str, value: Option<&str>) -> Result<()> {
        let value = value.map(str::trim).filter(|v| !v.is_empty());
        if let Some(v) = value {
            crate::config_cmd::validate(key, v).map_err(|why| anyhow!("{key}: {why}"))?;
        }
        if self.get(key).as_deref() == value {
            return Ok(());
        }
        self.config = match value {
            Some(v) => crate::config_edit::set_in(&self.config, key, v),
            None => crate::config_edit::unset_in(&self.config, key).0,
        };
        self.config_changed = true;
        Ok(())
    }

    fn cred(&self, name: &str) -> Option<String> {
        self.creds.get(name).map(str::to_string)
    }

    fn set_cred(&mut self, name: &str, value: Option<&str>) {
        let value = value.map(str::trim).filter(|v| !v.is_empty());
        if self.cred(name).as_deref() == value {
            return;
        }
        match value {
            Some(v) => self.creds.set(name, v),
            None => {
                self.creds.remove(name);
            }
        }
        if !self.creds_changed.iter().any(|n| n == name) {
            self.creds_changed.push(name.to_string());
        }
    }

    /// How a credential stands, never its value.
    fn cred_state(&self, name: &str) -> &'static str {
        if self.cred(name).is_some() {
            "set"
        } else if std::env::var(name).is_ok_and(|v| !v.trim().is_empty()) {
            "set in the environment"
        } else {
            "not set"
        }
    }

    /// Ask for a config value from `choices` (empty: free text). Enter
    /// keeps, `-` removes. Without a terminal, `flag` is the value.
    fn ask_key(
        &mut self,
        label: &str,
        key: &str,
        choices: &[&str],
        flag: Option<&String>,
    ) -> Result<Option<String>> {
        if !self.interactive {
            if let Some(v) = flag {
                let v = if v == "-" { None } else { Some(v.as_str()) };
                self.set(key, v)?;
            }
            return Ok(self.get(key));
        }
        let current = self.get(key);
        if !choices.is_empty() {
            eprintln!("    choices: {}", choices.join(", "));
        }
        loop {
            let shown = current.clone().unwrap_or_else(|| "not set".into());
            let answer = ask(&format!("  {label} [{}]: ", visible_inline(&shown)))?;
            let value = match answer.as_str() {
                "" => return Ok(current),
                "-" => None,
                v => Some(v.to_string()),
            };
            if let Some(v) = &value
                && !choices.is_empty()
                && !choices.contains(&v.to_ascii_lowercase().as_str())
            {
                eprintln!("  choose one of: {}", choices.join(", "));
                continue;
            }
            match self.set(key, value.as_deref()) {
                Ok(()) => return Ok(self.get(key)),
                Err(e) => eprintln!("  {e}"),
            }
        }
    }

    /// Ask for a secret (hidden). Enter keeps it, `-` removes it. Without a
    /// terminal it comes from --secrets-stdin.
    fn ask_secret(&mut self, label: &str, name: &str) -> Result<bool> {
        if !self.interactive {
            return Ok(match self.stdin.get(name).cloned() {
                Some(v) => {
                    self.set_cred(name, Some(&v));
                    true
                }
                None => false,
            });
        }
        let state = self.cred_state(name);
        let answer = read_hidden(&format!(
            "  {label} ({name}, {state}; input hidden, Enter keeps{}): ",
            if state == "set" { ", `-` removes" } else { "" }
        ))?;
        match answer.as_str() {
            "" => Ok(false),
            "-" => {
                self.set_cred(name, None);
                Ok(true)
            }
            v => {
                self.set_cred(name, Some(v));
                Ok(true)
            }
        }
    }

    /// A plain (not secret) value kept in credentials.env, such as a URL.
    fn ask_plain_cred(&mut self, label: &str, name: &str, flag: Option<&String>) -> Result<bool> {
        // URLs (MATRIX_HOMESERVER, SEARXNG_URL, ...) must look like one.
        let check = |v: &str| -> Result<()> {
            let url_like = name.ends_with("_URL") || name.ends_with("HOMESERVER");
            if url_like && !(v.starts_with("https://") || v.starts_with("http://")) {
                bail!("{name} must be a URL starting with https:// (got `{v}`)");
            }
            Ok(())
        };
        if !self.interactive {
            let value = flag.cloned().or_else(|| self.stdin.get(name).cloned());
            return Ok(match value {
                Some(v) => {
                    check(&v)?;
                    self.set_cred(name, Some(&v));
                    true
                }
                None => false,
            });
        }
        let current = self.cred(name);
        let shown = current.clone().unwrap_or_else(|| "not set".into());
        loop {
            let answer = ask(&format!(
                "  {label} ({name}) [{}]: ",
                visible_inline(&shown)
            ))?;
            match answer.as_str() {
                "" => return Ok(false),
                "-" => {
                    self.set_cred(name, None);
                    return Ok(true);
                }
                v => match check(v) {
                    Ok(()) => {
                        self.set_cred(name, Some(v));
                        return Ok(true);
                    }
                    Err(e) => eprintln!("  {e}"),
                },
            }
        }
    }

    /// Whether to go into a section, after showing its current state.
    fn enter(&self, title: &str, summary: &[String], configured: bool) -> Result<bool> {
        if !self.interactive {
            return Ok(true);
        }
        eprintln!("\n{title}");
        for line in summary {
            eprintln!("  {}", visible_inline(line));
        }
        confirm(
            if configured {
                "  Change these settings?"
            } else {
                "  Set this up now?"
            },
            false,
        )
    }

    fn save(&mut self) -> Result<()> {
        if self.config_changed {
            crate::config_edit::write_text(self.home, &self.config).map_err(|e| anyhow!(e))?;
            eprintln!(
                "wrote {} (no secrets)",
                FileConfig::path(self.home).display()
            );
            self.config_changed = false;
        }
        if !self.creds_changed.is_empty() {
            self.creds.save().map_err(|e| anyhow!(e))?;
            eprintln!(
                "wrote {} (mode 600): {}",
                self.creds.file().display(),
                self.creds_changed.join(", ")
            );
            self.creds_changed.clear();
        }
        Ok(())
    }
}

// ---- the sections ----

async fn gateways(s: &mut Session<'_>, f: &SectionFlags) -> Result<()> {
    let summary = vec![
        format!(
            "Matrix:   homeserver {}, token {}, allowed {}",
            s.cred("MATRIX_HOMESERVER")
                .unwrap_or_else(|| "not set".into()),
            s.cred_state("MATRIX_ACCESS_TOKEN"),
            s.get("matrix_allowed_users")
                .unwrap_or_else(|| "nobody".into())
        ),
        format!(
            "Telegram: token {}, allowed {}",
            s.cred_state("TELEGRAM_BOT_TOKEN"),
            s.get("telegram_allowed_users")
                .unwrap_or_else(|| "nobody".into())
        ),
        format!(
            "Discord:  token {}, allowed {}",
            s.cred_state("DISCORD_BOT_TOKEN"),
            s.get("discord_allowed_users")
                .unwrap_or_else(|| "nobody".into())
        ),
        format!(
            "Slack:    bot token {}, app token {}, allowed {}",
            s.cred_state("SLACK_BOT_TOKEN"),
            s.cred_state("SLACK_APP_TOKEN"),
            s.get("slack_allowed_users")
                .unwrap_or_else(|| "nobody".into())
        ),
    ];
    let configured = [
        "MATRIX_ACCESS_TOKEN",
        "TELEGRAM_BOT_TOKEN",
        "DISCORD_BOT_TOKEN",
        "SLACK_BOT_TOKEN",
    ]
    .iter()
    .any(|n| s.cred_state(n) != "not set");
    if !s.enter(
        "Chat gateways (Matrix, Telegram, Discord, Slack)",
        &summary,
        configured,
    )? {
        return Ok(());
    }
    // Matrix.
    let matrix = !s.interactive || confirm("  Matrix?", s.cred("MATRIX_HOMESERVER").is_some())?;
    if matrix {
        let mut touched = s.ask_plain_cred(
            "Homeserver URL",
            "MATRIX_HOMESERVER",
            f.matrix_homeserver.as_ref(),
        )?;
        if s.interactive && s.cred("MATRIX_HOMESERVER").is_some() {
            let how = ask(
                "  Access token: paste one (t), log in with a password (p), or keep (Enter) [Enter]: ",
            )?;
            match how.as_str() {
                "t" => touched |= s.ask_secret("Access token", "MATRIX_ACCESS_TOKEN")?,
                "p" => {
                    let homeserver = s.cred("MATRIX_HOMESERVER").unwrap_or_default();
                    let user = ask("  User (e.g. @oscar:example.org): ")?;
                    let password =
                        zeroize::Zeroizing::new(read_hidden("  Password (hidden, not saved): ")?);
                    match matrix_login(&homeserver, &user, &password).await {
                        Ok((token, who)) => {
                            s.set_cred("MATRIX_ACCESS_TOKEN", Some(&token));
                            eprintln!(
                                "  logged in as {}; the access token is saved, the password is not",
                                visible_inline(&who)
                            );
                            touched = true;
                        }
                        Err(e) => eprintln!("  login failed: {e}"),
                    }
                }
                _ => {}
            }
        } else if !s.interactive {
            touched |= s.ask_secret("Access token", "MATRIX_ACCESS_TOKEN")?;
        }
        let before = s.get("matrix_allowed_users");
        s.ask_key(
            "Allowed users (comma-separated MXIDs)",
            "matrix_allowed_users",
            &[],
            f.matrix_allowed.as_ref(),
        )?;
        if touched || s.get("matrix_allowed_users") != before {
            s.touched_platforms.push("matrix");
        }
    }
    // Telegram.
    let telegram = !s.interactive
        || confirm(
            "  Telegram?",
            s.cred_state("TELEGRAM_BOT_TOKEN") != "not set",
        )?;
    if telegram {
        if s.interactive {
            eprintln!("    a bot token comes from @BotFather; your user id from @userinfobot");
        }
        let mut touched = s.ask_secret("Bot token", "TELEGRAM_BOT_TOKEN")?;
        let before = s.get("telegram_allowed_users");
        // Nobody allowed yet: the first private message names the owner.
        if s.interactive
            && before.is_none()
            && f.telegram_allowed.is_none()
            && let Some(token) = s.cred("TELEGRAM_BOT_TOKEN")
            && confirm(
                "  Find your user id from a message you send the bot now?",
                true,
            )?
        {
            let base = Lookup::load(s.home)
                .get("TELEGRAM_API_URL")
                .unwrap_or_else(|| oscar_telegram::DEFAULT_API.to_string());
            let client = oscar_telegram::TelegramClient::new(base, token);
            eprintln!("    send the bot any message in a private chat (waiting up to 2 minutes)…");
            match crate::chat_cmd::telegram_owner(&client, std::time::Duration::from_secs(120))
                .await
            {
                Ok(Some(owner)) => {
                    if confirm(
                        &format!("  Allow {} (id {})?", visible_inline(&owner.name), owner.id),
                        true,
                    )? {
                        s.set("telegram_allowed_users", Some(&owner.id))?;
                    }
                }
                Ok(None) => eprintln!("    no message came; type the id below instead"),
                Err(e) => eprintln!("    could not read the bot's messages: {e}"),
            }
        }
        s.ask_key(
            "Allowed users (ids or @names)",
            "telegram_allowed_users",
            &[],
            f.telegram_allowed.as_ref(),
        )?;
        touched |= s.get("telegram_allowed_users") != before;
        if touched {
            s.touched_platforms.push("telegram");
        }
    }
    // Discord.
    let discord =
        !s.interactive || confirm("  Discord?", s.cred_state("DISCORD_BOT_TOKEN") != "not set")?;
    if discord {
        if s.interactive {
            eprintln!(
                "    a bot token comes from the Discord developer portal; your user id from \
                 Developer Mode → Copy User ID"
            );
        }
        let mut touched = s.ask_secret("Bot token", "DISCORD_BOT_TOKEN")?;
        let before = s.get("discord_allowed_users");
        if s.interactive
            && let Some(token) = s.cred("DISCORD_BOT_TOKEN")
        {
            let lookup = Lookup::load(s.home);
            let base = lookup
                .get("DISCORD_API_URL")
                .unwrap_or_else(|| oscar_discord::rest::DEFAULT_API.to_string());
            let rest = std::sync::Arc::new(oscar_discord::DiscordRest::new(base, token));
            match rest.get_me().await {
                Ok(me) => {
                    // What the bot can read, and how to add it to a server.
                    let wanted = crate::chat_cmd::flag(&lookup, "DISCORD_MESSAGE_CONTENT", true);
                    let on = crate::chat_cmd::discord_message_content(&rest).await;
                    eprintln!(
                        "    message content: {}",
                        crate::chat_cmd::intent_line(wanted, on)
                    );
                    eprintln!(
                        "    invite the bot: {}",
                        crate::chat_cmd::invite_url(&me.id)
                    );
                    if before.is_none()
                        && f.discord_allowed.is_none()
                        && confirm(
                            "  Find your user id from a direct message you send the bot now?",
                            true,
                        )?
                    {
                        eprintln!(
                            "    send {} a direct message (waiting up to 2 minutes)…",
                            visible_inline(&me.username)
                        );
                        match crate::chat_cmd::discord_owner(
                            rest.clone(),
                            lookup.get("DISCORD_GATEWAY_URL"),
                            std::time::Duration::from_secs(120),
                        )
                        .await
                        {
                            Ok(Some(owner)) => {
                                if confirm(
                                    &format!(
                                        "  Allow {} (id {})?",
                                        visible_inline(&owner.name),
                                        owner.id
                                    ),
                                    true,
                                )? {
                                    s.set("discord_allowed_users", Some(&owner.id))?;
                                }
                            }
                            Ok(None) => eprintln!("    no message came; type the id below instead"),
                            Err(e) => eprintln!("    could not listen for messages: {e}"),
                        }
                    }
                }
                Err(e) => eprintln!("    the token was not accepted: {e}"),
            }
        }
        s.ask_key(
            "Allowed users (user ids)",
            "discord_allowed_users",
            &[],
            f.discord_allowed.as_ref(),
        )?;
        touched |= s.get("discord_allowed_users") != before;
        if touched {
            s.touched_platforms.push("discord");
        }
    }
    // Slack.
    let slack =
        !s.interactive || confirm("  Slack?", s.cred_state("SLACK_BOT_TOKEN") != "not set")?;
    if slack {
        if s.interactive {
            eprintln!(
                "    create the app from the manifest in docs/slack.md (api.slack.com/apps → \
                 Create New App → From a manifest), install it, then copy the Bot User OAuth \
                 Token (xoxb-…) and an app-level token (xapp-…, Basic Information → App-Level \
                 Tokens, scope connections:write)"
            );
        }
        let mut touched = s.ask_secret("Bot token (xoxb-…)", "SLACK_BOT_TOKEN")?;
        touched |= s.ask_secret("App-level token (xapp-…)", "SLACK_APP_TOKEN")?;
        let before = s.get("slack_allowed_users");
        if s.interactive && before.is_none() && f.slack_allowed.is_none() {
            let lookup = Lookup::load(s.home);
            match crate::chat_cmd::slack_api(&lookup) {
                Ok(api) if api.has_app_token() => {
                    let api = std::sync::Arc::new(api);
                    match api.auth_test().await {
                        Ok(me)
                            if confirm(
                                "  Find your member id from a direct message you send the bot now?",
                                true,
                            )? =>
                        {
                            eprintln!(
                                "    send {} a direct message in Slack (waiting up to 2 minutes)…",
                                visible_inline(&me.name)
                            );
                            match crate::chat_cmd::slack_owner(
                                api.clone(),
                                &lookup,
                                std::time::Duration::from_secs(120),
                            )
                            .await
                            {
                                Ok(Some(owner)) => {
                                    if confirm(
                                        &format!(
                                            "  Allow {} (id {})?",
                                            visible_inline(&owner.name),
                                            owner.id
                                        ),
                                        true,
                                    )? {
                                        s.set("slack_allowed_users", Some(&owner.id))?;
                                    }
                                }
                                Ok(None) => {
                                    eprintln!("    no message came; type the id below instead")
                                }
                                Err(e) => eprintln!("    could not listen for messages: {e}"),
                            }
                        }
                        Ok(_) => {}
                        Err(e) => eprintln!("    the bot token was not accepted: {e}"),
                    }
                }
                Ok(_) => {}
                Err(e) => eprintln!("    {e}"),
            }
        }
        s.ask_key(
            "Allowed users (member ids, U…)",
            "slack_allowed_users",
            &[],
            f.slack_allowed.as_ref(),
        )?;
        touched |= s.get("slack_allowed_users") != before;
        if touched {
            s.touched_platforms.push("slack");
        }
    }
    Ok(())
}

/// Log in to a Matrix homeserver with a password; (access token, user id).
/// The password is sent once, to the homeserver only, and never kept.
async fn matrix_login(homeserver: &str, user: &str, password: &str) -> Result<(String, String)> {
    let base = homeserver.trim().trim_end_matches('/');
    if !base.starts_with("https://")
        && !base.starts_with("http://127.0.0.1")
        && !base.starts_with("http://localhost")
    {
        bail!("the homeserver URL must start with https://");
    }
    let client = oscar_net::builder()
        .user_agent(format!("Oscar-Agent/{}", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let body = serde_json::json!({
        "type": "m.login.password",
        "identifier": {"type": "m.id.user", "user": user.trim()},
        "password": password,
        "initial_device_display_name": "Oscar Agent",
    });
    let response = client
        .post(format!("{base}/_matrix/client/v3/login"))
        .json(&body)
        .send()
        .await
        .map_err(|e| anyhow!("{}", oscar_core::redact(&e.to_string())))?;
    let status = response.status();
    let value: serde_json::Value = response.json().await.unwrap_or_default();
    if !status.is_success() {
        let code = value.get("errcode").and_then(|v| v.as_str()).unwrap_or("");
        bail!("HTTP {status} {code}");
    }
    let token = value
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("the homeserver sent no access token"))?
        .to_string();
    let who = value
        .get("user_id")
        .and_then(|v| v.as_str())
        .unwrap_or(user)
        .to_string();
    Ok((token, who))
}

fn voice(s: &mut Session<'_>, f: &SectionFlags) -> Result<()> {
    let summary = vec![
        format!(
            "text to speech: {}",
            s.get("tts_backend")
                .unwrap_or_else(|| "auto (from the keys found)".into())
        ),
        format!(
            "speech to text: {}",
            s.get("stt_backend")
                .unwrap_or_else(|| "auto (from the keys found)".into())
        ),
    ];
    let configured = s.get("tts_backend").is_some() || s.get("stt_backend").is_some();
    if !s.enter(
        "Voice (spoken replies, voice messages)",
        &summary,
        configured,
    )? {
        return Ok(());
    }
    let tts = s.ask_key(
        "Text to speech",
        "tts_backend",
        &["openai", "elevenlabs", "piper", "espeak", "command", "off"],
        f.tts_backend.as_ref(),
    )?;
    match tts.as_deref() {
        Some("openai" | "openai-compatible") => {
            s.ask_secret("OpenAI key for speech", "OPENAI_API_KEY")?;
        }
        Some("elevenlabs") => {
            s.ask_secret("ElevenLabs key", "ELEVENLABS_API_KEY")?;
        }
        Some("piper") => {
            s.ask_key("Piper voice model (.onnx path)", "tts_model", &[], None)?;
        }
        Some("command") => {
            s.ask_key("Command ({text}, {output_path})", "tts_command", &[], None)?;
        }
        _ => {}
    }
    let stt = s.ask_key(
        "Speech to text",
        "stt_backend",
        &["openai", "groq", "whisper-cpp", "command", "off"],
        f.stt_backend.as_ref(),
    )?;
    match stt.as_deref() {
        Some("openai" | "openai-compatible") => {
            s.ask_secret("OpenAI key for transcription", "OPENAI_API_KEY")?;
        }
        Some("groq") => {
            s.ask_secret("Groq key", "GROQ_API_KEY")?;
        }
        Some("whisper-cpp" | "whisper.cpp" | "whispercpp") => {
            s.ask_key("whisper.cpp model (ggml file)", "stt_model", &[], None)?;
        }
        Some("command") => {
            s.ask_key("Command ({input_path})", "stt_command", &[], None)?;
        }
        _ => {}
    }
    Ok(())
}

fn web(s: &mut Session<'_>, f: &SectionFlags) -> Result<()> {
    let summary = vec![format!(
        "backend: {}",
        s.get("web_backend")
            .unwrap_or_else(|| "auto (a key found, else the keyless free tier)".into())
    )];
    let configured = s.get("web_backend").is_some();
    if !s.enter("Web search", &summary, configured)? {
        return Ok(());
    }
    let backend = s.ask_key(
        "Backend",
        "web_backend",
        &[
            "tavily",
            "exa",
            "parallel",
            "firecrawl",
            "brave",
            "searxng",
            "perplexity",
            "duckduckgo",
            "keyless",
        ],
        f.web_backend.as_ref(),
    )?;
    let key = match backend.as_deref() {
        Some("tavily") => Some(("Tavily key", "TAVILY_API_KEY")),
        Some("exa") => Some(("Exa key", "EXA_API_KEY")),
        Some("parallel") => Some(("Parallel key", "PARALLEL_API_KEY")),
        Some("firecrawl") => Some(("Firecrawl key", "FIRECRAWL_API_KEY")),
        Some("brave" | "brave-free" | "brave_free") => {
            Some(("Brave Search key", "BRAVE_SEARCH_API_KEY"))
        }
        Some("perplexity") => Some(("Perplexity key", "PERPLEXITY_API_KEY")),
        _ => None,
    };
    if let Some((label, name)) = key {
        s.ask_secret(label, name)?;
    }
    if backend.as_deref() == Some("searxng") {
        s.ask_plain_cred("SearXNG URL", "SEARXNG_URL", None)?;
    }
    Ok(())
}

fn browser(s: &mut Session<'_>, f: &SectionFlags) -> Result<()> {
    let summary = vec![format!(
        "mode: {}",
        s.get("browser").unwrap_or_else(|| "auto".into())
    )];
    let configured = s.get("browser").is_some();
    if !s.enter("Browser", &summary, configured)? {
        return Ok(());
    }
    let mode = s.ask_key(
        "Mode",
        "browser",
        &["auto", "local", "cdp", "browserbase", "off"],
        f.browser_mode.as_ref(),
    )?;
    match mode.as_deref() {
        Some("cdp") => {
            s.ask_key(
                "DevTools URL (ws:// or http://)",
                "browser_cdp_url",
                &[],
                f.browser_cdp_url.as_ref(),
            )?;
        }
        Some("browserbase") => {
            s.ask_secret("Browserbase key", "BROWSERBASE_API_KEY")?;
            s.ask_plain_cred("Browserbase project id", "BROWSERBASE_PROJECT_ID", None)?;
        }
        _ => {}
    }
    Ok(())
}

fn memory(s: &mut Session<'_>, f: &SectionFlags) -> Result<()> {
    let summary = vec![format!(
        "provider: {}",
        s.get("memory_provider")
            .unwrap_or_else(|| "built-in memory only".into())
    )];
    let configured = s.get("memory_provider").is_some();
    if !s.enter("Memory provider", &summary, configured)? {
        return Ok(());
    }
    let mut choices: Vec<&str> = crate::connectors::MEMORY_PROVIDERS.to_vec();
    choices.push("off");
    let chosen = s.ask_key(
        "Provider",
        "memory_provider",
        &choices,
        f.memory_provider.as_ref(),
    )?;
    match chosen.as_deref() {
        Some("honcho") => {
            s.ask_secret("Honcho key", "HONCHO_API_KEY")?;
        }
        Some("mem0") => {
            s.ask_secret("Mem0 key", "MEM0_API_KEY")?;
        }
        Some("supermemory") => {
            s.ask_secret("Supermemory key", "SUPERMEMORY_API_KEY")?;
        }
        Some("retaindb") => {
            s.ask_secret("RetainDB key", "RETAINDB_API_KEY")?;
        }
        Some("cognee") => {
            s.ask_plain_cred("Cognee URL", "COGNEE_BASE_URL", None)?;
            s.ask_secret("Cognee key", "COGNEE_API_KEY")?;
        }
        Some("hindsight") => {
            s.ask_plain_cred("Hindsight URL", "HINDSIGHT_API_URL", None)?;
            s.ask_secret("Hindsight key", "HINDSIGHT_API_KEY")?;
        }
        _ => {}
    }
    Ok(())
}

/// Where commands and file tools run, and the Docker or SSH settings.
fn sandbox(s: &mut Session<'_>, f: &SectionFlags) -> Result<()> {
    let mode = s.get("sandbox").unwrap_or_else(|| "host".into());
    let mut summary = vec![format!("sandbox: {mode}")];
    match mode.as_str() {
        "docker" => summary.push(format!(
            "image: {}",
            s.get("docker_image")
                .unwrap_or_else(|| "the default".into())
        )),
        "ssh" => summary.push(format!(
            "host: {}",
            s.get("ssh_host").unwrap_or_else(|| "not set".into())
        )),
        _ => {}
    }
    let configured = s.get("sandbox").is_some();
    if !s.enter("Where commands run (sandbox)", &summary, configured)? {
        return Ok(());
    }
    if s.interactive {
        eprintln!(
            "    host       this machine as you, with network (approvals apply)\n    \
             workspace  only the workspace folder, no network\n    \
             docker     a container that sees the workspace\n    \
             ssh        another machine over SSH"
        );
    }
    let mode = s.ask_key(
        "Sandbox",
        "sandbox",
        &["host", "workspace", "docker", "ssh"],
        f.sandbox_mode.as_ref(),
    )?;
    match mode.as_deref() {
        Some("docker") => {
            s.ask_key("Image", "docker_image", &[], f.docker_image.as_ref())?;
            s.ask_key(
                "Network in the container (on/off)",
                "docker_network",
                &["on", "off"],
                None,
            )?;
        }
        Some("ssh") => {
            s.ask_key("Host", "ssh_host", &[], f.ssh_host.as_ref())?;
            s.ask_key("User", "ssh_user", &[], f.ssh_user.as_ref())?;
            s.ask_key("Port", "ssh_port", &[], f.ssh_port.as_ref())?;
            s.ask_key(
                "Private key file (a path)",
                "ssh_key",
                &[],
                f.ssh_key.as_ref(),
            )?;
            s.ask_key(
                "Workspace on that host",
                "ssh_workspace",
                &[],
                f.ssh_workspace.as_ref(),
            )?;
        }
        _ => {}
    }
    Ok(())
}

/// Which tools every surface offers, and (on a terminal) one surface's own
/// list.
fn tools(s: &mut Session<'_>, f: &SectionFlags) -> Result<()> {
    let mut summary = vec![format!(
        "every surface: {}",
        s.get("tools").unwrap_or_else(|| "all tools".into())
    )];
    for surface in crate::toolsets::Surface::ALL {
        if let Some(list) = s.get(&format!("tools_{}", surface.id())) {
            summary.push(format!("{}: {list}", surface.id()));
        }
    }
    let configured = summary.len() > 1 || s.get("tools").is_some();
    if !s.enter("Tools (toolsets)", &summary, configured)? {
        return Ok(());
    }
    if s.interactive {
        let groups: Vec<&str> = crate::toolsets::GROUPS.iter().map(|(g, _)| *g).collect();
        eprintln!(
            "    groups: {} (also: terminal, file, cronjob, vision, ...)\n    \
             a list like `files,shell,web` offers only those; `all,-browser` all but one",
            groups.join(", ")
        );
    }
    s.ask_key("Tools for every surface", "tools", &[], f.toolsets.as_ref())?;
    if s.interactive && confirm("  Give one surface its own list too?", false)? {
        for surface in crate::toolsets::Surface::ALL {
            let key = format!("tools_{}", surface.id());
            s.ask_key(&format!("Tools for {}", surface.id()), &key, &[], None)?;
        }
    }
    Ok(())
}

/// The config.toml keys a part of setup owns (what `--reset` clears).
fn section_keys(section: Section) -> Vec<&'static str> {
    let with = |prefixes: &[&str]| -> Vec<&'static str> {
        crate::config::CONNECTOR_KEYS
            .iter()
            .map(|(k, _)| *k)
            .filter(|k| prefixes.iter().any(|p| k.starts_with(p)))
            .collect()
    };
    match section {
        Section::Provider => vec!["provider", "model", "base_url", "fallback"],
        Section::Gateways => with(&["matrix_", "telegram_", "discord_", "slack_"]),
        Section::Voice => with(&["tts_", "stt_", "voice_replies"]),
        Section::Web => with(&["web_"]),
        Section::Browser => with(&["browser"]),
        Section::Memory => vec!["memory_provider"],
        Section::Sandbox => {
            let mut keys = vec!["sandbox"];
            keys.extend(with(&["docker_", "ssh_"]));
            keys
        }
        Section::Tools => with(&["tools"]),
        Section::Service => Vec::new(),
    }
}

/// `oscar setup --reset <section>`: that part's settings back to the
/// built-in defaults (asks first on a terminal). Keys in credentials.env
/// are kept; `oscar config unset NAME` removes one.
pub(crate) fn reset(home: &Path, section: Section) -> Result<()> {
    if section == Section::Service {
        bail!("the service has no settings to reset; `oscar gateway uninstall` removes it");
    }
    FileConfig::writable().map_err(|e| anyhow!(e))?;
    let path = FileConfig::path(home);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => bail!("{}: {e}", path.display()),
    };
    let current = FileConfig::parse(&text).map_err(|e| {
        anyhow!(
            "{}: {e} (fix it first: `oscar config check`)",
            path.display()
        )
    })?;
    let set: Vec<&str> = section_keys(section)
        .into_iter()
        .filter(|k| match *k {
            "provider" => current.provider.is_some(),
            "model" => current.model.is_some(),
            "base_url" => current.base_url.is_some(),
            "sandbox" => current.sandbox.is_some(),
            other => current.connectors.contains_key(other),
        })
        .collect();
    let name = format!("{section:?}").to_ascii_lowercase();
    if set.is_empty() {
        eprintln!("{name}: nothing set in config.toml; already the defaults");
        return Ok(());
    }
    if terminal()
        && !confirm(
            &format!("Reset {name} to the defaults (removes {})?", set.join(", ")),
            false,
        )?
    {
        bail!("nothing was reset");
    }
    let mut updated = text;
    for key in &set {
        updated = crate::config_edit::unset_in(&updated, key).0;
    }
    crate::config_edit::write_text(home, &updated).map_err(|e| anyhow!(e))?;
    eprintln!(
        "{name} reset: removed {} from {} (keys in credentials.env are kept)",
        set.join(", "),
        path.display()
    );
    Ok(())
}

/// Offer to install (or restart) the gateway service.
fn service(home: &Path, interactive: bool, explicit: bool) -> Result<()> {
    let lookup = Lookup::load(home);
    let any = crate::gateway_cmd::Which::ALL
        .into_iter()
        .any(|w| w.configured(&lookup));
    let unit = crate::service::unit(home);
    if let Some((_, scope)) = crate::service::installed(home) {
        if interactive
            && confirm(
                &format!(
                    "\nThe gateway service ({unit}) is installed. Restart it to use the new settings?"
                ),
                true,
            )?
        {
            crate::service::restart(home, scope)?;
            eprintln!("restarted {unit}");
        } else if !interactive {
            eprintln!(
                "the gateway service ({unit}) is installed; restart it to use new settings: `oscar gateway restart`"
            );
        }
        return Ok(());
    }
    if !any {
        if explicit {
            eprintln!("no chat platform is configured yet: `oscar setup gateways` first");
        }
        return Ok(());
    }
    let go = if interactive {
        confirm(
            &format!("\nInstall the chat gateway as a service ({unit}) and start it?"),
            false,
        )?
    } else {
        explicit
    };
    if !go {
        eprintln!("later: `oscar gateway install --start`");
        return Ok(());
    }
    let exe = std::env::current_exe().context("where is this oscar binary?")?;
    let status = std::process::Command::new(exe)
        .arg("--home")
        .arg(home)
        .args(["gateway", "install", "--start"])
        .status()
        .context("could not run `oscar gateway install`")?;
    if !status.success() {
        bail!("`oscar gateway install --start` failed");
    }
    Ok(())
}

/// One live request per changed platform. Returns the failures.
async fn probe(home: &Path, platforms: &[&str]) -> Vec<String> {
    let lookup = Lookup::load(home);
    let mut failures = Vec::new();
    let limit = std::time::Duration::from_secs(20);
    for &platform in platforms {
        let outcome: Result<String> = match platform {
            "telegram" => {
                async {
                    let client = oscar_telegram::TelegramClient::from_lookup(&lookup.as_fn())
                        .map_err(|e| anyhow!("{e}"))?;
                    let me = tokio::time::timeout(limit, client.get_me())
                        .await
                        .map_err(|_| anyhow!("no answer in 20s"))?
                        .map_err(|e| anyhow!("{e}"))?;
                    Ok(format!("bot @{}", me.username))
                }
                .await
            }
            "discord" => {
                async {
                    let rest = oscar_discord::DiscordRest::from_lookup(&lookup.as_fn())
                        .map_err(|e| anyhow!("{e}"))?;
                    let me = tokio::time::timeout(limit, rest.get_me())
                        .await
                        .map_err(|_| anyhow!("no answer in 20s"))?
                        .map_err(|e| anyhow!("{e}"))?;
                    Ok(format!("bot {}", me.username))
                }
                .await
            }
            "slack" => {
                async {
                    let api = crate::chat_cmd::slack_api(&lookup)?;
                    let me = tokio::time::timeout(limit, api.auth_test())
                        .await
                        .map_err(|_| anyhow!("no answer in 20s"))?
                        .map_err(|e| anyhow!("{e}"))?;
                    if !api.has_app_token() {
                        bail!("SLACK_APP_TOKEN is not set (Socket Mode needs it)");
                    }
                    tokio::time::timeout(limit, api.open_connection())
                        .await
                        .map_err(|_| anyhow!("no answer in 20s"))?
                        .map_err(|e| anyhow!("app-level token: {e}"))?;
                    Ok(format!("bot {} in {}", me.name, me.team))
                }
                .await
            }
            _ => {
                async {
                    let client = crate::gateway_cmd::matrix_client(&lookup)?;
                    let who = tokio::time::timeout(limit, client.whoami())
                        .await
                        .map_err(|_| anyhow!("no answer in 20s"))?
                        .map_err(|e| anyhow!("{e}"))?;
                    Ok(format!("signed in as {who}"))
                }
                .await
            }
        };
        match outcome {
            Ok(text) => eprintln!("{platform}: ok, {}", visible_inline(&text)),
            Err(e) => {
                let why = crate::ops::mask_text(&format!("{e:#}"));
                eprintln!("{platform}: check failed: {why}");
                failures.push(format!("{platform}: {why}"));
            }
        }
    }
    failures
}

async fn run_sections(s: &mut Session<'_>, sections: &[Section], f: &SectionFlags) -> Result<()> {
    for section in sections {
        match section {
            Section::Gateways => gateways(s, f).await?,
            Section::Voice => voice(s, f)?,
            Section::Web => web(s, f)?,
            Section::Browser => browser(s, f)?,
            Section::Memory => memory(s, f)?,
            Section::Sandbox => sandbox(s, f)?,
            Section::Tools => tools(s, f)?,
            Section::Provider | Section::Service => {}
        }
    }
    s.save()?;
    if !s.touched_platforms.is_empty() && !f.skip_probe {
        let platforms = std::mem::take(&mut s.touched_platforms);
        let failures = probe(s.home, &platforms).await;
        if !failures.is_empty() && !s.interactive {
            bail!("saved, but the check failed: {}", failures.join("; "));
        }
    }
    Ok(())
}

const AFTER_PROVIDER: [Section; 7] = [
    Section::Sandbox,
    Section::Tools,
    Section::Gateways,
    Section::Voice,
    Section::Web,
    Section::Browser,
    Section::Memory,
];

/// `oscar setup SECTION` (not the provider). Returns whether to chat now
/// (never, after a single section).
pub(crate) async fn run_one(
    _cli: &Cli,
    home: &Path,
    section: Section,
    flags: &SectionFlags,
) -> Result<bool> {
    let interactive = terminal() && !flags.secrets_stdin;
    if section == Section::Service {
        service(home, interactive, true)?;
        return Ok(false);
    }
    let mut s = Session::open(home, interactive, flags)?;
    if !interactive && !flags.any() {
        bail!(
            "`oscar setup {}` without a terminal needs flags (see `oscar setup --help`); secrets \
             come as NAME=value lines with --secrets-stdin",
            format!("{section:?}").to_ascii_lowercase()
        );
    }
    run_sections(&mut s, &[section], flags).await?;
    if section == Section::Gateways && interactive {
        service(home, interactive, false)?;
    }
    Ok(false)
}

/// `oscar setup`: the provider (offered to keep when one is set), then the
/// other sections. Returns whether to start a chat afterwards.
pub(crate) async fn with_provider(
    cli: &Cli,
    home: &Path,
    existing: Option<&FileConfig>,
    start: Start,
    flags: &SectionFlags,
) -> Result<bool> {
    let Start {
        key_stdin,
        skip_verify,
        only_provider,
        quick,
    } = start;
    let interactive = terminal() && !key_stdin && !flags.secrets_stdin;
    let configured = existing.and_then(|f| f.provider.as_ref()).is_some();
    let provider_flag = crate::model_flags(cli).0.is_some();
    if interactive {
        let change = if only_provider || !configured || provider_flag {
            true
        } else {
            let f = existing.cloned().unwrap_or_default();
            eprintln!(
                "Provider: {}, model {}",
                f.provider.unwrap_or_default(),
                f.model.unwrap_or_else(|| "not set".into())
            );
            confirm("Change the provider or model?", false)?
        };
        if change {
            crate::setup::setup_provider(cli, home, existing, key_stdin, skip_verify, quick)
                .await?;
        }
        if !only_provider {
            let mut s = Session::open(home, true, flags)?;
            run_sections(&mut s, &AFTER_PROVIDER, flags).await?;
            service(home, true, false)?;
        }
        return confirm("Start a chat now?", true);
    }
    // Scripted: the provider part runs when asked for (or nothing is set
    // yet); the sections' flags apply after it.
    let provider_wanted =
        only_provider || provider_flag || key_stdin || !configured || !flags.any();
    if provider_wanted {
        crate::setup::setup_provider(cli, home, existing, key_stdin, skip_verify, quick).await?;
    }
    if flags.any() && !only_provider {
        let mut s = Session::open(home, false, flags)?;
        run_sections(&mut s, &AFTER_PROVIDER, flags).await?;
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdin_names_are_settings_with_known_homes() {
        for name in STDIN_NAMES {
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_'),
                "{name}"
            );
            assert!(
                crate::config_cmd::canonical(name).is_none(),
                "{name} is a config.toml key; it must not go to credentials.env"
            );
        }
    }
}

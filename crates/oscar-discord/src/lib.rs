//! Discord adapter: the Gateway (v10 websocket) for events, REST v10 for
//! everything sent, message components (buttons) for approvals and
//! questions.
//!
//! Replies are Discord Markdown as written, split at [`CHUNK`] characters,
//! and never ping anyone: every message is sent with `allowed_mentions`
//! empty. Commands are typed text (`!new`, `!status`, ...) and, unless
//! switched off, native slash commands too: registered per server as the
//! bot joins it (or globally), answered at once with "thinking…" and then
//! with the reply itself (a deferred response).

#![forbid(unsafe_code)]

pub mod gateway;
pub mod rest;

use async_trait::async_trait;
use gateway::Resume;
use oscar_gateway::chat::{
    Ack, Incoming, NextError, OfferStyle, Offers, Pick, Platform, Press, Received, parse_data,
};
use oscar_gateway::{GatewayError, Inbound, Media, MediaKind, OutboundMedia, Transport};
pub use rest::{BotUser, DiscordError, DiscordRest};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PLATFORM: &str = "discord";
/// What replies are cut to: Discord allows 2000 characters per message.
pub const CHUNK: usize = 1900;
const LIMIT: usize = 2000;
/// Message flag: no push or desktop notification.
const SUPPRESS_NOTIFICATIONS: u64 = 1 << 12;
/// Message flag: a recorded voice message.
const IS_VOICE_MESSAGE: u64 = 1 << 13;
/// Interaction response flag: only the presser sees it.
const EPHEMERAL: u64 = 1 << 6;

fn transport_err(e: DiscordError) -> GatewayError {
    match &e {
        // Network trouble or a server error: worth sending again later.
        DiscordError::Http(_) => GatewayError::Unavailable(e.to_string()),
        DiscordError::Api { status, .. } if *status >= 500 => {
            GatewayError::Unavailable(e.to_string())
        }
        _ => GatewayError::Transport(e.to_string()),
    }
}

/// Nobody is pinged by Oscar's status lines, prompts and notices.
fn no_pings() -> Value {
    json!({ "parse": [] })
}

/// Who a reply may ping (`DISCORD_ALLOWED_MENTIONS`): any of `users`,
/// `roles`, `everyone`; `none` for nobody. Default: nobody, whatever the
/// model writes — roles and everyone only ever when listed here.
pub fn allowed_mentions(raw: Option<&str>) -> Value {
    let kinds: Vec<&str> = match raw {
        None => Vec::new(),
        Some(raw) => raw
            .split([',', ' '])
            .map(str::trim)
            .filter_map(|k| match k.to_ascii_lowercase().as_str() {
                "users" | "user" => Some("users"),
                "roles" | "role" => Some("roles"),
                "everyone" | "here" => Some("everyone"),
                _ => None,
            })
            .collect(),
    };
    json!({ "parse": kinds, "replied_user": false })
}

/// Whether a reply points at the message it answers
/// (`DISCORD_REPLY_TO_MODE`): never, on its first message (default), or on
/// every message.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReplyTo {
    Off,
    #[default]
    First,
    All,
}

impl ReplyTo {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "no" | "false" => Some(Self::Off),
            "first" => Some(Self::First),
            "all" => Some(Self::All),
            _ => None,
        }
    }
}

/// Direct-message channels, learnt as messages arrive: replies there ping
/// nobody (the person is notified anyway). Shared by the platform, which
/// sees where a message came from, and the transport, which sends.
pub type DirectChannels = Arc<Mutex<std::collections::HashSet<String>>>;

/// `(channel, message)` of an event id: `channel/message` for a message
/// whose answer went into a thread started from it, else the message in
/// `room`.
fn locate<'a>(room: &'a str, event_id: &'a str) -> (&'a str, &'a str) {
    event_id.split_once('/').unwrap_or((room, event_id))
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit - 1).collect();
    out.push('…');
    out
}

/// The largest attachment fetched for the handler by default.
pub const DOWNLOAD_LIMIT: u64 = 50 * 1024 * 1024;
/// The largest file a bot may upload in a server without boosts.
pub const UPLOAD_LIMIT: u64 = 10 * 1024 * 1024;

/// A slash command answered with "thinking…" whose reply has not gone out
/// yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deferred {
    pub application: String,
    pub token: String,
    pub at: Instant,
}

/// Deferred slash commands by channel: the platform records them, and the
/// transport's next reply in that channel answers the command.
pub type Interactions = Arc<Mutex<HashMap<String, Deferred>>>;

/// How long an interaction's token stays usable (Discord allows 15
/// minutes).
const INTERACTION_LIFE: Duration = Duration::from_secs(14 * 60);

/// Files sent to a forum this soon after a text there go into the post the
/// text opened (a reply's attachments); later ones open a post of their own.
const POST_FOLLOW: Duration = Duration::from_secs(120);

/// Event ids of slash commands carry this prefix: they name no message to
/// react to.
pub const COMMAND_EVENT: &str = "i:";

/// Discord as a gateway transport.
pub struct DiscordTransport {
    rest: Arc<DiscordRest>,
    /// When typing was last shown per channel; it lasts ten seconds.
    typing: Mutex<HashMap<String, Instant>>,
    /// The largest attachment fetched for the handler.
    download_limit: u64,
    /// The largest file uploaded.
    upload_limit: u64,
    /// Who replies may ping.
    mentions: Value,
    /// Whether replies point at the message they answer.
    reply_to: ReplyTo,
    /// The bot's own id: history backfill stops at its last message.
    bot: Option<String>,
    /// Private chats: no pings there.
    direct: DirectChannels,
    /// Slash commands waiting for their answer.
    interactions: Interactions,
    /// Messages that answered a slash command: edited through it.
    answers: Mutex<HashMap<String, (String, String)>>,
    /// Forum posts this transport opened, by forum: (post, when). Files
    /// sent to the forum soon after a text go into its post.
    posts: Mutex<HashMap<String, (String, Instant)>>,
}

impl DiscordTransport {
    pub fn new(rest: Arc<DiscordRest>) -> Self {
        Self {
            rest,
            typing: Mutex::new(HashMap::new()),
            download_limit: DOWNLOAD_LIMIT,
            upload_limit: UPLOAD_LIMIT,
            mentions: allowed_mentions(None),
            reply_to: ReplyTo::default(),
            bot: None,
            direct: Arc::default(),
            interactions: Interactions::default(),
            answers: Mutex::new(HashMap::new()),
            posts: Mutex::new(HashMap::new()),
        }
    }

    /// Learn private chats from the platform (see [`DirectChannels`]).
    pub fn with_direct(mut self, direct: DirectChannels) -> Self {
        self.direct = direct;
        self
    }

    /// Who replies may ping (see [`allowed_mentions`]).
    pub fn with_allowed_mentions(mut self, mentions: Value) -> Self {
        self.mentions = mentions;
        self
    }

    /// Whether replies point at the message they answer.
    pub fn with_reply_to(mut self, mode: ReplyTo) -> Self {
        self.reply_to = mode;
        self
    }

    /// The bot's own user id.
    pub fn with_bot(mut self, id: impl Into<String>) -> Self {
        self.bot = Some(id.into());
        self
    }

    /// Answer slash commands recorded in `interactions` (shared with the
    /// platform) with the next reply in their channel.
    pub fn with_interactions(mut self, interactions: Interactions) -> Self {
        self.interactions = interactions;
        self
    }

    /// The slash command waiting in `channel`, still answerable.
    fn take_deferred(&self, channel: &str) -> Option<Deferred> {
        let mut waiting = self.interactions.lock().ok()?;
        waiting.retain(|_, d| d.at.elapsed() < INTERACTION_LIFE);
        waiting.remove(channel)
    }

    /// Fetch attachments up to `limit` bytes.
    pub fn with_download_limit(mut self, limit: u64) -> Self {
        self.download_limit = limit;
        self
    }

    /// Upload files up to `limit` bytes (boosted servers take more than
    /// [`UPLOAD_LIMIT`]).
    pub fn with_upload_limit(mut self, limit: u64) -> Self {
        self.upload_limit = limit;
        self
    }

    /// Attachment URLs are fetched only from Discord's own hosts (or the
    /// configured API host): a message cannot make Oscar fetch elsewhere.
    fn trusted(&self, url: &str) -> bool {
        let host = |u: &str| {
            u.split("://")
                .nth(1)
                .and_then(|rest| rest.split('/').next())
                .unwrap_or("")
                .to_string()
        };
        let api_host = host(self.rest.base());
        url.starts_with("https://cdn.discordapp.com/")
            || url.starts_with("https://media.discordapp.net/")
            || (!api_host.is_empty() && host(url) == api_host)
    }

    fn is_direct(&self, channel: &str) -> bool {
        self.direct.lock().is_ok_and(|d| d.contains(channel))
    }

    /// Send `text` as one or more messages; the last carries `components`.
    /// Status lines, notices and prompts (`silent`) never ping.
    async fn deliver(
        &self,
        channel: &str,
        text: &str,
        components: Option<Value>,
        silent: bool,
    ) -> Result<Vec<String>, GatewayError> {
        self.deliver_to(channel, text, components, silent, None)
            .await
    }

    async fn deliver_to(
        &self,
        channel: &str,
        text: &str,
        components: Option<Value>,
        silent: bool,
        reference: Option<&str>,
    ) -> Result<Vec<String>, GatewayError> {
        let pieces: Vec<String> = oscar_gateway::chunk(text, CHUNK)
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .collect();
        let mut ids = Vec::with_capacity(pieces.len());
        // A forum takes posts, not messages: the first piece opens one and
        // the rest go into it.
        let mut target = channel.to_string();
        for (i, piece) in pieces.iter().enumerate() {
            let mut body = json!({
                "content": truncate(piece, LIMIT),
                "allowed_mentions": if silent || self.is_direct(channel) {
                    no_pings()
                } else {
                    self.mentions.clone()
                },
            });
            if let Some(message) = reference
                && (i == 0 || self.reply_to == ReplyTo::All)
            {
                body["message_reference"] =
                    json!({ "message_id": message, "fail_if_not_exists": false });
            }
            if silent {
                body["flags"] = SUPPRESS_NOTIFICATIONS.into();
            }
            if i + 1 == pieces.len()
                && let Some(components) = &components
            {
                body["components"] = components.clone();
            }
            match self.rest.create_message(&target, &body).await {
                Ok(id) => ids.push(id),
                Err(_) if i == 0 && self.is_forum(&target).await => {
                    if let Some(fields) = body.as_object_mut() {
                        fields.remove("message_reference");
                    }
                    let post = self
                        .rest
                        .create_forum_post(&target, &post_title(text), &body)
                        .await
                        .map_err(transport_err)?;
                    self.remember_post(channel, &post);
                    ids.push(post.clone());
                    target = post;
                }
                Err(e) => return Err(transport_err(e)),
            }
        }
        Ok(ids)
    }

    /// Note the post just opened in `forum`.
    fn remember_post(&self, forum: &str, post: &str) {
        if let Ok(mut posts) = self.posts.lock() {
            posts.retain(|_, (_, at)| at.elapsed() < POST_FOLLOW);
            posts.insert(forum.to_string(), (post.to_string(), Instant::now()));
        }
    }

    /// The post opened in `forum` within [`POST_FOLLOW`], if any.
    fn recent_post(&self, forum: &str) -> Option<String> {
        let posts = self.posts.lock().ok()?;
        posts
            .get(forum)
            .filter(|(_, at)| at.elapsed() < POST_FOLLOW)
            .map(|(post, _)| post.clone())
    }

    /// Whether `channel` is a forum or media channel (types 15 and 16),
    /// which take posts instead of messages.
    async fn is_forum(&self, channel: &str) -> bool {
        self.rest
            .channel(channel)
            .await
            .ok()
            .is_some_and(|c| matches!(c["type"].as_u64(), Some(15 | 16)))
    }
}

/// A forum post's title from the text it opens with: its first line,
/// without Markdown marks, at most 100 characters.
fn post_title(text: &str) -> String {
    let line = text
        .lines()
        .map(|l| l.trim_matches(|c: char| c.is_whitespace() || "#*_`>".contains(c)))
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let title: String = line.chars().take(100).collect();
    if title.is_empty() {
        "Oscar".into()
    } else {
        title
    }
}

fn button_style(style: OfferStyle) -> u64 {
    match style {
        OfferStyle::Primary => 1,
        OfferStyle::Secondary => 2,
        OfferStyle::Success => 3,
        OfferStyle::Danger => 4,
    }
}

/// Buttons in action rows: five per row, at most five rows.
fn components(offers: &Offers) -> Value {
    let buttons: Vec<Value> = offers
        .options
        .iter()
        .take(25)
        .map(|offer| {
            json!({
                "type": 2,
                "style": button_style(offer.style),
                "label": truncate(&offer.label, 80),
                "custom_id": offers.data(offer),
            })
        })
        .collect();
    Value::Array(
        buttons
            .chunks(5)
            .map(|row| json!({ "type": 1, "components": row }))
            .collect(),
    )
}

#[async_trait]
impl Transport for DiscordTransport {
    async fn send(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        // The answer to a slash command replaces its "thinking…"; the rest
        // of a long reply follows as messages.
        if let Some(deferred) = self.take_deferred(room) {
            let pieces: Vec<String> = oscar_gateway::chunk(text, CHUNK)
                .into_iter()
                .filter(|p| !p.trim().is_empty())
                .collect();
            if let Some(first) = pieces.first() {
                let body = json!({
                    "content": truncate(first, LIMIT),
                    "allowed_mentions": no_pings(),
                });
                if let Ok(id) = self
                    .rest
                    .edit_original_message(&deferred.application, &deferred.token, &body)
                    .await
                {
                    if let Ok(mut answers) = self.answers.lock() {
                        answers.insert(id.clone(), (deferred.application, deferred.token));
                    }
                    let rest = pieces[1..].join("\n\n");
                    if !rest.trim().is_empty() {
                        self.deliver(room, &rest, None, false).await?;
                    }
                    return Ok(id);
                }
            }
        }
        let ids = self.deliver(room, text, None, false).await?;
        Ok(ids.into_iter().next().unwrap_or_default())
    }

    async fn notice(&self, room: &str, text: &str) -> Result<(), GatewayError> {
        self.deliver(room, text, None, true).await.map(|_| ())
    }

    /// A thread started from `opening` in a server channel; private chats
    /// and threads have none.
    async fn open_thread(
        &self,
        room: &str,
        title: &str,
        opening: &str,
    ) -> Result<Option<String>, GatewayError> {
        if self.is_direct(room) {
            return Ok(None);
        }
        // 1 and 3: private and group chats; 10-12: threads already; 15 and
        // 16: forums, where the conversation is a post of its own.
        if let Ok(channel) = self.rest.channel(room).await {
            match channel["type"].as_u64() {
                Some(1 | 3 | 10 | 11 | 12) => return Ok(None),
                Some(15 | 16) => {
                    let name: String = title.chars().take(100).collect();
                    let post = self
                        .rest
                        .create_forum_post(
                            room,
                            &name,
                            &json!({ "content": truncate(opening, LIMIT) }),
                        )
                        .await
                        .map_err(transport_err)?;
                    return Ok(Some(post));
                }
                _ => {}
            }
        }
        let ids = self.deliver(room, opening, None, false).await?;
        let Some(first) = ids.first() else {
            return Ok(None);
        };
        let name: String = title.chars().take(100).collect();
        match self.rest.start_thread(room, first, &name).await {
            Ok(thread) => Ok(Some(thread)),
            // The opening is in the channel already: the conversation stays
            // there.
            Err(_) => Ok(Some(room.to_string())),
        }
    }

    fn can_edit(&self) -> bool {
        true
    }

    async fn status(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        let ids = self.deliver(room, text, None, true).await?;
        Ok(ids.into_iter().next().unwrap_or_default())
    }

    /// A reply's piece `index`, pointing at the message it answers as
    /// `DISCORD_REPLY_TO_MODE` says (not across channels: a thread started
    /// from the message holds the answer).
    async fn send_reply(
        &self,
        room: &str,
        text: &str,
        _key: &str,
        reply_to: &str,
        index: usize,
    ) -> Result<String, GatewayError> {
        // A slash command waits for its answer: that replaces "thinking…".
        if self
            .interactions
            .lock()
            .is_ok_and(|waiting| waiting.contains_key(room))
        {
            return self.send(room, text).await;
        }
        let point = match self.reply_to {
            ReplyTo::Off => false,
            ReplyTo::First => index == 0,
            ReplyTo::All => true,
        } && !reply_to.is_empty()
            && reply_to.chars().all(|c| c.is_ascii_digit());
        let ids = self
            .deliver_to(room, text, None, false, point.then_some(reply_to))
            .await?;
        Ok(ids.into_iter().next().unwrap_or_default())
    }

    async fn edit(&self, room: &str, event_id: &str, text: &str) -> Result<(), GatewayError> {
        let body = json!({ "content": truncate(text, LIMIT), "allowed_mentions": no_pings() });
        let answer = self
            .answers
            .lock()
            .ok()
            .and_then(|a| a.get(event_id).cloned());
        if let Some((application, token)) = answer {
            return self
                .rest
                .edit_original(&application, &token, &body)
                .await
                .map_err(transport_err);
        }
        self.rest
            .edit_message(room, event_id, &body)
            .await
            .map_err(transport_err)
    }

    /// Discord allows about five edits per five seconds in a channel.
    fn stream_every(&self) -> std::time::Duration {
        std::time::Duration::from_millis(1_200)
    }

    fn has_buttons(&self) -> bool {
        true
    }

    /// Discord's Markdown has three-backtick fences only.
    fn long_fences(&self) -> bool {
        false
    }

    async fn send_choices(
        &self,
        room: &str,
        text: &str,
        offers: &Offers,
    ) -> Result<String, GatewayError> {
        let ids = self
            .deliver(room, text, Some(components(offers)), true)
            .await?;
        // The message carrying the buttons is the one a press names.
        Ok(ids.into_iter().last().unwrap_or_default())
    }

    /// A prompt nobody answered: the buttons go and the note is added
    /// under the content of the message that carried them (the last piece
    /// when the prompt was split), as after a press.
    async fn close_choices(
        &self,
        room: &str,
        event_id: &str,
        text: &str,
        note: &str,
    ) -> Result<(), GatewayError> {
        let piece = oscar_gateway::chunk(text, CHUNK)
            .into_iter()
            .rfind(|p| !p.trim().is_empty())
            .unwrap_or_default();
        // Room for the note: it is the part that must not be cut.
        let keep = LIMIT.saturating_sub(note.chars().count() + 2);
        let body = json!({
            "content": format!("{}\n\n{note}", truncate(&piece, keep)),
            "components": [],
            "allowed_mentions": no_pings(),
        });
        match self.rest.edit_message(room, event_id, &body).await {
            Ok(()) => Ok(()),
            // In a forum the prompt sits in the post it opened.
            Err(first) => match self.recent_post(room) {
                Some(post) => self
                    .rest
                    .edit_message(&post, event_id, &body)
                    .await
                    .map_err(transport_err),
                None => Err(transport_err(first)),
            },
        }
    }

    async fn typing(&self, room: &str) -> Result<(), GatewayError> {
        {
            let mut shown = self.typing.lock().unwrap();
            if shown
                .get(room)
                .is_some_and(|at| at.elapsed() < Duration::from_secs(8))
            {
                return Ok(());
            }
            shown.insert(room.to_string(), Instant::now());
        }
        self.rest.typing(room).await.map_err(transport_err)
    }

    fn typing_every(&self) -> Duration {
        // Discord shows typing for about ten seconds per call.
        Duration::from_secs(8)
    }

    async fn mark_working(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        // A slash command has "thinking…" instead.
        if event_id.starts_with(COMMAND_EVENT) {
            return Ok(());
        }
        let (channel, message) = locate(room, event_id);
        self.rest
            .own_reaction(channel, message, "👀", true)
            .await
            .map_err(transport_err)
    }

    async fn mark_done(
        &self,
        room: &str,
        event_id: &str,
        outcome: oscar_gateway::TurnOutcome,
    ) -> Result<(), GatewayError> {
        if event_id.starts_with(COMMAND_EVENT) {
            return Ok(());
        }
        let (channel, message) = locate(room, event_id);
        let _ = self.rest.own_reaction(channel, message, "👀", false).await;
        let emoji = match outcome {
            oscar_gateway::TurnOutcome::Done => "✅",
            oscar_gateway::TurnOutcome::Failed => "❌",
            oscar_gateway::TurnOutcome::Cancelled => return Ok(()),
        };
        self.rest
            .own_reaction(channel, message, emoji, true)
            .await
            .map_err(transport_err)
    }

    /// ⚡ / ⏳ / ⏩ on the message, as a reaction.
    async fn acknowledge(
        &self,
        room: &str,
        event_id: &str,
        busy: oscar_gateway::Busy,
    ) -> Result<(), GatewayError> {
        // A slash command names no message to react to.
        if event_id.starts_with(COMMAND_EVENT) {
            return self.notice(room, busy.note()).await;
        }
        let (channel, message) = locate(room, event_id);
        self.rest
            .own_reaction(channel, message, busy.emoji(), true)
            .await
            .map_err(transport_err)
    }

    async fn delete(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        self.rest
            .delete_message(room, event_id)
            .await
            .map_err(transport_err)
    }

    fn download_limit(&self) -> Option<u64> {
        Some(self.download_limit)
    }

    /// The channel's messages before the mention, back to the bot's own
    /// last message (what it has not seen), oldest first.
    async fn recent(
        &self,
        room: &str,
        before: &str,
        limit: usize,
    ) -> Result<Vec<(String, String)>, GatewayError> {
        let (channel, message) = locate(room, before);
        let found = self
            .rest
            .messages_before(channel, message, limit)
            .await
            .map_err(transport_err)?;
        let mut out = Vec::new();
        for m in found {
            if self.bot.as_deref().is_some_and(|b| m["author"]["id"] == b) {
                break;
            }
            let text = m["content"].as_str().unwrap_or("").trim();
            if text.is_empty() {
                continue;
            }
            let who = m["author"]["global_name"]
                .as_str()
                .or_else(|| m["author"]["username"].as_str())
                .unwrap_or("someone");
            out.push((who.to_string(), text.to_string()));
        }
        out.reverse();
        Ok(out)
    }

    /// One message with the file attached; Discord shows pictures inline
    /// and audio with a player. Nobody is pinged.
    async fn send_media(&self, room: &str, out: &OutboundMedia) -> Result<String, GatewayError> {
        let size = out.bytes.len() as u64;
        if size > self.upload_limit {
            return Err(GatewayError::Transport(format!(
                "the file is larger than {} MB, the most this bot may upload here \
                 (DISCORD_UPLOAD_LIMIT_MB)",
                self.upload_limit.div_ceil(1024 * 1024)
            )));
        }
        // The extension follows the bytes, so Discord plays a video and
        // animates a GIF in place.
        let name = oscar_gateway::mime::safe_name(&out.name, &out.mime);
        let payload = json!({
            "content": "",
            "allowed_mentions": no_pings(),
            "attachments": [{ "id": 0, "filename": name }],
        });
        // A forum takes posts: a file goes into the post a text just
        // opened there (the reply it belongs to), or opens one of its own,
        // named after the file.
        let target = self.recent_post(room).unwrap_or_else(|| room.to_string());
        match self
            .rest
            .create_message_with_file(&target, &payload, &name, &out.mime, &out.bytes)
            .await
        {
            Ok(id) => Ok(id),
            Err(_) if target == room && self.is_forum(room).await => {
                let post = self
                    .rest
                    .create_forum_post_with_file(
                        room,
                        &post_title(&name),
                        &payload,
                        &name,
                        &out.mime,
                        &out.bytes,
                    )
                    .await
                    .map_err(transport_err)?;
                self.remember_post(room, &post);
                Ok(post)
            }
            Err(e) => Err(transport_err(e)),
        }
    }

    async fn fetch_media(&self, media: &Media) -> Result<Vec<u8>, GatewayError> {
        if !self.trusted(&media.url) {
            return Err(GatewayError::Transport(
                "attachment URL is not on a Discord host".into(),
            ));
        }
        let limit = self.download_limit;
        if media.size.is_some_and(|size| size > limit) {
            return Err(too_large(limit));
        }
        self.rest
            .download(&media.url, limit)
            .await
            .map_err(|e| match e {
                DiscordError::Decode(why) if why.contains("larger than") => too_large(limit),
                other => transport_err(other),
            })
    }
}

fn too_large(limit: u64) -> GatewayError {
    GatewayError::Transport(format!(
        "the file is larger than {} MB",
        limit.div_ceil(1024 * 1024)
    ))
}

/// Where the bot answers, beyond the allowed-users list (which the gateway
/// checks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscordSettings {
    /// In server channels, answer only when mentioned. Default on.
    pub require_mention: bool,
    /// Server channels (ids; a thread counts by its parent too) where every
    /// message is addressed to the bot.
    pub free_response_channels: BTreeSet<String>,
    /// When set, the only server channels the bot answers in (a thread
    /// counts by its parent too). Direct messages are not affected.
    pub allowed_channels: BTreeSet<String>,
    /// Ask for the privileged Message Content intent. Without it Discord
    /// still sends the text of direct messages and of messages that mention
    /// the bot, so free-response channels need it and nothing else does.
    pub message_content: bool,
    /// Server channels (a thread counts by its parent too) never answered
    /// in, even when mentioned (`DISCORD_IGNORED_CHANNELS`).
    pub ignored_channels: BTreeSet<String>,
    /// Allowed users listed by username (lower case, without `@`): such a
    /// user is identified as `@username`, everyone else by id.
    pub usernames: BTreeSet<String>,
    /// A mention in a server channel starts a thread for the answer
    /// (`DISCORD_AUTO_THREAD`, default on); not in free-response channels,
    /// threads, replies or `no_thread_channels`.
    pub auto_thread: bool,
    /// Channels answered in place even with `auto_thread`.
    pub no_thread_channels: BTreeSet<String>,
    /// Earlier channel messages go with a mention as context
    /// (`DISCORD_HISTORY_BACKFILL`, default on).
    pub backfill: bool,
    /// Messages from other bots and webhooks (`DISCORD_ALLOW_BOTS`).
    pub allow_bots: AllowBots,
    /// Per-room `mention` switches.
    pub rules: oscar_gateway::RoomRules,
    /// Where Oscar's commands are registered as slash commands.
    pub slash_commands: SlashCommands,
    /// The commands to register: (name, description). None: no slash
    /// commands.
    pub commands: Vec<(String, String)>,
}

impl Default for DiscordSettings {
    fn default() -> Self {
        Self {
            require_mention: true,
            free_response_channels: BTreeSet::new(),
            allowed_channels: BTreeSet::new(),
            message_content: true,
            ignored_channels: BTreeSet::new(),
            usernames: BTreeSet::new(),
            auto_thread: true,
            no_thread_channels: BTreeSet::new(),
            backfill: true,
            allow_bots: AllowBots::Off,
            rules: Default::default(),
            slash_commands: SlashCommands::Guild,
            commands: Vec::new(),
        }
    }
}

/// Which messages from other bots are read (`DISCORD_ALLOW_BOTS`); a bot
/// must still be an allowed user, and the gateway's bot-loop guard stops
/// two bots answering each other forever.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum AllowBots {
    #[default]
    Off,
    /// Only messages that mention the bot.
    Mentions,
    All,
}

impl AllowBots {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "off" | "none" | "no" | "false" | "0" => Some(Self::Off),
            "mentions" | "mention" => Some(Self::Mentions),
            "all" | "on" | "yes" | "true" | "1" => Some(Self::All),
            _ => None,
        }
    }
}

/// Where slash commands are registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashCommands {
    Off,
    /// In each server as the bot joins it: changes show at once.
    Guild,
    /// For the whole application: also in private chats, but Discord may
    /// take a while to show changes.
    Global,
}

impl SlashCommands {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "no" | "false" | "0" => Some(Self::Off),
            "on" | "yes" | "true" | "1" | "guild" | "server" | "servers" => Some(Self::Guild),
            "global" => Some(Self::Global),
            _ => None,
        }
    }
}

/// The application command definitions for `commands`: each takes the
/// rest of the line as one optional text option.
pub fn command_definitions(commands: &[(String, String)]) -> Value {
    let valid = |name: &str| {
        !name.is_empty()
            && name.len() <= 32
            && name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
    };
    Value::Array(
        commands
            .iter()
            .filter(|(name, _)| valid(name))
            .take(100)
            .map(|(name, description)| {
                json!({
                    "name": name,
                    "type": 1,
                    "description": truncate(description, 100),
                    "options": [{
                        "type": 3,
                        "name": "text",
                        "description": "What follows the command (optional)",
                        "required": false,
                    }],
                })
            })
            .collect(),
    )
}

/// A slash command (`INTERACTION_CREATE` of type 2) as the message it
/// stands for (`/name text`), and the deferred answer it waits for.
pub fn parse_command(interaction: &Value) -> Option<(Received, Deferred)> {
    if interaction["type"].as_u64() != Some(2) {
        return None;
    }
    let user = if interaction["member"]["user"].is_object() {
        &interaction["member"]["user"]
    } else {
        &interaction["user"]
    };
    if user["bot"].as_bool() == Some(true) {
        return None;
    }
    let sender = user["id"].as_str()?;
    let room = interaction["channel_id"]
        .as_str()
        .or_else(|| interaction["channel"]["id"].as_str())?;
    let (id, token) = (interaction["id"].as_str()?, interaction["token"].as_str()?);
    let name = interaction["data"]["name"].as_str()?;
    let args: Vec<String> = interaction["data"]["options"]
        .as_array()
        .map(|options| {
            options
                .iter()
                .filter_map(|o| match &o["value"] {
                    Value::String(s) => Some(s.clone()),
                    Value::Null => None,
                    other => Some(other.to_string()),
                })
                .collect()
        })
        .unwrap_or_default();
    let text = format!("/{name} {}", args.join(" ")).trim().to_string();
    Some((
        Received {
            inbound: Inbound {
                platform: PLATFORM.into(),
                room: room.to_string(),
                sender: sender.to_string(),
                text,
                thread: None,
                mentioned: true,
                event_id: Some(format!("{COMMAND_EVENT}{id}")),
                media: None,
                meta: oscar_gateway::Meta {
                    group: interaction["guild_id"].as_str().is_some(),
                    roles: interaction["member"]["roles"]
                        .as_array()
                        .map(|r| {
                            r.iter()
                                .filter_map(|v| v.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                    ..Default::default()
                },
            },
            direct: interaction["guild_id"].as_str().is_none(),
        },
        Deferred {
            application: interaction["application_id"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            token: token.to_string(),
            at: Instant::now(),
        },
    ))
}

/// Register `commands` (in `guild`, or globally); logged when Discord
/// refuses (the bot needs the `applications.commands` scope).
async fn register_commands(rest: Arc<DiscordRest>, guild: Option<String>, commands: Value) {
    let application = match rest.application_id().await {
        Ok(id) => id,
        Err(e) => {
            eprintln!("discord: slash commands not registered: {e}");
            return;
        }
    };
    match rest
        .put_commands(&application, guild.as_deref(), &commands)
        .await
    {
        Ok(()) => eprintln!(
            "discord: slash commands registered {}",
            match &guild {
                Some(g) => format!("in server {g}"),
                None => "globally".into(),
            }
        ),
        Err(e) => eprintln!(
            "discord: slash commands not registered{}: {e} (invite the bot with the \
             applications.commands scope, or set discord_slash_commands = \"off\")",
            guild
                .as_deref()
                .map(|g| format!(" in server {g}"))
                .unwrap_or_default()
        ),
    }
}

/// What the platform knows about the channel a message came in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// The parent channel when it is a thread.
    pub parent: Option<String>,
    /// The thread was started by the bot (it answers there unmentioned).
    pub own_thread: bool,
    /// The channel's name.
    pub name: Option<String>,
}

impl DiscordSettings {
    pub fn intents(&self) -> u64 {
        let base = gateway::GUILDS | gateway::GUILD_MESSAGES | gateway::DIRECT_MESSAGES;
        if self.message_content {
            base | gateway::MESSAGE_CONTENT
        } else {
            base
        }
    }

    /// Whether deciding needs to know about the channel (a thread's
    /// parent, its owner).
    fn channel_rules(&self) -> bool {
        !self.allowed_channels.is_empty()
            || !self.free_response_channels.is_empty()
            || !self.ignored_channels.is_empty()
            || self.auto_thread
            || self.backfill
    }
}

/// What a dispatch became. Short-lived (one per event), so the size of the
/// message variant does not matter.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Parsed {
    Message(Received),
    Press(Press),
    Skip(&'static str),
}

/// The attachments of a message, as Discord describes them (the handler
/// checks the bytes). A message carries one attachment to the handler: the
/// first picture or voice note, else the first file; the others are only
/// named in the text.
fn media_of(message: &Value) -> Vec<Media> {
    let voice = message["flags"]
        .as_u64()
        .is_some_and(|f| f & IS_VOICE_MESSAGE != 0);
    message["attachments"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|a| {
                    let mime = a["content_type"].as_str().map(str::to_string);
                    let kind = match mime.as_deref() {
                        Some(m) if m.starts_with("audio/") => MediaKind::Audio,
                        Some(m) if m.starts_with("image/") => MediaKind::Image,
                        _ if voice => MediaKind::Audio,
                        _ => MediaKind::File,
                    };
                    Some(Media {
                        kind,
                        url: a["url"].as_str()?.to_string(),
                        mime,
                        name: a["filename"].as_str().map(str::to_string),
                        size: a["size"].as_u64(),
                        duration_ms: a["duration_secs"]
                            .as_f64()
                            .map(|s| (s * 1000.0).round() as u64),
                        voice: voice && kind == MediaKind::Audio,
                        encryption: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The message `message` replies to, for the model: Discord sends it along
/// with a reply as `referenced_message` (a forward has none). Its words,
/// what its files were, and an embed's text (another bot's card).
fn reply_quote_of(
    message: &Value,
    me: &BotUser,
    settings: &DiscordSettings,
) -> Option<oscar_gateway::ReplyQuote> {
    let reply = message
        .get("referenced_message")
        .filter(|r| r.is_object())?;
    let mut parts: Vec<String> = media_of(reply)
        .into_iter()
        .map(|m| match m.kind {
            MediaKind::Image => "[a picture]".to_string(),
            MediaKind::Audio if m.voice => "[a voice message]".to_string(),
            MediaKind::Audio => "[an audio file]".to_string(),
            MediaKind::Video => "[a video]".to_string(),
            MediaKind::File => match m.name {
                Some(name) => format!("[a file: {name}]"),
                None => "[a file]".to_string(),
            },
        })
        .collect();
    let words = reply["content"].as_str().unwrap_or("").trim();
    if !words.is_empty() {
        parts.push(words.to_string());
    }
    if let Some(embed) = reply["embeds"].as_array().and_then(|e| e.first()) {
        for key in ["title", "description"] {
            if let Some(t) = embed[key].as_str().map(str::trim).filter(|t| !t.is_empty()) {
                parts.push(t.to_string());
            }
        }
    }
    if parts.is_empty() {
        return None;
    }
    let author = &reply["author"];
    Some(oscar_gateway::ReplyQuote {
        text: parts.join(" "),
        sender: Some(identity(author, settings)).filter(|s| !s.is_empty()),
        name: author["global_name"]
            .as_str()
            .or_else(|| author["username"].as_str())
            .map(str::to_string),
        own: author["id"].as_str() == Some(me.id.as_str()),
    })
}

/// The attachment the handler gets and a note naming the rest.
fn pick_media(mut all: Vec<Media>) -> (Option<Media>, Option<String>) {
    if all.is_empty() {
        return (None, None);
    }
    let first = all
        .iter()
        .position(|m| m.kind != MediaKind::File)
        .unwrap_or(0);
    let picked = all.remove(first);
    let note = (!all.is_empty()).then(|| {
        let names: Vec<String> = all
            .iter()
            .map(|m| m.name.clone().unwrap_or_else(|| "a file".into()))
            .collect();
        format!(
            "[Also attached, but only one file per message reaches me: {}]",
            names.join(", ")
        )
    });
    (Some(picked), note)
}

/// Whether the message names the bot: Discord lists it in `mentions` (a
/// reply ping counts) or the text has `<@id>`.
fn mentions_bot(message: &Value, me: &BotUser) -> bool {
    let listed = message["mentions"].as_array().is_some_and(|list| {
        list.iter()
            .any(|u| u["id"].as_str() == Some(me.id.as_str()))
    });
    let content = message["content"].as_str().unwrap_or("");
    listed
        || content.contains(&format!("<@{}>", me.id))
        || content.contains(&format!("<@!{}>", me.id))
}

/// Decide what a `MESSAGE_CREATE` is. `parent` is the channel's parent (a
/// thread's channel), when known. Direct messages are always addressed to
/// the bot; in server channels a message counts when it mentions the bot or
/// arrives in a free-response channel (or anywhere, with `require_mention`
/// off). Bots, webhooks and system messages are never answered.
pub fn parse_message(
    message: &Value,
    me: &BotUser,
    settings: &DiscordSettings,
    parent: Option<&str>,
) -> Parsed {
    let place = Place {
        parent: parent.map(str::to_string),
        ..Default::default()
    };
    parse_message_in(message, me, settings, &place)
}

/// How a user is named to the gateway: `@username` when that name is on
/// the allowed list, otherwise the id. Messages and button presses use the
/// same rule.
pub fn identity(user: &Value, settings: &DiscordSettings) -> String {
    if let Some(name) = user["username"].as_str() {
        let name = name.to_ascii_lowercase();
        if settings.usernames.contains(&name) {
            return format!("@{name}");
        }
    }
    user["id"].as_str().unwrap_or_default().to_string()
}

/// [`parse_message`] with what is known about the channel.
pub fn parse_message_in(
    message: &Value,
    me: &BotUser,
    settings: &DiscordSettings,
    place: &Place,
) -> Parsed {
    let parent = place.parent.as_deref();
    let author = &message["author"];
    let Some(author_id) = author["id"].as_str() else {
        return Parsed::Skip("no author");
    };
    if author_id == me.id {
        return Parsed::Skip("own message");
    }
    let from_bot = author["bot"].as_bool() == Some(true)
        || message.get("webhook_id").is_some_and(|w| !w.is_null());
    if from_bot
        && (settings.allow_bots == AllowBots::Off
            || (settings.allow_bots == AllowBots::Mentions && !mentions_bot(message, me)))
    {
        return Parsed::Skip("from a bot");
    }
    // 0 = a message, 19 = a reply; everything else is a system message.
    if !matches!(message["type"].as_u64(), Some(0) | Some(19) | None) {
        return Parsed::Skip("system message");
    }
    let (Some(channel), Some(id)) = (message["channel_id"].as_str(), message["id"].as_str()) else {
        return Parsed::Skip("no channel");
    };
    let direct = message["guild_id"].as_str().is_none();
    let named = mentions_bot(message, me);
    // Named, or a private chat: the gateway can hold a room to needing a
    // mention even when the bot answers every message.
    let mentioned = direct || named;
    let listed =
        |set: &BTreeSet<String>| set.contains(channel) || parent.is_some_and(|p| set.contains(p));
    let free = listed(&settings.free_response_channels) || place.own_thread;
    if !direct {
        if listed(&settings.ignored_channels) {
            return Parsed::Skip("channel ignored");
        }
        if !settings.allowed_channels.is_empty() && !listed(&settings.allowed_channels) {
            return Parsed::Skip("channel not allowed");
        }
        let required = settings
            .rules
            .require_mention(channel)
            .unwrap_or(settings.require_mention && !free);
        if required && !mentioned {
            return Parsed::Skip("not addressed to the bot");
        }
    }
    let content = message["content"].as_str().unwrap_or("");
    let text = content
        .replace(&format!("<@{}>", me.id), "")
        .replace(&format!("<@!{}>", me.id), "")
        .trim()
        .trim_start_matches([',', ':'])
        .trim()
        .to_string();
    let (media, others) = pick_media(media_of(message));
    if text.is_empty() && media.is_none() {
        return Parsed::Skip("nothing to read");
    }
    let text = match others {
        Some(note) if text.is_empty() => note,
        Some(note) => format!("{text}\n\n{note}"),
        None => text,
    };
    let meta = if direct {
        oscar_gateway::Meta {
            from_bot,
            sender_name: author["global_name"]
                .as_str()
                .or_else(|| author["username"].as_str())
                .map(str::to_string),
            ..Default::default()
        }
    } else {
        oscar_gateway::Meta {
            group: true,
            sender_name: message["member"]["nick"]
                .as_str()
                .or_else(|| author["global_name"].as_str())
                .or_else(|| author["username"].as_str())
                .map(str::to_string),
            room_name: place.name.clone(),
            roles: message["member"]["roles"]
                .as_array()
                .map(|r| {
                    r.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            from_bot,
            backfill: settings.backfill && named && !free,
            ..Default::default()
        }
    };
    // A reply to one of Oscar's messages (a job's result, say).
    let meta = oscar_gateway::Meta {
        reply_to: message["message_reference"]["message_id"]
            .as_str()
            .map(str::to_string),
        reply_quote: reply_quote_of(message, me, settings),
        ..meta
    };
    Parsed::Message(Received {
        inbound: Inbound {
            platform: PLATFORM.into(),
            room: channel.to_string(),
            sender: identity(author, settings),
            text,
            thread: None,
            mentioned,
            event_id: Some(id.to_string()),
            media,
            meta,
        },
        direct,
    })
}

/// Whether a mention in a server channel gets a thread of its own.
fn wants_thread(
    message: &Value,
    received: &Received,
    settings: &DiscordSettings,
    place: &Place,
) -> bool {
    oscar_gateway::wants_thread(&oscar_gateway::ThreadAsk {
        enabled: settings.auto_thread,
        direct: received.direct,
        mentioned: received.inbound.mentioned,
        in_thread: place.parent.is_some(),
        // A reply continues where it is.
        reply: message["type"].as_u64() == Some(19),
        command: false,
        room: received.inbound.room.as_str(),
        free_response: &settings.free_response_channels,
        no_thread: &settings.no_thread_channels,
        rules: &settings.rules,
    })
}

/// A thread's name from the message that starts it.
fn thread_name(text: &str) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let name: String = line.chars().take(80).collect();
    if name.is_empty() {
        "Oscar".into()
    } else {
        name
    }
}

/// Decide what an `INTERACTION_CREATE` is: a button press becomes a
/// [`Press`]; anything else is skipped.
pub fn parse_interaction(interaction: &Value) -> Parsed {
    if interaction["type"].as_u64() != Some(3) {
        return Parsed::Skip("not a button");
    }
    let user = if interaction["member"]["user"].is_object() {
        &interaction["member"]["user"]
    } else {
        &interaction["user"]
    };
    let Some(sender) = user["id"].as_str() else {
        return Parsed::Skip("no user");
    };
    if user["bot"].as_bool() == Some(true) {
        return Parsed::Skip("from a bot");
    }
    let room = interaction["channel_id"]
        .as_str()
        .or_else(|| interaction["channel"]["id"].as_str());
    let (Some(room), Some(message)) = (room, interaction["message"]["id"].as_str()) else {
        return Parsed::Skip("no message");
    };
    let data = interaction["data"]["custom_id"].as_str().unwrap_or("");
    let (token, option) = parse_data(data).unwrap_or(("", ""));
    let roles: Vec<String> = interaction["member"]["roles"]
        .as_array()
        .map(|r| {
            r.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    Parsed::Press(Press {
        room: room.to_string(),
        sender: sender.to_string(),
        message: message.to_string(),
        pick: Pick::Button {
            token: token.into(),
            option: option.into(),
        },
        handle: json!({
            "app": interaction["application_id"],
            "token": interaction["token"],
            "content": interaction["message"]["content"],
        })
        .to_string(),
        roles,
    })
}

/// Discord as a chat platform. Events come from the gateway task; the
/// cursor is the session's resume state, so a restart resumes the session
/// and Discord replays what was missed (the ledger drops anything already
/// answered).
pub struct DiscordPlatform {
    rest: Arc<DiscordRest>,
    me: BotUser,
    settings: DiscordSettings,
    events: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<gateway::Event>>,
    /// What each channel is (thread parent, owner, name), learnt on first
    /// sight.
    places: Mutex<HashMap<String, Place>>,
    /// Private chats seen, for the transport.
    direct: DirectChannels,
    /// Slash commands waiting for their answer (shared with the transport).
    interactions: Interactions,
    /// Servers (or `*`: global) the slash commands were registered in.
    registered: Mutex<BTreeSet<String>>,
    /// The commands as last set while running (`set_commands`); before
    /// that, `settings.commands`.
    menu: Mutex<Option<Vec<(String, String)>>>,
}

impl DiscordPlatform {
    /// Start the gateway at `gateway_url` (default: asked from Discord),
    /// resuming the session in `cursor` when there is one.
    pub async fn connect(
        rest: Arc<DiscordRest>,
        me: BotUser,
        settings: DiscordSettings,
        gateway_url: Option<String>,
        cursor: Option<&str>,
    ) -> Result<Self, DiscordError> {
        let url = match gateway_url {
            Some(url) => url,
            None => rest.gateway_url().await?,
        };
        let events = gateway::spawn(
            gateway::Config {
                url,
                token: rest.token().clone(),
                intents: settings.intents(),
                defer: Some(rest.clone()),
                proxy: rest.proxy().cloned(),
            },
            cursor.and_then(Resume::from_cursor),
        );
        Ok(Self {
            rest,
            me,
            settings,
            events: tokio::sync::Mutex::new(events),
            places: Mutex::new(HashMap::new()),
            direct: Arc::default(),
            interactions: Interactions::default(),
            registered: Mutex::new(BTreeSet::new()),
            menu: Mutex::new(None),
        })
    }

    /// Share the private chats it sees with the transport.
    pub fn with_direct(mut self, direct: DirectChannels) -> Self {
        self.direct = direct;
        self
    }

    pub fn me(&self) -> &BotUser {
        &self.me
    }

    /// Record slash commands in `interactions` (shared with the transport,
    /// see [`DiscordTransport::with_interactions`]).
    pub fn with_interactions(mut self, interactions: Interactions) -> Self {
        self.interactions = interactions;
        self
    }

    /// The slash commands to register: as last set, else the settings'.
    fn commands(&self) -> Vec<(String, String)> {
        self.menu
            .lock()
            .ok()
            .and_then(|m| m.clone())
            .unwrap_or_else(|| self.settings.commands.clone())
    }

    /// Register the slash commands in `guild` (or globally) once.
    fn register(&self, guild: Option<&str>) {
        let wanted = matches!(
            (self.settings.slash_commands, guild),
            (SlashCommands::Guild, Some(_)) | (SlashCommands::Global, None)
        );
        let commands = self.commands();
        if !wanted || commands.is_empty() {
            return;
        }
        let key = guild.unwrap_or("*").to_string();
        if !self
            .registered
            .lock()
            .map(|mut r| r.insert(key))
            .unwrap_or(false)
        {
            return;
        }
        tokio::spawn(register_commands(
            self.rest.clone(),
            guild.map(str::to_string),
            command_definitions(&commands),
        ));
    }

    /// What a server channel is (a thread's parent and owner, its name),
    /// looked up once.
    async fn place_of(&self, channel: &str) -> Place {
        if let Some(known) = self.places.lock().unwrap().get(channel) {
            return known.clone();
        }
        let place = match self.rest.channel(channel).await {
            Ok(info) => {
                // 10, 11, 12: announcement, public and private threads.
                let thread = matches!(info["type"].as_u64(), Some(10..=12));
                Place {
                    parent: thread
                        .then(|| info["parent_id"].as_str().map(str::to_string))
                        .flatten(),
                    own_thread: thread && info["owner_id"].as_str() == Some(self.me.id.as_str()),
                    name: info["name"].as_str().map(str::to_string),
                }
            }
            // Unknown for now: ask again next time.
            Err(_) => return Place::default(),
        };
        self.places
            .lock()
            .unwrap()
            .insert(channel.to_string(), place.clone());
        place
    }

    /// Start a thread from a mention and move its conversation there; the
    /// event id becomes `channel/message` so the marks still find the
    /// message. When the thread cannot be made (no permission), the
    /// answer stays in the channel.
    async fn move_to_thread(&self, mut received: Received) -> Received {
        let channel = received.inbound.room.clone();
        let Some(message) = received.inbound.event_id.clone() else {
            return received;
        };
        match self
            .rest
            .start_thread(&channel, &message, &thread_name(&received.inbound.text))
            .await
        {
            Ok(thread) => {
                self.places.lock().unwrap().insert(
                    thread.clone(),
                    Place {
                        parent: Some(channel.clone()),
                        own_thread: true,
                        name: None,
                    },
                );
                received.inbound.room = thread;
                received.inbound.event_id = Some(format!("{channel}/{message}"));
            }
            Err(e) => eprintln!("discord: could not start a thread in {channel}: {e}"),
        }
        received
    }

    async fn take(&self, event: gateway::Event, incoming: &mut Incoming) -> Result<(), NextError> {
        match event {
            gateway::Event::Fatal(why) => return Err(NextError::Fatal(why)),
            gateway::Event::Ready { resumed } => {
                eprintln!(
                    "discord: connected as {} ({})",
                    self.me.username,
                    if resumed {
                        "session resumed"
                    } else {
                        "new session"
                    }
                );
                self.register(None);
            }
            gateway::Event::Dispatch { kind, data, resume } => {
                if let Some(resume) = resume {
                    incoming.cursor = Some(resume.to_cursor());
                }
                let parsed = match kind.as_str() {
                    "MESSAGE_CREATE" => {
                        let guild = data["guild_id"].as_str().is_some();
                        let place = if guild && self.settings.channel_rules() {
                            match data["channel_id"].as_str() {
                                Some(channel) => self.place_of(channel).await,
                                None => Place::default(),
                            }
                        } else {
                            Place::default()
                        };
                        match parse_message_in(&data, &self.me, &self.settings, &place) {
                            Parsed::Message(received)
                                if wants_thread(&data, &received, &self.settings, &place) =>
                            {
                                Parsed::Message(self.move_to_thread(received).await)
                            }
                            other => other,
                        }
                    }
                    "INTERACTION_CREATE" if data["type"].as_u64() == Some(2) => {
                        match parse_command(&data) {
                            Some((received, deferred)) => {
                                if let Ok(mut waiting) = self.interactions.lock() {
                                    waiting.insert(received.inbound.room.clone(), deferred);
                                }
                                Parsed::Message(received)
                            }
                            None => Parsed::Skip("not a command"),
                        }
                    }
                    "INTERACTION_CREATE" => parse_interaction(&data),
                    "GUILD_CREATE" => {
                        if let Some(guild) = data["id"].as_str() {
                            self.register(Some(guild));
                        }
                        Parsed::Skip("a server")
                    }
                    _ => Parsed::Skip("not handled"),
                };
                match parsed {
                    Parsed::Message(message) => {
                        if message.direct
                            && let Ok(mut direct) = self.direct.lock()
                        {
                            direct.insert(message.inbound.room.clone());
                        }
                        incoming.messages.push(message)
                    }
                    Parsed::Press(press) => incoming.presses.push(press),
                    Parsed::Skip(_) => {}
                }
            }
        }
        Ok(())
    }
}

#[async_trait]
impl Platform for DiscordPlatform {
    fn name(&self) -> &'static str {
        PLATFORM
    }

    /// The slash commands again, wherever they were registered (servers
    /// joined later get these). Rate limits are waited out by the client.
    async fn set_commands(&self, commands: &[(String, String)]) -> Result<bool, String> {
        if let Ok(mut menu) = self.menu.lock() {
            *menu = Some(commands.to_vec());
        }
        let places: Vec<String> = self
            .registered
            .lock()
            .map(|r| r.iter().cloned().collect())
            .unwrap_or_default();
        if places.is_empty() || commands.is_empty() {
            return Ok(false);
        }
        let application = self
            .rest
            .application_id()
            .await
            .map_err(|e| e.to_string())?;
        let definitions = command_definitions(commands);
        for place in places {
            let guild = (place != "*").then_some(place.as_str());
            self.rest
                .put_commands(&application, guild, &definitions)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(true)
    }

    async fn next(&self, _cursor: Option<&str>) -> Result<Incoming, NextError> {
        let mut events = self.events.lock().await;
        let Some(first) = events.recv().await else {
            return Err(NextError::Fatal("the Discord gateway task ended".into()));
        };
        let mut incoming = Incoming::default();
        self.take(first, &mut incoming).await?;
        // Whatever else is already waiting joins this batch.
        while let Ok(event) = events.try_recv() {
            self.take(event, &mut incoming).await?;
        }
        Ok(incoming)
    }

    /// The press was already acknowledged as it arrived (a deferred
    /// update). Applied: the buttons are removed and the note is added to
    /// the message. Refused: the note goes to the presser only.
    async fn ack(&self, press: &Press, ack: &Ack) {
        let Ok(handle) = serde_json::from_str::<Value>(&press.handle) else {
            return;
        };
        let (Some(app), Some(token)) = (handle["app"].as_str(), handle["token"].as_str()) else {
            return;
        };
        let result = match ack {
            Ack::Applied(note) => {
                let content = handle["content"].as_str().unwrap_or("");
                let body = json!({
                    "content": truncate(&format!("{content}\n\n{note}"), LIMIT),
                    "components": [],
                    "allowed_mentions": no_pings(),
                });
                self.rest.edit_original(app, token, &body).await
            }
            Ack::Refused(note) => {
                let body =
                    json!({ "content": note, "flags": EPHEMERAL, "allowed_mentions": no_pings() });
                self.rest.followup(app, token, &body).await
            }
        };
        if let Err(e) = result {
            eprintln!("discord: could not answer a button press: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> BotUser {
        BotUser {
            id: "900".into(),
            username: "oscar".into(),
        }
    }

    fn message(content: &str, extra: Value) -> Value {
        let mut m = json!({
            "id": "1001", "channel_id": "20", "guild_id": "30", "type": 0,
            "author": {"id": "5", "username": "yuri"},
            "content": content, "mentions": [],
        });
        if let (Some(m), Some(e)) = (m.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                m.insert(k.clone(), v.clone());
            }
        }
        m
    }

    fn text(parsed: Parsed) -> Option<String> {
        match parsed {
            Parsed::Message(m) => Some(m.inbound.text),
            _ => None,
        }
    }

    #[test]
    fn direct_messages_are_always_addressed() {
        let dm = message("hello", json!({"guild_id": null}));
        match parse_message(&dm, &me(), &DiscordSettings::default(), None) {
            Parsed::Message(m) => {
                assert!(m.direct);
                assert_eq!(m.inbound.room, "20");
                assert_eq!(m.inbound.sender, "5");
                assert_eq!(m.inbound.event_id.as_deref(), Some("1001"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_reply_carries_the_message_it_answers() {
        let s = DiscordSettings::default();
        let quote_of = |m: Value| match parse_message(&m, &me(), &s, None) {
            Parsed::Message(m) => m.inbound.meta.reply_quote,
            other => panic!("{other:?}"),
        };
        let own = quote_of(message(
            "and then?",
            json!({"guild_id": null, "type": 19,
                   "message_reference": {"message_id": "999"},
                   "referenced_message": {"id": "999", "content": "Step one is done.",
                                          "author": {"id": "900", "username": "oscar", "bot": true}}}),
        ))
        .unwrap();
        assert_eq!((own.text.as_str(), own.own), ("Step one is done.", true));
        let other = quote_of(message(
            "what is this?",
            json!({"guild_id": null, "type": 19,
                   "message_reference": {"message_id": "998"},
                   "referenced_message": {"id": "998", "content": "look",
                                          "attachments": [{"url": "https://cdn/x.png", "filename": "x.png",
                                                           "content_type": "image/png"}],
                                          "author": {"id": "6", "username": "bob", "global_name": "Bob"}}}),
        ))
        .unwrap();
        assert_eq!(other.text, "[a picture] look");
        assert_eq!(
            (other.sender.as_deref(), other.name.as_deref(), other.own),
            (Some("6"), Some("Bob"), false)
        );
        // A forward carries no referenced message; a plain message nothing.
        let forward = message(
            "fyi",
            json!({"guild_id": null, "message_reference": {"type": 1, "message_id": "997"}}),
        );
        assert_eq!(quote_of(forward), None);
        assert_eq!(quote_of(message("hi", json!({"guild_id": null}))), None);
    }

    #[test]
    fn server_channels_need_a_mention_or_a_free_channel() {
        let s = DiscordSettings::default();
        assert_eq!(
            parse_message(&message("chatting", json!({})), &me(), &s, None),
            Parsed::Skip("not addressed to the bot")
        );
        assert_eq!(
            text(parse_message(
                &message("<@900> hi there", json!({})),
                &me(),
                &s,
                None
            ))
            .unwrap(),
            "hi there"
        );
        assert_eq!(
            text(parse_message(
                &message("<@!900>, status?", json!({})),
                &me(),
                &s,
                None
            ))
            .unwrap(),
            "status?"
        );
        let reply_ping = message(
            "and then?",
            json!({"mentions": [{"id": "900"}], "type": 19}),
        );
        assert!(text(parse_message(&reply_ping, &me(), &s, None)).is_some());
        let mut free = DiscordSettings::default();
        free.free_response_channels.insert("77".into());
        assert!(
            text(parse_message(
                &message("hi", json!({})),
                &me(),
                &free,
                Some("77")
            ))
            .is_some(),
            "a thread in a free channel"
        );
        let mut allowed = DiscordSettings::default();
        allowed.allowed_channels.insert("21".into());
        assert_eq!(
            parse_message(&message("<@900> hi", json!({})), &me(), &allowed, None),
            Parsed::Skip("channel not allowed")
        );
    }

    #[test]
    fn bots_webhooks_and_system_messages_are_ignored() {
        let s = DiscordSettings::default();
        let bot = message("<@900> hi", json!({"author": {"id": "6", "bot": true}}));
        assert_eq!(
            parse_message(&bot, &me(), &s, None),
            Parsed::Skip("from a bot")
        );
        let hook = message("<@900> hi", json!({"webhook_id": "8"}));
        assert_eq!(
            parse_message(&hook, &me(), &s, None),
            Parsed::Skip("from a bot")
        );
        let own = message("hi", json!({"author": {"id": "900"}, "guild_id": null}));
        assert_eq!(
            parse_message(&own, &me(), &s, None),
            Parsed::Skip("own message")
        );
        let pin = message("<@900>", json!({"type": 6}));
        assert_eq!(
            parse_message(&pin, &me(), &s, None),
            Parsed::Skip("system message")
        );
    }

    #[test]
    fn voice_messages_and_images_are_listed() {
        let voice = message(
            "",
            json!({"guild_id": null, "flags": 8192, "attachments": [
            {"url": "https://cdn.discordapp.com/a/voice.ogg", "content_type": "audio/ogg", "size": 10, "filename": "voice-message.ogg"}]}),
        );
        match parse_message(&voice, &me(), &DiscordSettings::default(), None) {
            Parsed::Message(m) => {
                let media = m.inbound.media.unwrap();
                assert_eq!(media.kind, MediaKind::Audio);
                assert!(media.voice);
                assert_eq!(media.url, "https://cdn.discordapp.com/a/voice.ogg");
            }
            other => panic!("{other:?}"),
        }
        let image = message(
            "look",
            json!({"guild_id": null, "attachments": [
            {"url": "https://cdn.discordapp.com/a/p.png", "content_type": "image/png"}]}),
        );
        match parse_message(&image, &me(), &DiscordSettings::default(), None) {
            Parsed::Message(m) => {
                assert_eq!(m.inbound.media.unwrap().kind, MediaKind::Image);
                assert_eq!(m.inbound.text, "look");
            }
            other => panic!("{other:?}"),
        }
        // Several attachments: the picture reaches the handler, the rest are
        // named.
        let several = message(
            "see these",
            json!({"guild_id": null, "attachments": [
            {"url": "https://cdn.discordapp.com/a/r.pdf", "content_type": "application/pdf", "filename": "r.pdf"},
            {"url": "https://cdn.discordapp.com/a/p.png", "content_type": "image/png", "filename": "p.png"}]}),
        );
        match parse_message(&several, &me(), &DiscordSettings::default(), None) {
            Parsed::Message(m) => {
                assert_eq!(m.inbound.media.unwrap().kind, MediaKind::Image);
                assert!(m.inbound.text.starts_with("see these"));
                assert!(m.inbound.text.contains("r.pdf"), "{}", m.inbound.text);
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn button_interactions_become_presses() {
        let interaction = json!({
            "id": "i1", "token": "tok", "application_id": "app", "type": 3,
            "channel_id": "20", "member": {"user": {"id": "5"}},
            "message": {"id": "m1", "content": "Approval needed"},
            "data": {"custom_id": "a0123456789abcd:session", "component_type": 2},
        });
        match parse_interaction(&interaction) {
            Parsed::Press(p) => {
                assert_eq!(
                    (p.room.as_str(), p.sender.as_str(), p.message.as_str()),
                    ("20", "5", "m1")
                );
                assert_eq!(
                    p.pick,
                    Pick::Button {
                        token: "a0123456789abcd".into(),
                        option: "session".into()
                    }
                );
            }
            other => panic!("{other:?}"),
        }
        let dm = json!({"type": 3, "channel_id": "20", "user": {"id": "6"},
            "message": {"id": "m1"}, "data": {"custom_id": "junk"}});
        match parse_interaction(&dm) {
            Parsed::Press(p) => {
                assert_eq!(p.sender, "6");
                assert_eq!(
                    p.pick,
                    Pick::Button {
                        token: String::new(),
                        option: String::new()
                    }
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            parse_interaction(&json!({"type": 2})),
            Parsed::Skip("not a button")
        );
    }

    #[test]
    fn buttons_fill_rows_of_five() {
        let offers = Offers {
            token: "a1".into(),
            options: (0..7)
                .map(|i| oscar_gateway::chat::Offer {
                    id: i.to_string(),
                    label: "x".repeat(100),
                    emoji: None,
                    style: OfferStyle::Secondary,
                })
                .collect(),
        };
        let rows = components(&offers);
        assert_eq!(rows.as_array().unwrap().len(), 2);
        assert_eq!(rows[0]["components"].as_array().unwrap().len(), 5);
        assert_eq!(rows[0]["components"][0]["custom_id"], "a1:0");
        assert_eq!(
            rows[0]["components"][0]["label"]
                .as_str()
                .unwrap()
                .chars()
                .count(),
            80
        );
    }

    #[test]
    fn slash_commands_become_messages_with_a_deferred_answer() {
        let interaction = json!({
            "id": "77", "application_id": "901", "type": 2, "token": "tok",
            "channel_id": "chan-1", "guild_id": "30",
            "member": {"user": {"id": "5"}},
            "data": {"name": "steer", "options": [{"name": "text", "type": 3, "value": "use staging"}]},
        });
        let (received, deferred) = parse_command(&interaction).unwrap();
        assert_eq!(received.inbound.text, "/steer use staging");
        assert_eq!(received.inbound.room, "chan-1");
        assert_eq!(received.inbound.sender, "5");
        assert_eq!(received.inbound.event_id.as_deref(), Some("i:77"));
        assert!(!received.direct);
        assert_eq!(
            (deferred.application.as_str(), deferred.token.as_str()),
            ("901", "tok")
        );
        let dm = json!({
            "id": "78", "application_id": "901", "type": 2, "token": "t2",
            "channel_id": "dm-5", "user": {"id": "5"}, "data": {"name": "status"},
        });
        let (received, _) = parse_command(&dm).unwrap();
        assert_eq!(received.inbound.text, "/status");
        assert!(received.direct);
        assert!(
            parse_command(&json!({"type": 3})).is_none(),
            "a button is no command"
        );
        let bot = json!({"id": "1", "type": 2, "token": "t", "channel_id": "c",
                         "user": {"id": "9", "bot": true}, "data": {"name": "new"}});
        assert!(parse_command(&bot).is_none());
    }

    #[test]
    fn command_definitions_take_the_rest_of_the_line() {
        let defs = command_definitions(&[
            ("status".into(), "Model and usage".into()),
            ("Bad Name".into(), "skipped".into()),
            ("long".into(), "x".repeat(300)),
        ]);
        let list = defs.as_array().unwrap();
        assert_eq!(list.len(), 2, "invalid names are left out");
        assert_eq!(list[0]["name"], "status");
        assert_eq!(list[0]["options"][0]["type"], 3);
        assert_eq!(list[0]["options"][0]["required"], false);
        assert!(list[1]["description"].as_str().unwrap().chars().count() <= 100);
        assert_eq!(SlashCommands::parse("off"), Some(SlashCommands::Off));
        assert_eq!(SlashCommands::parse("on"), Some(SlashCommands::Guild));
        assert_eq!(SlashCommands::parse("global"), Some(SlashCommands::Global));
        assert_eq!(SlashCommands::parse("maybe"), None);
        assert_eq!(
            DiscordSettings::default().slash_commands,
            SlashCommands::Guild
        );
    }

    #[test]
    fn a_mention_is_told_apart_from_free_chatter() {
        let settings = DiscordSettings {
            require_mention: false,
            ..Default::default()
        };
        match parse_message(&message("plain chatter", json!({})), &me(), &settings, None) {
            Parsed::Message(m) => assert!(!m.inbound.mentioned),
            other => panic!("{other:?}"),
        }
        match parse_message(
            &message("<@900> hi", json!({"mentions": [{"id": "900"}]})),
            &me(),
            &settings,
            None,
        ) {
            Parsed::Message(m) => assert!(m.inbound.mentioned),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn intents_follow_the_message_content_setting() {
        let on = DiscordSettings::default();
        assert_ne!(on.intents() & gateway::MESSAGE_CONTENT, 0);
        let off = DiscordSettings {
            message_content: false,
            ..Default::default()
        };
        assert_eq!(off.intents() & gateway::MESSAGE_CONTENT, 0);
        assert_ne!(off.intents() & gateway::DIRECT_MESSAGES, 0);
    }
}

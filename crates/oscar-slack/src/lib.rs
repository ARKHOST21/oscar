//! Slack adapter: Socket Mode for events (no public URL needed), the Web
//! API for everything sent, Block Kit buttons for approvals and questions.
//!
//! Rooms are channel ids (`C…`, `G…`, `D…` for a direct message), or
//! `channel/thread_ts` for a thread: an answer goes where the message was,
//! and a mention at the top of a channel starts a thread of its own unless
//! switched off (`SLACK_AUTO_THREAD`). Replies are the model's Markdown
//! turned into Slack's mrkdwn, split so each message is at most [`CHUNK`]
//! characters as Slack gets it (escapes included), never
//! unfurled (Slack would otherwise fetch every link a reply names). Commands
//! are typed text with `!` (`!new`, `!status`): Slack keeps `/` for its own
//! slash commands.

#![forbid(unsafe_code)]

pub mod api;
pub mod format;
pub mod socket;

pub use api::{BotUser, SlackApi, SlackError};
use async_trait::async_trait;
use oscar_gateway::chat::{
    Ack, Incoming, NextError, OfferStyle, Offers, Pick, Platform, Press, Received, parse_data,
};
use oscar_gateway::{GatewayError, Inbound, Media, MediaKind, OutboundMedia, Transport};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PLATFORM: &str = "slack";
/// What replies are split at, counted as Slack gets them (mrkdwn, escapes
/// included): Slack recommends at most 4,000 characters per message.
pub const CHUNK: usize = 3900;
/// Slack's hard limit for a message's text (it truncates beyond it). An
/// edit cannot be split, but a piece of [`CHUNK`] Markdown characters stays
/// far below it even with every character escaped.
const HARD_LIMIT: usize = 40_000;
/// A Block Kit section takes at most 3,000 characters; split to a little
/// less (lengths are counted in UTF-16 units, as Slack may count them).
const SECTION: usize = 2900;
/// Below this many Markdown characters a piece is not split further (its
/// mrkdwn is at most five times as long: far below any limit here).
const SMALLEST: usize = 64;
/// The largest file fetched for the handler by default.
pub const DOWNLOAD_LIMIT: u64 = 50 * 1024 * 1024;
/// The largest file uploaded (Slack takes up to 1 GB).
pub const UPLOAD_LIMIT: u64 = 100 * 1024 * 1024;
/// How many message ids are remembered to drop a message Slack delivers
/// twice (as `message` and as `app_mention`).
const SEEN: usize = 512;
/// How long a display name is looked up (`users.info`) before the message
/// goes on with the member id alone.
const NAME_WAIT: Duration = Duration::from_secs(2);
/// A name lookup that failed is tried again after this long.
const NAME_RETRY: Duration = Duration::from_secs(600);

fn transport_err(e: SlackError) -> GatewayError {
    if e.is_transient() {
        GatewayError::Unavailable(e.to_string())
    } else {
        GatewayError::Transport(e.to_string())
    }
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit - 1).collect();
    out.push('…');
    out
}

/// `markdown` as mrkdwn pieces of at most `limit` characters each. The
/// Markdown is split first (code fences closed and reopened at a cut);
/// a piece whose mrkdwn is longer than `limit` (escapes make `<`, `>` and
/// `&` grow) is split again, smaller. Nothing is cut off.
fn pieces(markdown: &str, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    split_into(markdown, limit, limit, &mut out);
    out
}

/// A length as Slack may count it: UTF-16 units (an emoji outside the
/// basic plane counts two).
fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// Whether mrkdwn shows anything: not only whitespace and code fences (a
/// cut can leave a fence opened and closed around nothing, and a piece of
/// empty headings converts to nothing; Slack refuses an empty message).
fn shows_something(mrkdwn: &str) -> bool {
    mrkdwn
        .lines()
        .any(|line| !line.trim().is_empty() && line.trim() != "```")
}

fn split_into(markdown: &str, size: usize, limit: usize, out: &mut Vec<String>) {
    for piece in oscar_gateway::chunk(markdown, size) {
        let converted = format::to_mrkdwn(&piece);
        if !shows_something(&converted) {
            continue;
        }
        let length = units(&converted);
        if length <= limit || size <= SMALLEST {
            out.push(converted);
            continue;
        }
        let smaller = (size * limit / length)
            .saturating_sub(16)
            .clamp(SMALLEST, size - 1);
        split_into(&piece, smaller, limit, out);
    }
}

/// `text` cut to at most `limit` UTF-16 units, with `…` when cut.
fn truncate_units(text: &str, limit: usize) -> String {
    if units(text) <= limit {
        return text.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + c.len_utf16() > limit.saturating_sub(1) {
            break;
        }
        used += c.len_utf16();
        out.push(c);
    }
    out.push('…');
    out
}

/// The channel and thread a room stands for.
pub fn split_room(room: &str) -> (&str, Option<&str>) {
    match room.split_once('/') {
        Some((channel, thread)) if !thread.is_empty() => (channel, Some(thread)),
        _ => (room.trim_end_matches('/'), None),
    }
}

/// `channel`, or `channel/thread_ts` for a thread.
pub fn room_for(channel: &str, thread: Option<&str>) -> String {
    match thread {
        Some(thread) => format!("{channel}/{thread}"),
        None => channel.to_string(),
    }
}

/// A direct message with the bot: Slack's ids for those start with `D`.
pub fn is_direct_channel(channel: &str) -> bool {
    channel.starts_with('D')
}

/// `(channel, ts)` of a message id: received messages are named
/// `channel/ts`, Oscar's own by their `ts` in `room`.
fn locate<'a>(room: &'a str, id: &'a str) -> (&'a str, &'a str) {
    match id.split_once('/') {
        Some((channel, ts)) => (channel, ts),
        None => (split_room(room).0, id),
    }
}

/// Slack's name for a reaction emoji Oscar uses; `None` for one it has no
/// name for here.
pub fn reaction_name(emoji: &str) -> Option<&'static str> {
    Some(match emoji.trim_end_matches('\u{fe0f}') {
        "👀" => "eyes",
        "✅" => "white_check_mark",
        "❌" => "x",
        "⚡" => "zap",
        "⏳" => "hourglass_flowing_sand",
        "⏩" => "fast_forward",
        "👍" => "+1",
        "👎" => "-1",
        "🛑" => "octagonal_sign",
        "♻" => "recycle",
        _ => return None,
    })
}

/// Threads Oscar started or answered in, by room (`channel/ts`): it reads
/// every message there without a mention. Shared by the platform, which
/// decides, and the transport, which posts. Kept for the process.
pub type OwnThreads = Arc<Mutex<HashSet<String>>>;

/// Slack as a gateway transport.
pub struct SlackTransport {
    api: Arc<SlackApi>,
    download_limit: u64,
    upload_limit: u64,
    own_threads: OwnThreads,
}

impl SlackTransport {
    pub fn new(api: Arc<SlackApi>) -> Self {
        Self {
            api,
            download_limit: DOWNLOAD_LIMIT,
            upload_limit: UPLOAD_LIMIT,
            own_threads: OwnThreads::default(),
        }
    }

    /// Share the threads it posts in with the platform (see [`OwnThreads`]).
    pub fn with_own_threads(mut self, threads: OwnThreads) -> Self {
        self.own_threads = threads;
        self
    }

    pub fn with_download_limit(mut self, limit: u64) -> Self {
        self.download_limit = limit;
        self
    }

    pub fn with_upload_limit(mut self, limit: u64) -> Self {
        self.upload_limit = limit;
        self
    }

    /// Files are fetched (with the bot token) only from Slack's file host
    /// or the configured API host: a message cannot make Oscar send the
    /// token elsewhere.
    fn trusted(&self, url: &str) -> bool {
        let host = |u: &str| {
            u.split("://")
                .nth(1)
                .and_then(|rest| rest.split(['/', '?']).next())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        let api_host = host(self.api.base());
        url.starts_with("https://files.slack.com/")
            || (!api_host.is_empty()
                && host(url) == api_host
                && url.split("://").next() == self.api.base().split("://").next())
    }

    fn note_thread(&self, room: &str) {
        if split_room(room).1.is_some()
            && let Ok(mut threads) = self.own_threads.lock()
        {
            threads.insert(room.to_string());
        }
    }

    /// One message: `mrkdwn` (converted and cut already), with `blocks`
    /// when given; never unfurled.
    async fn post(
        &self,
        room: &str,
        mrkdwn: &str,
        blocks: Option<Value>,
    ) -> Result<String, GatewayError> {
        let (channel, thread) = split_room(room);
        let mut body = json!({
            "channel": channel,
            "text": truncate(mrkdwn, HARD_LIMIT),
            "unfurl_links": false,
            "unfurl_media": false,
        });
        if let Some(thread) = thread {
            body["thread_ts"] = thread.into();
        }
        if let Some(blocks) = blocks {
            body["blocks"] = blocks;
        }
        let ts = self.api.post_message(&body).await.map_err(transport_err)?;
        self.note_thread(room);
        Ok(ts)
    }

    /// `text` (Markdown) as one or more messages; the ids in order.
    async fn deliver(&self, room: &str, text: &str) -> Result<Vec<String>, GatewayError> {
        let pieces = pieces(text, CHUNK);
        let mut ids = Vec::with_capacity(pieces.len());
        for piece in pieces {
            ids.push(self.post(room, &piece, None).await?);
        }
        Ok(ids)
    }
}

/// A section with `mrkdwn` (at most [`SECTION`] characters) and, under
/// it, a button per offer.
fn blocks(mrkdwn: &str, offers: &Offers) -> Value {
    let buttons: Vec<Value> = offers
        .options
        .iter()
        .take(25)
        .enumerate()
        .map(|(i, offer)| {
            let mut button = json!({
                "type": "button",
                "action_id": format!("oscar-{i}"),
                "text": { "type": "plain_text", "text": truncate(&offer.label, 75), "emoji": true },
                "value": offers.data(offer),
            });
            match offer.style {
                OfferStyle::Primary | OfferStyle::Success => button["style"] = "primary".into(),
                OfferStyle::Danger => button["style"] = "danger".into(),
                OfferStyle::Secondary => {}
            }
            button
        })
        .collect();
    json!([
        { "type": "section", "text": { "type": "mrkdwn", "text": section_text(mrkdwn) } },
        { "type": "actions", "block_id": "oscar-offers", "elements": buttons },
    ])
}

/// A prompt's message once it takes no more answers (decided, or nobody
/// answered in time): `shown`, the mrkdwn its buttons sat under (one
/// section's worth when it was sent), and `note` (Markdown) in sections of
/// their own, so neither is cut; no buttons.
fn closed(shown: &str, note: &str) -> Value {
    let note = format::to_mrkdwn(note);
    json!({
        "text": truncate(&format!("{shown}\n\n{note}"), HARD_LIMIT),
        "blocks": [
            { "type": "section", "text": { "type": "mrkdwn", "text": section_text(shown) } },
            { "type": "section", "text": { "type": "mrkdwn", "text": section_text(&note) } },
        ],
    })
}

/// mrkdwn for a section: never empty (Slack refuses that), at most
/// [`SECTION`] characters (the callers split to that; this only guards).
fn section_text(mrkdwn: &str) -> String {
    let text = truncate_units(mrkdwn, SECTION);
    if text.trim().is_empty() {
        " ".into()
    } else {
        text
    }
}

#[async_trait]
impl Transport for SlackTransport {
    async fn send(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        let ids = self.deliver(room, text).await?;
        Ok(ids.into_iter().next().unwrap_or_default())
    }

    fn can_edit(&self) -> bool {
        true
    }

    async fn status(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        self.send(room, text).await
    }

    async fn edit(&self, room: &str, event_id: &str, text: &str) -> Result<(), GatewayError> {
        let (channel, ts) = locate(room, event_id);
        let body = json!({ "text": truncate(&format::to_mrkdwn(text), HARD_LIMIT) });
        self.api
            .update(channel, ts, &body)
            .await
            .map_err(transport_err)
    }

    /// `chat.update` is rate limited at about 50 a minute per workspace.
    fn stream_every(&self) -> Duration {
        Duration::from_millis(1_500)
    }

    fn has_buttons(&self) -> bool {
        true
    }

    /// Slack's code blocks are three backticks, nothing longer.
    fn long_fences(&self) -> bool {
        false
    }

    async fn send_choices(
        &self,
        room: &str,
        text: &str,
        offers: &Offers,
    ) -> Result<String, GatewayError> {
        // The message with the buttons holds a section: every piece fits one.
        let mut pieces = pieces(text, SECTION);
        let last = pieces.pop().unwrap_or_default();
        for piece in pieces {
            self.post(room, &piece, None).await?;
        }
        // The message carrying the buttons is the one a press names.
        self.post(room, &last, Some(blocks(&last, offers))).await
    }

    /// A prompt nobody answered: the buttons go and the note is added under
    /// the message that carried them (the last piece when the prompt was
    /// split), as after a press.
    async fn close_choices(
        &self,
        room: &str,
        event_id: &str,
        text: &str,
        note: &str,
    ) -> Result<(), GatewayError> {
        let shown = pieces(text, SECTION).pop().unwrap_or_default();
        let (channel, ts) = locate(room, event_id);
        self.api
            .update(channel, ts, &closed(&shown, note))
            .await
            .map_err(transport_err)
    }

    async fn react(&self, room: &str, target: &str, key: &str) -> Result<(), GatewayError> {
        let Some(name) = reaction_name(key) else {
            return Ok(());
        };
        let (channel, ts) = locate(room, target);
        self.api
            .reaction(channel, ts, name, true)
            .await
            .map_err(transport_err)
    }

    async fn mark_working(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        let (channel, ts) = locate(room, event_id);
        self.api
            .reaction(channel, ts, "eyes", true)
            .await
            .map_err(transport_err)
    }

    async fn mark_done(
        &self,
        room: &str,
        event_id: &str,
        outcome: oscar_gateway::TurnOutcome,
    ) -> Result<(), GatewayError> {
        let (channel, ts) = locate(room, event_id);
        let _ = self.api.reaction(channel, ts, "eyes", false).await;
        let name = match outcome {
            oscar_gateway::TurnOutcome::Done => "white_check_mark",
            oscar_gateway::TurnOutcome::Failed => "x",
            oscar_gateway::TurnOutcome::Cancelled => return Ok(()),
        };
        self.api
            .reaction(channel, ts, name, true)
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
        let Some(name) = reaction_name(busy.emoji()) else {
            return self.notice(room, busy.note()).await;
        };
        let (channel, ts) = locate(room, event_id);
        self.api
            .reaction(channel, ts, name, true)
            .await
            .map_err(transport_err)
    }

    async fn delete(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        let (channel, ts) = locate(room, event_id);
        self.api.delete(channel, ts).await.map_err(transport_err)
    }

    fn download_limit(&self) -> Option<u64> {
        Some(self.download_limit)
    }

    /// A thread in a channel: `opening` goes to the channel and the
    /// conversation continues under it. Direct messages and threads have
    /// none.
    async fn open_thread(
        &self,
        room: &str,
        _title: &str,
        opening: &str,
    ) -> Result<Option<String>, GatewayError> {
        let (channel, thread) = split_room(room);
        if thread.is_some() || is_direct_channel(channel) {
            return Ok(None);
        }
        let ids = self.deliver(channel, opening).await?;
        let Some(first) = ids.first() else {
            return Ok(None);
        };
        let thread = room_for(channel, Some(first));
        self.note_thread(&thread);
        Ok(Some(thread))
    }

    async fn send_media(&self, room: &str, out: &OutboundMedia) -> Result<String, GatewayError> {
        let size = out.bytes.len() as u64;
        if size > self.upload_limit {
            return Err(GatewayError::Transport(format!(
                "the file is larger than {} MB, the most uploaded to Slack \
                 (SLACK_UPLOAD_LIMIT_MB)",
                self.upload_limit.div_ceil(1024 * 1024)
            )));
        }
        let name = oscar_gateway::mime::safe_name(&out.name, &out.mime);
        let (channel, thread) = split_room(room);
        let id = self
            .api
            .upload(channel, thread, &name, &out.bytes)
            .await
            .map_err(transport_err)?;
        self.note_thread(room);
        Ok(id)
    }

    async fn fetch_media(&self, media: &Media) -> Result<Vec<u8>, GatewayError> {
        if !self.trusted(&media.url) {
            return Err(GatewayError::Transport(
                "the file URL is not on Slack's file host".into(),
            ));
        }
        let limit = self.download_limit;
        if media.size.is_some_and(|size| size > limit) {
            return Err(too_large(limit));
        }
        self.api
            .download(&media.url, limit, is_html(media))
            .await
            .map_err(|e| match e {
                SlackError::Decode(why) if why.contains("larger than") => too_large(limit),
                other => transport_err(other),
            })
    }
}

/// Whether a file is declared as an HTML page (by Slack's `mimetype`, or
/// its name when there is none).
fn is_html(media: &Media) -> bool {
    match media.mime.as_deref() {
        Some(mime) => mime.trim().to_ascii_lowercase().starts_with("text/html"),
        None => media.name.as_deref().is_some_and(|n| {
            let n = n.to_ascii_lowercase();
            n.ends_with(".html") || n.ends_with(".htm")
        }),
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
pub struct SlackSettings {
    /// In channels, answer only when mentioned. Default on.
    pub require_mention: bool,
    /// Channels (a thread counts by its channel) where every message is
    /// addressed to the bot.
    pub free_response_channels: BTreeSet<String>,
    /// When set, the only channels the bot answers in. Direct messages are
    /// not affected.
    pub allowed_channels: BTreeSet<String>,
    /// Channels never answered in, even when mentioned.
    pub ignored_channels: BTreeSet<String>,
    /// A mention at the top of a channel is answered in a thread under it
    /// (`SLACK_AUTO_THREAD`, default on); not in free-response channels or
    /// `no_thread_channels`.
    pub auto_thread: bool,
    /// Channels answered in place even with `auto_thread`.
    pub no_thread_channels: BTreeSet<String>,
    /// Per-room `mention` switches.
    pub rules: oscar_gateway::RoomRules,
}

impl Default for SlackSettings {
    fn default() -> Self {
        Self {
            require_mention: true,
            free_response_channels: BTreeSet::new(),
            allowed_channels: BTreeSet::new(),
            ignored_channels: BTreeSet::new(),
            auto_thread: true,
            no_thread_channels: BTreeSet::new(),
            rules: Default::default(),
        }
    }
}

/// What an envelope became. Short-lived (one per event), so the size of
/// the message variant does not matter.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Parsed {
    Message(Received),
    Press(Press),
    Skip(&'static str),
}

/// The files of a message, as Slack describes them (the handler checks the
/// bytes).
fn media_of(event: &Value) -> Vec<Media> {
    event["files"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|f| {
                    // A file shared from elsewhere has no download URL.
                    let url = f["url_private_download"]
                        .as_str()
                        .or_else(|| f["url_private"].as_str())?;
                    let mime = f["mimetype"].as_str().map(str::to_string);
                    let voice = f["subtype"].as_str() == Some("slack_audio");
                    let kind = match mime.as_deref() {
                        _ if voice => MediaKind::Audio,
                        Some(m) if m.starts_with("audio/") => MediaKind::Audio,
                        Some(m) if m.starts_with("image/") => MediaKind::Image,
                        Some(m) if m.starts_with("video/") => MediaKind::Video,
                        _ => MediaKind::File,
                    };
                    Some(Media {
                        kind,
                        url: url.to_string(),
                        mime,
                        name: f["name"].as_str().map(str::to_string),
                        size: f["size"].as_u64(),
                        duration_ms: f["duration_ms"].as_u64(),
                        voice,
                        encryption: None,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The file the handler gets and the others, which ride along as
/// [`oscar_gateway::Meta::more_media`] (a picture or voice note first).
fn pick_media(mut all: Vec<Media>) -> (Option<Media>, Vec<Media>) {
    if all.is_empty() {
        return (None, Vec::new());
    }
    let first = all
        .iter()
        .position(|m| m.kind != MediaKind::File)
        .unwrap_or(0);
    let picked = all.remove(first);
    (Some(picked), all)
}

/// What is known about a message's place when it is decided.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    /// Oscar started or answered in this thread: it reads every message
    /// there.
    pub own_thread: bool,
}

/// Decide what an Events API event is. Direct messages are always
/// addressed to the bot; in channels a message counts when it mentions the
/// bot, arrives in a free-response channel or one of Oscar's threads (or
/// anywhere, with `require_mention` off). Bots, edits and channel notices
/// are never answered. `room_of` is the room it will be answered in.
pub fn parse_event(event: &Value, me: &BotUser, settings: &SlackSettings, place: &Place) -> Parsed {
    let kind = event["type"].as_str().unwrap_or_default();
    if !matches!(kind, "message" | "app_mention") {
        return Parsed::Skip("not a message");
    }
    // Plain messages, messages with files and thread replies also sent to
    // the channel; edits, deletions, joins and bot posts are not read.
    if !matches!(
        event["subtype"].as_str(),
        None | Some("file_share") | Some("thread_broadcast")
    ) {
        return Parsed::Skip("system message");
    }
    if event.get("bot_id").is_some_and(|b| !b.is_null())
        || event.get("bot_profile").is_some_and(|b| !b.is_null())
    {
        return Parsed::Skip("from a bot");
    }
    let Some(user) = event["user"].as_str() else {
        return Parsed::Skip("no user");
    };
    if user == me.user_id {
        return Parsed::Skip("own message");
    }
    let (Some(channel), Some(ts)) = (event["channel"].as_str(), event["ts"].as_str()) else {
        return Parsed::Skip("no channel");
    };
    let direct = match event["channel_type"].as_str() {
        Some(kind) => kind == "im",
        None => is_direct_channel(channel),
    };
    let thread = event["thread_ts"].as_str().filter(|t| *t != ts);
    let room = room_for(channel, thread);
    let mention = format!("<@{}>", me.user_id);
    let raw = event["text"].as_str().unwrap_or("");
    let named = kind == "app_mention" || raw.contains(&mention);
    let mentioned = direct || named;
    let listed = |set: &BTreeSet<String>| set.contains(channel) || set.contains(&room);
    // A thread under one of Oscar's own posts (a handed-over conversation,
    // a job's result) is Oscar's too, also after a restart.
    let under_own_post =
        thread.is_some() && event["parent_user_id"].as_str() == Some(me.user_id.as_str());
    let free = listed(&settings.free_response_channels) || place.own_thread || under_own_post;
    if !direct {
        if listed(&settings.ignored_channels) {
            return Parsed::Skip("channel ignored");
        }
        if !settings.allowed_channels.is_empty() && !listed(&settings.allowed_channels) {
            return Parsed::Skip("channel not allowed");
        }
        let required = settings
            .rules
            .require_mention(&room)
            .or_else(|| settings.rules.require_mention(channel))
            .unwrap_or(settings.require_mention && !free);
        if required && !mentioned {
            return Parsed::Skip("not addressed to the bot");
        }
    }
    let text = format::from_slack(&raw.replace(&mention, ""))
        .trim()
        .trim_start_matches([',', ':'])
        .trim()
        .to_string();
    let (media, more_media) = pick_media(media_of(event));
    if text.is_empty() && media.is_none() {
        return Parsed::Skip("nothing to read");
    }
    let profile = &event["user_profile"];
    let sender_name = ["display_name", "real_name", "name"]
        .iter()
        .find_map(|k| profile[*k].as_str().filter(|s| !s.is_empty()))
        .map(str::to_string);
    let meta = oscar_gateway::Meta {
        group: !direct,
        sender_name,
        // A message in a thread points at the thread's start (one of
        // Oscar's messages: a job's result, say), which the gateway quotes
        // once per conversation.
        reply_to: thread.map(str::to_string),
        thread_reply: thread.is_some(),
        more_media,
        ..Default::default()
    };
    Parsed::Message(Received {
        inbound: Inbound {
            platform: PLATFORM.into(),
            room,
            sender: user.to_string(),
            text,
            thread: thread.map(str::to_string),
            mentioned,
            event_id: Some(format!("{channel}/{ts}")),
            media,
            meta,
        },
        direct,
    })
}

/// Whether a mention at the top of a channel gets a thread of its own.
fn wants_thread(received: &Received, settings: &SlackSettings) -> bool {
    let (channel, thread) = split_room(&received.inbound.room);
    oscar_gateway::wants_thread(&oscar_gateway::ThreadAsk {
        enabled: settings.auto_thread,
        direct: received.direct,
        mentioned: received.inbound.mentioned,
        in_thread: thread.is_some(),
        reply: false,
        command: received.inbound.text.starts_with('!'),
        room: channel,
        free_response: &settings.free_response_channels,
        no_thread: &settings.no_thread_channels,
        rules: &settings.rules,
    })
}

/// Decide what an `interactive` payload is: a button press on one of
/// Oscar's messages becomes a [`Press`]; anything else is skipped.
pub fn parse_interactive(payload: &Value) -> Parsed {
    if payload["type"].as_str() != Some("block_actions") {
        return Parsed::Skip("not a button");
    }
    let Some(sender) = payload["user"]["id"].as_str() else {
        return Parsed::Skip("no user");
    };
    let channel = payload["channel"]["id"]
        .as_str()
        .or_else(|| payload["container"]["channel_id"].as_str());
    let ts = payload["container"]["message_ts"]
        .as_str()
        .or_else(|| payload["message"]["ts"].as_str());
    let (Some(channel), Some(ts)) = (channel, ts) else {
        return Parsed::Skip("no message");
    };
    // In a thread when the message is a reply (not the thread's start).
    let thread = payload["container"]["thread_ts"]
        .as_str()
        .or_else(|| payload["message"]["thread_ts"].as_str())
        .filter(|t| *t != ts);
    let Some(action) = payload["actions"].as_array().and_then(|a| a.first()) else {
        return Parsed::Skip("no action");
    };
    let data = action["value"].as_str().unwrap_or("");
    let (token, option) = parse_data(data).unwrap_or(("", ""));
    Parsed::Press(Press {
        room: room_for(channel, thread),
        sender: sender.to_string(),
        message: ts.to_string(),
        pick: Pick::Button {
            token: token.into(),
            option: option.into(),
        },
        handle: json!({
            "channel": channel,
            "ts": ts,
            "thread": thread,
            "text": payload["message"]["text"],
        })
        .to_string(),
        roles: Vec::new(),
    })
}

/// Slack as a chat platform. Events come from the Socket Mode task, which
/// has acknowledged them already; there is no cursor (Slack does not
/// replay what was missed while no connection was open).
pub struct SlackPlatform {
    api: Arc<SlackApi>,
    me: BotUser,
    settings: SlackSettings,
    events: tokio::sync::Mutex<tokio::sync::mpsc::Receiver<socket::Event>>,
    own_threads: OwnThreads,
    /// Messages already taken (`channel/ts`), newest last.
    seen: Mutex<VecDeque<String>>,
    /// Display names by member id (`None`: the lookup failed, at that
    /// time).
    names: Mutex<HashMap<String, (Option<String>, Instant)>>,
    /// Whose display names are looked up: the people who may talk, asked
    /// on every message (`None`: everyone). A stranger costs no lookup.
    named: Option<oscar_gateway::UserCheck>,
}

impl SlackPlatform {
    /// Start Socket Mode (the API client needs the app-level token).
    pub fn connect(api: Arc<SlackApi>, me: BotUser, settings: SlackSettings) -> Self {
        let events = socket::spawn(api.clone());
        Self::with_events(api, me, settings, events)
    }

    /// Read events from `events` (tests feed them directly).
    pub fn with_events(
        api: Arc<SlackApi>,
        me: BotUser,
        settings: SlackSettings,
        events: tokio::sync::mpsc::Receiver<socket::Event>,
    ) -> Self {
        Self {
            api,
            me,
            settings,
            events: tokio::sync::Mutex::new(events),
            own_threads: OwnThreads::default(),
            seen: Mutex::new(VecDeque::new()),
            names: Mutex::new(HashMap::new()),
            named: None,
        }
    }

    /// Look up display names only for the people `check` admits (asked on
    /// every message, so someone approved or revoked by pairing meanwhile
    /// counts at once).
    pub fn with_named_users(mut self, check: oscar_gateway::UserCheck) -> Self {
        self.named = Some(check);
        self
    }

    /// Share Oscar's threads with the transport (see [`OwnThreads`]).
    pub fn with_own_threads(mut self, threads: OwnThreads) -> Self {
        self.own_threads = threads;
        self
    }

    pub fn me(&self) -> &BotUser {
        &self.me
    }

    /// Whether `key` was taken before (and note it).
    fn seen_before(&self, key: &str) -> bool {
        let Ok(mut seen) = self.seen.lock() else {
            return false;
        };
        if seen.iter().any(|k| k == key) {
            return true;
        }
        seen.push_back(key.to_string());
        while seen.len() > SEEN {
            seen.pop_front();
        }
        false
    }

    fn own_thread(&self, room: &str) -> bool {
        self.own_threads.lock().is_ok_and(|t| t.contains(room))
    }

    /// `user`'s display name: from the cache, else `users.info` (at most
    /// [`NAME_WAIT`]; a failure is remembered for [`NAME_RETRY`]). `None`:
    /// the message goes on with the member id.
    async fn name_of(&self, user: &str) -> Option<String> {
        if let Some((name, at)) = self.names.lock().ok()?.get(user).cloned()
            && (name.is_some() || at.elapsed() < NAME_RETRY)
        {
            return name;
        }
        let name = match tokio::time::timeout(NAME_WAIT, self.api.user_name(user)).await {
            Ok(Ok(name)) => name,
            _ => None,
        };
        if let Ok(mut names) = self.names.lock() {
            names.insert(user.to_string(), (name.clone(), Instant::now()));
        }
        name
    }

    async fn take(&self, event: socket::Event, incoming: &mut Incoming) -> Result<(), NextError> {
        let (kind, payload) = match event {
            socket::Event::Fatal(why) => return Err(NextError::Fatal(why)),
            socket::Event::Ready => {
                eprintln!("slack: connected as {} ({})", self.me.name, self.me.team);
                return Ok(());
            }
            socket::Event::Envelope { kind, payload } => (kind, payload),
        };
        let parsed = match kind.as_str() {
            "events_api" => {
                let event = &payload["event"];
                let room = room_for(
                    event["channel"].as_str().unwrap_or_default(),
                    event["thread_ts"]
                        .as_str()
                        .filter(|t| Some(*t) != event["ts"].as_str()),
                );
                let place = Place {
                    own_thread: self.own_thread(&room),
                };
                match parse_event(event, &self.me, &self.settings, &place) {
                    Parsed::Message(received)
                        if self.seen_before(received.inbound.event_id.as_deref().unwrap_or("")) =>
                    {
                        Parsed::Skip("delivered twice")
                    }
                    Parsed::Message(mut received) => {
                        if wants_thread(&received, &self.settings)
                            && let Some((channel, ts)) = received
                                .inbound
                                .event_id
                                .as_deref()
                                .and_then(|id| id.split_once('/'))
                        {
                            let thread = room_for(channel, Some(ts));
                            if let Ok(mut threads) = self.own_threads.lock() {
                                threads.insert(thread.clone());
                            }
                            received.inbound.room = thread;
                            received.inbound.thread = Some(ts.to_string());
                        }
                        Parsed::Message(received)
                    }
                    other => other,
                }
            }
            "interactive" => parse_interactive(&payload),
            _ => Parsed::Skip("not handled"),
        };
        match parsed {
            Parsed::Message(mut message) => {
                // Events do not always carry the sender's profile.
                let named = self
                    .named
                    .as_ref()
                    .is_none_or(|check| check(&message.inbound.sender));
                if message.inbound.meta.sender_name.is_none() && named {
                    message.inbound.meta.sender_name = self.name_of(&message.inbound.sender).await;
                }
                incoming.messages.push(message)
            }
            Parsed::Press(press) => incoming.presses.push(press),
            Parsed::Skip(_) => {}
        }
        Ok(())
    }
}

#[async_trait]
impl Platform for SlackPlatform {
    fn name(&self) -> &'static str {
        PLATFORM
    }

    async fn next(&self, _cursor: Option<&str>) -> Result<Incoming, NextError> {
        let mut events = self.events.lock().await;
        let Some(first) = events.recv().await else {
            return Err(NextError::Fatal("the Slack Socket Mode task ended".into()));
        };
        let mut incoming = Incoming::default();
        self.take(first, &mut incoming).await?;
        // Whatever else is already waiting joins this batch.
        while let Ok(event) = events.try_recv() {
            self.take(event, &mut incoming).await?;
        }
        Ok(incoming)
    }

    /// Applied: the buttons are removed and the note is added to the
    /// message. Refused: the note goes to the presser only.
    async fn ack(&self, press: &Press, ack: &Ack) {
        let Ok(handle) = serde_json::from_str::<Value>(&press.handle) else {
            return;
        };
        let (Some(channel), Some(ts)) = (handle["channel"].as_str(), handle["ts"].as_str()) else {
            return;
        };
        let result = match ack {
            Ack::Applied(note) => {
                let shown = handle["text"].as_str().unwrap_or("");
                self.api.update(channel, ts, &closed(shown, note)).await
            }
            Ack::Refused(note) => {
                self.api
                    .ephemeral(channel, &press.sender, note, handle["thread"].as_str())
                    .await
            }
        };
        if let Err(e) = result {
            eprintln!("slack: could not answer a button press: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> BotUser {
        BotUser {
            user_id: "UBOT".into(),
            bot_id: Some("BBOT".into()),
            name: "oscar".into(),
            team: "Team".into(),
        }
    }

    fn event(channel: &str, user: &str, text: &str, extra: Value) -> Value {
        let mut e = json!({
            "type": "message", "channel": channel, "user": user, "text": text,
            "ts": "1700000000.000100",
            "channel_type": if channel.starts_with('D') { "im" } else { "channel" },
        });
        if let (Some(e), Some(x)) = (e.as_object_mut(), extra.as_object()) {
            for (k, v) in x {
                e.insert(k.clone(), v.clone());
            }
        }
        e
    }

    fn parse(e: &Value, settings: &SlackSettings) -> Parsed {
        parse_event(e, &me(), settings, &Place::default())
    }

    fn message(parsed: Parsed) -> Received {
        match parsed {
            Parsed::Message(m) => m,
            other => panic!("not a message: {other:?}"),
        }
    }

    #[test]
    fn direct_messages_are_always_addressed() {
        let m = message(parse(
            &event("D1", "U5", "hello", json!({})),
            &SlackSettings::default(),
        ));
        assert!(m.direct && m.inbound.mentioned);
        assert_eq!(m.inbound.room, "D1");
        assert_eq!(m.inbound.sender, "U5");
        assert_eq!(m.inbound.event_id.as_deref(), Some("D1/1700000000.000100"));
        assert!(!m.inbound.meta.group);
    }

    #[test]
    fn channels_need_a_mention_or_a_free_channel() {
        let s = SlackSettings::default();
        assert_eq!(
            parse(&event("C1", "U5", "chatter", json!({})), &s),
            Parsed::Skip("not addressed to the bot")
        );
        let m = message(parse(
            &event("C1", "U5", "<@UBOT>: hi there", json!({})),
            &s,
        ));
        assert_eq!(m.inbound.text, "hi there");
        assert!(m.inbound.mentioned && m.inbound.meta.group);
        let free = SlackSettings {
            free_response_channels: ["C2".to_string()].into(),
            ..Default::default()
        };
        let m = message(parse(&event("C2", "U5", "no mention", json!({})), &free));
        assert!(!m.inbound.mentioned);
        // A thread counts by its channel.
        let reply = event("C2", "U5", "in a thread", json!({"thread_ts": "1699.1"}));
        let m = message(parse(&reply, &free));
        assert_eq!(m.inbound.room, "C2/1699.1");
        assert_eq!(m.inbound.thread.as_deref(), Some("1699.1"));
        assert_eq!(m.inbound.meta.reply_to.as_deref(), Some("1699.1"));
        assert!(
            m.inbound.meta.thread_reply,
            "the thread's start, not a chosen reply"
        );
        let top = message(parse(&event("C2", "U5", "top", json!({})), &free));
        assert!(top.inbound.meta.reply_to.is_none() && !top.inbound.meta.thread_reply);
        // Oscar's own threads need no mention either.
        let own = parse_event(
            &event("C1", "U5", "follow-up", json!({"thread_ts": "1699.1"})),
            &me(),
            &s,
            &Place { own_thread: true },
        );
        assert!(matches!(own, Parsed::Message(_)));
        // Also a thread under one of Oscar's own posts it never noted (a
        // handoff from the terminal, a job's result, after a restart).
        let under_own = event(
            "C1",
            "U5",
            "reply here",
            json!({"thread_ts": "1699.1", "parent_user_id": "UBOT"}),
        );
        assert!(matches!(parse(&under_own, &s), Parsed::Message(_)));
        let under_other = event(
            "C1",
            "U5",
            "chatter",
            json!({"thread_ts": "1699.1", "parent_user_id": "U7"}),
        );
        assert_eq!(
            parse(&under_other, &s),
            Parsed::Skip("not addressed to the bot")
        );
        let ignored = SlackSettings {
            ignored_channels: ["C1".to_string()].into(),
            ..Default::default()
        };
        assert_eq!(
            parse(&event("C1", "U5", "<@UBOT> hi", json!({})), &ignored),
            Parsed::Skip("channel ignored")
        );
        let only = SlackSettings {
            allowed_channels: ["C9".to_string()].into(),
            ..Default::default()
        };
        assert_eq!(
            parse(&event("C1", "U5", "<@UBOT> hi", json!({})), &only),
            Parsed::Skip("channel not allowed")
        );
        // Direct messages are not held to the channel lists.
        assert!(matches!(
            parse(&event("D1", "U5", "hi", json!({})), &only),
            Parsed::Message(_)
        ));
    }

    #[test]
    fn bots_edits_and_notices_are_ignored() {
        let s = SlackSettings::default();
        let cases = [
            event("D1", "U5", "hi", json!({"bot_id": "B2"})),
            event("D1", "UBOT", "my own", json!({})),
            event("D1", "U5", "edited", json!({"subtype": "message_changed"})),
            event(
                "C1",
                "U5",
                "<@UBOT> joined",
                json!({"subtype": "channel_join"}),
            ),
            event("D1", "U5", "", json!({})),
        ];
        for case in cases {
            assert!(matches!(parse(&case, &s), Parsed::Skip(_)), "{case}");
        }
        let broadcast = event(
            "C1",
            "U5",
            "<@UBOT> also",
            json!({"subtype": "thread_broadcast"}),
        );
        assert!(matches!(parse(&broadcast, &s), Parsed::Message(_)));
        let mention = json!({
            "type": "app_mention", "channel": "C1", "user": "U5",
            "text": "<@UBOT> via app_mention", "ts": "1.2",
        });
        let m = message(parse(&mention, &s));
        assert_eq!(m.inbound.text, "via app_mention");
        assert!(!m.direct);
    }

    #[test]
    fn files_ride_along_with_a_voice_clip_first() {
        let files = json!({"subtype": "file_share", "files": [
            {"name": "notes.pdf", "mimetype": "application/pdf", "size": 10,
             "url_private_download": "https://files.slack.com/files-pri/T1-F1/download/notes.pdf"},
            {"name": "clip.webm", "mimetype": "audio/webm", "subtype": "slack_audio", "size": 5,
             "url_private_download": "https://files.slack.com/files-pri/T1-F2/download/clip.webm"},
        ]});
        let m = message(parse(
            &event("D1", "U5", "", files),
            &SlackSettings::default(),
        ));
        let media = m.inbound.media.unwrap();
        assert_eq!(media.kind, MediaKind::Audio);
        assert!(media.voice);
        assert_eq!(m.inbound.meta.more_media.len(), 1);
        assert_eq!(
            m.inbound.meta.more_media[0].name.as_deref(),
            Some("notes.pdf")
        );
    }

    #[test]
    fn a_mention_at_the_top_gets_a_thread_but_not_in_free_channels() {
        let s = SlackSettings {
            free_response_channels: ["CFREE".to_string()].into(),
            ..Default::default()
        };
        let m = message(parse(&event("C1", "U5", "<@UBOT> hi", json!({})), &s));
        assert!(wants_thread(&m, &s));
        let m = message(parse(&event("CFREE", "U5", "hi", json!({})), &s));
        assert!(!wants_thread(&m, &s));
        let m = message(parse(&event("D1", "U5", "hi", json!({})), &s));
        assert!(!wants_thread(&m, &s));
        let m = message(parse(&event("C1", "U5", "<@UBOT> !status", json!({})), &s));
        assert!(!wants_thread(&m, &s), "commands answer in place");
        let off = SlackSettings {
            auto_thread: false,
            ..Default::default()
        };
        let m = message(parse(&event("C1", "U5", "<@UBOT> hi", json!({})), &off));
        assert!(!wants_thread(&m, &off));
    }

    #[test]
    fn button_presses_become_presses_in_the_right_room() {
        let payload = json!({
            "type": "block_actions",
            "user": {"id": "U5"},
            "channel": {"id": "C1"},
            "container": {"type": "message", "message_ts": "1700.2", "thread_ts": "1700.1"},
            "message": {"ts": "1700.2", "text": "Run this?"},
            "actions": [{"action_id": "oscar-0", "value": "aabc123:once"}],
        });
        match parse_interactive(&payload) {
            Parsed::Press(p) => {
                assert_eq!(p.room, "C1/1700.1");
                assert_eq!(p.sender, "U5");
                assert_eq!(p.message, "1700.2");
                assert_eq!(
                    p.pick,
                    Pick::Button {
                        token: "aabc123".into(),
                        option: "once".into()
                    }
                );
            }
            other => panic!("{other:?}"),
        }
        // The start of a thread is not in it.
        let mut top = payload.clone();
        top["container"]["thread_ts"] = "1700.2".into();
        match parse_interactive(&top) {
            Parsed::Press(p) => assert_eq!(p.room, "C1"),
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            parse_interactive(&json!({"type": "view_submission"})),
            Parsed::Skip(_)
        ));
    }

    #[test]
    fn buttons_carry_the_offer_data_and_styles() {
        let offers = Offers {
            token: "a1".into(),
            options: vec![
                oscar_gateway::chat::Offer {
                    id: "once".into(),
                    label: "Allow once".into(),
                    emoji: None,
                    style: OfferStyle::Success,
                },
                oscar_gateway::chat::Offer {
                    id: "deny".into(),
                    label: "Deny".into(),
                    emoji: None,
                    style: OfferStyle::Danger,
                },
            ],
        };
        let b = blocks(&format::to_mrkdwn("**Run** `ls`?"), &offers);
        assert_eq!(b[0]["text"]["text"], "*Run* `ls`?");
        let buttons = b[1]["elements"].as_array().unwrap();
        assert_eq!(buttons[0]["value"], "a1:once");
        assert_eq!(buttons[0]["style"], "primary");
        assert_eq!(buttons[1]["style"], "danger");
        assert_ne!(buttons[0]["action_id"], buttons[1]["action_id"]);
        assert_eq!(section_text(""), " ");
    }

    fn unescaped(pieces: &[String]) -> String {
        pieces
            .iter()
            .map(|p| {
                p.replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&amp;", "&")
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn a_resplit_leaves_no_empty_code_blocks() {
        let text = format!("```\n{}\n```", "&".repeat(5000));
        let out = pieces(&text, CHUNK);
        assert!(out.len() > 1);
        for piece in &out {
            assert!(shows_something(piece), "an empty piece: {piece:?}");
            assert!(units(piece) <= CHUNK);
        }
        assert_eq!(unescaped(&out).matches('&').count(), 5000, "nothing lost");
    }

    #[test]
    fn pieces_that_show_nothing_are_dropped_and_the_rest_kept() {
        assert!(pieces("# \n\n# ", CHUNK).is_empty());
        let out = pieces("aaa\n\n# \n\nbbb", 6);
        assert!(out.iter().all(|p| shows_something(p)), "{out:?}");
        let joined = out.join("\n");
        assert!(joined.contains("aaa") && joined.contains("bbb"), "{out:?}");
    }

    #[test]
    fn sections_keep_a_margin_counted_in_utf16_units() {
        let out = pieces(&"😀 ".repeat(2000), SECTION);
        assert!(out.len() > 1);
        for piece in &out {
            assert!(units(piece) <= SECTION, "{}", units(piece));
        }
        assert_eq!(out.join(" ").matches('😀').count(), 2000);
        let cut = section_text(&"😀".repeat(2000));
        assert!(units(&cut) <= SECTION && cut.ends_with('…'));
    }

    #[test]
    fn rooms_and_ids_take_apart() {
        assert_eq!(split_room("C1"), ("C1", None));
        assert_eq!(split_room("C1/1700.1"), ("C1", Some("1700.1")));
        assert_eq!(locate("C1/1700.1", "1700.5"), ("C1", "1700.5"));
        assert_eq!(locate("C1/1700.1", "C1/1700.3"), ("C1", "1700.3"));
        assert_eq!(reaction_name("⏳"), Some("hourglass_flowing_sand"));
        assert_eq!(reaction_name("✅"), Some("white_check_mark"));
        assert_eq!(reaction_name("🦀"), None);
    }

    #[test]
    fn files_are_fetched_from_slack_only() {
        let t = SlackTransport::new(Arc::new(SlackApi::new(api::DEFAULT_API, "xoxb-test")));
        assert!(t.trusted("https://files.slack.com/files-pri/T1-F1/download/a.png"));
        assert!(!t.trusted("https://evil.example/files.slack.com/a.png"));
        assert!(!t.trusted("http://files.slack.com/a.png"));
        assert!(t.trusted("https://slack.com/api/x") && !t.trusted("http://slack.com/api/x"));
    }

    #[tokio::test]
    async fn a_message_delivered_twice_is_taken_once() {
        let (tx, rx) = tokio::sync::mpsc::channel(8);
        let api = Arc::new(SlackApi::new("http://127.0.0.1:9", "xoxb-test"));
        let platform = SlackPlatform::with_events(api, me(), SlackSettings::default(), rx);
        let message = event("C1", "U5", "<@UBOT> hi", json!({}));
        let mut mention = message.clone();
        mention["type"] = "app_mention".into();
        for e in [message, mention] {
            tx.send(socket::Event::Envelope {
                kind: "events_api".into(),
                payload: json!({ "event": e }),
            })
            .await
            .unwrap();
        }
        let incoming = platform.next(None).await.unwrap();
        assert_eq!(incoming.messages.len(), 1);
        // The mention starts a thread of its own, which Oscar then reads
        // without a mention.
        let m = &incoming.messages[0];
        assert_eq!(m.inbound.room, "C1/1700000000.000100");
        let follow = event(
            "C1",
            "U6",
            "and more",
            json!({"thread_ts": "1700000000.000100", "ts": "1700000001.1"}),
        );
        tx.send(socket::Event::Envelope {
            kind: "events_api".into(),
            payload: json!({ "event": follow }),
        })
        .await
        .unwrap();
        let incoming = platform.next(None).await.unwrap();
        assert_eq!(incoming.messages.len(), 1);
        assert!(!incoming.messages[0].inbound.mentioned);
        tx.send(socket::Event::Fatal("gone".into())).await.unwrap();
        assert!(matches!(
            platform.next(None).await,
            Err(NextError::Fatal(_))
        ));
    }
}

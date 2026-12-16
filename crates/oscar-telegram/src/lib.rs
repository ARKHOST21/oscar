//! Telegram adapter over the Bot API: long polling with `getUpdates` (or a
//! webhook behind a reverse proxy, see [`webhook`]), replies as HTML, live
//! progress by editing one message, inline keyboard buttons for approvals
//! and questions, albums in and out, stickers and shared locations.
//!
//! The token lives in the URL path of every Bot API call, so errors never
//! carry a URL and every error text is scrubbed of the token before it
//! leaves this crate.

#![forbid(unsafe_code)]

pub mod format;
pub mod webhook;

use async_trait::async_trait;
use oscar_core::Secret;
use oscar_gateway::chat::{
    Ack, Incoming, NextError, Offers, Pick, Platform, Press, Received, parse_data,
};
use oscar_gateway::{GatewayError, Inbound, Media, MediaKind, OutboundMedia, Transport};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const PLATFORM: &str = "telegram";
pub const DEFAULT_API: &str = "https://api.telegram.org";
/// What replies are cut to: under Telegram's 4096-character limit, so a
/// piece stays under it once formatted.
pub const CHUNK: usize = 4000;
/// The largest file the public Bot API lets a bot download.
pub const DOWNLOAD_LIMIT: u64 = 20 * 1024 * 1024;
/// The largest file a bot may send.
pub const UPLOAD_LIMIT: u64 = 50 * 1024 * 1024;
/// The largest picture Telegram takes as a photo (bigger ones go as
/// documents).
pub const PHOTO_LIMIT: u64 = 10 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramError {
    Missing(&'static str),
    Http(String),
    Api {
        code: u16,
        description: String,
        retry_after: Option<u64>,
    },
    Decode(String),
}

impl std::fmt::Display for TelegramError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "{name} is not set"),
            Self::Http(e) => write!(f, "telegram: {e}"),
            Self::Api {
                code, description, ..
            } => write!(f, "telegram returned {code}: {description}"),
            Self::Decode(e) => write!(f, "telegram: unexpected response: {e}"),
        }
    }
}

impl std::error::Error for TelegramError {}

impl TelegramError {
    /// The token was refused (revoked, mistyped).
    pub fn is_unauthorized(&self) -> bool {
        matches!(
            self,
            Self::Api {
                code: 401 | 404,
                ..
            }
        )
    }

    fn cannot_parse(&self) -> bool {
        matches!(self, Self::Api { code: 400, description, .. } if description.contains("can't parse"))
    }

    fn not_modified(&self) -> bool {
        matches!(self, Self::Api { code: 400, description, .. } if description.contains("not modified"))
    }
}

fn transport_err(e: TelegramError) -> GatewayError {
    match &e {
        // Network trouble or a server error: worth sending again later.
        TelegramError::Http(_) => GatewayError::Unavailable(e.to_string()),
        TelegramError::Api { code, .. } if *code >= 500 => GatewayError::Unavailable(e.to_string()),
        _ => GatewayError::Transport(e.to_string()),
    }
}

/// The bot's own account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Me {
    pub id: i64,
    /// Without the `@`.
    pub username: String,
    pub name: String,
}

/// `chat_id`, or `chat_id/topic_id` for a forum topic.
pub fn room_for(chat: i64, topic: Option<i64>) -> String {
    match topic {
        Some(topic) => format!("{chat}/{topic}"),
        None => chat.to_string(),
    }
}

/// The chat and forum topic a room stands for.
pub fn split_room(room: &str) -> (&str, Option<i64>) {
    match room.split_once('/') {
        Some((chat, topic)) => (chat, topic.parse().ok()),
        None => (room, None),
    }
}

fn chat_params(room: &str) -> Value {
    let (chat, topic) = split_room(room);
    let chat = chat
        .parse::<i64>()
        .map(Value::from)
        .unwrap_or_else(|_| Value::from(chat));
    let mut params = json!({ "chat_id": chat });
    if let Some(topic) = topic {
        params["message_thread_id"] = topic.into();
    }
    params
}

pub struct TelegramClient {
    base: String,
    token: Secret,
    http: reqwest::Client,
}

impl TelegramClient {
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            token: Secret::new(token.into().trim()),
            http: oscar_net::builder()
                .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
                .build()
                .unwrap_or_default(),
        }
    }

    /// `TELEGRAM_BOT_TOKEN`, `TELEGRAM_API_URL` for a local Bot API server
    /// (default: the public one) and `TELEGRAM_PROXY`, through `get`.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, TelegramError> {
        let token =
            get("TELEGRAM_BOT_TOKEN").ok_or(TelegramError::Missing("TELEGRAM_BOT_TOKEN"))?;
        let base = get("TELEGRAM_API_URL").unwrap_or_else(|| DEFAULT_API.to_string());
        let client = Self::new(base, token);
        match get("TELEGRAM_PROXY") {
            Some(proxy) => client.with_proxy(&proxy),
            None => Ok(client),
        }
    }

    /// Every Bot API call through `proxy` (`http://`, `https://`,
    /// `socks5://` or `socks5h://`, credentials allowed). The URL never
    /// shows up in an error.
    pub fn with_proxy(mut self, proxy: &str) -> Result<Self, TelegramError> {
        oscar_gateway::check_proxy_url(proxy)
            .map_err(|why| TelegramError::Http(format!("TELEGRAM_PROXY: {why}")))?;
        let proxy = reqwest::Proxy::all(proxy.trim())
            .map_err(|_| TelegramError::Http("TELEGRAM_PROXY is not a usable proxy URL".into()))?;
        self.http = oscar_net::builder()
            .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
            .proxy(proxy)
            .build()
            .map_err(|_| TelegramError::Http("TELEGRAM_PROXY could not be set up".into()))?;
        Ok(self)
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    /// `text` without the token, then with key-shaped strings redacted.
    fn scrub(&self, text: &str) -> String {
        let token = self.token.expose();
        let text = if token.is_empty() {
            text.to_string()
        } else {
            text.replace(token, "<token>")
        };
        oscar_core::redact(&text)
    }

    fn http_err(&self, e: reqwest::Error) -> TelegramError {
        TelegramError::Http(self.scrub(&e.without_url().to_string()))
    }

    pub async fn call(&self, method: &str, params: &Value) -> Result<Value, TelegramError> {
        self.call_with(method, params, Duration::from_secs(30))
            .await
    }

    /// One Bot API call. Flood control (429) is waited out as Telegram asks,
    /// up to three times.
    async fn call_with(
        &self,
        method: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<Value, TelegramError> {
        let url = format!("{}/bot{}/{method}", self.base, self.token.expose());
        self.send_with(|| Ok(self.http.post(&url).json(params).timeout(timeout)))
            .await
    }

    /// Upload `bytes` as the `field` of `method` (`sendPhoto` / `photo`,
    /// `sendDocument` / `document`, ...) into `room`; returns the message id.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_file(
        &self,
        room: &str,
        method: &str,
        field: &str,
        name: &str,
        mime: &str,
        bytes: &[u8],
        caption: Option<&str>,
    ) -> Result<i64, TelegramError> {
        let url = format!("{}/bot{}/{method}", self.base, self.token.expose());
        let (chat, topic) = split_room(room);
        let sent = self
            .send_with(|| {
                let part = reqwest::multipart::Part::bytes(bytes.to_vec())
                    .file_name(name.to_string())
                    .mime_str(mime)
                    .map_err(|e| TelegramError::Decode(format!("file type {mime}: {e}")))?;
                let mut form = reqwest::multipart::Form::new()
                    .text("chat_id", chat.to_string())
                    .part(field.to_string(), part);
                if let Some(topic) = topic {
                    form = form.text("message_thread_id", topic.to_string());
                }
                if let Some(caption) = caption {
                    form = form.text("caption", caption.chars().take(1000).collect::<String>());
                }
                Ok(self
                    .http
                    .post(&url)
                    .multipart(form)
                    .timeout(Duration::from_secs(180)))
            })
            .await?;
        sent["message_id"]
            .as_i64()
            .ok_or_else(|| TelegramError::Decode(format!("{method} has no message_id")))
    }

    /// Several pictures and videos as one album (`sendMediaGroup`, 2 to 10
    /// items): `(type, name, mime, bytes)` with type `photo` or `video`.
    /// Returns the message ids, in order.
    pub async fn send_media_group(
        &self,
        room: &str,
        items: &[(&str, &str, &str, &[u8])],
    ) -> Result<Vec<i64>, TelegramError> {
        let url = format!("{}/bot{}/sendMediaGroup", self.base, self.token.expose());
        let (chat, topic) = split_room(room);
        let media: Vec<Value> = items
            .iter()
            .enumerate()
            .map(|(i, (kind, ..))| json!({ "type": kind, "media": format!("attach://file{i}") }))
            .collect();
        let sent = self
            .send_with(|| {
                let mut form = reqwest::multipart::Form::new()
                    .text("chat_id", chat.to_string())
                    .text("media", Value::Array(media.clone()).to_string());
                if let Some(topic) = topic {
                    form = form.text("message_thread_id", topic.to_string());
                }
                for (i, (_, name, mime, bytes)) in items.iter().enumerate() {
                    let part = reqwest::multipart::Part::bytes(bytes.to_vec())
                        .file_name(name.to_string())
                        .mime_str(mime)
                        .map_err(|e| TelegramError::Decode(format!("file type {mime}: {e}")))?;
                    form = form.part(format!("file{i}"), part);
                }
                Ok(self
                    .http
                    .post(&url)
                    .multipart(form)
                    .timeout(Duration::from_secs(300)))
            })
            .await?;
        sent.as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|m| m["message_id"].as_i64())
                    .collect()
            })
            .ok_or_else(|| TelegramError::Decode("sendMediaGroup did not return a list".into()))
    }

    /// Send what `build` makes, waiting out flood control (429) as Telegram
    /// asks, up to three times. `build` is called for every attempt.
    async fn send_with(
        &self,
        build: impl Fn() -> Result<reqwest::RequestBuilder, TelegramError>,
    ) -> Result<Value, TelegramError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let response = build()?.send().await.map_err(|e| self.http_err(e))?;
            let status = response.status().as_u16();
            let text = response.text().await.map_err(|e| self.http_err(e))?;
            let body: Value = match serde_json::from_str(&text) {
                Ok(body) => body,
                // A server error without Telegram's answer (a proxy's
                // "502 Bad Gateway" page): the same error as one it
                // answers itself, worth sending again later.
                Err(_) if status >= 500 => {
                    return Err(TelegramError::Api {
                        code: status,
                        description: self.scrub(&oscar_gateway::error_body(&text, 200)),
                        retry_after: None,
                    });
                }
                Err(_) => {
                    return Err(TelegramError::Decode(format!(
                        "HTTP {status}: {}",
                        self.scrub(&oscar_gateway::error_body(&text, 200))
                    )));
                }
            };
            if body["ok"].as_bool() == Some(true) {
                return Ok(body["result"].clone());
            }
            let code = body["error_code"]
                .as_u64()
                .map(|c| c as u16)
                .unwrap_or(status);
            let retry_after = body["parameters"]["retry_after"].as_u64();
            if code == 429 && attempt < 4 {
                tokio::time::sleep(Duration::from_secs(retry_after.unwrap_or(1).clamp(1, 60)))
                    .await;
                continue;
            }
            return Err(TelegramError::Api {
                code,
                description: self.scrub(body["description"].as_str().unwrap_or("no description")),
                retry_after,
            });
        }
    }

    pub async fn get_me(&self) -> Result<Me, TelegramError> {
        let me = self.call("getMe", &json!({})).await?;
        Ok(Me {
            id: me["id"]
                .as_i64()
                .ok_or_else(|| TelegramError::Decode("getMe has no id".into()))?,
            username: me["username"].as_str().unwrap_or_default().to_string(),
            name: me["first_name"].as_str().unwrap_or_default().to_string(),
        })
    }

    /// Updates from `offset` on, waiting up to `timeout` seconds for one.
    /// Passing an offset confirms everything before it.
    pub async fn get_updates(
        &self,
        offset: Option<i64>,
        timeout: u64,
    ) -> Result<Vec<Value>, TelegramError> {
        let mut params = json!({
            "timeout": timeout,
            "allowed_updates": ["message", "callback_query"],
        });
        if let Some(offset) = offset {
            params["offset"] = offset.into();
        }
        let result = self
            .call_with("getUpdates", &params, Duration::from_secs(timeout + 15))
            .await?;
        result
            .as_array()
            .cloned()
            .ok_or_else(|| TelegramError::Decode("getUpdates did not return a list".into()))
    }

    /// Send one message; `html` selects `parse_mode: HTML`. Returns its id.
    pub async fn send_text(
        &self,
        room: &str,
        text: &str,
        html: bool,
        markup: Option<&Value>,
        silent: bool,
    ) -> Result<i64, TelegramError> {
        let mut params = chat_params(room);
        params["text"] = text.into();
        if html {
            params["parse_mode"] = "HTML".into();
        }
        if let Some(markup) = markup {
            params["reply_markup"] = markup.clone();
        }
        if silent {
            params["disable_notification"] = true.into();
        }
        // No link previews: Telegram would fetch a URL the model wrote with
        // nobody clicking it (a page can carry data away in its address).
        params["link_preview_options"] = no_preview();
        let sent = self.call("sendMessage", &params).await?;
        sent["message_id"]
            .as_i64()
            .ok_or_else(|| TelegramError::Decode("sendMessage has no message_id".into()))
    }

    /// Rename the topic `room` (`chat/topic`) to `name` (`editForumTopic`).
    pub async fn edit_topic(&self, room: &str, name: &str) -> Result<(), TelegramError> {
        let mut params = chat_params(room);
        let name: String = name.chars().take(128).collect();
        if name.trim().is_empty() || params.get("message_thread_id").is_none() {
            return Ok(());
        }
        params["name"] = name.into();
        self.call("editForumTopic", &params).await.map(|_| ())
    }

    /// A new forum topic named `name` in the supergroup `chat`, or a topic
    /// in a private chat with the bot where the user turned topics on
    /// (`createForumTopic`); returns its `message_thread_id`.
    pub async fn create_topic(&self, chat: &str, name: &str) -> Result<i64, TelegramError> {
        let mut params = chat_params(chat);
        if let Some(map) = params.as_object_mut() {
            map.remove("message_thread_id");
        }
        // Telegram takes 1-128 characters.
        let name: String = name.chars().take(128).collect();
        params["name"] = if name.trim().is_empty() {
            "Oscar".into()
        } else {
            name.into()
        };
        let created = self.call("createForumTopic", &params).await?;
        created["message_thread_id"].as_i64().ok_or_else(|| {
            TelegramError::Decode("createForumTopic has no message_thread_id".into())
        })
    }

    pub async fn edit_text(
        &self,
        room: &str,
        message: i64,
        text: &str,
        html: bool,
    ) -> Result<(), TelegramError> {
        let mut params = chat_params(room);
        if let Some(map) = params.as_object_mut() {
            map.remove("message_thread_id");
        }
        params["message_id"] = message.into();
        params["text"] = text.into();
        if html {
            params["parse_mode"] = "HTML".into();
        }
        params["link_preview_options"] = no_preview();
        self.call("editMessageText", &params).await.map(|_| ())
    }

    pub async fn chat_action(&self, room: &str, action: &str) -> Result<(), TelegramError> {
        let mut params = chat_params(room);
        params["action"] = action.into();
        self.call("sendChatAction", &params).await.map(|_| ())
    }

    /// Set the bot's reaction on a message (replacing any it had); `None`
    /// clears it.
    pub async fn set_reaction(
        &self,
        room: &str,
        message_id: i64,
        emoji: Option<&str>,
    ) -> Result<(), TelegramError> {
        let mut params = chat_params(room);
        if let Some(obj) = params.as_object_mut() {
            obj.remove("message_thread_id");
        }
        params["message_id"] = message_id.into();
        params["reaction"] = match emoji {
            Some(e) => json!([{ "type": "emoji", "emoji": e }]),
            None => json!([]),
        };
        self.call("setMessageReaction", &params).await.map(|_| ())
    }

    /// Delete one of the bot's messages.
    pub async fn delete_message(&self, room: &str, message: i64) -> Result<(), TelegramError> {
        let mut params = chat_params(room);
        if let Some(obj) = params.as_object_mut() {
            obj.remove("message_thread_id");
        }
        params["message_id"] = message.into();
        self.call("deleteMessage", &params).await.map(|_| ())
    }

    pub async fn answer_callback(&self, id: &str, text: Option<&str>) -> Result<(), TelegramError> {
        let mut params = json!({ "callback_query_id": id });
        if let Some(text) = text {
            params["text"] = text.chars().take(190).collect::<String>().into();
        }
        self.call("answerCallbackQuery", &params).await.map(|_| ())
    }

    /// Publish the command menu (the `/` button in clients).
    pub async fn set_commands(&self, commands: &[(&str, &str)]) -> Result<(), TelegramError> {
        let list: Vec<Value> = commands
            .iter()
            .map(|(name, description)| json!({ "command": name, "description": description }))
            .collect();
        self.call("setMyCommands", &json!({ "commands": list }))
            .await
            .map(|_| ())
    }

    /// Remove a webhook if one is set: `getUpdates` refuses to run while a
    /// webhook is active. Returns whether one was removed.
    pub async fn drop_webhook(&self) -> Result<bool, TelegramError> {
        let info = self.call("getWebhookInfo", &json!({})).await?;
        if info["url"].as_str().unwrap_or("").is_empty() {
            return Ok(false);
        }
        self.call("deleteWebhook", &json!({ "drop_pending_updates": false }))
            .await?;
        Ok(true)
    }

    /// The bytes of a file by `file_id`, refusing anything over `limit`.
    pub async fn download(&self, file_id: &str, limit: u64) -> Result<Vec<u8>, TelegramError> {
        let file = self.call("getFile", &json!({ "file_id": file_id })).await?;
        if file["file_size"].as_u64().is_some_and(|size| size > limit) {
            return Err(TelegramError::Decode(format!(
                "the file is larger than {limit} bytes"
            )));
        }
        let path = file["file_path"]
            .as_str()
            .ok_or_else(|| TelegramError::Decode("getFile has no file_path".into()))?;
        let url = format!("{}/file/bot{}/{path}", self.base, self.token.expose());
        let mut response = self
            .http
            .get(&url)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| self.http_err(e))?;
        if !response.status().is_success() {
            return Err(TelegramError::Api {
                code: response.status().as_u16(),
                description: "file download failed".into(),
                retry_after: None,
            });
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| self.http_err(e))? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > limit {
                return Err(TelegramError::Decode(format!(
                    "the file is larger than {limit} bytes"
                )));
            }
        }
        Ok(bytes)
    }
}

/// `link_preview_options` that turn link previews off: every message and
/// edit the bot sends carries it.
fn no_preview() -> Value {
    json!({ "is_disabled": true })
}

/// Telegram as a gateway transport: Markdown replies as HTML (plain text if
/// Telegram refuses the markup), split at [`CHUNK`]; status, notices and
/// prompts are sent silently.
pub struct TelegramTransport {
    client: Arc<TelegramClient>,
    /// The largest file fetched for the handler.
    download_limit: u64,
}

impl TelegramTransport {
    pub fn new(client: Arc<TelegramClient>) -> Self {
        Self {
            client,
            download_limit: DOWNLOAD_LIMIT,
        }
    }

    /// Fetch files up to `limit` bytes. The public Bot API serves at most
    /// [`DOWNLOAD_LIMIT`]; a local Bot API server serves more.
    pub fn with_download_limit(mut self, limit: u64) -> Self {
        self.download_limit = limit;
        self
    }

    /// Send `text` as one or more messages; the last one carries `markup`.
    async fn deliver(
        &self,
        room: &str,
        text: &str,
        markup: Option<&Value>,
        silent: bool,
    ) -> Result<Vec<i64>, GatewayError> {
        let pieces: Vec<String> = oscar_gateway::chunk(text, CHUNK)
            .into_iter()
            .filter(|p| !p.trim().is_empty())
            .collect();
        let mut ids = Vec::with_capacity(pieces.len());
        for (i, piece) in pieces.iter().enumerate() {
            let markup = markup.filter(|_| i + 1 == pieces.len());
            let html = format::html(piece);
            let id = match self
                .client
                .send_text(room, &html, true, markup, silent)
                .await
            {
                Ok(id) => id,
                // The same words without formatting rather than nothing.
                Err(e) if e.cannot_parse() => self
                    .client
                    .send_text(room, piece, false, markup, silent)
                    .await
                    .map_err(transport_err)?,
                Err(e) => return Err(transport_err(e)),
            };
            ids.push(id);
        }
        Ok(ids)
    }
}

fn first(ids: &[i64]) -> String {
    ids.first().map(i64::to_string).unwrap_or_default()
}

#[async_trait]
impl Transport for TelegramTransport {
    async fn send(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        Ok(first(&self.deliver(room, text, None, false).await?))
    }

    /// A forum topic in a group (its id is negative), or a topic in a
    /// private chat where the user turned topics on; a topic has none.
    async fn open_thread(
        &self,
        room: &str,
        title: &str,
        opening: &str,
    ) -> Result<Option<String>, GatewayError> {
        let (chat, topic) = split_room(room);
        if topic.is_some() {
            return Ok(None);
        }
        let id = match self.client.create_topic(chat, title).await {
            Ok(id) => id,
            // A private chat without topics: the conversation stays here.
            Err(_) if !chat.starts_with('-') => return Ok(None),
            Err(e) => return Err(transport_err(e)),
        };
        let thread = room_for(chat.parse().unwrap_or_default(), Some(id));
        self.deliver(&thread, opening, None, false).await?;
        Ok(Some(thread))
    }

    async fn notice(&self, room: &str, text: &str) -> Result<(), GatewayError> {
        self.deliver(room, text, None, true).await.map(|_| ())
    }

    /// A topic of a private chat takes its conversation's title (a group's
    /// topics keep the names people gave them).
    async fn rename_thread(&self, room: &str, title: &str) -> Result<bool, GatewayError> {
        let (chat, topic) = split_room(room);
        if topic.is_none() || chat.starts_with('-') {
            return Ok(false);
        }
        self.client
            .edit_topic(room, title)
            .await
            .map(|()| true)
            .map_err(transport_err)
    }

    fn can_edit(&self) -> bool {
        true
    }

    /// Telegram takes about one edit a second in a chat; flood control
    /// (429) is waited out by the client.
    fn stream_every(&self) -> Duration {
        Duration::from_millis(1_500)
    }

    async fn status(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        Ok(first(&self.deliver(room, text, None, true).await?))
    }

    async fn edit(&self, room: &str, event_id: &str, text: &str) -> Result<(), GatewayError> {
        let id: i64 = event_id
            .parse()
            .map_err(|_| GatewayError::Transport(format!("not a message id: {event_id}")))?;
        let mut piece: String = text.chars().take(CHUNK).collect();
        if piece.len() < text.len() {
            piece.push('…');
        }
        let result = match self
            .client
            .edit_text(room, id, &format::html(&piece), true)
            .await
        {
            Err(e) if e.cannot_parse() => self.client.edit_text(room, id, &piece, false).await,
            other => other,
        };
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.not_modified() => Ok(()),
            Err(e) => Err(transport_err(e)),
        }
    }

    fn command_prefix(&self) -> &'static str {
        "/"
    }

    fn has_buttons(&self) -> bool {
        true
    }

    /// One button per row: labels stay readable on a phone.
    async fn send_choices(
        &self,
        room: &str,
        text: &str,
        offers: &Offers,
    ) -> Result<String, GatewayError> {
        let rows: Vec<Value> = offers
            .options
            .iter()
            .map(|offer| json!([{ "text": offer.label, "callback_data": offers.data(offer) }]))
            .collect();
        let markup = json!({ "inline_keyboard": rows });
        let ids = self.deliver(room, text, Some(&markup), true).await?;
        // The message carrying the buttons is the one a press names.
        Ok(ids.last().map(i64::to_string).unwrap_or_default())
    }

    /// A prompt nobody answered: the buttons go and the note is added
    /// under the text of the message that carried them (the last piece
    /// when the prompt was split), as after a press. When the text cannot
    /// be edited, the buttons alone are removed.
    async fn close_choices(
        &self,
        room: &str,
        event_id: &str,
        text: &str,
        note: &str,
    ) -> Result<(), GatewayError> {
        let id: i64 = event_id
            .parse()
            .map_err(|_| GatewayError::Transport(format!("not a message id: {event_id}")))?;
        let piece = oscar_gateway::chunk(text, CHUNK)
            .into_iter()
            .rfind(|p| !p.trim().is_empty())
            .unwrap_or_default();
        // Room for the note: it is the part that must not be cut.
        let keep = CHUNK.saturating_sub(note.chars().count() + 2);
        let shown: String = piece.chars().take(keep).collect();
        // An edit without a keyboard removes the one the message had.
        if self
            .edit(room, event_id, &format!("{shown}\n\n{note}"))
            .await
            .is_ok()
        {
            return Ok(());
        }
        let mut params = chat_params(room);
        if let Some(map) = params.as_object_mut() {
            map.remove("message_thread_id");
        }
        params["message_id"] = id.into();
        params["reply_markup"] = json!({ "inline_keyboard": [] });
        self.client
            .call("editMessageReplyMarkup", &params)
            .await
            .map(|_| ())
            .map_err(transport_err)
    }

    async fn typing(&self, room: &str) -> Result<(), GatewayError> {
        self.client
            .chat_action(room, "typing")
            .await
            .map_err(transport_err)
    }

    /// 👀 while the turn runs. Telegram allows only a fixed set of reaction
    /// emoji, so the outcome is 👍 / 👎 rather than ✅ / ❌.
    async fn mark_working(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        let Some(message) = message_id_of(event_id) else {
            return Ok(());
        };
        self.client
            .set_reaction(room, message, Some("👀"))
            .await
            .map_err(transport_err)
    }

    async fn mark_done(
        &self,
        room: &str,
        event_id: &str,
        outcome: oscar_gateway::TurnOutcome,
    ) -> Result<(), GatewayError> {
        let Some(message) = message_id_of(event_id) else {
            return Ok(());
        };
        let emoji = match outcome {
            oscar_gateway::TurnOutcome::Done => Some("👍"),
            oscar_gateway::TurnOutcome::Failed => Some("👎"),
            oscar_gateway::TurnOutcome::Cancelled => None,
        };
        self.client
            .set_reaction(room, message, emoji)
            .await
            .map_err(transport_err)
    }

    /// Remove one of the bot's messages (the activity message, with
    /// `cleanup_progress`).
    async fn delete(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        let id: i64 = event_id
            .parse()
            .map_err(|_| GatewayError::Transport(format!("not a message id: {event_id}")))?;
        self.client
            .delete_message(room, id)
            .await
            .map_err(transport_err)
    }

    fn download_limit(&self) -> Option<u64> {
        Some(self.download_limit)
    }

    /// A picture as a photo (a document when Telegram will not take it as
    /// one: too big, odd dimensions, a type photos cannot be), a GIF as an
    /// animation, an MP4 as a video, Ogg audio as a voice note, MP3/M4A as
    /// audio, anything else as a document.
    async fn send_media(&self, room: &str, out: &OutboundMedia) -> Result<String, GatewayError> {
        let size = out.bytes.len() as u64;
        if size > UPLOAD_LIMIT {
            return Err(GatewayError::Transport(format!(
                "the file is larger than {} MB, the most a bot may send on Telegram",
                UPLOAD_LIMIT / (1024 * 1024)
            )));
        }
        let (method, field) = media_method(out);
        let send = |method: &'static str, field: &'static str| {
            self.client
                .send_file(room, method, field, &out.name, &out.mime, &out.bytes, None)
        };
        let sent = match send(method, field).await {
            // Photos, videos and animations have size and shape rules; the
            // same file as a document always goes.
            Err(TelegramError::Api { code: 400, .. })
                if matches!(method, "sendPhoto" | "sendVideo" | "sendAnimation") =>
            {
                send("sendDocument", "document").await
            }
            other => other,
        };
        sent.map(|id| id.to_string()).map_err(transport_err)
    }

    /// Two to ten photos and MP4 videos as one album; anything else, or an
    /// album Telegram refuses, one by one.
    async fn send_album(
        &self,
        room: &str,
        items: &[OutboundMedia],
    ) -> Vec<Result<String, GatewayError>> {
        let kinds: Vec<Option<&str>> = items.iter().map(album_kind).collect();
        if (2..=10).contains(&items.len()) && kinds.iter().all(Option::is_some) {
            let parts: Vec<(&str, &str, &str, &[u8])> = items
                .iter()
                .zip(&kinds)
                .map(|(m, k)| {
                    (
                        k.unwrap_or("photo"),
                        m.name.as_str(),
                        m.mime.as_str(),
                        m.bytes.as_slice(),
                    )
                })
                .collect();
            match self.client.send_media_group(room, &parts).await {
                Ok(ids) => {
                    return items
                        .iter()
                        .enumerate()
                        .map(|(i, _)| {
                            Ok(ids
                                .get(i)
                                .or(ids.last())
                                .map(i64::to_string)
                                .unwrap_or_default())
                        })
                        .collect();
                }
                // Size and shape rules: the items one by one still go.
                Err(TelegramError::Api { code: 400, .. }) => {}
                Err(e) => {
                    let why = e.to_string();
                    return items
                        .iter()
                        .map(|_| Err(GatewayError::Transport(why.clone())))
                        .collect();
                }
            }
        }
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            out.push(self.send_media(room, item).await);
        }
        out
    }

    /// `getFile`, then the file itself, within the download limit.
    async fn fetch_media(&self, media: &Media) -> Result<Vec<u8>, GatewayError> {
        let limit = self.download_limit;
        if media.size.is_some_and(|size| size > limit) {
            return Err(too_large(limit));
        }
        self.client
            .download(&media.url, limit)
            .await
            .map_err(|e| match e {
                TelegramError::Decode(why) if why.contains("larger than") => too_large(limit),
                other => transport_err(other),
            })
    }
}

/// The Bot API method and field for a file. The kind and type were decided
/// from the bytes by the gateway.
fn media_method(out: &OutboundMedia) -> (&'static str, &'static str) {
    let size = out.bytes.len() as u64;
    match out.kind {
        MediaKind::Image
            if size <= PHOTO_LIMIT
                && matches!(out.mime.as_str(), "image/png" | "image/jpeg" | "image/webp") =>
        {
            ("sendPhoto", "photo")
        }
        MediaKind::Image if out.mime == "image/gif" => ("sendAnimation", "animation"),
        MediaKind::Video if out.mime == "video/mp4" => ("sendVideo", "video"),
        MediaKind::Audio if out.voice => ("sendVoice", "voice"),
        MediaKind::Audio if matches!(out.mime.as_str(), "audio/mpeg" | "audio/mp4") => {
            ("sendAudio", "audio")
        }
        _ => ("sendDocument", "document"),
    }
}

/// How an item goes in an album: a photo (what `sendPhoto` takes) or an
/// MP4 video; `None` for anything an album cannot hold.
fn album_kind(out: &OutboundMedia) -> Option<&'static str> {
    match media_method(out).0 {
        "sendPhoto" => Some("photo"),
        "sendVideo" => Some("video"),
        _ => None,
    }
}

fn too_large(limit: u64) -> GatewayError {
    GatewayError::Transport(format!(
        "the file is larger than {} MB, the most Telegram lets a bot download",
        limit.div_ceil(1024 * 1024)
    ))
}

/// The message id in an inbound event id (`<chat>:<message>`).
fn message_id_of(event_id: &str) -> Option<i64> {
    event_id.rsplit_once(':').and_then(|(_, m)| m.parse().ok())
}

/// Who may talk to the bot where, beyond the allowed-users list (which the
/// gateway checks).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TelegramSettings {
    /// Allowed users listed by `@username` (lower case, without `@`). Such a
    /// user is identified as `@username`; everyone else by numeric id.
    pub usernames: BTreeSet<String>,
    /// In groups, answer only when addressed (a mention, a reply to the bot,
    /// a command). Default on.
    pub require_mention: bool,
    /// Group chats (ids) where every message is addressed to the bot.
    pub free_response_chats: BTreeSet<String>,
    /// When set, the only group chats (ids) the bot answers in. Private
    /// chats are not affected.
    pub allowed_chats: BTreeSet<String>,
    /// Seconds each `getUpdates` waits for something to arrive.
    pub poll_timeout: u64,
    /// Wake words: a group message matching one of these (regular
    /// expressions, case-insensitive) is addressed to the bot
    /// (`TELEGRAM_MENTION_PATTERNS`).
    pub mention_patterns: Patterns,
    /// Forum topics (`chat/topic`): when set, the only topics answered in.
    pub allowed_topics: BTreeSet<String>,
    /// Forum topics never answered in.
    pub ignored_topics: BTreeSet<String>,
    /// Forum topics where every message is addressed to the bot.
    pub free_response_topics: BTreeSet<String>,
    /// Messages from other bots: off (default), only those that mention
    /// the bot, or all (`TELEGRAM_ALLOW_BOTS`).
    pub allow_bots: AllowBots,
    /// Per-room `mention` switches.
    pub rules: oscar_gateway::RoomRules,
    /// Observe mode (`telegram_observe_groups`): group messages not
    /// addressed to the bot, in chats it may answer in, are passed on as
    /// [`Incoming::observed`] (kept by the gateway in memory only).
    pub observe: bool,
}

/// Which messages from other bots are read (`<platform>_allow_bots`); a
/// bot must still be an allowed user, and the gateway's bot-loop guard
/// stops two bots answering each other forever.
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

/// Wake-word patterns, compiled once.
#[derive(Debug, Clone, Default)]
pub struct Patterns(Vec<regex::Regex>);

impl Patterns {
    /// Comma-separated patterns; one that does not compile is reported in
    /// the error and nothing is kept.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let mut out = Vec::new();
        for pattern in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            out.push(
                regex::RegexBuilder::new(pattern)
                    .case_insensitive(true)
                    .size_limit(1 << 20)
                    .build()
                    .map_err(|e| format!("mention pattern {pattern:?}: {e}"))?,
            );
        }
        Ok(Self(out))
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn matches(&self, text: &str) -> bool {
        self.0.iter().any(|p| p.is_match(text))
    }
}

impl PartialEq for Patterns {
    fn eq(&self, other: &Self) -> bool {
        self.0.len() == other.0.len()
            && self
                .0
                .iter()
                .zip(&other.0)
                .all(|(a, b)| a.as_str() == b.as_str())
    }
}

impl Eq for Patterns {}

/// What an update became. Short-lived (one per update), so the size of the
/// message variant does not matter.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)]
pub enum Parsed {
    Message(Received),
    Press(Press),
    /// A group message not addressed to the bot, in observe mode.
    Observed(Received),
    Skip(&'static str),
}

/// How a user is named to the gateway: `@username` when that name is on the
/// allowed list, otherwise the numeric id. Messages and button presses use
/// the same rule, so an approval is checked exactly like a message.
pub fn identity(user: &Value, settings: &TelegramSettings) -> String {
    if let Some(name) = user["username"].as_str() {
        let name = name.to_ascii_lowercase();
        if settings.usernames.contains(&name) {
            return format!("@{name}");
        }
    }
    user["id"]
        .as_i64()
        .map(|id| id.to_string())
        .unwrap_or_default()
}

fn room_of(message: &Value) -> Option<String> {
    let chat = message.get("chat")?;
    let id = chat.get("id")?.as_i64()?;
    // A forum group's topics, and the topics of a private chat with the
    // bot (where the user turned them on): each a conversation of its own.
    let topic = (chat["is_forum"].as_bool() == Some(true)
        || chat["type"].as_str() == Some("private"))
        && message["is_topic_message"].as_bool() == Some(true);
    let thread = if topic {
        message["message_thread_id"].as_i64()
    } else {
        None
    };
    Some(room_for(id, thread))
}

/// An entity's text. Telegram counts offsets in UTF-16 code units.
fn entity_text(text: &str, entity: &Value) -> String {
    let (Some(offset), Some(length)) = (entity["offset"].as_u64(), entity["length"].as_u64())
    else {
        return String::new();
    };
    let units: Vec<u16> = text.encode_utf16().collect();
    let (start, end) = (offset as usize, (offset + length) as usize);
    if end > units.len() || start >= end {
        return String::new();
    }
    String::from_utf16_lossy(&units[start..end])
}

fn handle_at(text: &str, handle: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let mut from = 0;
    while let Some(pos) = lower[from..].find(handle) {
        let start = from + pos;
        let end = start + handle.len();
        let before = lower[..start].chars().next_back();
        let after = lower[end..].chars().next();
        let word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
        if !word(before) && before != Some('/') && !word(after) {
            return true;
        }
        from = end;
    }
    false
}

/// Whether the text names the bot: an `@username` mention, a mention by id
/// (users without a username), or `/command@username`. Entities are
/// authoritative; plain text is searched only when there are none.
fn mentions_bot(text: &str, entities: &[Value], me: &Me) -> bool {
    if me.username.is_empty() {
        return entities
            .iter()
            .any(|e| e["type"] == "text_mention" && e["user"]["id"].as_i64() == Some(me.id));
    }
    let handle = format!("@{}", me.username.to_ascii_lowercase());
    for entity in entities {
        match entity["type"].as_str() {
            Some("mention") if entity_text(text, entity).to_ascii_lowercase() == handle => {
                return true;
            }
            Some("text_mention") if entity["user"]["id"].as_i64() == Some(me.id) => return true,
            Some("bot_command")
                if entity_text(text, entity)
                    .to_ascii_lowercase()
                    .ends_with(&handle) =>
            {
                return true;
            }
            _ => {}
        }
    }
    entities.is_empty() && handle_at(text, &handle)
}

/// A reply to one of the bot's messages. In a forum topic every message
/// "replies" to the topic's first message, which does not count.
fn replies_to_bot(message: &Value, me: &Me) -> bool {
    let Some(reply) = message.get("reply_to_message") else {
        return false;
    };
    if reply.get("forum_topic_created").is_some()
        && message["message_thread_id"].as_i64() == reply["message_id"].as_i64()
    {
        return false;
    }
    reply["from"]["id"].as_i64() == Some(me.id)
}

/// The text as the gateway sees it: `/cmd@bot` becomes `/cmd`, the bot's
/// `@username` is removed, and `/start` (sent when a chat with the bot is
/// opened) asks for the help text.
fn clean_text(raw: &str, me: &Me) -> String {
    let mut text = raw.trim().to_string();
    if text.starts_with('/') {
        let end = text.find(char::is_whitespace).unwrap_or(text.len());
        if let Some(at) = text[..end].find('@') {
            text.replace_range(at..end, "");
        }
    }
    if !me.username.is_empty() {
        let handle = format!("@{}", me.username.to_ascii_lowercase());
        loop {
            let lower = text.to_ascii_lowercase();
            let Some(pos) = lower.find(&handle) else {
                break;
            };
            text.replace_range(pos..pos + handle.len(), "");
        }
    }
    let text = text
        .trim()
        .trim_start_matches([',', ':'])
        .trim()
        .to_string();
    let first = text.split_whitespace().next().unwrap_or("");
    if first.eq_ignore_ascii_case("/start") {
        return "/help".into();
    }
    text
}

/// The picture, voice note or file a message carries (Telegram sends one
/// per message; an album is several messages, folded by the platform). Kind
/// and type are what Telegram says; the handler checks the bytes. A static
/// sticker is a picture; an animated or video sticker has no media (its
/// note says which emoji it was).
fn media_of(message: &Value) -> Option<Media> {
    let file = |value: &Value, kind: MediaKind, mime: Option<&str>, voice: bool| {
        Some(Media {
            kind,
            url: value["file_id"].as_str()?.to_string(),
            mime: value["mime_type"].as_str().or(mime).map(str::to_string),
            name: value["file_name"].as_str().map(str::to_string),
            size: value["file_size"].as_u64(),
            duration_ms: value["duration"].as_u64().map(|s| s * 1000),
            voice,
            encryption: None,
        })
    };
    if let Some(v) = message.get("voice") {
        return file(v, MediaKind::Audio, Some("audio/ogg"), true);
    }
    if let Some(v) = message.get("audio") {
        return file(v, MediaKind::Audio, None, false);
    }
    // Photos come in several sizes, smallest first.
    if let Some(largest) = message["photo"].as_array().and_then(|sizes| sizes.last()) {
        return file(largest, MediaKind::Image, Some("image/jpeg"), false);
    }
    if let Some(sticker) = message.get("sticker") {
        let moving = sticker["is_animated"].as_bool() == Some(true)
            || sticker["is_video"].as_bool() == Some(true);
        return if moving {
            None
        } else {
            file(sticker, MediaKind::Image, Some("image/webp"), false)
        };
    }
    if let Some(doc) = message.get("document")
        && message.get("animation").is_none()
    {
        let declared = doc["mime_type"].as_str().unwrap_or("");
        let kind = if declared.starts_with("image/") {
            MediaKind::Image
        } else if declared.starts_with("audio/") {
            MediaKind::Audio
        } else {
            MediaKind::File
        };
        return file(doc, kind, None, false);
    }
    ["video", "video_note", "animation"]
        .iter()
        .find_map(|key| message.get(*key))
        .and_then(|v| file(v, MediaKind::Video, Some("video/mp4"), false))
}

/// What a message without words says: a sticker (`[sticker: 👍]`), a
/// shared location or venue (`[location: lat, lon — name, address]`).
fn note_of(message: &Value) -> Option<String> {
    if let Some(sticker) = message.get("sticker") {
        let emoji = sticker["emoji"].as_str().unwrap_or("?");
        return Some(format!("[sticker: {emoji}]"));
    }
    let (location, named) = match message.get("venue") {
        Some(venue) => {
            let title = venue["title"].as_str().unwrap_or("").trim();
            let address = venue["address"].as_str().unwrap_or("").trim();
            let named = [title, address]
                .into_iter()
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            (venue.get("location")?, named)
        }
        None => (message.get("location")?, String::new()),
    };
    let lat = location["latitude"].as_f64()?;
    let lon = location["longitude"].as_f64()?;
    let place: String = named
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '[' | ']'))
        .take(200)
        .collect();
    Some(if place.is_empty() {
        format!("[location: {lat:.6}, {lon:.6}]")
    } else {
        format!("[location: {lat:.6}, {lon:.6} — {place}]")
    })
}

/// Decide what an update is. Private chats are always addressed to the bot;
/// in groups a message counts when it mentions the bot, replies to it, is a
/// command (`/cmd@bot` or a known bare `/cmd`), or arrives in a
/// free-response chat (or anywhere, with `require_mention` off).
pub fn parse_update(update: &Value, me: &Me, settings: &TelegramSettings) -> Parsed {
    if let Some(query) = update.get("callback_query") {
        return parse_callback(query, settings);
    }
    match update.get("message") {
        Some(message) => parse_message(message, me, settings),
        None => Parsed::Skip("not a message"),
    }
}

fn parse_message(m: &Value, me: &Me, settings: &TelegramSettings) -> Parsed {
    let Some(from) = m.get("from") else {
        return Parsed::Skip("no sender");
    };
    if from["id"].as_i64() == Some(me.id) {
        return Parsed::Skip("from a bot");
    }
    let from_bot = from["is_bot"].as_bool() == Some(true);
    if from_bot && settings.allow_bots == AllowBots::Off {
        return Parsed::Skip("from a bot");
    }
    let Some(room) = room_of(m) else {
        return Parsed::Skip("no chat");
    };
    let chat = m["chat"]["id"].as_i64().unwrap_or_default().to_string();
    let direct = m["chat"]["type"].as_str() == Some("private");
    let (raw, entities) = match m["text"].as_str() {
        Some(text) => (text, m.get("entities")),
        None => (
            m["caption"].as_str().unwrap_or(""),
            m.get("caption_entities"),
        ),
    };
    let entities: &[Value] = entities
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let media = media_of(m);
    let note = note_of(m);
    if raw.trim().is_empty() && media.is_none() && note.is_none() {
        return Parsed::Skip("nothing to read");
    }

    // `/cmd@otherbot` is for another bot in the chat.
    let first = raw.split_whitespace().next().unwrap_or("");
    let target = first
        .strip_prefix('/')
        .and_then(|c| c.split_once('@'))
        .map(|(_, bot)| bot.to_ascii_lowercase());
    if let Some(target) = &target
        && *target != me.username.to_ascii_lowercase()
    {
        return Parsed::Skip("command for another bot");
    }

    let mut text = clean_text(raw, me);
    let named = target.is_some() || mentions_bot(raw, entities, me) || replies_to_bot(m, me);
    if from_bot && settings.allow_bots == AllowBots::Mentions && !named {
        return Parsed::Skip("a bot that did not mention us");
    }
    // Named, replied to, a wake word, or a private chat: the gateway can
    // hold a room to needing a mention even when the bot answers every
    // message.
    let mentioned = direct || named || settings.mention_patterns.matches(raw);
    let mut addressed = true;
    if !direct {
        if !settings.allowed_chats.is_empty() && !settings.allowed_chats.contains(&chat) {
            return Parsed::Skip("chat not allowed");
        }
        let topic = room.contains('/');
        if topic && settings.ignored_topics.contains(&room) {
            return Parsed::Skip("topic ignored");
        }
        if topic && !settings.allowed_topics.is_empty() && !settings.allowed_topics.contains(&room)
        {
            return Parsed::Skip("topic not allowed");
        }
        let free = settings.free_response_chats.contains(&chat)
            || settings.free_response_chats.contains(&room)
            || settings.free_response_topics.contains(&room);
        let required = settings
            .rules
            .require_mention(&room)
            .unwrap_or(settings.require_mention && !free);
        addressed = mentioned || oscar_gateway::commands::parse(&text).is_some() || !required;
        if !addressed && !settings.observe {
            return Parsed::Skip("not addressed to the bot");
        }
    }

    let Some(message_id) = m["message_id"].as_i64() else {
        return Parsed::Skip("no message id");
    };
    // A sticker or a location says what it is in words.
    if let Some(note) = note {
        text = if text.is_empty() {
            note
        } else {
            format!("{text}\n{note}")
        };
    }
    // The other parts of an album, folded into this message by the platform.
    let more_media: Vec<Media> = m["_album_parts"]
        .as_array()
        .map(|parts| parts.iter().filter_map(media_of).collect())
        .unwrap_or_default();
    let meta = if direct {
        oscar_gateway::Meta::default()
    } else {
        oscar_gateway::Meta {
            group: true,
            sender_name: display_name(from),
            room_name: m["chat"]["title"].as_str().map(str::to_string),
            from_bot,
            ..Default::default()
        }
    };
    if !addressed {
        // Observe mode: words only (a picture is named, not fetched).
        if text.is_empty() {
            text = match media.as_ref().map(|m| m.kind) {
                Some(MediaKind::Image) => "[a picture]".into(),
                Some(MediaKind::Audio) => "[a voice note or audio]".into(),
                Some(MediaKind::Video) => "[a video]".into(),
                _ => "[a file]".into(),
            };
        }
        return Parsed::Observed(Received {
            inbound: Inbound {
                platform: PLATFORM.into(),
                room,
                sender: identity(from, settings),
                text,
                thread: None,
                mentioned: false,
                event_id: Some(format!("{chat}:{message_id}")),
                media: None,
                meta,
            },
            direct,
        });
    }
    Parsed::Message(Received {
        inbound: Inbound {
            platform: PLATFORM.into(),
            room,
            sender: identity(from, settings),
            text,
            thread: None,
            mentioned,
            event_id: Some(format!("{chat}:{message_id}")),
            media,
            meta: oscar_gateway::Meta {
                from_bot,
                // A reply to one of Oscar's messages (a job's result, say).
                reply_to: m["reply_to_message"]["message_id"]
                    .as_i64()
                    .map(|id| id.to_string()),
                reply_quote: reply_quote_of(m, me, settings),
                more_media,
                ..meta
            },
        },
        direct,
    })
}

/// Fold the parts of each album (messages sharing a `media_group_id` in
/// one chat) into its first message: the caption of whichever part has
/// one, the other parts' files under `_album_parts`. Other updates pass as
/// they are, in order.
pub fn fold_albums(updates: &[Value]) -> Vec<Value> {
    let group_of = |u: &Value| -> Option<(i64, String)> {
        let m = u.get("message")?;
        Some((
            m["chat"]["id"].as_i64()?,
            m["media_group_id"].as_str()?.to_string(),
        ))
    };
    let mut out: Vec<Value> = Vec::new();
    let mut slots: std::collections::HashMap<(i64, String), usize> = Default::default();
    for update in updates {
        let Some(group) = group_of(update) else {
            out.push(update.clone());
            continue;
        };
        match slots.get(&group) {
            None => {
                slots.insert(group, out.len());
                out.push(update.clone());
            }
            Some(&at) => {
                let part = update["message"].clone();
                let first = &mut out[at]["message"];
                // The caption, from whichever part carries one.
                if first["caption"]
                    .as_str()
                    .is_none_or(|c| c.trim().is_empty())
                    && part["caption"]
                        .as_str()
                        .is_some_and(|c| !c.trim().is_empty())
                {
                    first["caption"] = part["caption"].clone();
                    first["caption_entities"] = part["caption_entities"].clone();
                }
                match first["_album_parts"].as_array_mut() {
                    Some(parts) => parts.push(part),
                    None => first["_album_parts"] = json!([part]),
                }
            }
        }
    }
    out
}

/// Whether `updates` hold a part of an album.
fn has_album(updates: &[Value]) -> bool {
    updates
        .iter()
        .any(|u| u["message"]["media_group_id"].as_str().is_some())
}

/// How people see a user: first and last name, else the @username.
/// What a message without words was, in words: `[a picture]`, `[a file:
/// report.pdf]`, a sticker or a location as [`note_of`] says it.
fn what_it_was(message: &Value) -> Option<String> {
    if let Some(note) = note_of(message) {
        return Some(note);
    }
    let media = media_of(message)?;
    Some(match media.kind {
        MediaKind::Image => "[a picture]".into(),
        MediaKind::Audio if media.voice => "[a voice note]".into(),
        MediaKind::Audio => "[an audio file]".into(),
        MediaKind::Video => "[a video]".into(),
        MediaKind::File => match media.name {
            Some(name) => format!("[a file: {name}]"),
            None => "[a file]".into(),
        },
    })
}

/// The message `m` replies to, for the model: the part the person selected
/// (Telegram's quote), else its text or caption, else what it was. The
/// first message of a forum topic, which every message in the topic
/// "replies" to, is not a reply anyone chose.
fn reply_quote_of(
    m: &Value,
    me: &Me,
    settings: &TelegramSettings,
) -> Option<oscar_gateway::ReplyQuote> {
    let selected = m["quote"]["text"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty());
    let Some(reply) = m.get("reply_to_message") else {
        // A reply to a message of another chat: only the selected part is
        // known.
        m.get("external_reply")?;
        return Some(oscar_gateway::ReplyQuote {
            text: selected?.to_string(),
            ..Default::default()
        });
    };
    if reply.get("forum_topic_created").is_some()
        && m["message_thread_id"].as_i64() == reply["message_id"].as_i64()
    {
        return None;
    }
    let text = match selected {
        Some(part) => part.to_string(),
        None => {
            let words = reply["text"]
                .as_str()
                .or_else(|| reply["caption"].as_str())
                .unwrap_or("")
                .trim();
            match (what_it_was(reply), words.is_empty()) {
                (Some(what), false) => format!("{what} {words}"),
                (Some(what), true) => what,
                (None, false) => words.to_string(),
                (None, true) => return None,
            }
        }
    };
    let from = &reply["from"];
    Some(oscar_gateway::ReplyQuote {
        text,
        sender: Some(identity(from, settings)).filter(|s| !s.is_empty()),
        name: display_name(from),
        own: from["id"].as_i64() == Some(me.id),
    })
}

fn display_name(user: &Value) -> Option<String> {
    let first = user["first_name"].as_str().unwrap_or("").trim();
    let last = user["last_name"].as_str().unwrap_or("").trim();
    let full = format!("{first} {last}").trim().to_string();
    if !full.is_empty() {
        return Some(full);
    }
    user["username"].as_str().map(|u| format!("@{u}"))
}

fn parse_callback(query: &Value, settings: &TelegramSettings) -> Parsed {
    let Some(from) = query.get("from") else {
        return Parsed::Skip("no sender");
    };
    if from["is_bot"].as_bool() == Some(true) {
        return Parsed::Skip("from a bot");
    }
    let Some(message) = query.get("message") else {
        return Parsed::Skip("press without a message");
    };
    let Some(room) = room_of(message) else {
        return Parsed::Skip("no chat");
    };
    let data = query["data"].as_str().unwrap_or("");
    // Data that is not ours still gets a press, so the spinner is answered.
    let (token, option) = parse_data(data).unwrap_or(("", ""));
    Parsed::Press(Press {
        room,
        sender: identity(from, settings),
        message: message["message_id"]
            .as_i64()
            .map(|id| id.to_string())
            .unwrap_or_default(),
        pick: Pick::Button {
            token: token.into(),
            option: option.into(),
        },
        handle: json!({
            "id": query["id"],
            "chat": message["chat"]["id"],
            "message_id": message["message_id"],
            "text": message["text"],
            "entities": message["entities"],
        })
        .to_string(),
        roles: Vec::new(),
    })
}

/// How long an album waits for its next part before it is handed on.
pub const ALBUM_WAIT: Duration = Duration::from_millis(1_500);

/// The longest an album is waited for in all.
const ALBUM_WAIT_MAX: Duration = Duration::from_secs(10);

/// Where updates come from.
enum Source {
    /// `getUpdates` long polling, the offset as the cursor.
    Poll,
    /// Pushed by Telegram to [`webhook::serve`] (no cursor).
    Hook(tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Value>>),
}

/// Telegram as a chat platform: `getUpdates` long polling with the offset
/// as the cursor, or updates pushed to a webhook.
pub struct TelegramPlatform {
    client: Arc<TelegramClient>,
    me: Me,
    settings: TelegramSettings,
    source: Source,
}

impl TelegramPlatform {
    pub fn new(client: Arc<TelegramClient>, me: Me, settings: TelegramSettings) -> Self {
        Self {
            client,
            me,
            settings,
            source: Source::Poll,
        }
    }

    /// Take updates from a webhook (see [`webhook::serve`]) instead of
    /// polling.
    pub fn with_webhook(mut self, updates: tokio::sync::mpsc::Receiver<Value>) -> Self {
        self.source = Source::Hook(tokio::sync::Mutex::new(updates));
        self
    }

    /// Updates from the offset on (polling): the first call waits up to
    /// `timeout` seconds. Already-seen updates are not confirmed again, so
    /// a restart before the batch is committed loses nothing.
    async fn poll(&self, offset: Option<i64>, timeout: u64) -> Result<Vec<Value>, NextError> {
        match self.client.get_updates(offset, timeout).await {
            Ok(updates) => Ok(updates),
            Err(e) if e.is_unauthorized() => {
                Err(NextError::Fatal(format!("{e}; check TELEGRAM_BOT_TOKEN")))
            }
            Err(e) => Err(NextError::Transient(e.to_string())),
        }
    }

    /// The next updates from the webhook: waits up to `timeout`, then
    /// takes whatever else is already there.
    async fn pushed(
        updates: &tokio::sync::Mutex<tokio::sync::mpsc::Receiver<Value>>,
        timeout: Duration,
    ) -> Result<Vec<Value>, NextError> {
        let mut rx = updates.lock().await;
        let mut out = Vec::new();
        match tokio::time::timeout(timeout, rx.recv()).await {
            Ok(Some(update)) => out.push(update),
            Ok(None) => return Err(NextError::Fatal("the webhook listener stopped".into())),
            Err(_) => return Ok(out),
        }
        while let Ok(update) = rx.try_recv() {
            out.push(update);
        }
        Ok(out)
    }

    pub fn me(&self) -> &Me {
        &self.me
    }
}

#[async_trait]
impl Platform for TelegramPlatform {
    fn name(&self) -> &'static str {
        PLATFORM
    }

    /// The `/` menu again (`setMyCommands`; flood control is waited out
    /// by the client).
    async fn set_commands(&self, commands: &[(String, String)]) -> Result<bool, String> {
        let list: Vec<(&str, &str)> = commands
            .iter()
            .map(|(name, description)| (name.as_str(), description.as_str()))
            .collect();
        self.client
            .set_commands(&list)
            .await
            .map(|_| true)
            .map_err(|e| e.to_string())
    }

    async fn next(&self, cursor: Option<&str>) -> Result<Incoming, NextError> {
        let offset = match self.source {
            Source::Poll => cursor.and_then(|c| c.parse::<i64>().ok()),
            Source::Hook(_) => None,
        };
        let started = Instant::now();
        let mut updates = match &self.source {
            Source::Poll => self.poll(offset, self.settings.poll_timeout).await?,
            Source::Hook(rx) => {
                Self::pushed(rx, Duration::from_secs(self.settings.poll_timeout.max(1))).await?
            }
        };
        // An album arrives as one update per part: wait until no part has
        // come for a moment, then fold it into one message (one turn).
        if has_album(&updates) {
            let mut quiet = Instant::now();
            while quiet.elapsed() < ALBUM_WAIT && started.elapsed() < ALBUM_WAIT_MAX {
                let more = match &self.source {
                    Source::Poll => {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        // The same offset: nothing new is confirmed before
                        // the batch is committed.
                        self.poll(offset, 0).await.unwrap_or_default()
                    }
                    Source::Hook(rx) => Self::pushed(rx, Duration::from_millis(300))
                        .await
                        .unwrap_or_default(),
                };
                for update in more {
                    let id = update["update_id"].as_i64();
                    if id.is_some() && updates.iter().any(|u| u["update_id"].as_i64() == id) {
                        continue;
                    }
                    if update["message"]["media_group_id"].as_str().is_some() {
                        quiet = Instant::now();
                    }
                    updates.push(update);
                }
            }
        }
        let mut incoming = Incoming::default();
        let mut next = offset;
        for update in &updates {
            if let Some(id) = update["update_id"].as_i64() {
                next = Some(next.map_or(id + 1, |n| n.max(id + 1)));
            }
        }
        for update in fold_albums(&updates) {
            match parse_update(&update, &self.me, &self.settings) {
                Parsed::Message(message) => incoming.messages.push(message),
                Parsed::Press(press) => incoming.presses.push(press),
                Parsed::Observed(message) => incoming.observed.push(message),
                Parsed::Skip(_) => {}
            }
        }
        if matches!(self.source, Source::Hook(_)) {
            return Ok(incoming);
        }
        if updates.is_empty() && started.elapsed() < Duration::from_millis(300) {
            // A server that answers at once instead of holding the poll.
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        incoming.cursor = next.filter(|n| Some(*n) != offset).map(|n| n.to_string());
        Ok(incoming)
    }

    /// Stops the client's spinner with the note. Once applied, the buttons
    /// are removed and the note is added under the message's text (its
    /// formatting kept through the original entities).
    async fn ack(&self, press: &Press, ack: &Ack) {
        let Ok(handle) = serde_json::from_str::<Value>(&press.handle) else {
            return;
        };
        let id = handle["id"].as_str().unwrap_or_default();
        let note = match ack {
            Ack::Applied(note) | Ack::Refused(note) => note,
        };
        let _ = self.client.answer_callback(id, Some(note)).await;
        if matches!(ack, Ack::Refused(_)) {
            return;
        }
        let base = json!({ "chat_id": handle["chat"], "message_id": handle["message_id"] });
        if let Some(text) = handle["text"].as_str() {
            let mut params = base.clone();
            params["text"] = format!("{text}\n\n{note}").into();
            params["link_preview_options"] = no_preview();
            if handle["entities"].is_array() {
                params["entities"] = handle["entities"].clone();
            }
            if self.client.call("editMessageText", &params).await.is_ok() {
                return;
            }
        }
        let mut params = base;
        params["reply_markup"] = json!({ "inline_keyboard": [] });
        let _ = self.client.call("editMessageReplyMarkup", &params).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn me() -> Me {
        Me {
            id: 99,
            username: "oscar_bot".into(),
            name: "Oscar".into(),
        }
    }

    fn settings() -> TelegramSettings {
        TelegramSettings {
            require_mention: true,
            usernames: ["alice".to_string()].into(),
            poll_timeout: 0,
            ..Default::default()
        }
    }

    fn group(text: &str, extra: Value) -> Value {
        let mut message = json!({
            "message_id": 7,
            "from": {"id": 5, "is_bot": false, "first_name": "Yuri"},
            "chat": {"id": -100, "type": "supergroup"},
            "text": text,
        });
        if let (Some(m), Some(e)) = (message.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                m.insert(k.clone(), v.clone());
            }
        }
        json!({"update_id": 1, "message": message})
    }

    fn text_of(parsed: Parsed) -> Option<String> {
        match parsed {
            Parsed::Message(m) => Some(m.inbound.text),
            _ => None,
        }
    }

    #[test]
    fn private_chats_are_always_addressed() {
        let update = json!({"update_id": 1, "message": {
            "message_id": 3, "from": {"id": 5, "is_bot": false},
            "chat": {"id": 5, "type": "private"}, "text": "hello"}});
        match parse_update(&update, &me(), &settings()) {
            Parsed::Message(m) => {
                assert!(m.direct);
                assert_eq!(m.inbound.room, "5");
                assert_eq!(m.inbound.sender, "5");
                assert_eq!(m.inbound.event_id.as_deref(), Some("5:3"));
                assert_eq!(m.inbound.text, "hello");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn groups_need_a_mention_a_reply_or_a_command() {
        let (me, s) = (me(), settings());
        assert_eq!(
            parse_update(&group("just chatting", json!({})), &me, &s),
            Parsed::Skip("not addressed to the bot")
        );
        let mention = group(
            "@Oscar_Bot what is up",
            json!({"entities": [{"type": "mention", "offset": 0, "length": 10}]}),
        );
        assert_eq!(
            text_of(parse_update(&mention, &me, &s)).unwrap(),
            "what is up"
        );
        let by_id = group(
            "Oscar look",
            json!({"entities": [{"type": "text_mention", "offset": 0, "length": 5, "user": {"id": 99}}]}),
        );
        assert!(text_of(parse_update(&by_id, &me, &s)).is_some());
        let reply = group(
            "and then?",
            json!({"reply_to_message": {"message_id": 2, "from": {"id": 99, "is_bot": true}}}),
        );
        assert_eq!(text_of(parse_update(&reply, &me, &s)).unwrap(), "and then?");
        let command = group(
            "/new@oscar_bot",
            json!({"entities": [{"type": "bot_command", "offset": 0, "length": 14}]}),
        );
        assert_eq!(text_of(parse_update(&command, &me, &s)).unwrap(), "/new");
        assert_eq!(
            text_of(parse_update(&group("/status", json!({})), &me, &s)).unwrap(),
            "/status"
        );
        assert_eq!(
            parse_update(&group("/new@other_bot", json!({})), &me, &s),
            Parsed::Skip("command for another bot")
        );
        // A forum topic's opening message is not a reply to the bot.
        let topic = group(
            "in a topic",
            json!({"message_thread_id": 2, "is_topic_message": true,
                   "chat": {"id": -100, "type": "supergroup", "is_forum": true},
                   "reply_to_message": {"message_id": 2, "from": {"id": 99},
                                        "forum_topic_created": {"name": "t"}}}),
        );
        assert_eq!(
            parse_update(&topic, &me, &s),
            Parsed::Skip("not addressed to the bot")
        );
    }

    #[test]
    fn a_reply_carries_the_message_it_answers() {
        let (me, s) = (me(), settings());
        let quote_of = |update: Value| match parse_update(&update, &me, &s) {
            Parsed::Message(m) => m.inbound.meta.reply_quote,
            other => panic!("{other:?}"),
        };
        // A reply to Oscar's own message.
        let own = quote_of(group(
            "and then?",
            json!({"reply_to_message": {"message_id": 2, "text": "Step one is done.",
                                        "from": {"id": 99, "is_bot": true, "first_name": "Oscar"}}}),
        ))
        .unwrap();
        assert_eq!(own.text, "Step one is done.");
        assert!(own.own);
        // Someone else's picture with a caption, by its sender's name.
        let other = quote_of(group(
            "@oscar_bot what is this?",
            json!({"entities": [{"type": "mention", "offset": 0, "length": 10}],
                   "reply_to_message": {"message_id": 3, "caption": "found it",
                                        "photo": [{"file_id": "p1"}],
                                        "from": {"id": 6, "first_name": "Bob"}}}),
        ))
        .unwrap();
        assert_eq!(other.text, "[a picture] found it");
        assert_eq!(
            (other.sender.as_deref(), other.name.as_deref(), other.own),
            (Some("6"), Some("Bob"), false)
        );
        // The part the person selected wins over the whole message.
        let part = quote_of(group(
            "this one",
            json!({"quote": {"text": "second item", "position": 12},
                   "reply_to_message": {"message_id": 2, "text": "first item, second item",
                                        "from": {"id": 99, "is_bot": true}}}),
        ))
        .unwrap();
        assert_eq!(part.text, "second item");
        // No reply, and a forum topic's first message: nothing.
        assert_eq!(quote_of(group("/status", json!({}))), None);
        let topic = group(
            "/status",
            json!({"message_thread_id": 2, "is_topic_message": true,
                   "chat": {"id": -100, "type": "supergroup", "is_forum": true},
                   "reply_to_message": {"message_id": 2, "from": {"id": 5},
                                        "forum_topic_created": {"name": "t"}}}),
        );
        assert_eq!(quote_of(topic), None);
    }

    #[test]
    fn free_response_and_allowed_chats() {
        let me = me();
        let mut s = settings();
        s.free_response_chats.insert("-100".into());
        assert!(text_of(parse_update(&group("hi all", json!({})), &me, &s)).is_some());
        s.allowed_chats.insert("-200".into());
        assert_eq!(
            parse_update(&group("hi all", json!({})), &me, &s),
            Parsed::Skip("chat not allowed")
        );
    }

    #[test]
    fn forum_topics_are_their_own_rooms_and_start_asks_for_help() {
        let update = group(
            "/start",
            json!({"message_thread_id": 42, "is_topic_message": true,
                   "chat": {"id": -100, "type": "supergroup", "is_forum": true}}),
        );
        match parse_update(&update, &me(), &settings()) {
            Parsed::Message(m) => {
                assert_eq!(m.inbound.room, "-100/42");
                assert_eq!(m.inbound.text, "/help");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(split_room("-100/42"), ("-100", Some(42)));
        assert_eq!(split_room("5"), ("5", None));
    }

    #[test]
    fn mentions_are_told_apart_and_a_topic_can_answer_freely() {
        let open = TelegramSettings {
            require_mention: false,
            ..settings()
        };
        match parse_update(&group("just chatting", json!({})), &me(), &open) {
            Parsed::Message(m) => assert!(!m.inbound.mentioned, "not named"),
            other => panic!("{other:?}"),
        }
        let named = group(
            "@oscar_bot hi",
            json!({"entities": [{"type": "mention", "offset": 0, "length": 10}]}),
        );
        match parse_update(&named, &me(), &open) {
            Parsed::Message(m) => assert!(m.inbound.mentioned),
            other => panic!("{other:?}"),
        }
        // A topic listed as free answers without a mention; its chat's
        // other topics still need one.
        let free = TelegramSettings {
            free_response_chats: ["-100/42".to_string()].into(),
            ..settings()
        };
        let topic = |id: i64| {
            group(
                "chatter",
                json!({"message_thread_id": id, "is_topic_message": true,
                       "chat": {"id": -100, "type": "supergroup", "is_forum": true}}),
            )
        };
        assert!(matches!(
            parse_update(&topic(42), &me(), &free),
            Parsed::Message(_)
        ));
        assert!(matches!(
            parse_update(&topic(43), &me(), &free),
            Parsed::Skip(_)
        ));
    }

    #[test]
    fn listed_usernames_name_the_user_and_bots_are_ignored() {
        let alice = json!({"id": 6, "username": "Alice"});
        assert_eq!(identity(&alice, &settings()), "@alice");
        let bob = json!({"id": 7, "username": "bob"});
        assert_eq!(identity(&bob, &settings()), "7");
        let update = json!({"update_id": 1, "message": {
            "message_id": 3, "from": {"id": 8, "is_bot": true},
            "chat": {"id": 5, "type": "private"}, "text": "hello"}});
        assert_eq!(
            parse_update(&update, &me(), &settings()),
            Parsed::Skip("from a bot")
        );
    }

    #[test]
    fn callbacks_become_presses_bound_to_their_message() {
        let update = json!({"update_id": 2, "callback_query": {
            "id": "cb1", "from": {"id": 5, "is_bot": false}, "data": "a0123456789abcd:once",
            "message": {"message_id": 11, "chat": {"id": 5, "type": "private"}, "text": "Approve?"}}});
        match parse_update(&update, &me(), &settings()) {
            Parsed::Press(p) => {
                assert_eq!(p.room, "5");
                assert_eq!(p.sender, "5");
                assert_eq!(p.message, "11");
                assert_eq!(
                    p.pick,
                    Pick::Button {
                        token: "a0123456789abcd".into(),
                        option: "once".into()
                    }
                );
                assert!(p.handle.contains("cb1"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn media_rides_on_the_message() {
        let update = json!({"update_id": 1, "message": {
            "message_id": 3, "from": {"id": 5}, "chat": {"id": 5, "type": "private"},
            "voice": {"file_id": "v1", "duration": 2, "file_size": 1000}}});
        match parse_update(&update, &me(), &settings()) {
            Parsed::Message(m) => {
                let media = m.inbound.media.expect("the voice note");
                assert_eq!(media.kind, MediaKind::Audio);
                assert!(media.voice);
                assert_eq!(media.url, "v1");
                assert_eq!(media.mime.as_deref(), Some("audio/ogg"));
                assert_eq!(media.duration_ms, Some(2000));
                assert_eq!(m.inbound.text, "");
            }
            other => panic!("{other:?}"),
        }
        let photo = json!({"update_id": 1, "message": {
            "message_id": 3, "from": {"id": 5}, "chat": {"id": 5, "type": "private"},
            "caption": "what is this?",
            "photo": [{"file_id": "small"}, {"file_id": "large", "file_size": 9}]}});
        match parse_update(&photo, &me(), &settings()) {
            Parsed::Message(m) => {
                let media = m.inbound.media.expect("the photo");
                assert_eq!(media.kind, MediaKind::Image);
                assert_eq!(media.url, "large");
                assert_eq!(m.inbound.text, "what is this?");
            }
            other => panic!("{other:?}"),
        }
        let document = |mime: &str| {
            json!({"update_id": 1, "message": {
                "message_id": 3, "from": {"id": 5}, "chat": {"id": 5, "type": "private"},
                "document": {"file_id": "d1", "file_name": "x", "mime_type": mime}}})
        };
        let kind = |update: Value| match parse_update(&update, &me(), &settings()) {
            Parsed::Message(m) => m.inbound.media.map(|m| m.kind),
            _ => None,
        };
        assert_eq!(kind(document("image/png")), Some(MediaKind::Image));
        assert_eq!(kind(document("audio/mp4")), Some(MediaKind::Audio));
        assert_eq!(kind(document("application/pdf")), Some(MediaKind::File));
        let video = json!({"update_id": 1, "message": {
            "message_id": 3, "from": {"id": 5}, "chat": {"id": 5, "type": "private"},
            "video": {"file_id": "vid", "duration": 3}}});
        assert_eq!(kind(video), Some(MediaKind::Video));
    }

    #[test]
    fn big_pictures_and_gifs_are_not_photos() {
        let file = |kind, mime: &str, len: u64| OutboundMedia {
            kind,
            bytes: vec![0; len as usize],
            mime: mime.into(),
            name: "x".into(),
            voice: false,
        };
        assert_eq!(
            media_method(&file(MediaKind::Image, "image/jpeg", 1000)).0,
            "sendPhoto"
        );
        assert_eq!(
            media_method(&file(MediaKind::Image, "image/jpeg", PHOTO_LIMIT + 1)).0,
            "sendDocument"
        );
        assert_eq!(
            media_method(&file(MediaKind::Image, "image/gif", 10)).0,
            "sendAnimation"
        );
        assert_eq!(
            media_method(&file(MediaKind::Image, "image/heic", 10)).0,
            "sendDocument"
        );
        assert_eq!(
            media_method(&file(MediaKind::Audio, "audio/flac", 10)).0,
            "sendDocument"
        );
    }

    #[test]
    fn wake_words_topics_bots_and_who_is_speaking() {
        let me = me();
        let mut s = settings();
        s.mention_patterns = Patterns::parse(r"\boscar\b, hey bot").unwrap();
        assert!(text_of(parse_update(&group("Oscar, what now?", json!({})), &me, &s)).is_some());
        assert!(text_of(parse_update(&group("hey bot!", json!({})), &me, &s)).is_some());
        assert_eq!(
            parse_update(&group("oscarville is far", json!({})), &me, &s),
            Parsed::Skip("not addressed to the bot")
        );
        assert!(Patterns::parse("(unclosed").is_err());

        // Who said it and where, in a group; nothing extra in private.
        let named = group(
            "@oscar_bot hi",
            json!({"entities": [{"type": "mention", "offset": 0, "length": 10}],
                   "from": {"id": 5, "is_bot": false, "first_name": "Yuri", "last_name": "K"},
                   "chat": {"id": -100, "type": "supergroup", "title": "Ops"}}),
        );
        match parse_update(&named, &me, &s) {
            Parsed::Message(m) => {
                assert!(m.inbound.meta.group);
                assert_eq!(m.inbound.meta.sender_name.as_deref(), Some("Yuri K"));
                assert_eq!(m.inbound.meta.room_name.as_deref(), Some("Ops"));
            }
            other => panic!("{other:?}"),
        }

        // Forum topics: ignored, allowed only, free.
        let topic = |text: &str, id: i64| {
            group(
                text,
                json!({"message_thread_id": id, "is_topic_message": true,
                       "chat": {"id": -100, "type": "supergroup", "is_forum": true}}),
            )
        };
        let mut t = settings();
        t.ignored_topics.insert("-100/7".into());
        t.free_response_topics.insert("-100/8".into());
        assert_eq!(
            parse_update(&topic("/status", 7), &me, &t),
            Parsed::Skip("topic ignored")
        );
        assert!(text_of(parse_update(&topic("anyone?", 8), &me, &t)).is_some());
        t.allowed_topics.insert("-100/9".into());
        assert_eq!(
            parse_update(&topic("/status", 8), &me, &t),
            Parsed::Skip("topic not allowed")
        );
        // A per-room switch beats the platform's setting.
        let r = settings();
        r.rules.set_require_mention("-100", Some(false));
        assert!(text_of(parse_update(&group("no mention", json!({})), &me, &r)).is_some());

        // Other bots: off by default, only when they mention us, or all.
        let from_bot = |text: &str, entities: Value| {
            group(
                text,
                json!({"from": {"id": 8, "is_bot": true, "first_name": "Ci"},
                       "entities": entities}),
            )
        };
        let quiet = from_bot("build done", json!([]));
        let pinged = from_bot(
            "@oscar_bot build done",
            json!([{"type": "mention", "offset": 0, "length": 10}]),
        );
        assert_eq!(parse_update(&pinged, &me, &s), Parsed::Skip("from a bot"));
        let mut b = settings();
        b.allow_bots = AllowBots::Mentions;
        b.free_response_chats.insert("-100".into());
        assert_eq!(
            parse_update(&quiet, &me, &b),
            Parsed::Skip("a bot that did not mention us")
        );
        match parse_update(&pinged, &me, &b) {
            Parsed::Message(m) => assert!(m.inbound.meta.from_bot),
            other => panic!("{other:?}"),
        }
        b.allow_bots = AllowBots::All;
        assert!(text_of(parse_update(&quiet, &me, &b)).is_some());
        assert_eq!(AllowBots::parse("mentions"), Some(AllowBots::Mentions));
    }

    #[test]
    fn videos_go_out_as_videos() {
        let out = OutboundMedia {
            kind: MediaKind::Video,
            bytes: vec![0; 10],
            mime: "video/mp4".into(),
            name: "demo.mp4".into(),
            voice: false,
        };
        assert_eq!(media_method(&out), ("sendVideo", "video"));
        let webm = OutboundMedia {
            mime: "video/webm".into(),
            ..out
        };
        assert_eq!(media_method(&webm).0, "sendDocument");
    }

    #[test]
    fn utf16_offsets_are_respected() {
        let text = "😀 @oscar_bot hi";
        let entities = [json!({"type": "mention", "offset": 3, "length": 10})];
        assert!(mentions_bot(text, &entities, &me()));
        assert!(!mentions_bot("mail me at x@oscar_bot.example", &[], &me()));
        assert!(mentions_bot("hey @oscar_bot", &[], &me()));
    }

    #[test]
    fn album_parts_fold_into_their_first_message_with_the_caption() {
        let part = |id: i64, file: &str, caption: Option<&str>| {
            let mut m = json!({
                "message_id": id,
                "from": {"id": 5, "is_bot": false, "first_name": "Yuri"},
                "chat": {"id": 5, "type": "private"},
                "media_group_id": "g1",
                "photo": [{"file_id": file}],
            });
            if let Some(c) = caption {
                m["caption"] = c.into();
            }
            json!({"update_id": id, "message": m})
        };
        let updates = vec![
            part(10, "p1", None),
            json!({"update_id": 11, "message": {
                "message_id": 11, "from": {"id": 5, "is_bot": false},
                "chat": {"id": 5, "type": "private"}, "text": "between"}}),
            part(12, "p2", Some("look at these")),
            part(13, "p3", None),
        ];
        let folded = fold_albums(&updates);
        assert_eq!(folded.len(), 2, "the album is one message");
        match parse_update(&folded[0], &me(), &settings()) {
            Parsed::Message(m) => {
                assert_eq!(m.inbound.text, "look at these");
                assert_eq!(m.inbound.media.unwrap().url, "p1");
                let more: Vec<String> = m
                    .inbound
                    .meta
                    .more_media
                    .iter()
                    .map(|m| m.url.clone())
                    .collect();
                assert_eq!(more, vec!["p2", "p3"]);
                assert_eq!(m.inbound.event_id.as_deref(), Some("5:10"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            text_of(parse_update(&folded[1], &me(), &settings())).unwrap(),
            "between"
        );
        // Two albums in two chats stay apart.
        let mut other = part(14, "q1", None);
        other["message"]["chat"]["id"] = 6.into();
        assert_eq!(fold_albums(&[part(10, "p1", None), other]).len(), 2);
    }

    #[test]
    fn stickers_and_locations_say_what_they_are() {
        let private = |extra: Value| {
            let mut m = json!({
                "message_id": 3,
                "from": {"id": 5, "is_bot": false},
                "chat": {"id": 5, "type": "private"},
            });
            for (k, v) in extra.as_object().unwrap() {
                m[k] = v.clone();
            }
            json!({"update_id": 1, "message": m})
        };
        // A static sticker is a picture with its note.
        match parse_update(
            &private(json!({"sticker": {"file_id": "st", "emoji": "👍", "is_animated": false}})),
            &me(),
            &settings(),
        ) {
            Parsed::Message(m) => {
                assert_eq!(m.inbound.text, "[sticker: 👍]");
                let media = m.inbound.media.unwrap();
                assert_eq!(media.kind, MediaKind::Image);
                assert_eq!(media.mime.as_deref(), Some("image/webp"));
            }
            other => panic!("{other:?}"),
        }
        // A video sticker is the note alone.
        match parse_update(
            &private(json!({"sticker": {"file_id": "sv", "emoji": "🎉", "is_video": true}})),
            &me(),
            &settings(),
        ) {
            Parsed::Message(m) => {
                assert_eq!(m.inbound.text, "[sticker: 🎉]");
                assert!(m.inbound.media.is_none());
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            text_of(parse_update(
                &private(json!({"location": {"latitude": 1.5, "longitude": -2.25}})),
                &me(),
                &settings()
            ))
            .unwrap(),
            "[location: 1.500000, -2.250000]"
        );
        assert_eq!(
            text_of(parse_update(
                &private(json!({
                    "venue": {"location": {"latitude": 1.5, "longitude": 2.0},
                              "title": "Café [x]", "address": "Main St 1"},
                    "location": {"latitude": 1.5, "longitude": 2.0}
                })),
                &me(),
                &settings()
            ))
            .unwrap(),
            "[location: 1.500000, 2.000000 — Café x, Main St 1]"
        );
    }

    #[test]
    fn observe_mode_passes_unaddressed_group_messages_on_as_observed() {
        let chatter = group("the deploy moved to Friday", json!({}));
        assert_eq!(
            parse_update(&chatter, &me(), &settings()),
            Parsed::Skip("not addressed to the bot"),
            "off by default"
        );
        let observing = TelegramSettings {
            observe: true,
            ..settings()
        };
        match parse_update(&chatter, &me(), &observing) {
            Parsed::Observed(m) => {
                assert_eq!(m.inbound.text, "the deploy moved to Friday");
                assert!(!m.inbound.mentioned && m.inbound.media.is_none());
                assert!(m.inbound.meta.group);
            }
            other => panic!("{other:?}"),
        }
        // A picture without words is named, never fetched.
        match parse_update(
            &group("", json!({"photo": [{"file_id": "p"}]})),
            &me(),
            &observing,
        ) {
            Parsed::Observed(m) => assert_eq!(m.inbound.text, "[a picture]"),
            other => panic!("{other:?}"),
        }
        // The same chat rules as replies: a chat not allowed is not observed.
        let allowed_elsewhere = TelegramSettings {
            allowed_chats: ["-555".to_string()].into(),
            ..observing.clone()
        };
        assert_eq!(
            parse_update(&chatter, &me(), &allowed_elsewhere),
            Parsed::Skip("chat not allowed")
        );
        // A mention is still a message.
        assert!(matches!(
            parse_update(&group("@oscar_bot hi", json!({})), &me(), &observing),
            Parsed::Message(_)
        ));
    }
}

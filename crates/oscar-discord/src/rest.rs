//! Discord REST v10 with its rate limits respected: a route whose bucket is
//! empty (`X-RateLimit-Remaining: 0`) waits for `X-RateLimit-Reset-After`,
//! and a 429 waits `retry_after` (for every route when it is global) before
//! trying again.

use oscar_core::Secret;
use reqwest::Method;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub const DEFAULT_API: &str = "https://discord.com/api/v10";

const USER_AGENT: &str = concat!(
    "DiscordBot (https://gitlab.com/ArkHost/oscar-agent, ",
    env!("CARGO_PKG_VERSION"),
    ") Oscar-Agent"
);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscordError {
    Missing(&'static str),
    Http(String),
    Api { status: u16, message: String },
    Decode(String),
}

impl std::fmt::Display for DiscordError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "{name} is not set"),
            Self::Http(e) => write!(f, "discord: {e}"),
            Self::Api { status, message } => write!(f, "discord returned {status}: {message}"),
            Self::Decode(e) => write!(f, "discord: unexpected response: {e}"),
        }
    }
}

impl std::error::Error for DiscordError {}

impl DiscordError {
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Api { status: 401, .. })
    }
}

/// What a request carries.
enum Body<'a> {
    Empty,
    Json(&'a Value),
    /// A message with one file: `payload_json` and `files[0]`.
    File {
        payload: &'a Value,
        name: &'a str,
        mime: &'a str,
        bytes: &'a [u8],
    },
}

#[derive(Default)]
struct Limits {
    /// When each route may be called again after its bucket ran out.
    routes: HashMap<String, Instant>,
    /// Every route waits until then.
    global: Option<Instant>,
}

/// The bot's own user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotUser {
    pub id: String,
    pub username: String,
}

pub struct DiscordRest {
    base: String,
    token: Secret,
    http: reqwest::Client,
    limits: Mutex<Limits>,
    /// `DISCORD_PROXY`, for the gateway websocket too.
    proxy: Option<Secret>,
}

/// The rate-limit key of a request: method and path, with message ids
/// folded so edits of one channel's messages share a key.
fn route_key(method: &Method, path: &str) -> String {
    let mut out = String::new();
    let mut previous = "";
    for segment in path.split('/') {
        out.push('/');
        if previous == "messages" && segment.chars().all(|c| c.is_ascii_digit()) {
            out.push_str(":id");
        } else {
            out.push_str(segment);
        }
        previous = segment;
    }
    format!("{method} {out}")
}

impl DiscordRest {
    pub fn new(base: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            token: Secret::new(token.into().trim()),
            http: oscar_net::client(),
            limits: Mutex::new(Limits::default()),
            proxy: None,
        }
    }

    /// `DISCORD_BOT_TOKEN`, `DISCORD_API_URL` (default: Discord's v10 API)
    /// and `DISCORD_PROXY`, through `get`.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, DiscordError> {
        let token = get("DISCORD_BOT_TOKEN").ok_or(DiscordError::Missing("DISCORD_BOT_TOKEN"))?;
        let base = get("DISCORD_API_URL").unwrap_or_else(|| DEFAULT_API.to_string());
        let rest = Self::new(base, token);
        match get("DISCORD_PROXY") {
            Some(proxy) => rest.with_proxy(&proxy),
            None => Ok(rest),
        }
    }

    /// REST calls and the gateway websocket through `proxy` (`http://`,
    /// `https://` for REST only, `socks5://`, `socks5h://`). The URL never
    /// shows up in an error.
    pub fn with_proxy(mut self, proxy: &str) -> Result<Self, DiscordError> {
        oscar_gateway::check_proxy_url(proxy)
            .map_err(|why| DiscordError::Http(format!("DISCORD_PROXY: {why}")))?;
        let all = reqwest::Proxy::all(proxy.trim())
            .map_err(|_| DiscordError::Http("DISCORD_PROXY is not a usable proxy URL".into()))?;
        self.http = oscar_net::builder()
            .proxy(all)
            .build()
            .map_err(|_| DiscordError::Http("DISCORD_PROXY could not be set up".into()))?;
        self.proxy = Some(Secret::new(proxy.trim()));
        Ok(self)
    }

    /// The proxy the gateway websocket goes through, if any.
    pub(crate) fn proxy(&self) -> Option<&Secret> {
        self.proxy.as_ref()
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub(crate) fn token(&self) -> &Secret {
        &self.token
    }

    /// `text` without the token, then with key-shaped strings redacted.
    pub(crate) fn scrub(&self, text: &str) -> String {
        let token = self.token.expose();
        let text = if token.is_empty() {
            text.to_string()
        } else {
            text.replace(token, "<token>")
        };
        oscar_core::redact(&text)
    }

    fn http_err(&self, e: reqwest::Error) -> DiscordError {
        DiscordError::Http(self.scrub(&e.without_url().to_string()))
    }

    async fn wait_for(&self, route: &str) {
        let until = {
            let limits = self.limits.lock().unwrap();
            [limits.global, limits.routes.get(route).copied()]
                .into_iter()
                .flatten()
                .max()
        };
        if let Some(until) = until {
            let now = Instant::now();
            if until > now {
                tokio::time::sleep(until - now).await;
            }
        }
    }

    fn note_limits(&self, route: &str, headers: &reqwest::header::HeaderMap) {
        let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
        let remaining = header("x-ratelimit-remaining").and_then(|v| v.parse::<u64>().ok());
        let reset_after = header("x-ratelimit-reset-after").and_then(seconds);
        let mut limits = self.limits.lock().unwrap();
        match (remaining, reset_after) {
            (Some(0), Some(after)) => {
                let until = Instant::now() + Duration::from_secs_f64(after.clamp(0.0, 60.0));
                limits.routes.insert(route.to_string(), until);
            }
            _ => {
                limits.routes.remove(route);
            }
        }
    }

    fn hold(&self, route: &str, global: bool, wait: Duration) {
        let until = Instant::now() + wait;
        let mut limits = self.limits.lock().unwrap();
        if global {
            limits.global = Some(until);
        } else {
            limits.routes.insert(route.to_string(), until);
        }
    }

    /// One request, `auth` adding the bot token. A 429 is retried up to
    /// three times after the wait Discord asks for.
    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
        auth: bool,
    ) -> Result<Value, DiscordError> {
        let body = match body {
            Some(json) => Body::Json(json),
            None => Body::Empty,
        };
        self.send(method, path, body, auth).await
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Body<'_>,
        auth: bool,
    ) -> Result<Value, DiscordError> {
        let route = route_key(&method, path);
        let mut attempt = 0;
        loop {
            attempt += 1;
            self.wait_for(&route).await;
            let mut request = self
                .http
                .request(method.clone(), format!("{}{path}", self.base))
                .header("User-Agent", USER_AGENT)
                .timeout(Duration::from_secs(match body {
                    Body::File { .. } => 180,
                    _ => 30,
                }));
            if auth {
                request = request.header("Authorization", format!("Bot {}", self.token.expose()));
            }
            match &body {
                Body::Empty => {}
                Body::Json(json) => request = request.json(json),
                // Built again for every attempt: a form is used up by sending.
                Body::File {
                    payload,
                    name,
                    mime,
                    bytes,
                } => {
                    let part = reqwest::multipart::Part::bytes(bytes.to_vec())
                        .file_name(name.to_string())
                        .mime_str(mime)
                        .map_err(|e| DiscordError::Decode(format!("file type {mime}: {e}")))?;
                    let form = reqwest::multipart::Form::new()
                        .text("payload_json", payload.to_string())
                        .part("files[0]", part);
                    request = request.multipart(form);
                }
            }
            let response = request.send().await.map_err(|e| self.http_err(e))?;
            let status = response.status().as_u16();
            let headers = response.headers().clone();
            self.note_limits(&route, &headers);
            let text = response.text().await.map_err(|e| self.http_err(e))?;
            let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            if status == 429 {
                let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
                let wait = retry_after(&value, header("retry-after"));
                let global = value["global"].as_bool() == Some(true)
                    || header("x-ratelimit-global") == Some("true");
                self.hold(&route, global, Duration::from_secs_f64(wait));
                if attempt < 4 {
                    continue;
                }
                return Err(DiscordError::Api {
                    status,
                    message: "rate limited".into(),
                });
            }
            if !(200..300).contains(&status) {
                let message = value["message"]
                    .as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| oscar_gateway::error_body(&text, 200));
                return Err(DiscordError::Api {
                    status,
                    message: self.scrub(&message),
                });
            }
            if text.trim().is_empty() {
                return Ok(Value::Null);
            }
            return serde_json::from_str(&text)
                .map_err(|e| DiscordError::Decode(format!("{path}: {e}")));
        }
    }

    pub async fn get_me(&self) -> Result<BotUser, DiscordError> {
        let me = self.request(Method::GET, "/users/@me", None, true).await?;
        Ok(BotUser {
            id: me["id"]
                .as_str()
                .ok_or_else(|| DiscordError::Decode("/users/@me has no id".into()))?
                .to_string(),
            username: me["username"].as_str().unwrap_or_default().to_string(),
        })
    }

    /// The websocket URL to connect to.
    pub async fn gateway_url(&self) -> Result<String, DiscordError> {
        let value = self
            .request(Method::GET, "/gateway/bot", None, true)
            .await?;
        value["url"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DiscordError::Decode("/gateway/bot has no url".into()))
    }

    pub async fn create_message(
        &self,
        channel: &str,
        body: &Value,
    ) -> Result<String, DiscordError> {
        let sent = self
            .request(
                Method::POST,
                &format!("/channels/{channel}/messages"),
                Some(&without_embeds(body)),
                true,
            )
            .await?;
        sent["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DiscordError::Decode("message create has no id".into()))
    }

    /// A message with one file attached (`payload` is the message body; its
    /// `attachments` should name the file as id 0). Returns the message id.
    pub async fn create_message_with_file(
        &self,
        channel: &str,
        payload: &Value,
        name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<String, DiscordError> {
        let payload = &without_embeds(payload);
        let sent = self
            .send(
                Method::POST,
                &format!("/channels/{channel}/messages"),
                Body::File {
                    payload,
                    name,
                    mime,
                    bytes,
                },
                true,
            )
            .await?;
        sent["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DiscordError::Decode("message create has no id".into()))
    }

    pub async fn edit_message(
        &self,
        channel: &str,
        message: &str,
        body: &Value,
    ) -> Result<(), DiscordError> {
        self.request(
            Method::PATCH,
            &format!("/channels/{channel}/messages/{message}"),
            Some(&without_embeds(body)),
            true,
        )
        .await
        .map(|_| ())
    }

    /// Add (`true`) or remove (`false`) the bot's own reaction on a message.
    pub async fn own_reaction(
        &self,
        channel: &str,
        message: &str,
        emoji: &str,
        add: bool,
    ) -> Result<(), DiscordError> {
        let encoded: String = emoji.bytes().map(|b| format!("%{b:02X}")).collect();
        self.request(
            if add { Method::PUT } else { Method::DELETE },
            &format!("/channels/{channel}/messages/{message}/reactions/{encoded}/@me"),
            None,
            true,
        )
        .await
        .map(|_| ())
    }

    pub async fn typing(&self, channel: &str) -> Result<(), DiscordError> {
        self.request(
            Method::POST,
            &format!("/channels/{channel}/typing"),
            None,
            true,
        )
        .await
        .map(|_| ())
    }

    pub async fn channel(&self, channel: &str) -> Result<Value, DiscordError> {
        self.request(Method::GET, &format!("/channels/{channel}"), None, true)
            .await
    }

    pub async fn delete_message(&self, channel: &str, message: &str) -> Result<(), DiscordError> {
        self.request(
            Method::DELETE,
            &format!("/channels/{channel}/messages/{message}"),
            None,
            true,
        )
        .await
        .map(|_| ())
    }

    /// Up to `limit` messages before `before` in `channel`, newest first.
    pub async fn messages_before(
        &self,
        channel: &str,
        before: &str,
        limit: usize,
    ) -> Result<Vec<Value>, DiscordError> {
        let value = self
            .request(
                Method::GET,
                &format!(
                    "/channels/{channel}/messages?before={before}&limit={}",
                    limit.clamp(1, 100)
                ),
                None,
                true,
            )
            .await?;
        Ok(value.as_array().cloned().unwrap_or_default())
    }

    /// Start a thread from `message` in `channel`; returns the thread's id
    /// (a thread started from a message has that message's id, so asking
    /// twice finds the same thread).
    /// A post in the forum (or media) channel `forum`, named `name`, whose
    /// first message is `message` (a message body). Returns the post's id:
    /// it is the thread's channel id, and its first message's id.
    pub async fn create_forum_post(
        &self,
        forum: &str,
        name: &str,
        message: &Value,
    ) -> Result<String, DiscordError> {
        let body = serde_json::json!({
            "name": name,
            "auto_archive_duration": 1440,
            "message": without_embeds(message),
        });
        let post = self
            .request(
                Method::POST,
                &format!("/channels/{forum}/threads"),
                Some(&body),
                true,
            )
            .await?;
        post["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DiscordError::Decode("forum post has no id".into()))
    }

    /// A post in the forum `forum`, named `name`, whose first message is
    /// `message` with one file attached (`message`'s `attachments` should
    /// name it as id 0). Returns the post's id.
    pub async fn create_forum_post_with_file(
        &self,
        forum: &str,
        name: &str,
        message: &Value,
        file_name: &str,
        mime: &str,
        bytes: &[u8],
    ) -> Result<String, DiscordError> {
        let payload = serde_json::json!({
            "name": name,
            "auto_archive_duration": 1440,
            "message": message,
        });
        let post = self
            .send(
                Method::POST,
                &format!("/channels/{forum}/threads"),
                Body::File {
                    payload: &payload,
                    name: file_name,
                    mime,
                    bytes,
                },
                true,
            )
            .await?;
        post["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DiscordError::Decode("forum post has no id".into()))
    }

    pub async fn start_thread(
        &self,
        channel: &str,
        message: &str,
        name: &str,
    ) -> Result<String, DiscordError> {
        let body = serde_json::json!({ "name": name, "auto_archive_duration": 1440 });
        match self
            .request(
                Method::POST,
                &format!("/channels/{channel}/messages/{message}/threads"),
                Some(&body),
                true,
            )
            .await
        {
            Ok(thread) => Ok(thread["id"].as_str().unwrap_or(message).to_string()),
            Err(DiscordError::Api {
                status: 400,
                message: why,
            }) if why.contains("already") => Ok(message.to_string()),
            Err(e) => Err(e),
        }
    }

    /// The bot's application (its flags say which privileged intents are
    /// switched on).
    pub async fn application(&self) -> Result<Value, DiscordError> {
        self.request(Method::GET, "/applications/@me", None, true)
            .await
    }

    /// Answer an interaction (it must be answered within three seconds).
    pub async fn interaction_callback(
        &self,
        id: &str,
        token: &str,
        body: &Value,
    ) -> Result<(), DiscordError> {
        self.request(
            Method::POST,
            &format!("/interactions/{id}/{token}/callback"),
            Some(body),
            false,
        )
        .await
        .map(|_| ())
    }

    /// Edit the message an answered interaction came from.
    pub async fn edit_original(
        &self,
        application: &str,
        token: &str,
        body: &Value,
    ) -> Result<(), DiscordError> {
        self.request(
            Method::PATCH,
            &format!("/webhooks/{application}/{token}/messages/@original"),
            Some(&without_embeds(body)),
            false,
        )
        .await
        .map(|_| ())
    }

    /// Edit an interaction's own answer (a deferred slash command's
    /// "thinking…") and return the message's id.
    pub async fn edit_original_message(
        &self,
        application: &str,
        token: &str,
        body: &Value,
    ) -> Result<String, DiscordError> {
        let answer = self
            .request(
                Method::PATCH,
                &format!("/webhooks/{application}/{token}/messages/@original"),
                Some(&without_embeds(body)),
                false,
            )
            .await?;
        Ok(answer["id"].as_str().unwrap_or_default().to_string())
    }

    /// The bot's application id.
    pub async fn application_id(&self) -> Result<String, DiscordError> {
        let app = self
            .request(Method::GET, "/applications/@me", None, true)
            .await?;
        app["id"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| DiscordError::Decode("the application has no id".into()))
    }

    /// Replace the application's slash commands in `guild` (or globally).
    pub async fn put_commands(
        &self,
        application: &str,
        guild: Option<&str>,
        commands: &Value,
    ) -> Result<(), DiscordError> {
        let path = match guild {
            Some(guild) => format!("/applications/{application}/guilds/{guild}/commands"),
            None => format!("/applications/{application}/commands"),
        };
        self.request(Method::PUT, &path, Some(commands), true)
            .await
            .map(|_| ())
    }

    /// A follow-up message for an answered interaction.
    pub async fn followup(
        &self,
        application: &str,
        token: &str,
        body: &Value,
    ) -> Result<(), DiscordError> {
        self.request(
            Method::POST,
            &format!("/webhooks/{application}/{token}"),
            Some(body),
            false,
        )
        .await
        .map(|_| ())
    }

    /// The bytes behind an attachment URL, refusing anything over `limit`.
    pub async fn download(&self, url: &str, limit: u64) -> Result<Vec<u8>, DiscordError> {
        let mut response = self
            .http
            .get(url)
            .header("User-Agent", USER_AGENT)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| self.http_err(e))?;
        if !response.status().is_success() {
            return Err(DiscordError::Api {
                status: response.status().as_u16(),
                message: "attachment download failed".into(),
            });
        }
        if response.content_length().is_some_and(|len| len > limit) {
            return Err(DiscordError::Decode(format!(
                "the file is larger than {limit} bytes"
            )));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| self.http_err(e))? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > limit {
                return Err(DiscordError::Decode(format!(
                    "the file is larger than {limit} bytes"
                )));
            }
        }
        Ok(bytes)
    }
}

/// Discord's `SUPPRESS_EMBEDS` message flag.
pub const SUPPRESS_EMBEDS: u64 = 1 << 2;

/// `body` (a message) with link embeds turned off: Discord would otherwise
/// fetch every URL a reply names, with nobody clicking it (an address can
/// carry data away). Every message and edit the bot writes goes through it.
pub(crate) fn without_embeds(body: &Value) -> Value {
    let mut body = body.clone();
    if let Some(map) = body.as_object_mut() {
        let flags = map.get("flags").and_then(Value::as_u64).unwrap_or(0);
        map.insert("flags".into(), (flags | SUPPRESS_EMBEDS).into());
    }
    body
}

/// Seconds as a rate-limit header gives them, when they are a number one
/// can wait for. `NaN` and `inf` parse as numbers, `NaN` passes every
/// clamp, and neither is a duration: making one of them panics (while the
/// limits are locked, which would fail every later request too).
fn seconds(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// How long a 429 says to wait, in seconds: the body's `retry_after`, else
/// the `Retry-After` header, else one second; never less than 50 ms or
/// more than a minute.
fn retry_after(body: &Value, header: Option<&str>) -> f64 {
    body["retry_after"]
        .as_f64()
        .filter(|v| v.is_finite())
        .or_else(|| header.and_then(seconds))
        .unwrap_or(1.0)
        .clamp(0.05, 60.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limit_times_that_are_no_numbers_are_ignored_not_panicked_on() {
        for raw in ["NaN", "nan", "inf", "-inf", "infinity", "soon", ""] {
            assert_eq!(seconds(raw), None, "{raw:?}");
            // A 429 with such a header waits the usual second.
            let wait = retry_after(&Value::Null, Some(raw));
            assert_eq!(wait, 1.0, "{raw:?}");
            let _ = Duration::from_secs_f64(wait);
        }
        assert_eq!(seconds(" 2.5 "), Some(2.5));
        assert_eq!(
            retry_after(&serde_json::json!({"retry_after": 0.3}), Some("9")),
            0.3
        );
        assert_eq!(retry_after(&Value::Null, Some("9")), 9.0);
        assert_eq!(retry_after(&Value::Null, Some("1e400")), 1.0);
        assert_eq!(retry_after(&Value::Null, Some("600")), 60.0);
        assert_eq!(retry_after(&Value::Null, Some("-3")), 0.05);

        // The bucket header: noted when it is a time, ignored (and the
        // limits left usable) when it is not.
        let rest = DiscordRest::new("http://x", "token");
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert("x-ratelimit-remaining", "0".parse().unwrap());
        headers.insert("x-ratelimit-reset-after", "NaN".parse().unwrap());
        rest.note_limits("POST /channels/1/messages", &headers);
        assert!(rest.limits.lock().unwrap().routes.is_empty());
        headers.insert("x-ratelimit-reset-after", "0.2".parse().unwrap());
        rest.note_limits("POST /channels/1/messages", &headers);
        assert_eq!(rest.limits.lock().unwrap().routes.len(), 1);
    }

    #[test]
    fn message_ids_share_a_route_key() {
        assert_eq!(
            route_key(&Method::PATCH, "/channels/1/messages/22"),
            route_key(&Method::PATCH, "/channels/1/messages/33")
        );
        assert_ne!(
            route_key(&Method::POST, "/channels/1/messages"),
            route_key(&Method::POST, "/channels/2/messages")
        );
    }

    #[test]
    fn the_token_never_survives_scrubbing() {
        let rest = DiscordRest::new("http://x", "MTIz.abc.def-secret");
        let out = rest.scrub("failed with Bot MTIz.abc.def-secret in it");
        assert!(!out.contains("MTIz.abc.def-secret"), "{out}");
    }
}

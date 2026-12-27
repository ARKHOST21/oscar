//! Matrix transport over the client-server HTTP API.
//!
//! **Encryption policy:** a message never goes into an encrypted room in
//! plaintext — that is the one failure mode that makes the whole gateway
//! untrustworthy. With `MATRIX_E2EE=on` what is sent to a room with
//! `m.room.encryption` in its state is encrypted by the crypto layer
//! ([`crypto`]; reactions go in the clear, as other clients send them);
//! without it such a room is refused before anything is sent.

#![forbid(unsafe_code)]

pub mod crypto;
pub mod format;
pub mod media;
pub mod platform;

pub use platform::MatrixPlatform;

use async_trait::async_trait;
use oscar_core::Secret;
use oscar_gateway::{GatewayError, Inbound, Media, MediaKind, OutboundMedia, Transport};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Mutex;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum MatrixError {
    #[error("missing environment variable {0}")]
    MissingEnv(&'static str),
    #[error("http: {0}")]
    Http(String),
    #[error("matrix returned HTTP {status}: {body}")]
    Status { status: u16, body: String },
    #[error("decode: {0}")]
    Decode(String),
    #[error("e2ee: {0}")]
    Crypto(String),
}

pub(crate) fn encode_segment(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let ch = byte as char;
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_' | '~') {
            out.push(ch);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// How long the homeserver gets to answer one request, by default
/// (`MATRIX_REQUEST_TIMEOUT` changes it). Every request has a limit: a
/// homeserver that takes a request and never answers (a restart at the
/// wrong moment, a connection that died without a word) costs that one
/// request, never the turn or the gateway. Uploads, downloads and `/sync`
/// get a multiple of it.
pub const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// The shortest and longest `MATRIX_REQUEST_TIMEOUT`, in seconds.
pub const REQUEST_TIMEOUT_RANGE: std::ops::RangeInclusive<u64> = 1..=600;

/// How long connecting to the homeserver may take, at most.
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// The slowest link a file is still sent over: an upload gets a second
/// more for every this many bytes (64 kbit/s), so a large file on a slow
/// link that works is not cut off by a limit made for small ones.
pub const SLOWEST_UPLOAD: usize = 8 * 1024;

/// A request that did not get its answer: said plainly when the homeserver
/// took longer than `within` (or, to be reached at all, longer than
/// connecting may take).
pub(crate) fn http_error(e: reqwest::Error, within: std::time::Duration) -> MatrixError {
    if e.is_timeout() {
        return MatrixError::Http(timed_out(e.is_connect(), within));
    }
    MatrixError::Http(e.to_string())
}

/// What a request that ran out of time says: while `connecting` the limit
/// that ran out is the one on connecting, when that is the shorter one.
fn timed_out(connecting: bool, within: std::time::Duration) -> String {
    let (what, within) = if connecting {
        ("could not be reached", within.min(CONNECT_TIMEOUT))
    } else {
        ("did not answer", within)
    };
    format!("the homeserver {what} within {}s", within.as_secs().max(1))
}

/// Nothing of a file came for `pause`.
fn stood_still(pause: std::time::Duration) -> MatrixError {
    MatrixError::Http(format!(
        "the homeserver did not answer within {}s (nothing of the file came for that long)",
        pause.as_secs().max(1)
    ))
}

/// The HTTP client every homeserver request goes through: Oscar's HTTPS
/// trust, and a limit on connecting.
fn http_builder() -> reqwest::ClientBuilder {
    oscar_net::builder().connect_timeout(CONNECT_TIMEOUT)
}

pub struct MatrixClient {
    base: String,
    token: Secret,
    http: reqwest::Client,
    /// How long one request may take ([`REQUEST_TIMEOUT`]).
    timeout: std::time::Duration,
    seq: std::sync::atomic::AtomicU64,
    /// The largest download (`MATRIX_MAX_MEDIA_MB`; default
    /// [`media::MAX_MEDIA_BYTES`]).
    max_media: std::sync::atomic::AtomicUsize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reaction {
    pub room: String,
    pub sender: String,
    pub target: String,
    pub key: String,
}

impl Reaction {
    /// Once / for the session / deny, or `None` for an unrecognised key.
    pub fn choice(&self) -> Option<oscar_gateway::Choice> {
        oscar_gateway::Choice::from_reaction(&self.key)
    }

    /// `Some(true)` = allow, `Some(false)` = deny, `None` = unrecognised key.
    /// Unrecognised keys are ignored, which is the fail-closed direction.
    pub fn decision(&self) -> Option<bool> {
        // Clients attach a variation selector (U+FE0F) to emoji; Element sends
        // "✅️" (U+2705 U+FE0F), not bare "✅".
        let key: String = self
            .key
            .trim()
            .chars()
            .filter(|c| !matches!(c, '\u{fe0f}' | '\u{fe0e}'))
            .collect();
        match key.trim() {
            "✅" | "✔" | "☑" | "👍" | "yes" | "allow" | "y" => Some(true),
            "❌" | "✖" | "☒" | "👎" | "no" | "deny" | "n" => Some(false),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invite {
    pub room: String,
    pub inviter: String,
    pub encrypted: bool,
    /// Marked as a direct (private) chat by the inviter's client.
    pub direct: bool,
}

/// A thread is addressed as a room of its own, `<room>/<thread root>`, so
/// it gets its own conversation and replies go back into it. A room id ends
/// in its server name, which never holds a `/`.
pub fn thread_room(room: &str, root: &str) -> String {
    format!("{room}/{root}")
}

/// The room and thread root a room address stands for.
pub fn split_thread(room: &str) -> (&str, Option<&str>) {
    let Some(colon) = room.find(':') else {
        return (room, None);
    };
    match room[colon..].find("/$") {
        Some(at) => (&room[..colon + at], Some(&room[colon + at + 1..])),
        None => (room, None),
    }
}

/// Put an event in `thread` (when there is one), falling back to a reply to
/// its root for clients without threads.
fn in_thread(content: &mut serde_json::Value, thread: Option<&str>) {
    if let Some(root) = thread {
        content["m.relates_to"] = serde_json::json!({
            "rel_type": "m.thread",
            "event_id": root,
            "is_falling_back": true,
            "m.in_reply_to": {"event_id": root},
        });
    }
}

#[derive(Debug, Default, Clone)]
pub struct SyncBatch {
    pub next_batch: Option<String>,
    pub messages: Vec<Inbound>,
    /// For each message (same order as `messages`): what in it could name
    /// the bot.
    pub mentions: Vec<MentionSignals>,
    /// Display names seen in member events: (room, user) → name.
    pub names: Vec<(String, String, String)>,
    /// Room names seen in `m.room.name` events: (room, name).
    pub room_names: Vec<(String, String)>,
    pub invites: Vec<String>,
    /// Pending invites with who sent them and whether the room says it is
    /// encrypted (from the invite's stripped state).
    pub invite_details: Vec<Invite>,
    pub encrypted_rooms: BTreeSet<String>,
    pub reactions: Vec<Reaction>,
}

/// How long one request may wait out a homeserver's rate limit in all.
pub const RATE_LIMIT_PATIENCE: std::time::Duration = std::time::Duration::from_secs(60);

/// Send a request, waiting out rate limits. A homeserver answers 429
/// `M_LIMIT_EXCEEDED` with how long to wait (`retry_after_ms`, or a
/// `Retry-After` header); we wait that long and send again, up to
/// `patience` in all ([`RATE_LIMIT_PATIENCE`] for most requests; zero for
/// ones a later request supersedes, like progress edits). Event sends carry
/// a transaction id, so a resend can never post twice.
///
/// Each try gets `timeout` for its answer (headers and body): a homeserver
/// that never answers is an error, not a wait without end.
pub(crate) async fn send_patiently(
    build: impl Fn() -> reqwest::RequestBuilder,
    patience: std::time::Duration,
    timeout: std::time::Duration,
) -> Result<(reqwest::StatusCode, Vec<u8>), MatrixError> {
    let mut waited = std::time::Duration::ZERO;
    loop {
        let response = build()
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| http_error(e, timeout))?;
        let status = response.status();
        let header = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(std::time::Duration::from_secs);
        let bytes = response
            .bytes()
            .await
            .map_err(|e| http_error(e, timeout))?
            .to_vec();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            let wait = retry_after(&bytes)
                .or(header)
                .unwrap_or(std::time::Duration::from_secs(1))
                .clamp(
                    std::time::Duration::from_millis(50),
                    std::time::Duration::from_secs(30),
                );
            if waited + wait <= patience {
                tokio::time::sleep(wait).await;
                waited += wait;
                continue;
            }
        }
        return Ok((status, bytes));
    }
}

/// `retry_after_ms` from a 429 body.
fn retry_after(body: &[u8]) -> Option<std::time::Duration> {
    serde_json::from_slice::<serde_json::Value>(body)
        .ok()?
        .get("retry_after_ms")?
        .as_u64()
        .map(std::time::Duration::from_millis)
}

impl MatrixClient {
    pub fn new(homeserver: impl Into<String>, token: impl Into<String>) -> Self {
        Self {
            base: homeserver.into().trim_end_matches('/').to_string(),
            token: Secret::new(token),
            http: http_builder().build().unwrap_or_default(),
            timeout: REQUEST_TIMEOUT,
            seq: std::sync::atomic::AtomicU64::new(0),
            max_media: std::sync::atomic::AtomicUsize::new(media::MAX_MEDIA_BYTES),
        }
    }

    /// Give the homeserver `timeout` to answer a request instead of
    /// [`REQUEST_TIMEOUT`] (uploads, downloads and `/sync` get a multiple).
    pub fn with_request_timeout(mut self, timeout: std::time::Duration) -> Self {
        self.timeout = timeout.max(std::time::Duration::from_millis(1));
        self
    }

    /// How long the homeserver gets to answer one request.
    pub fn request_timeout(&self) -> std::time::Duration {
        self.timeout
    }

    /// A file gets this long whatever its size: for a download to start
    /// and for each further piece of it to come (it has no limit on the
    /// whole: as long as it moves it goes on), and for a small upload.
    fn media_timeout(&self) -> std::time::Duration {
        self.timeout * 6
    }

    /// An upload of `bytes` may take this long in all: [`Self::media_timeout`]
    /// and a second more for every [`SLOWEST_UPLOAD`] bytes, so a large
    /// file gets the time a slow link needs for it.
    pub fn upload_timeout(&self, bytes: usize) -> std::time::Duration {
        self.media_timeout() + std::time::Duration::from_secs((bytes / SLOWEST_UPLOAD) as u64)
    }

    /// A `/sync` may take this long: the first one (no `since`) carries
    /// every room's state.
    fn sync_timeout(&self, first: bool) -> std::time::Duration {
        self.timeout * if first { 10 } else { 2 }
    }

    /// Every request (the encryption layer's too) through `proxy`
    /// (`http://`, `https://`, `socks5://`, `socks5h://`). The URL never
    /// shows up in an error.
    pub fn with_proxy(mut self, proxy: &str) -> Result<Self, MatrixError> {
        oscar_gateway::check_proxy_url(proxy)
            .map_err(|why| MatrixError::Http(format!("MATRIX_PROXY: {why}")))?;
        let all = reqwest::Proxy::all(proxy.trim())
            .map_err(|_| MatrixError::Http("MATRIX_PROXY is not a usable proxy URL".into()))?;
        self.http = http_builder()
            .proxy(all)
            .build()
            .map_err(|_| MatrixError::Http("MATRIX_PROXY could not be set up".into()))?;
        Ok(self)
    }

    /// Download media up to `bytes` (instead of [`media::MAX_MEDIA_BYTES`]).
    pub fn with_max_media(self, bytes: usize) -> Self {
        self.max_media
            .store(bytes.max(1), std::sync::atomic::Ordering::Relaxed);
        self
    }

    /// The largest download.
    pub fn max_media(&self) -> usize {
        self.max_media.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn from_env() -> Result<Self, MatrixError> {
        let base = std::env::var("MATRIX_HOMESERVER")
            .map_err(|_| MatrixError::MissingEnv("MATRIX_HOMESERVER"))?;
        let token = std::env::var("MATRIX_ACCESS_TOKEN")
            .map_err(|_| MatrixError::MissingEnv("MATRIX_ACCESS_TOKEN"))?;
        Ok(Self::new(base, token))
    }

    pub fn homeserver(&self) -> &str {
        &self.base
    }

    /// [`send_patiently`] with the answer as text.
    async fn send_patiently(
        &self,
        build: impl Fn() -> reqwest::RequestBuilder,
        patience: std::time::Duration,
    ) -> Result<(reqwest::StatusCode, String), MatrixError> {
        let (status, bytes) = send_patiently(build, patience, self.timeout).await?;
        Ok((status, String::from_utf8_lossy(&bytes).into_owned()))
    }

    async fn get(&self, path: &str) -> Result<serde_json::Value, MatrixError> {
        self.get_within(path, self.timeout).await
    }

    /// A GET answered (headers and body) within `timeout`.
    async fn get_within(
        &self,
        path: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, MatrixError> {
        let response = self
            .http
            .get(format!("{}{}", self.base, path))
            .bearer_auth(self.token.expose())
            .timeout(timeout)
            .send()
            .await
            .map_err(|e| http_error(e, timeout))?;
        let status = response.status();
        // A good answer whose body is cut off or not sent in time is an
        // error of its own, not an empty answer that fails to parse.
        let text = match response.text().await {
            Ok(text) => text,
            Err(e) if status.is_success() => return Err(http_error(e, timeout)),
            Err(_) => String::new(),
        };
        if !status.is_success() {
            return Err(MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&text, 300),
            });
        }
        serde_json::from_str(&text).map_err(|e| MatrixError::Decode(e.to_string()))
    }

    /// A JSON request with no interesting answer (typing, receipts, redactions).
    async fn send_json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<(), MatrixError> {
        let url = format!("{}{}", self.base, path);
        let (status, text) = self
            .send_patiently(
                || {
                    self.http
                        .request(method.clone(), &url)
                        .bearer_auth(self.token.expose())
                        .json(body)
                },
                RATE_LIMIT_PATIENCE,
            )
            .await?;
        if !status.is_success() {
            return Err(MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&text, 300),
            });
        }
        Ok(())
    }

    /// Show (or stop showing) "is typing" as `user` in `room`.
    pub async fn set_typing(
        &self,
        room: &str,
        user: &str,
        typing: bool,
    ) -> Result<(), MatrixError> {
        let body = if typing {
            serde_json::json!({"typing": true, "timeout": 30000})
        } else {
            serde_json::json!({"typing": false})
        };
        self.send_json(
            reqwest::Method::PUT,
            &format!(
                "/_matrix/client/v3/rooms/{}/typing/{}",
                encode_segment(room),
                encode_segment(user)
            ),
            &body,
        )
        .await
    }

    /// Mark `event` as read.
    pub async fn read_receipt(&self, room: &str, event: &str) -> Result<(), MatrixError> {
        self.send_json(
            reqwest::Method::POST,
            &format!(
                "/_matrix/client/v3/rooms/{}/receipt/m.read/{}",
                encode_segment(room),
                encode_segment(event)
            ),
            &serde_json::json!({}),
        )
        .await
    }

    /// Redact (remove) one of our events, e.g. a reaction.
    pub async fn redact(&self, room: &str, event: &str, reason: &str) -> Result<(), MatrixError> {
        let txn = self.next_txn("redact");
        self.send_json(
            reqwest::Method::PUT,
            &format!(
                "/_matrix/client/v3/rooms/{}/redact/{}/{}",
                encode_segment(room),
                encode_segment(event),
                encode_segment(&txn)
            ),
            &serde_json::json!({"reason": reason}),
        )
        .await
    }

    /// Download media by `mxc://` URI: the authenticated media endpoint
    /// first, then the older unauthenticated one for servers without it.
    pub async fn download(&self, mxc: &str) -> Result<Vec<u8>, MatrixError> {
        let (server, id) = media::parse_mxc(mxc)?;
        let (server, id) = (encode_segment(server), encode_segment(id));
        let mut last = None;
        // No limit on the whole file (a large one on a slow link takes
        // what it takes): the answer has to start, and each further piece
        // to come, within this long.
        let within = self.media_timeout();
        for path in [
            format!("/_matrix/client/v1/media/download/{server}/{id}"),
            format!("/_matrix/media/v3/download/{server}/{id}"),
        ] {
            let asked = self
                .http
                .get(format!("{}{}", self.base, path))
                .bearer_auth(self.token.expose())
                .send();
            let response = tokio::time::timeout(within, asked)
                .await
                .map_err(|_| stood_still(within))?
                .map_err(|e| http_error(e, within))?;
            let status = response.status();
            if status.is_success() {
                let cap = self.max_media();
                if response.content_length().is_some_and(|n| n as usize > cap) {
                    return Err(MatrixError::Decode(format!(
                        "media is larger than {} MB",
                        cap / (1024 * 1024)
                    )));
                }
                // Read as it arrives, so a server that sends more than it
                // announced cannot make Oscar hold more than the cap.
                let mut response = response;
                let mut bytes = Vec::new();
                while let Some(chunk) = tokio::time::timeout(within, response.chunk())
                    .await
                    .map_err(|_| stood_still(within))?
                    .map_err(|e| http_error(e, within))?
                {
                    bytes.extend_from_slice(&chunk);
                    if bytes.len() > cap {
                        return Err(MatrixError::Decode("media is too large".into()));
                    }
                }
                return Ok(bytes);
            }
            let body = tokio::time::timeout(within, response.text())
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_default();
            let error = MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&body, 300),
            };
            // Only "this server has no such endpoint" moves on to the next.
            if !matches!(status.as_u16(), 400 | 404 | 405) {
                return Err(error);
            }
            last = Some(error);
        }
        Err(last.unwrap_or_else(|| MatrixError::Decode("download failed".into())))
    }

    /// Upload bytes to the media repository; returns the `mxc://` URI.
    /// `filename`: named to the server, or `None` (an attachment for an
    /// encrypted room, whose name stays inside the encrypted event).
    pub async fn upload(
        &self,
        bytes: Vec<u8>,
        mime: &str,
        filename: Option<&str>,
    ) -> Result<String, MatrixError> {
        let url = match filename {
            Some(name) => format!(
                "{}/_matrix/media/v3/upload?filename={}",
                self.base,
                encode_segment(name)
            ),
            None => format!("{}/_matrix/media/v3/upload", self.base),
        };
        let within = self.upload_timeout(bytes.len());
        let response = self
            .http
            .post(url)
            .bearer_auth(self.token.expose())
            .header(reqwest::header::CONTENT_TYPE, mime)
            .body(bytes)
            .timeout(within)
            .send()
            .await
            .map_err(|e| http_error(e, within))?;
        let status = response.status();
        let body = match response.text().await {
            Ok(body) => body,
            Err(e) if status.is_success() => return Err(http_error(e, within)),
            Err(_) => String::new(),
        };
        if !status.is_success() {
            return Err(MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&body, 300),
            });
        }
        let value: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| MatrixError::Decode(e.to_string()))?;
        value
            .get("content_uri")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| MatrixError::Decode("upload has no content_uri".into()))
    }

    pub async fn whoami(&self) -> Result<String, MatrixError> {
        let value = self.get("/_matrix/client/v3/account/whoami").await?;
        value
            .get("user_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| MatrixError::Decode("whoami has no user_id".into()))
    }

    pub async fn room_is_encrypted(&self, room: &str) -> Result<bool, MatrixError> {
        let path = format!(
            "/_matrix/client/v3/rooms/{}/state/m.room.encryption",
            encode_segment(room)
        );
        match self.get(&path).await {
            Ok(_) => Ok(true),
            Err(MatrixError::Status { status: 404, .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Send one event of `kind` with `content` under transaction id `txn`,
    /// waiting out rate limits.
    pub async fn send_event(
        &self,
        room: &str,
        kind: &str,
        content: &serde_json::Value,
        txn: &str,
    ) -> Result<String, MatrixError> {
        self.send_event_within(room, kind, content, txn, RATE_LIMIT_PATIENCE)
            .await
    }

    /// [`Self::send_event`], waiting out rate limits for at most `patience`.
    pub async fn send_event_within(
        &self,
        room: &str,
        kind: &str,
        content: &serde_json::Value,
        txn: &str,
        patience: std::time::Duration,
    ) -> Result<String, MatrixError> {
        let path = format!(
            "/_matrix/client/v3/rooms/{}/send/{}/{}",
            encode_segment(room),
            encode_segment(kind),
            encode_segment(txn)
        );
        let url = format!("{}{}", self.base, path);
        let (status, body) = self
            .send_patiently(
                || {
                    self.http
                        .put(&url)
                        .bearer_auth(self.token.expose())
                        .json(content)
                },
                patience,
            )
            .await?;
        if !status.is_success() {
            return Err(MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&body, 300),
            });
        }
        let value: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| MatrixError::Decode(e.to_string()))?;
        value
            .get("event_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| MatrixError::Decode("send has no event_id".into()))
    }

    fn next_txn(&self, prefix: &str) -> String {
        let seq = self.seq.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        format!("oscar-{prefix}-{}-{nonce}-{seq}", std::process::id())
    }

    /// The reaction content for an annotation on `target`.
    pub fn reaction_content(target: &str, key: &str) -> serde_json::Value {
        serde_json::json!({
            "m.relates_to": {"rel_type": "m.annotation", "event_id": target, "key": key}
        })
    }

    /// Add an annotation reaction to a message (plaintext rooms).
    pub async fn react(&self, room: &str, target: &str, key: &str) -> Result<(), MatrixError> {
        let txn = self.next_txn("react");
        self.send_event(
            room,
            "m.reaction",
            &Self::reaction_content(target, key),
            &txn,
        )
        .await
        .map(|_| ())
    }

    /// One event of a room, as the homeserver keeps it (encrypted in an
    /// encrypted room), answered within `timeout`.
    pub async fn event(
        &self,
        room: &str,
        event_id: &str,
        timeout: std::time::Duration,
    ) -> Result<serde_json::Value, MatrixError> {
        self.get_within(
            &format!(
                "/_matrix/client/v3/rooms/{}/event/{}",
                encode_segment(room),
                encode_segment(event_id)
            ),
            timeout,
        )
        .await
    }

    /// The latest edits (`m.replace`) of an event, newest first, answered
    /// within `timeout`.
    pub async fn edits(
        &self,
        room: &str,
        event_id: &str,
        timeout: std::time::Duration,
    ) -> Result<Vec<serde_json::Value>, MatrixError> {
        let value = self
            .get_within(
                &format!(
                    "/_matrix/client/v1/rooms/{}/relations/{}/m.replace?dir=b&limit=10",
                    encode_segment(room),
                    encode_segment(event_id)
                ),
                timeout,
            )
            .await?;
        Ok(value
            .get("chunk")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default())
    }

    /// Joined members of a room (the users whose devices get room keys).
    pub async fn room_members(&self, room: &str) -> Result<Vec<String>, MatrixError> {
        let value = self
            .get(&format!(
                "/_matrix/client/v3/rooms/{}/joined_members",
                encode_segment(room)
            ))
            .await?;
        Ok(value
            .get("joined")
            .and_then(|v| v.as_object())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default())
    }

    /// Accept an invite.
    pub async fn join(&self, room: &str) -> Result<(), MatrixError> {
        let response = self
            .http
            .post(format!(
                "{}/_matrix/client/v3/rooms/{}/join",
                self.base,
                encode_segment(room)
            ))
            .bearer_auth(self.token.expose())
            .json(&serde_json::json!({}))
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| http_error(e, self.timeout))?;
        if !response.status().is_success() {
            let status = response.status().as_u16();
            let body = response.text().await.unwrap_or_default();
            return Err(MatrixError::Status {
                status,
                body: oscar_gateway::error_body(&body, 200),
            });
        }
        Ok(())
    }

    /// Create a private, unencrypted room and invite one user.
    pub async fn create_room(&self, name: &str, invite: &str) -> Result<String, MatrixError> {
        let response = self
            .http
            .post(format!("{}/_matrix/client/v3/createRoom", self.base))
            .bearer_auth(self.token.expose())
            .json(&serde_json::json!({
                "name": name,
                "preset": "private_chat",
                "invite": [invite],
                "topic": "Oscar Agent test room",
            }))
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| http_error(e, self.timeout))?;
        let status = response.status();
        let body = match response.text().await {
            Ok(body) => body,
            Err(e) if status.is_success() => return Err(http_error(e, self.timeout)),
            Err(_) => String::new(),
        };
        if !status.is_success() {
            return Err(MatrixError::Status {
                status: status.as_u16(),
                body: oscar_gateway::error_body(&body, 300),
            });
        }
        let value: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| MatrixError::Decode(e.to_string()))?;
        value
            .get("room_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| MatrixError::Decode("createRoom has no room_id".into()))
    }

    pub async fn sync(&self, since: Option<&str>) -> Result<SyncBatch, MatrixError> {
        Ok(parse_sync(&self.sync_raw(since).await?))
    }

    /// The `/sync` response as JSON, for the crypto layer to read to-device
    /// events and decrypt timeline events before `parse_sync`. Answered at
    /// once, with what there is.
    pub async fn sync_raw(&self, since: Option<&str>) -> Result<serde_json::Value, MatrixError> {
        self.sync_waiting(since, std::time::Duration::ZERO).await
    }

    /// [`MatrixClient::sync_raw`], the homeserver holding its answer until
    /// something arrives, `wait` at most (which comes on top of the time the
    /// request gets). The first one (no `since`) never waits.
    pub async fn sync_waiting(
        &self,
        since: Option<&str>,
        wait: std::time::Duration,
    ) -> Result<serde_json::Value, MatrixError> {
        let wait = if since.is_some() {
            wait
        } else {
            std::time::Duration::ZERO
        };
        let mut path = format!("/_matrix/client/v3/sync?timeout={}", wait.as_millis());
        if let Some(since) = since {
            path.push_str(&format!("&since={}", encode_segment(since)));
        }
        self.get_within(&path, self.sync_timeout(since.is_none()) + wait)
            .await
    }

    /// `(user_id, device_id)` behind the access token.
    pub async fn whoami_device(&self) -> Result<(String, String), MatrixError> {
        let value = self.get("/_matrix/client/v3/account/whoami").await?;
        let field = |name: &str| {
            value
                .get(name)
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .ok_or_else(|| MatrixError::Decode(format!("whoami has no {name}")))
        };
        Ok((field("user_id")?, field("device_id")?))
    }

    /// Open the E2EE layer for this token's device: the crypto store under
    /// `root`, device keys published if needed, and the server's copy of our
    /// signing key checked against the local one.
    pub async fn open_crypto(
        &self,
        root: &std::path::Path,
        trust: crypto::Trust,
    ) -> Result<crypto::Crypto, MatrixError> {
        let (user, device) = self.whoami_device().await?;
        let crypto = crypto::Crypto::open_with(
            &self.base,
            self.token.expose(),
            &user,
            &device,
            root,
            trust,
            self.http.clone(),
            self.timeout,
        )
        .await?;
        crypto.check_published_key().await?;
        Ok(crypto)
    }
}

#[derive(Debug, Deserialize, Serialize)]
struct RawEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    event_id: Option<String>,
    #[serde(default)]
    sender: Option<String>,
    #[serde(default)]
    content: serde_json::Value,
}

pub fn parse_sync(value: &serde_json::Value) -> SyncBatch {
    let mut batch = SyncBatch {
        next_batch: value
            .get("next_batch")
            .and_then(|v| v.as_str())
            .map(str::to_string),
        ..Default::default()
    };

    if let Some(rooms) = value.get("rooms") {
        if let Some(joined) = rooms.get("join").and_then(|v| v.as_object()) {
            for (room_id, room) in joined {
                let has_encryption = ["/state/events", "/timeline/events"]
                    .iter()
                    .filter_map(|path| room.pointer(path).and_then(|v| v.as_array()))
                    .flatten()
                    .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("m.room.encryption"));
                if has_encryption {
                    batch.encrypted_rooms.insert(room_id.clone());
                }

                // Who is called what, and what the room is called, from the
                // state and the timeline.
                for event in ["/state/events", "/timeline/events"]
                    .iter()
                    .filter_map(|path| room.pointer(path).and_then(|v| v.as_array()))
                    .flatten()
                {
                    match event.get("type").and_then(|t| t.as_str()) {
                        Some("m.room.member") => {
                            if let (Some(user), Some(name)) = (
                                event.get("state_key").and_then(|v| v.as_str()),
                                event
                                    .pointer("/content/displayname")
                                    .and_then(|v| v.as_str()),
                            ) {
                                batch.names.push((
                                    room_id.clone(),
                                    user.to_string(),
                                    name.to_string(),
                                ));
                            }
                        }
                        Some("m.room.name") => {
                            if let Some(name) =
                                event.pointer("/content/name").and_then(|v| v.as_str())
                            {
                                batch.room_names.push((room_id.clone(), name.to_string()));
                            }
                        }
                        _ => {}
                    }
                }
                let Some(events) = room.pointer("/timeline/events").and_then(|v| v.as_array())
                else {
                    continue;
                };
                for event in events {
                    let Ok(event) = serde_json::from_value::<RawEvent>(event.clone()) else {
                        continue;
                    };
                    if event.kind == "m.reaction" {
                        let target = event
                            .content
                            .pointer("/m.relates_to/event_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or_default();
                        let key = event
                            .content
                            .get("m.relates_to")
                            .and_then(|r| r.get("key"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("");
                        if !target.is_empty() && !key.is_empty() {
                            batch.reactions.push(Reaction {
                                room: room_id.clone(),
                                sender: event.sender.clone().unwrap_or_default(),
                                target: target.to_string(),
                                key: key.to_string(),
                            });
                        }
                        continue;
                    }
                    if event.kind != "m.room.message" {
                        continue;
                    }
                    let kind = match event.content.get("msgtype").and_then(|v| v.as_str()) {
                        Some("m.text") | Some("m.notice") | Some("m.emote") => None,
                        Some("m.image") => Some(MediaKind::Image),
                        Some("m.audio") => Some(MediaKind::Audio),
                        Some("m.video") => Some(MediaKind::Video),
                        Some("m.file") => Some(MediaKind::File),
                        _ => continue,
                    };
                    // Notices are other bots' status lines: never input.
                    if event.content.get("msgtype").and_then(|v| v.as_str()) == Some("m.notice") {
                        continue;
                    }
                    let media = match kind {
                        None => None,
                        Some(kind) => match inbound_media(&event.content, kind) {
                            Some(media) => Some(media),
                            None => continue,
                        },
                    };
                    let Some(body) = event.content.get("body").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    // For media the body is a caption only when a separate
                    // file name is given and differs; otherwise it is the
                    // file name.
                    let text = match &media {
                        // A reply is the person's own words: without the
                        // message it answers, which a client may have put
                        // in front (that message comes as the reply's
                        // quote), so a command sent as a reply is one.
                        None if event
                            .content
                            .pointer("/m.relates_to/m.in_reply_to")
                            .is_some() =>
                        {
                            strip_reply_fallback(body)
                        }
                        None => body,
                        Some(_) => match event.content.get("filename").and_then(|v| v.as_str()) {
                            Some(name) if name != body => body,
                            _ => "",
                        },
                    };
                    let sender = event.sender.unwrap_or_default();
                    batch.messages.push(Inbound {
                        platform: "matrix".into(),
                        room: room_id.clone(),
                        text: text.to_string(),
                        // Only a thread is a thread: an edit or a reply also
                        // relates to an event.
                        thread: event
                            .content
                            .get("m.relates_to")
                            .filter(|r| {
                                r.get("rel_type").and_then(|v| v.as_str()) == Some("m.thread")
                            })
                            .and_then(|r| r.get("event_id"))
                            .and_then(|v| v.as_str())
                            .map(str::to_string),
                        mentioned: false,
                        meta: oscar_gateway::Meta {
                            reply_to: event
                                .content
                                .pointer("/m.relates_to/m.in_reply_to/event_id")
                                .and_then(|v| v.as_str())
                                .map(str::to_string),
                            ..Default::default()
                        },
                        event_id: event.event_id,
                        media,
                        sender,
                    });
                    batch.mentions.push(MentionSignals::of(&event.content));
                }
            }
        }
        if let Some(invited) = rooms.get("invite").and_then(|v| v.as_object()) {
            batch.invites = invited.keys().cloned().collect();
            for (room_id, room) in invited {
                let events = room
                    .pointer("/invite_state/events")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                let inviter = events.iter().find_map(|e| {
                    (e.get("type").and_then(|t| t.as_str()) == Some("m.room.member")
                        && e.pointer("/content/membership").and_then(|m| m.as_str())
                            == Some("invite"))
                    .then(|| e.get("sender").and_then(|s| s.as_str()).map(str::to_string))
                    .flatten()
                });
                let encrypted = events
                    .iter()
                    .any(|e| e.get("type").and_then(|t| t.as_str()) == Some("m.room.encryption"));
                let direct = events.iter().any(|e| {
                    e.get("type").and_then(|t| t.as_str()) == Some("m.room.member")
                        && e.pointer("/content/is_direct").and_then(|d| d.as_bool()) == Some(true)
                });
                if let Some(inviter) = inviter {
                    batch.invite_details.push(Invite {
                        room: room_id.clone(),
                        inviter,
                        encrypted,
                        direct,
                    });
                }
            }
        }
    }
    batch
}

/// What in a message could name the bot: the intentional mentions
/// (`m.mentions.user_ids`), the HTML (links to the bot), the body, and a
/// reply's fallback quote.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MentionSignals {
    pub user_ids: Vec<String>,
    pub formatted: String,
    pub body: String,
    /// The event the message replies to, if it is a reply.
    pub reply_to: Option<String>,
    /// [`MentionSignals::reply_to`] is only the fallback a thread message
    /// carries for clients without threads (`is_falling_back`), not a
    /// message the person chose to reply to.
    pub falling_back: bool,
    /// An edit (`m.replace`) of a message already answered: never a new
    /// message for the gateway.
    pub edit: bool,
}

impl MentionSignals {
    fn of(content: &serde_json::Value) -> Self {
        Self {
            user_ids: content
                .pointer("/m.mentions/user_ids")
                .and_then(|v| v.as_array())
                .map(|ids| {
                    ids.iter()
                        .filter_map(|v| v.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default(),
            formatted: content
                .get("formatted_body")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            body: content
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
            reply_to: content
                .pointer("/m.relates_to/m.in_reply_to/event_id")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            falling_back: content
                .pointer("/m.relates_to/is_falling_back")
                .and_then(|v| v.as_bool())
                == Some(true),
            edit: content
                .pointer("/m.relates_to/rel_type")
                .and_then(|v| v.as_str())
                == Some("m.replace"),
        }
    }

    /// Whether this names `bot` (a user id like `@oscar:server`): an
    /// intentional mention, a link to the bot, its id in the text, a reply
    /// quoting it, or the text opening with its name (`oscar: …`).
    pub fn names(&self, bot: &str, display: Option<&str>) -> bool {
        if self.user_ids.iter().any(|u| u == bot) {
            return true;
        }
        if self.formatted.contains(&format!("matrix.to/#/{bot}"))
            || self.formatted.contains(&format!("matrix.to/#/{}", encode_segment(bot)))
            || self.body.contains(bot)
            // The quote a client puts into a reply: "> <@oscar:server> …".
            || self.body.starts_with(&format!("> <{bot}>"))
        {
            return true;
        }
        let local = bot
            .trim_start_matches('@')
            .split(':')
            .next()
            .unwrap_or_default();
        let opens_with = |name: &str| {
            let name = name.trim().to_lowercase();
            let body = self.body.trim_start().to_lowercase();
            !name.is_empty()
                && body.starts_with(&name)
                && body[name.len()..]
                    .chars()
                    .next()
                    .is_some_and(|c| matches!(c, ':' | ',' | ' ' | '!' | '?'))
        };
        opens_with(local) || display.is_some_and(opens_with)
    }
}

/// What a message says, for quoting it to the model: its body (without the
/// quote an older client put in front of a reply), or what it was when it
/// is a file (`[a picture]`, `[a file: report.pdf]`). `None` for anything
/// else (a redacted message has no content).
pub fn quote_text(content: &serde_json::Value) -> Option<String> {
    let body = content.get("body").and_then(|v| v.as_str()).unwrap_or("");
    let named = |what: &str| {
        let name = content
            .get("filename")
            .and_then(|v| v.as_str())
            .unwrap_or(body)
            .trim();
        // A caption is a body beside a file name of its own.
        let caption = content
            .get("filename")
            .and_then(|v| v.as_str())
            .filter(|f| *f != body)
            .map(|_| body.trim())
            .filter(|c| !c.is_empty());
        match (what, caption) {
            ("file", Some(caption)) => format!("[a file: {name}] {caption}"),
            ("file", None) if !name.is_empty() => format!("[a file: {name}]"),
            ("file", None) => "[a file]".to_string(),
            (what, Some(caption)) => format!("[{what}] {caption}"),
            (what, None) => format!("[{what}]"),
        }
    };
    let text = match content.get("msgtype").and_then(|v| v.as_str())? {
        "m.text" | "m.notice" | "m.emote" => strip_reply_fallback(body).trim().to_string(),
        "m.image" => named("a picture"),
        "m.video" => named("a video"),
        "m.audio" if content.get("org.matrix.msc3245.voice").is_some() => named("a voice message"),
        "m.audio" => named("an audio file"),
        "m.file" => named("file"),
        _ => return None,
    };
    (!text.is_empty()).then_some(text)
}

/// `body` split into the quote older clients put in front of a reply
/// (`> <@alice:server> what she said` lines, then an empty line) and the
/// rest; no quote, and the whole body, when it has none.
fn split_reply_fallback(body: &str) -> (Option<&str>, &str) {
    if !body.starts_with("> <") {
        return (None, body);
    }
    match body.find("\n\n") {
        Some(end) if body[..end].lines().all(|l| l.starts_with('>')) => {
            (Some(&body[..end]), &body[end + 2..])
        }
        _ => (None, body),
    }
}

/// `body` without the quote older clients put in front of a reply.
fn strip_reply_fallback(body: &str) -> &str {
    split_reply_fallback(body).1
}

/// What the quote an older client put in front of a reply says: its lines
/// without their `> ` and without the `<sender>` it opens with (the
/// client wrote that, so it says nothing sure about who wrote the words).
/// `None` when there is no quote, or nothing in it.
pub fn reply_fallback_text(body: &str) -> Option<String> {
    let quote = split_reply_fallback(body).0?;
    let mut lines = quote.lines().map(|line| {
        let line = line.strip_prefix('>').unwrap_or(line);
        line.strip_prefix(' ').unwrap_or(line)
    });
    let first = lines.next().unwrap_or_default();
    let first = first
        .strip_prefix('<')
        .and_then(|f| f.split_once('>'))
        .map(|(_, words)| words.strip_prefix(' ').unwrap_or(words))
        .unwrap_or(first);
    let text = std::iter::once(first)
        .chain(lines)
        .collect::<Vec<_>>()
        .join("\n");
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The media of an `m.image` / `m.audio` / `m.video` / `m.file` event: plain
/// (`url`) or encrypted (`file`). `None` when it has no usable `mxc://`
/// reference.
fn inbound_media(content: &serde_json::Value, kind: MediaKind) -> Option<Media> {
    let (url, encryption) = match content.get("file") {
        Some(file) => (file.get("url")?.as_str()?, Some(file.clone())),
        None => (content.get("url")?.as_str()?, None),
    };
    if media::parse_mxc(url).is_err() {
        return None;
    }
    let info = content.get("info");
    let name = content
        .get("filename")
        .or_else(|| content.get("body"))
        .and_then(|v| v.as_str())
        .map(str::to_string);
    Some(Media {
        kind,
        url: url.to_string(),
        mime: info
            .and_then(|i| i.get("mimetype"))
            .and_then(|v| v.as_str())
            .map(str::to_string),
        name,
        size: info.and_then(|i| i.get("size")).and_then(|v| v.as_u64()),
        duration_ms: info
            .and_then(|i| i.get("duration"))
            .and_then(|v| v.as_u64()),
        voice: content.get("org.matrix.msc3245.voice").is_some(),
        encryption,
    })
}

/// A send that failed: temporary (network, 5xx) or not.
fn send_error(e: MatrixError) -> GatewayError {
    match e {
        MatrixError::Http(_) => GatewayError::Unavailable(e.to_string()),
        MatrixError::Status { status, .. } if status >= 500 => {
            GatewayError::Unavailable(e.to_string())
        }
        other => GatewayError::Transport(other.to_string()),
    }
}

/// A message body of `msgtype`, with Matrix HTML when `text` has Markdown.
fn text_content(msgtype: &str, text: &str) -> serde_json::Value {
    let mut content = serde_json::json!({"msgtype": msgtype, "body": text});
    if let Some(html) = format::markdown_html(text) {
        content["format"] = "org.matrix.custom.html".into();
        content["formatted_body"] = html.into();
    }
    content
}

/// Matrix transport. In an encrypted room it encrypts what it sends through
/// the crypto layer, except reactions, which go in the clear; without one it
/// refuses. A message is never sent into an encrypted room in plaintext.
pub struct MatrixTransport {
    client: std::sync::Arc<MatrixClient>,
    known_encrypted: Mutex<BTreeSet<String>>,
    crypto: Option<std::sync::Arc<crypto::Crypto>>,
    /// Our user id, looked up once (typing needs it).
    me: tokio::sync::OnceCell<String>,
    /// The 👀 reaction on each message being worked on, to take it back.
    working: Mutex<std::collections::HashMap<(String, String), String>>,
}

const REFUSED: &str = "encrypted room: end-to-end encryption is not enabled for this gateway";

/// How long the 👀 stays after the reply before it is taken back.
const WORKING_REACTION_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

impl MatrixTransport {
    pub fn new(client: MatrixClient) -> Self {
        Self {
            client: std::sync::Arc::new(client),
            known_encrypted: Mutex::new(BTreeSet::new()),
            crypto: None,
            me: tokio::sync::OnceCell::new(),
            working: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Encrypt in encrypted rooms instead of refusing them.
    pub fn with_crypto(mut self, crypto: std::sync::Arc<crypto::Crypto>) -> Self {
        self.crypto = Some(crypto);
        self
    }

    pub fn mark_encrypted(&self, room: &str) {
        self.known_encrypted
            .lock()
            .unwrap()
            .insert(room.to_string());
    }

    /// Encryption only ever turns on, so a positive answer is cached; a
    /// negative one is re-checked every time (a room can be upgraded).
    async fn is_encrypted(&self, room: &str) -> Result<bool, GatewayError> {
        if self.known_encrypted.lock().unwrap().contains(room) {
            return Ok(true);
        }
        match self.client.room_is_encrypted(room).await {
            Ok(true) => {
                self.mark_encrypted(room);
                Ok(true)
            }
            Ok(false) => Ok(false),
            Err(e) => Err(send_error(e)),
        }
    }

    async fn send_content(
        &self,
        room: &str,
        kind: &str,
        content: serde_json::Value,
        txn: &str,
    ) -> Result<String, GatewayError> {
        // A send carries its transaction id, so sending it again later can
        // never post twice: network trouble and server errors are worth a
        // retry.
        self.send_content_within(room, kind, content, txn, RATE_LIMIT_PATIENCE)
            .await
    }

    async fn send_content_within(
        &self,
        room: &str,
        kind: &str,
        content: serde_json::Value,
        txn: &str,
        patience: std::time::Duration,
    ) -> Result<String, GatewayError> {
        let transport = send_error;
        if !self.is_encrypted(room).await? {
            return self
                .client
                .send_event_within(room, kind, &content, txn, patience)
                .await
                .map_err(transport);
        }
        let Some(crypto) = &self.crypto else {
            return Err(GatewayError::Refused(REFUSED));
        };
        // Reactions go out in the clear even in encrypted rooms, as the usual
        // Matrix clients and libraries send them: the relation is visible to
        // the server either way, and a reaction taken back then stays a
        // reaction (clients just drop it) instead of an encrypted event that,
        // once redacted, shows as "Message deleted". Without end-to-end
        // encryption the room is refused above, reactions included.
        if kind == "m.reaction" {
            return self
                .client
                .send_event_within(room, kind, &content, txn, patience)
                .await
                .map_err(transport);
        }
        let members = self.client.room_members(room).await.map_err(transport)?;
        let encrypted = crypto
            .encrypt(room, &members, kind, &content)
            .await
            .map_err(transport)?;
        self.client
            .send_event_within(room, "m.room.encrypted", &encrypted, txn, patience)
            .await
            .map_err(transport)
    }
}

#[async_trait]
impl Transport for MatrixTransport {
    async fn send(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        let txn = self.client.next_txn("msg");
        self.send_keyed(room, text, &txn).await
    }

    /// A thread rooted at the opening message (a thread already has none).
    async fn open_thread(
        &self,
        room: &str,
        _title: &str,
        opening: &str,
    ) -> Result<Option<String>, GatewayError> {
        if split_thread(room).1.is_some() {
            return Ok(None);
        }
        let root = self.send(room, opening).await?;
        if root.is_empty() {
            return Ok(Some(room.to_string()));
        }
        Ok(Some(thread_room(room, &root)))
    }

    async fn send_keyed(&self, room: &str, text: &str, key: &str) -> Result<String, GatewayError> {
        let (room, thread) = split_thread(room);
        let mut content = text_content("m.text", text);
        in_thread(&mut content, thread);
        self.send_content(room, "m.room.message", content, key)
            .await
    }

    fn can_edit(&self) -> bool {
        true
    }

    /// Activity messages are `m.notice`: clients show them as bot status.
    async fn status(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        let (room, thread) = split_thread(room);
        let txn = self.client.next_txn("status");
        let mut content = text_content("m.notice", text);
        in_thread(&mut content, thread);
        self.send_content(room, "m.room.message", content, &txn)
            .await
    }

    /// An `m.replace` edit; clients without edit support see the "* " body.
    async fn edit(&self, room: &str, event_id: &str, text: &str) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        let txn = self.client.next_txn("edit");
        let mut content = text_content("m.notice", &format!("* {text}"));
        content["m.new_content"] = text_content("m.notice", text);
        content["m.relates_to"] =
            serde_json::json!({"rel_type": "m.replace", "event_id": event_id});
        // A rate-limited edit is not waited for: the next one replaces it,
        // and the progress keeps the change for then.
        self.send_content_within(
            room,
            "m.room.message",
            content,
            &txn,
            std::time::Duration::ZERO,
        )
        .await
        .map(|_| ())
    }

    /// A streamed reply is an `m.text` message edited with `m.replace`.
    /// Edits on the way are not waited for when rate-limited (the next one
    /// replaces them); the final one waits out the homeserver's limit.
    async fn edit_reply(
        &self,
        room: &str,
        event_id: &str,
        text: &str,
        last: bool,
    ) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        let txn = self.client.next_txn("edit");
        let mut content = text_content("m.text", &format!("* {text}"));
        content["m.new_content"] = text_content("m.text", text);
        content["m.relates_to"] =
            serde_json::json!({"rel_type": "m.replace", "event_id": event_id});
        let patience = if last {
            RATE_LIMIT_PATIENCE
        } else {
            std::time::Duration::ZERO
        };
        self.send_content_within(room, "m.room.message", content, &txn, patience)
            .await
            .map(|_| ())
    }

    /// A prompt nobody answered: its text gets the note (an `m.replace`
    /// edit). The reaction pills stay, as Matrix has no way to take
    /// another's view of them back, but the prompt now says they are of
    /// no use, and a pill pressed later answers nothing.
    async fn close_choices(
        &self,
        room: &str,
        event_id: &str,
        text: &str,
        note: &str,
    ) -> Result<(), GatewayError> {
        self.edit_reply(room, event_id, &format!("{text}\n\n{note}"), true)
            .await
    }

    async fn react(&self, room: &str, target: &str, key: &str) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        let txn = self.client.next_txn("react");
        self.send_content(
            room,
            "m.reaction",
            MatrixClient::reaction_content(target, key),
            &txn,
        )
        .await
        .map(|_| ())
    }

    fn typing_every(&self) -> std::time::Duration {
        // Each call shows the indicator for 30 s; refresh well before that.
        std::time::Duration::from_secs(20)
    }

    async fn typing(&self, room: &str) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        let transport = |e: MatrixError| GatewayError::Transport(e.to_string());
        let me = self
            .me
            .get_or_try_init(|| self.client.whoami())
            .await
            .map_err(transport)?;
        self.client
            .set_typing(room, me, true)
            .await
            .map_err(transport)
    }

    async fn stop_typing(&self, room: &str) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        let Some(me) = self.me.get() else {
            return Ok(());
        };
        self.client
            .set_typing(room, me, false)
            .await
            .map_err(|e| GatewayError::Transport(e.to_string()))
    }

    async fn read_receipt(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        self.client
            .read_receipt(room, event_id)
            .await
            .map_err(|e| GatewayError::Transport(e.to_string()))
    }

    async fn mark_working(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        let txn = self.client.next_txn("react");
        let reaction = self
            .send_content(
                room,
                "m.reaction",
                MatrixClient::reaction_content(event_id, "👀"),
                &txn,
            )
            .await?;
        if let Ok(mut working) = self.working.lock() {
            working.insert((room.to_string(), event_id.to_string()), reaction);
        }
        Ok(())
    }

    async fn mark_done(
        &self,
        room: &str,
        event_id: &str,
        outcome: oscar_gateway::TurnOutcome,
    ) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        let eyes = self
            .working
            .lock()
            .ok()
            .and_then(|mut w| w.remove(&(room.to_string(), event_id.to_string())));
        if let Some(eyes) = eyes {
            // Taken back a moment after the reply has landed (some clients
            // miss a reply that arrives together with the redaction).
            let client = self.client.clone();
            let room = room.to_string();
            tokio::spawn(async move {
                tokio::time::sleep(WORKING_REACTION_GRACE).await;
                let _ = client.redact(&room, &eyes, "processing complete").await;
            });
        }
        let key = match outcome {
            oscar_gateway::TurnOutcome::Done => "✅",
            oscar_gateway::TurnOutcome::Failed => "❌",
            oscar_gateway::TurnOutcome::Cancelled => return Ok(()),
        };
        self.react(room, event_id, key).await
    }

    /// ⚡ / ⏳ / ⏩ on the message, as a reaction.
    async fn acknowledge(
        &self,
        room: &str,
        event_id: &str,
        busy: oscar_gateway::Busy,
    ) -> Result<(), GatewayError> {
        self.react(room, event_id, busy.emoji()).await
    }

    /// Redact one of our own events.
    async fn delete(&self, room: &str, event_id: &str) -> Result<(), GatewayError> {
        let room = split_thread(room).0;
        self.client
            .redact(room, event_id, "cleaned up")
            .await
            .map_err(|e| GatewayError::Transport(e.to_string()))
    }

    fn download_limit(&self) -> Option<u64> {
        Some(self.client.max_media() as u64)
    }

    /// Download, and decrypt when the event carried an encrypted file.
    async fn fetch_media(&self, media: &Media) -> Result<Vec<u8>, GatewayError> {
        let transport = |e: MatrixError| GatewayError::Transport(e.to_string());
        let bytes = self.client.download(&media.url).await.map_err(transport)?;
        match &media.encryption {
            Some(file) => media::decrypt_attachment(&bytes, file).map_err(transport),
            None => Ok(bytes),
        }
    }

    /// Upload and post `m.image` / `m.audio` / `m.file`. In an encrypted room the file
    /// is encrypted before upload and the event (itself encrypted) carries
    /// the key; without E2EE such rooms are refused, as for text.
    async fn send_media(&self, room: &str, out: &OutboundMedia) -> Result<String, GatewayError> {
        let (room, thread) = split_thread(room);
        let transport = |e: MatrixError| GatewayError::Transport(e.to_string());
        let encrypted = self.is_encrypted(room).await?;
        if encrypted && self.crypto.is_none() {
            return Err(GatewayError::Refused(REFUSED));
        }
        let msgtype = match out.kind {
            MediaKind::Image => "m.image",
            MediaKind::Audio => "m.audio",
            MediaKind::Video => "m.video",
            MediaKind::File => "m.file",
        };
        let mut content = serde_json::json!({
            "msgtype": msgtype,
            "body": out.name,
            "filename": out.name,
            "info": {"mimetype": out.mime, "size": out.bytes.len()},
        });
        if encrypted {
            let (ciphertext, mut file) =
                media::encrypt_attachment(&out.bytes).map_err(transport)?;
            let url = self
                .client
                // No file name for the server: it is in the encrypted
                // event only.
                .upload(ciphertext, "application/octet-stream", None)
                .await
                .map_err(transport)?;
            file["url"] = url.into();
            content["file"] = file;
        } else {
            let url = self
                .client
                .upload(out.bytes.clone(), &out.mime, Some(&out.name))
                .await
                .map_err(transport)?;
            content["url"] = url.into();
        }
        if out.voice {
            // MSC3245: clients show it as a voice message, not a file.
            content["org.matrix.msc3245.voice"] = serde_json::json!({});
            content["org.matrix.msc1767.audio"] = serde_json::json!({});
        }
        in_thread(&mut content, thread);
        let txn = self.client.next_txn("media");
        self.send_content(room, "m.room.message", content, &txn)
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_timeout_names_the_limit_that_ran_out() {
        // Connecting has its own, shorter limit: that is the one named.
        assert_eq!(
            timed_out(true, Duration::from_secs(30)),
            "the homeserver could not be reached within 15s"
        );
        assert_eq!(
            timed_out(true, Duration::from_secs(5)),
            "the homeserver could not be reached within 5s"
        );
        assert_eq!(
            timed_out(false, Duration::from_secs(30)),
            "the homeserver did not answer within 30s"
        );
    }

    #[test]
    fn a_large_upload_gets_the_time_a_slow_link_needs() {
        let client = MatrixClient::new("http://x", "t");
        let flat = REQUEST_TIMEOUT * 6;
        assert_eq!(client.upload_timeout(0), flat);
        assert_eq!(client.upload_timeout(SLOWEST_UPLOAD - 1), flat);
        // 100 MB at 64 kbit/s: three and a half hours, and the flat part.
        assert_eq!(
            client.upload_timeout(100 * 1024 * 1024),
            flat + Duration::from_secs(12_800)
        );
    }
}

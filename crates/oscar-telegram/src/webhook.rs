//! Webhook mode (`telegram_mode = webhook`): Telegram posts each update to a
//! public HTTPS URL instead of being polled. TLS is the reverse proxy's job;
//! this listens on a local address (127.0.0.1 by default), answers only
//! `POST` on the URL's path, and checks the secret token Telegram echoes in
//! `X-Telegram-Bot-Api-Secret-Token` on every request before reading the
//! body. Accepted updates go to the platform through a channel.

use crate::{TelegramClient, TelegramError};
use oscar_core::Secret;
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// The largest update body taken.
const MAX_BODY: usize = 1024 * 1024;
/// The largest request head taken.
const MAX_HEAD: usize = 16 * 1024;
/// The default local address.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8443";

/// The path Telegram posts to: the URL's path (`/` when it has none).
pub fn path_of(url: &str) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let path = match rest.find('/') {
        Some(at) => &rest[at..],
        None => "/",
    };
    let path = path.split(['?', '#']).next().unwrap_or("/");
    if path.is_empty() {
        "/".into()
    } else {
        path.to_string()
    }
}

/// `addr:port`, or a bare port (on 127.0.0.1).
pub fn parse_listen(raw: &str) -> Result<SocketAddr, String> {
    let raw = raw.trim();
    if let Ok(port) = raw.parse::<u16>() {
        return Ok(SocketAddr::from(([127, 0, 0, 1], port)));
    }
    raw.parse::<SocketAddr>()
        .map_err(|_| format!("`{raw}` is not an address:port (e.g. 127.0.0.1:8443)"))
}

/// A secret token Telegram accepts: 1–256 of `A-Z a-z 0-9 _ -`.
pub fn valid_secret(secret: &str) -> bool {
    (1..=256).contains(&secret.len())
        && secret
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Equal without telling, by its timing, how much of `given` matched.
fn same(given: &[u8], expected: &[u8]) -> bool {
    let mut diff = given.len() ^ expected.len();
    for (i, b) in expected.iter().enumerate() {
        diff |= usize::from(given.get(i).copied().unwrap_or(0) ^ b);
    }
    diff == 0
}

/// Listen on `listen` for updates posted to `path` with `secret`; returns
/// the updates and the address actually bound.
pub async fn serve(
    listen: SocketAddr,
    path: String,
    secret: Secret,
) -> Result<(mpsc::Receiver<Value>, SocketAddr), String> {
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("cannot listen on {listen}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    let (tx, rx) = mpsc::channel(1024);
    let secret = std::sync::Arc::new(secret);
    let path = std::sync::Arc::new(path);
    tokio::spawn(async move {
        loop {
            // The port is let go once nobody takes updates any more (the
            // platform stopped, or is being started again).
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                () = tx.closed() => return,
            };
            let Ok((stream, _)) = accepted else {
                continue;
            };
            let (tx, secret, path) = (tx.clone(), secret.clone(), path.clone());
            tokio::spawn(async move {
                let _ = tokio::time::timeout(
                    Duration::from_secs(15),
                    one(stream, &path, secret.expose(), &tx),
                )
                .await;
            });
        }
    });
    Ok((rx, bound))
}

/// One request: the status sent back.
async fn one(
    mut stream: tokio::net::TcpStream,
    path: &str,
    secret: &str,
    tx: &mpsc::Sender<Value>,
) -> u16 {
    let status = match read_update(&mut stream, path, secret).await {
        Ok(update) => {
            if tx.send(update).await.is_err() {
                503
            } else {
                200
            }
        }
        Err(status) => status,
    };
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        503 => "Service Unavailable",
        _ => "Bad Request",
    };
    let _ = stream
        .write_all(
            format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await;
    let _ = stream.shutdown().await;
    status
}

/// Read and check one request; the update, or the status to refuse with.
async fn read_update(
    stream: &mut tokio::net::TcpStream,
    path: &str,
    secret: &str,
) -> Result<Value, u16> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let head_end = loop {
        let n = stream.read(&mut chunk).await.map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(at) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if buf.len() > MAX_HEAD {
            return Err(413);
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let mut request = lines.next().unwrap_or("").split_whitespace();
    let (method, target) = (request.next().unwrap_or(""), request.next().unwrap_or(""));
    let target = target.split('?').next().unwrap_or("");
    if target != path {
        return Err(404);
    }
    if method != "POST" {
        return Err(405);
    }
    let header = |name: &str| {
        head.lines().skip(1).find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.trim()
                .eq_ignore_ascii_case(name)
                .then(|| value.trim().to_string())
        })
    };
    // The secret first: nothing more is read from a request without it.
    let given = header("x-telegram-bot-api-secret-token").unwrap_or_default();
    if !same(given.as_bytes(), secret.as_bytes()) {
        return Err(401);
    }
    let length: usize = header("content-length")
        .and_then(|v| v.parse().ok())
        .ok_or(400u16)?;
    if length > MAX_BODY {
        return Err(413);
    }
    let mut body = buf[head_end + 4..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).await.map_err(|_| 400u16)?;
        if n == 0 {
            return Err(400);
        }
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    let update: Value = serde_json::from_slice(&body).map_err(|_| 400u16)?;
    if update["update_id"].as_i64().is_none() {
        return Err(400);
    }
    Ok(update)
}

impl TelegramClient {
    /// Point the bot's updates at `url`, with `secret` echoed on every
    /// request (messages and button presses only).
    pub async fn set_webhook(&self, url: &str, secret: &str) -> Result<(), TelegramError> {
        self.call(
            "setWebhook",
            &json!({
                "url": url,
                "secret_token": secret,
                "allowed_updates": ["message", "callback_query"],
                "drop_pending_updates": false,
            }),
        )
        .await
        .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_listen_addresses_and_secrets() {
        assert_eq!(path_of("https://bot.example.org/telegram"), "/telegram");
        assert_eq!(path_of("https://bot.example.org"), "/");
        assert_eq!(path_of("https://bot.example.org/a/b?x=1"), "/a/b");
        assert_eq!(
            parse_listen("8443").unwrap(),
            "127.0.0.1:8443".parse().unwrap()
        );
        assert_eq!(
            parse_listen("0.0.0.0:9000").unwrap(),
            "0.0.0.0:9000".parse().unwrap()
        );
        assert!(parse_listen("somewhere").is_err());
        assert!(valid_secret("abc-DEF_123"));
        assert!(!valid_secret("with space"));
        assert!(!valid_secret(""));
        assert!(same(b"secret", b"secret"));
        assert!(!same(b"secre", b"secret"));
        assert!(!same(b"secrex", b"secret"));
        assert!(!same(b"", b"secret"));
    }
}

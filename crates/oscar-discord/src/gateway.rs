//! The Discord Gateway (v10, JSON, no compression) as a background task.
//!
//! It identifies (or resumes a stored session), heartbeats on Discord's
//! interval with a random first beat, treats a missing heartbeat ACK as a
//! dead connection, follows `RECONNECT` and `INVALID_SESSION`, resumes at
//! `resume_gateway_url` with the last sequence number, and backs off with
//! jitter when connecting fails. Close codes that retrying cannot fix (a
//! refused token, intents the application may not use) end the task with
//! an explanation.

use crate::rest::DiscordRest;
use futures_util::{SinkExt, StreamExt};
use oscar_core::Secret;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

pub const GUILDS: u64 = 1 << 0;
pub const GUILD_MESSAGES: u64 = 1 << 9;
pub const DIRECT_MESSAGES: u64 = 1 << 12;
/// Privileged: must be switched on for the application in the developer
/// portal, or Discord closes the connection with 4014.
pub const MESSAGE_CONTENT: u64 = 1 << 15;

/// Where a session can be resumed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resume {
    pub session_id: String,
    pub seq: u64,
    pub url: String,
}

impl Resume {
    pub fn to_cursor(&self) -> String {
        json!({ "session_id": self.session_id, "seq": self.seq, "url": self.url }).to_string()
    }

    pub fn from_cursor(cursor: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(cursor).ok()?;
        Some(Self {
            session_id: value["session_id"].as_str()?.to_string(),
            seq: value["seq"].as_u64()?,
            url: value["url"].as_str()?.to_string(),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The session is live (`READY`, or `RESUMED` after a resume).
    Ready { resumed: bool },
    /// A dispatch, with where the session can be resumed after it.
    Dispatch {
        kind: String,
        data: Value,
        resume: Option<Resume>,
    },
    /// The gateway gave up; the text says why and what to change.
    Fatal(String),
}

pub struct Config {
    pub url: String,
    pub token: Secret,
    pub intents: u64,
    /// Answers component interactions with a deferred update the moment
    /// they arrive, so Discord's three-second deadline never depends on how
    /// busy the rest of the gateway is.
    pub defer: Option<Arc<DiscordRest>>,
    /// `DISCORD_PROXY`: the websocket goes through it (an HTTP proxy with
    /// CONNECT, or SOCKS5).
    pub proxy: Option<Secret>,
}

enum End {
    /// Connect again; resume when the session is still valid.
    Reconnect,
    /// Connect again with a new session.
    Fresh,
    /// Connecting or talking failed; back off first.
    Failed(String),
    Fatal(String),
    /// Nobody listens any more.
    Closed,
}

/// A fraction in [0, 1) from fresh randomness.
fn jitter() -> f64 {
    let (high, low) = uuid::Uuid::new_v4().as_u64_pair();
    ((high ^ low) >> 11) as f64 / (1u64 << 53) as f64
}

fn tls() -> Result<Arc<rustls::ClientConfig>, String> {
    // The bundled roots, the system store and any configured ca_bundle.
    let roots = oscar_net::root_store();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| format!("TLS setup: {e}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

fn with_query(url: &str) -> String {
    if url.contains('?') {
        format!("{url}&v=10&encoding=json")
    } else {
        format!("{}/?v=10&encoding=json", url.trim_end_matches('/'))
    }
}

/// What a close code means for the next step.
fn on_close(code: u16) -> End {
    match code {
        // The session cannot be resumed: identify again.
        4007 | 4009 => End::Fresh,
        4004 => {
            End::Fatal("Discord refused the bot token (close 4004); check DISCORD_BOT_TOKEN".into())
        }
        4010 | 4011 => End::Fatal(format!(
            "Discord wants this bot sharded (close {code}); Oscar runs one shard"
        )),
        4012 => End::Fatal("Discord refused the gateway version (close 4012)".into()),
        4013 => End::Fatal("Discord refused the gateway intents as invalid (close 4013)".into()),
        4014 => End::Fatal(
            "Discord refused a privileged intent (close 4014): in the Developer Portal, open the \
             application, then Bot, and switch on Message Content Intent under Privileged Gateway \
             Intents. Or set DISCORD_MESSAGE_CONTENT=off: direct messages and @mentions still work \
             without it."
                .into(),
        ),
        _ => End::Reconnect,
    }
}

/// Start the gateway. Events arrive on the returned channel; the task ends
/// when the receiver is dropped or after a [`Event::Fatal`].
pub fn spawn(config: Config, resume: Option<Resume>) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(256);
    tokio::spawn(run(config, resume, tx));
    rx
}

async fn run(config: Config, mut resume: Option<Resume>, tx: mpsc::Sender<Event>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let url = resume
            .as_ref()
            .map(|r| r.url.clone())
            .unwrap_or_else(|| config.url.clone());
        let mut live = false;
        let why = match session(&config, &url, &mut resume, &tx, &mut live).await {
            End::Closed => return,
            End::Fatal(why) => {
                let _ = tx.send(Event::Fatal(why)).await;
                return;
            }
            End::Fresh => {
                resume = None;
                None
            }
            End::Reconnect => None,
            End::Failed(why) => Some(why),
        };
        if tx.is_closed() {
            return;
        }
        if live {
            // The session worked: reconnect after a short, jittered pause.
            backoff = Duration::from_secs(1);
            tokio::time::sleep(Duration::from_millis(200 + (jitter() * 800.0) as u64)).await;
        } else {
            // It never got going: wait longer each time, so a flapping
            // connection cannot spend Discord's daily identify budget.
            let wait = backoff.mul_f64(1.0 + jitter());
            eprintln!(
                "discord: {}; reconnecting in {:.1}s",
                why.as_deref()
                    .unwrap_or("the gateway closed the connection"),
                wait.as_secs_f64()
            );
            tokio::time::sleep(wait).await;
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    }
}

async fn session(
    config: &Config,
    url: &str,
    resume: &mut Option<Resume>,
    tx: &mpsc::Sender<Event>,
    live: &mut bool,
) -> End {
    let connector = match tls() {
        Ok(c) => tokio_tungstenite::Connector::Rustls(c),
        Err(e) => return End::Fatal(e),
    };
    let connect = async {
        let url = with_query(url);
        match &config.proxy {
            None => {
                tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(connector))
                    .await
                    .map_err(|e| e.to_string())
            }
            Some(proxy) => {
                let tcp =
                    oscar_gateway::proxy::tunnel(proxy.expose(), "DISCORD_PROXY", &url).await?;
                tokio_tungstenite::client_async_tls_with_config(url, tcp, None, Some(connector))
                    .await
                    .map_err(|e| e.to_string())
            }
        }
    };
    let (stream, _) = match tokio::time::timeout(Duration::from_secs(20), connect).await {
        Ok(Ok(ok)) => ok,
        Ok(Err(e)) => return End::Failed(format!("cannot connect to the gateway: {e}")),
        Err(_) => return End::Failed("timed out connecting to the gateway".into()),
    };
    let (mut sink, mut source) = stream.split();

    // Hello first: it carries the heartbeat interval.
    let interval = loop {
        match tokio::time::timeout(Duration::from_secs(20), source.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                let value: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                if value["op"] == 10 {
                    break Duration::from_millis(
                        value["d"]["heartbeat_interval"].as_u64().unwrap_or(41_250),
                    );
                }
            }
            Ok(Some(Ok(Message::Close(frame)))) => {
                return frame.map_or(End::Reconnect, |f| on_close(f.code.into()));
            }
            Ok(Some(Ok(_))) => {}
            Ok(Some(Err(e))) => return End::Failed(format!("gateway: {e}")),
            Ok(None) => return End::Failed("the gateway closed before saying hello".into()),
            Err(_) => return End::Failed("no hello from the gateway".into()),
        }
    };

    let hello_reply = match resume.as_ref() {
        Some(r) => json!({"op": 6, "d": {
            "token": config.token.expose(), "session_id": r.session_id, "seq": r.seq,
        }}),
        None => json!({"op": 2, "d": {
            "token": config.token.expose(),
            "intents": config.intents,
            "properties": {"os": std::env::consts::OS, "browser": "oscar", "device": "oscar"},
        }}),
    };
    if let Err(e) = sink
        .send(Message::Text(hello_reply.to_string().into()))
        .await
    {
        return End::Failed(format!("gateway: {e}"));
    }

    let mut seq: Option<u64> = resume.as_ref().map(|r| r.seq);
    let mut acked = true;
    let first = interval.mul_f64(jitter());
    let beat = tokio::time::sleep(first);
    tokio::pin!(beat);

    let close = |code: u16| {
        Message::Close(Some(CloseFrame {
            code: CloseCode::from(code),
            reason: "".into(),
        }))
    };

    loop {
        tokio::select! {
            _ = &mut beat => {
                if !acked {
                    // No ACK for the last beat: the connection is dead even if
                    // the socket is not. Close without ending the session.
                    let _ = sink.send(close(4000)).await;
                    return End::Reconnect;
                }
                acked = false;
                let payload = json!({"op": 1, "d": seq});
                if sink.send(Message::Text(payload.to_string().into())).await.is_err() {
                    return End::Reconnect;
                }
                beat.as_mut().reset(tokio::time::Instant::now() + interval);
            }
            message = source.next() => {
                let text = match message {
                    Some(Ok(Message::Text(text))) => text.to_string(),
                    Some(Ok(Message::Close(frame))) => {
                        return frame.map_or(End::Reconnect, |f| on_close(f.code.into()));
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return End::Failed(format!("gateway: {e}")),
                    None => return End::Reconnect,
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                match value["op"].as_u64() {
                    Some(0) => {
                        if let Some(s) = value["s"].as_u64() {
                            seq = Some(s);
                            if let Some(r) = resume.as_mut() {
                                r.seq = s;
                            }
                        }
                        let kind = value["t"].as_str().unwrap_or_default().to_string();
                        let data = value["d"].clone();
                        match kind.as_str() {
                            "READY" => {
                                *resume = Some(Resume {
                                    session_id: data["session_id"].as_str().unwrap_or_default().to_string(),
                                    seq: seq.unwrap_or(0),
                                    url: data["resume_gateway_url"].as_str().unwrap_or(url).to_string(),
                                });
                                *live = true;
                                if tx.send(Event::Ready { resumed: false }).await.is_err() {
                                    return End::Closed;
                                }
                            }
                            "RESUMED" => {
                                *live = true;
                                if tx.send(Event::Ready { resumed: true }).await.is_err() {
                                    return End::Closed;
                                }
                            }
                            _ => {
                                if kind == "INTERACTION_CREATE" && data["type"] == 3 {
                                    defer(config, &data, json!({ "type": 6 })).await;
                                }
                                // A slash command: "thinking…" until the
                                // reply replaces it.
                                if kind == "INTERACTION_CREATE" && data["type"] == 2 {
                                    defer(config, &data, json!({ "type": 5 })).await;
                                }
                                let event = Event::Dispatch { kind, data, resume: resume.clone() };
                                if tx.send(event).await.is_err() {
                                    return End::Closed;
                                }
                            }
                        }
                    }
                    // Discord asks for a beat now.
                    Some(1) => {
                        let payload = json!({"op": 1, "d": seq});
                        if sink.send(Message::Text(payload.to_string().into())).await.is_err() {
                            return End::Reconnect;
                        }
                    }
                    Some(7) => {
                        let _ = sink.send(close(4000)).await;
                        return End::Reconnect;
                    }
                    Some(9) => {
                        if value["d"].as_bool() != Some(true) {
                            *resume = None;
                        }
                        let _ = sink.send(close(4000)).await;
                        // Discord asks for a random 1-5 s wait before identifying again.
                        tokio::time::sleep(Duration::from_millis(1000 + (jitter() * 4000.0) as u64)).await;
                        return End::Reconnect;
                    }
                    Some(11) => acked = true,
                    _ => {}
                }
            }
        }
        if tx.is_closed() {
            // Not 1000: that would end the session, and the next process
            // should be able to resume it.
            let _ = sink.send(close(4000)).await;
            return End::Closed;
        }
    }
}

/// Acknowledge a button press at once (deferred update: no visible change);
/// the press is answered properly once the gateway has decided on it. This
/// finishes before the press is passed on, so the answer can never overtake
/// the acknowledgement. Discord allows three seconds; waiting longer than
/// that is pointless and would hold up the heartbeat.
async fn defer(config: &Config, data: &Value, answer: Value) {
    let Some(rest) = &config.defer else {
        return;
    };
    let (Some(id), Some(token)) = (data["id"].as_str(), data["token"].as_str()) else {
        return;
    };
    let ack = rest.interaction_callback(id, token, &answer);
    match tokio::time::timeout(Duration::from_millis(2500), ack).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => eprintln!("discord: could not acknowledge an interaction: {e}"),
        Err(_) => eprintln!("discord: acknowledging an interaction took too long"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resume_state_round_trips_as_a_cursor() {
        let r = Resume {
            session_id: "abc".into(),
            seq: 42,
            url: "wss://resume.example".into(),
        };
        assert_eq!(Resume::from_cursor(&r.to_cursor()), Some(r));
        assert_eq!(Resume::from_cursor("garbage"), None);
    }

    #[test]
    fn urls_get_the_version_query() {
        assert_eq!(
            with_query("wss://gateway.discord.gg"),
            "wss://gateway.discord.gg/?v=10&encoding=json"
        );
        assert_eq!(
            with_query("wss://gateway.discord.gg/"),
            "wss://gateway.discord.gg/?v=10&encoding=json"
        );
        assert_eq!(
            with_query("ws://127.0.0.1:9/x?a=1"),
            "ws://127.0.0.1:9/x?a=1&v=10&encoding=json"
        );
    }

    #[test]
    fn close_codes_that_cannot_be_retried_are_fatal() {
        assert!(matches!(on_close(4004), End::Fatal(_)));
        match on_close(4014) {
            End::Fatal(why) => assert!(why.contains("Message Content Intent"), "{why}"),
            _ => panic!("4014 must be fatal"),
        }
        assert!(matches!(on_close(4000), End::Reconnect));
        assert!(matches!(on_close(4009), End::Fresh));
        let j = jitter();
        assert!((0.0..1.0).contains(&j));
    }
}

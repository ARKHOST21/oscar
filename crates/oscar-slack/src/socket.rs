//! Slack's Socket Mode as a background task: it asks for a websocket URL
//! (`apps.connections.open`, app-level token), waits for `hello`,
//! acknowledges every envelope by its `envelope_id` the moment it arrives
//! (Slack sends it again otherwise). When Slack says `disconnect` (it
//! refreshes connections every few hours) the next connection is opened
//! before the old one closes; when the socket drops, or nothing has come for
//! a while, it connects again. Failing connections back off
//! with jitter; a refused token, or Socket Mode switched off, ends the task
//! with what to change.

use crate::api::{SlackApi, SlackError};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// A ping goes out this often; Slack pings too.
const PING_EVERY: Duration = Duration::from_secs(30);
/// Nothing at all for this long: the connection is dead even if the
/// socket is not.
const SILENT_FOR: Duration = Duration::from_secs(100);
/// A connection being replaced is read until it has been quiet this long,
const DRAIN_FOR: Duration = Duration::from_millis(300);
/// and for at most this long in all, so steady traffic on it cannot keep
/// the new one waiting.
const DRAIN_AT_MOST: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A connection is live (`hello`).
    Ready,
    /// An envelope, already acknowledged: its `type` (`events_api`,
    /// `interactive`, `slash_commands`) and `payload`.
    Envelope { kind: String, payload: Value },
    /// Socket Mode gave up; the text says why and what to change.
    Fatal(String),
}

enum End {
    /// Connect again soon (Slack asked, or a live connection dropped).
    Reconnect,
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

/// What a refused `apps.connections.open` means.
fn refused(e: &SlackError) -> Option<String> {
    match e {
        SlackError::Missing(_) | SlackError::Setting(_) => Some(e.to_string()),
        _ if e.code() == Some("not_allowed_token_type") => Some(
            "Slack refused SLACK_APP_TOKEN for Socket Mode: it must be an app-level token \
             (xapp-…) with the connections:write scope (Basic Information, App-Level Tokens)"
                .into(),
        ),
        _ if e.is_unauthorized() => Some(format!(
            "{e}: check SLACK_APP_TOKEN (an app-level token, xapp-…, with connections:write)"
        )),
        _ => None,
    }
}

/// Start Socket Mode. Events arrive on the returned channel; the task ends
/// when the receiver is dropped or after an [`Event::Fatal`].
pub fn spawn(api: Arc<SlackApi>) -> mpsc::Receiver<Event> {
    let (tx, rx) = mpsc::channel(256);
    tokio::spawn(run(api, tx));
    rx
}

async fn run(api: Arc<SlackApi>, tx: mpsc::Sender<Event>) {
    let mut backoff = Duration::from_secs(1);
    loop {
        let mut live = false;
        let end = match api.open_connection().await {
            Ok(url) => session(&api, &url, &tx, &mut live).await,
            Err(e) => match refused(&e) {
                Some(why) => End::Fatal(why),
                None => End::Failed(format!("cannot open a Socket Mode connection: {e}")),
            },
        };
        let why = match end {
            End::Closed => return,
            End::Fatal(why) => {
                let _ = tx.send(Event::Fatal(why)).await;
                return;
            }
            End::Reconnect => None,
            End::Failed(why) => Some(why),
        };
        if tx.is_closed() {
            return;
        }
        if live {
            backoff = Duration::from_secs(1);
            tokio::time::sleep(Duration::from_millis(200 + (jitter() * 800.0) as u64)).await;
        } else {
            let wait = backoff.mul_f64(1.0 + jitter());
            eprintln!(
                "slack: {}; reconnecting in {:.1}s",
                why.as_deref()
                    .unwrap_or("Socket Mode closed the connection"),
                wait.as_secs_f64()
            );
            tokio::time::sleep(wait).await;
            backoff = (backoff * 2).min(Duration::from_secs(60));
        }
    }
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;
type Sink = futures_util::stream::SplitSink<Socket, Message>;
type Source = futures_util::stream::SplitStream<Socket>;

/// A websocket to `url` (through `SLACK_PROXY` when set).
async fn connect(api: &SlackApi, url: &str) -> Result<Socket, String> {
    let connector = tokio_tungstenite::Connector::Rustls(tls()?);
    let connect = async {
        match api.proxy() {
            None => {
                tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(connector))
                    .await
                    .map_err(|e| api.scrub(&e.to_string()))
            }
            Some(proxy) => {
                let tcp = oscar_gateway::proxy::tunnel(proxy.expose(), "SLACK_PROXY", url).await?;
                tokio_tungstenite::client_async_tls_with_config(url, tcp, None, Some(connector))
                    .await
                    .map_err(|e| api.scrub(&e.to_string()))
            }
        }
    };
    match tokio::time::timeout(Duration::from_secs(20), connect).await {
        Ok(Ok((stream, _))) => Ok(stream),
        Ok(Err(e)) => Err(format!("cannot connect to Socket Mode: {e}")),
        Err(_) => Err("timed out connecting to Socket Mode".into()),
    }
}

/// What one frame asked for.
enum Step {
    Go,
    /// Slack is about to close this connection (`disconnect`): open the
    /// next one first.
    Replace,
    End(End),
}

/// Handle one text frame: `hello`, `disconnect`, or an envelope, which is
/// acknowledged and passed on. Nothing is acknowledged once nobody listens:
/// Slack then sends it again on another connection (a gateway's).
async fn frame(text: &str, sink: &mut Sink, tx: &mpsc::Sender<Event>, live: &mut bool) -> Step {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return Step::Go;
    };
    let kind = value["type"].as_str().unwrap_or_default().to_string();
    match kind.as_str() {
        "hello" => {
            *live = true;
            if tx.send(Event::Ready).await.is_err() {
                return Step::End(End::Closed);
            }
            Step::Go
        }
        "disconnect" => match value["reason"].as_str() {
            Some("link_disabled") => Step::End(End::Fatal(
                "Slack switched Socket Mode off for this app (link_disabled): turn it on again \
                 under Settings, Socket Mode"
                    .into(),
            )),
            _ => Step::Replace,
        },
        _ => {
            if tx.is_closed() {
                return Step::End(End::Closed);
            }
            // Acknowledged before anything else, so Slack's three-second
            // deadline never depends on how busy the gateway is.
            if let Some(id) = value["envelope_id"].as_str() {
                let ack = json!({ "envelope_id": id }).to_string();
                if sink.send(Message::Text(ack.into())).await.is_err() {
                    return Step::End(End::Reconnect);
                }
            }
            if matches!(
                kind.as_str(),
                "events_api" | "interactive" | "slash_commands"
            ) {
                let event = Event::Envelope {
                    kind,
                    payload: value["payload"].clone(),
                };
                if tx.send(event).await.is_err() {
                    return Step::End(End::Closed);
                }
            }
            Step::Go
        }
    }
}

/// Read what is already waiting on a connection being replaced (for at most
/// [`DRAIN_FOR`] of quiet), so nothing sent on it before the switch is
/// lost; then close it. An event that also comes on the new connection is
/// dropped by the platform's duplicate check.
async fn drain(mut sink: Sink, mut source: Source, tx: &mpsc::Sender<Event>) -> Option<End> {
    let mut live = true;
    let until = tokio::time::Instant::now() + DRAIN_AT_MOST;
    while let Ok(Some(Ok(message))) = tokio::time::timeout(
        DRAIN_FOR.min(until.saturating_duration_since(tokio::time::Instant::now())),
        source.next(),
    )
    .await
    {
        if let Message::Text(text) = message
            && let Step::End(end @ (End::Closed | End::Fatal(_))) =
                frame(&text, &mut sink, tx, &mut live).await
        {
            let _ = sink.close().await;
            return Some(end);
        }
    }
    let _ = sink.close().await;
    None
}

async fn session(api: &SlackApi, url: &str, tx: &mpsc::Sender<Event>, live: &mut bool) -> End {
    let (mut sink, mut source) = match connect(api, url).await {
        Ok(stream) => stream.split(),
        Err(e) => return End::Failed(e),
    };
    let mut ping = tokio::time::interval(PING_EVERY);
    ping.tick().await;
    let mut heard = tokio::time::Instant::now();
    loop {
        let step = tokio::select! {
            _ = ping.tick() => {
                if heard.elapsed() > SILENT_FOR {
                    let _ = sink.close().await;
                    return if *live { End::Reconnect } else {
                        End::Failed("Socket Mode went silent".into())
                    };
                }
                if sink.send(Message::Ping(Vec::new().into())).await.is_err() {
                    return End::Reconnect;
                }
                Step::Go
            }
            // Nobody listens any more: close at once, before anything else
            // arrives here and is taken from a gateway.
            _ = tx.closed() => Step::End(End::Closed),
            message = source.next() => {
                heard = tokio::time::Instant::now();
                match message {
                    Some(Ok(Message::Text(text))) => frame(&text, &mut sink, tx, live).await,
                    Some(Ok(Message::Close(_))) | None => Step::End(if *live {
                        End::Reconnect
                    } else {
                        End::Failed("Socket Mode closed the connection".into())
                    }),
                    Some(Ok(_)) => Step::Go,
                    Some(Err(e)) => Step::End(End::Failed(format!(
                        "Socket Mode: {}",
                        api.scrub(&e.to_string())
                    ))),
                }
            }
        };
        match step {
            Step::Go => {}
            Step::End(end) => {
                let _ = sink.close().await;
                return end;
            }
            // Make before break: the next connection is open before this
            // one closes, so no event finds Oscar without one.
            Step::Replace => {
                let opening = async {
                    match api.open_connection().await {
                        Ok(url) => connect(api, &url).await,
                        Err(e) => Err(e.to_string()),
                    }
                };
                tokio::pin!(opening);
                // The old connection is still served (acknowledged and
                // passed on) while the next one opens.
                let mut old_open = true;
                let next = loop {
                    tokio::select! {
                        next = &mut opening => break next,
                        message = source.next(), if old_open => match message {
                            Some(Ok(Message::Text(text))) => {
                                if let Step::End(end @ (End::Closed | End::Fatal(_))) =
                                    frame(&text, &mut sink, tx, live).await
                                {
                                    let _ = sink.close().await;
                                    return end;
                                }
                            }
                            Some(Ok(_)) => {}
                            _ => old_open = false,
                        },
                    }
                };
                let Ok(next) = next else {
                    let _ = sink.close().await;
                    return End::Reconnect;
                };
                let (new_sink, new_source) = next.split();
                let old_sink = std::mem::replace(&mut sink, new_sink);
                let old_source = std::mem::replace(&mut source, new_source);
                if let Some(end) = drain(old_sink, old_source, tx).await {
                    let _ = sink.close().await;
                    return end;
                }
                heard = tokio::time::Instant::now();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_that_retrying_cannot_fix_say_what_to_change() {
        let why = refused(&SlackError::Api("not_allowed_token_type".into())).unwrap();
        assert!(why.contains("xapp-"), "{why}");
        let why = refused(&SlackError::Api("invalid_auth".into())).unwrap();
        assert!(why.contains("SLACK_APP_TOKEN"), "{why}");
        assert!(refused(&SlackError::Missing("SLACK_APP_TOKEN")).is_some());
        assert!(refused(&SlackError::Http("connection reset".into())).is_none());
        assert!(refused(&SlackError::Api("internal_error".into())).is_none());
        let j = jitter();
        assert!((0.0..1.0).contains(&j));
    }
}

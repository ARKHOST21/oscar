//! A minimal Chrome DevTools Protocol client over one browser-level
//! websocket. Page commands use flattened target sessions (`sessionId`).

use crate::detect::redact_url;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Full-page screenshots arrive as one large base64 message.
const MAX_MESSAGE: usize = 256 << 20;

#[derive(Debug, Clone)]
pub(crate) struct Event {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) enum CdpError {
    Protocol { code: i64, message: String },
    Closed,
}

impl fmt::Display for CdpError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CdpError::Protocol { code, message } => write!(f, "CDP error {code}: {message}"),
            CdpError::Closed => f.write_str("the browser connection is closed"),
        }
    }
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, CdpError>>>>>;

pub(crate) struct Connection {
    out: mpsc::UnboundedSender<Message>,
    pending: Pending,
    next_id: AtomicU64,
    events: broadcast::Sender<Event>,
    closed: Arc<AtomicBool>,
    detached: Arc<Mutex<HashSet<String>>>,
    tasks: Vec<JoinHandle<()>>,
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>, String> {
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

impl Connection {
    /// Connect to a browser-level websocket (`ws://` or `wss://`).
    pub(crate) async fn connect(url: &str) -> Result<Connection, String> {
        let shown = redact_url(url);
        let mut ws_config = WebSocketConfig::default();
        ws_config.max_message_size = Some(MAX_MESSAGE);
        ws_config.max_frame_size = Some(MAX_MESSAGE);
        let connector = tokio_tungstenite::Connector::Rustls(tls_config()?);
        let connect = tokio_tungstenite::connect_async_tls_with_config(
            url,
            Some(ws_config),
            true,
            Some(connector),
        );
        let (stream, _response) = tokio::time::timeout(CONNECT_TIMEOUT, connect)
            .await
            .map_err(|_| format!("timed out connecting to {shown}"))?
            .map_err(|e| format!("cannot connect to {shown}: {}", describe_ws_error(&e)))?;

        let (mut sink, mut source) = stream.split();
        let (out, mut rx) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::default();
        let (events, _) = broadcast::channel(512);
        let closed = Arc::new(AtomicBool::new(false));
        let detached: Arc<Mutex<HashSet<String>>> = Arc::default();

        let writer_closed = closed.clone();
        let writer = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                let is_close = matches!(msg, Message::Close(_));
                if sink.send(msg).await.is_err() || is_close {
                    break;
                }
            }
            writer_closed.store(true, Ordering::SeqCst);
            let _ = sink.close().await;
        });

        let reader_pending = pending.clone();
        let reader_events = events.clone();
        let reader_closed = closed.clone();
        let reader_detached = detached.clone();
        let reader = tokio::spawn(async move {
            while let Some(msg) = source.next().await {
                let text = match msg {
                    Ok(Message::Text(t)) => t.to_string(),
                    Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).to_string(),
                    Ok(Message::Close(_)) | Err(_) => break,
                    Ok(_) => continue,
                };
                let Ok(value) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                if let Some(id) = value.get("id").and_then(Value::as_u64) {
                    let sender = reader_pending.lock().ok().and_then(|mut p| p.remove(&id));
                    if let Some(sender) = sender {
                        let result = match value.get("error") {
                            Some(err) => Err(CdpError::Protocol {
                                code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                                message: err
                                    .get("message")
                                    .and_then(Value::as_str)
                                    .unwrap_or("unknown error")
                                    .to_string(),
                            }),
                            None => Ok(value.get("result").cloned().unwrap_or(json!({}))),
                        };
                        let _ = sender.send(result);
                    }
                } else if let Some(method) = value.get("method").and_then(Value::as_str) {
                    let params = value.get("params").cloned().unwrap_or(Value::Null);
                    if method == "Target.detachedFromTarget"
                        && let Some(sid) = params.get("sessionId").and_then(Value::as_str)
                        && let Ok(mut set) = reader_detached.lock()
                    {
                        set.insert(sid.to_string());
                    }
                    let session_id = value
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    if method == "Inspector.targetCrashed"
                        && let Some(sid) = &session_id
                        && let Ok(mut set) = reader_detached.lock()
                    {
                        set.insert(sid.clone());
                    }
                    let _ = reader_events.send(Event {
                        method: method.to_string(),
                        params,
                        session_id,
                    });
                }
            }
            // Order matters: mark closed first, then fail everything still
            // waiting (see `call`).
            reader_closed.store(true, Ordering::SeqCst);
            if let Ok(mut p) = reader_pending.lock() {
                for (_, sender) in p.drain() {
                    let _ = sender.send(Err(CdpError::Closed));
                }
            }
        });

        Ok(Connection {
            out,
            pending,
            next_id: AtomicU64::new(1),
            events,
            closed,
            detached,
            tasks: vec![reader, writer],
        })
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    pub(crate) fn is_detached(&self, session_id: &str) -> bool {
        self.detached
            .lock()
            .map(|s| s.contains(session_id))
            .unwrap_or(false)
    }

    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Send a command and wait for its result. `session` routes it to a
    /// page session; `None` addresses the browser target.
    pub(crate) async fn call(
        &self,
        method: &str,
        params: Value,
        session: Option<&str>,
    ) -> Result<Value, CdpError> {
        if self.is_closed() {
            return Err(CdpError::Closed);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        self.pending
            .lock()
            .map_err(|_| CdpError::Closed)?
            .insert(id, tx);
        let _guard = PendingGuard {
            pending: &self.pending,
            id,
        };
        // The reader marks `closed` before draining, so if it is not closed
        // now, the drain (if any) will still see our entry.
        if self.is_closed() {
            return Err(CdpError::Closed);
        }
        let mut msg = json!({"id": id, "method": method, "params": params});
        if let Some(sid) = session {
            msg["sessionId"] = Value::String(sid.to_string());
        }
        self.out
            .send(Message::text(msg.to_string()))
            .map_err(|_| CdpError::Closed)?;
        rx.await.unwrap_or(Err(CdpError::Closed))
    }

    /// Ask the peer to close the websocket.
    pub(crate) async fn close(&self) {
        if self.out.send(Message::Close(None)).is_ok() {
            for _ in 0..20 {
                if self.is_closed() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        }
    }

    /// Wait until the connection is gone (e.g. the browser exited).
    pub(crate) async fn wait_closed(&self, max: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + max;
        while tokio::time::Instant::now() < deadline {
            if self.is_closed() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        self.is_closed()
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

/// Removes a pending entry when the caller stops waiting (timeout, cancel).
struct PendingGuard<'a> {
    pending: &'a Pending,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut p) = self.pending.lock() {
            p.remove(&self.id);
        }
    }
}

fn describe_ws_error(e: &tokio_tungstenite::tungstenite::Error) -> String {
    use tokio_tungstenite::tungstenite::Error as E;
    match e {
        E::Http(resp) => format!("HTTP {}", resp.status()),
        E::Io(io) => io.to_string(),
        E::Tls(tls) => format!("TLS: {tls}"),
        E::Url(u) => format!("bad URL: {u}"),
        other => other.to_string(),
    }
}

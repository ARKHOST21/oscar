//! Outbound event webhooks: `[[event_webhooks]]` in config.toml. Each
//! event Oscar tells its hooks about (see `hooks.rs`) can also be POSTed as
//! JSON to a URL the owner chose, for dashboards, alerting or audit trails
//! elsewhere.
//!
//! - **Redacted.** The event is the one the hooks get (known secrets
//!   masked, long texts cut), masked once more on the way out.
//! - **Signed.** Every request carries `X-Oscar-Signature: sha256=<hex>`,
//!   an HMAC-SHA256 of the body with the secret named by `secret_env`
//!   (environment or credentials.env). A webhook whose secret is not set
//!   sends nothing: an unsigned event cannot be trusted by its receiver.
//! - **Retried.** A failed delivery (no connection, HTTP 429 or 5xx) is
//!   tried again `retries` times with a growing pause; other answers are
//!   final. Deliveries run in the background and never hold up a turn.
//! - Plain `http://` only to this machine; anything else is `https://`.

use crate::config::{EventWebhookEntry, FileConfig};
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// The header carrying the signature.
pub const SIGNATURE_HEADER: &str = "x-oscar-signature";
/// Deliveries in flight at once (more wait their turn).
const MAX_IN_FLIGHT: usize = 8;
/// Longest pause between two attempts.
const MAX_PAUSE: Duration = Duration::from_secs(30);

/// One configured webhook, ready to send.
#[derive(Clone)]
pub struct EventWebhook {
    pub url: String,
    pub events: Vec<String>,
    secret: Arc<oscar_core::Secret>,
    pub retries: u64,
    pub timeout: Duration,
}

impl std::fmt::Debug for EventWebhook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventWebhook")
            .field("url", &self.url)
            .field("events", &self.events)
            .field("retries", &self.retries)
            .finish_non_exhaustive()
    }
}

impl EventWebhook {
    /// From its table; `Err` (for the log) when the secret is not set.
    pub fn from_entry(
        entry: &EventWebhookEntry,
        lookup: &crate::connectors::Lookup,
    ) -> Result<Self, String> {
        let secret = lookup
            .get(&entry.secret_env)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| {
                format!(
                    "event webhook {}: {} is not set (environment or credentials.env); nothing \
                     is sent to it",
                    shown_url(&entry.url),
                    entry.secret_env
                )
            })?;
        oscar_core::register_secret(&secret);
        Ok(Self {
            url: entry.url.trim().to_string(),
            events: entry.events.clone(),
            secret: Arc::new(oscar_core::Secret::new(secret)),
            retries: entry.retries.unwrap_or(3).min(10),
            timeout: Duration::from_secs(entry.timeout.unwrap_or(10).clamp(1, 120)),
        })
    }

    pub fn wants(&self, event: &str) -> bool {
        self.events.is_empty() || self.events.iter().any(|e| e == event)
    }
}

/// The URL without its query (which may carry a token), for messages.
pub fn shown_url(url: &str) -> String {
    url.split(['?', '#']).next().unwrap_or(url).to_string()
}

/// The webhooks in `home`'s config.toml whose secret is set, and a line for
/// each one left out. None under `--safe-mode`.
pub fn load(home: &Path) -> (Vec<EventWebhook>, Vec<String>) {
    if crate::overrides::safe_mode() {
        return (Vec::new(), Vec::new());
    }
    let entries = FileConfig::load(home)
        .ok()
        .flatten()
        .map(|f| f.event_webhooks)
        .unwrap_or_default();
    if entries.is_empty() {
        return (Vec::new(), Vec::new());
    }
    let lookup = crate::connectors::Lookup::load(home);
    let mut ready = Vec::new();
    let mut problems = Vec::new();
    for entry in &entries {
        match EventWebhook::from_entry(entry, &lookup) {
            Ok(hook) => ready.push(hook),
            Err(why) => problems.push(why),
        }
    }
    (ready, problems)
}

/// Every string in `value` masked (Oscar's redaction and the masker that
/// also catches `NAME=value` and tokens in URLs).
fn masked(value: &Value) -> Value {
    match value {
        Value::String(s) => Value::String(crate::ops::mask_text(s)),
        Value::Array(items) => Value::Array(items.iter().map(masked).collect()),
        Value::Object(map) => {
            Value::Object(map.iter().map(|(k, v)| (k.clone(), masked(v))).collect())
        }
        other => other.clone(),
    }
}

/// `sha256=<hex>` of `body` under `secret`.
pub fn signature(secret: &[u8], body: &[u8]) -> String {
    let mac = crate::webhooks::hmac_sha256(secret, body);
    format!(
        "sha256={}",
        mac.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

/// Deliveries (and background hook runs) not finished yet.
static IN_FLIGHT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Counts one piece of background work for [`settle`] while it lives.
pub struct InFlight(());

impl InFlight {
    pub fn start() -> Self {
        IN_FLIGHT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self(())
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        IN_FLIGHT.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Wait (up to `limit`) for deliveries and background hooks still running,
/// so a command that ends right after an event (`oscar run`) still tells
/// its webhooks. Returns at once when nothing is in flight.
pub async fn settle(limit: Duration) {
    let deadline = tokio::time::Instant::now() + limit;
    while IN_FLIGHT.load(std::sync::atomic::Ordering::SeqCst) > 0
        && tokio::time::Instant::now() < deadline
    {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn limiter() -> &'static Arc<tokio::sync::Semaphore> {
    static LIMIT: std::sync::OnceLock<Arc<tokio::sync::Semaphore>> = std::sync::OnceLock::new();
    LIMIT.get_or_init(|| Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT)))
}

/// What one attempt came to.
#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Delivered,
    /// Worth another try (no connection, 429, 5xx).
    Again(String),
    /// Refused for good (another 4xx, a bad URL).
    Refused(String),
}

async fn attempt(
    client: &reqwest::Client,
    hook: &EventWebhook,
    event: &str,
    body: &[u8],
) -> Attempt {
    let sent = client
        .post(&hook.url)
        .timeout(hook.timeout)
        .header("content-type", "application/json")
        .header(
            "user-agent",
            concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")),
        )
        .header("x-oscar-event", event)
        .header(
            SIGNATURE_HEADER,
            signature(hook.secret.expose().as_bytes(), body),
        )
        .body(body.to_vec())
        .send()
        .await;
    match sent {
        Ok(response) => {
            let status = response.status().as_u16();
            match status {
                200..=299 => Attempt::Delivered,
                429 | 500..=599 => Attempt::Again(format!("HTTP {status}")),
                _ => Attempt::Refused(format!("HTTP {status}")),
            }
        }
        Err(e) if e.is_builder() => Attempt::Refused(crate::ops::mask_text(&e.to_string())),
        Err(e) => Attempt::Again(crate::ops::mask_text(&e.to_string())),
    }
}

/// Deliver `payload` to `hook`, retrying; `Ok` when it was accepted.
pub async fn deliver(hook: &EventWebhook, payload: &Value) -> Result<(), String> {
    let event = payload["event"].as_str().unwrap_or("event").to_string();
    let body = serde_json::to_vec(&masked(payload)).map_err(|e| e.to_string())?;
    let client = oscar_net::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| e.to_string())?;
    let mut pause = Duration::from_secs(1);
    let mut last = String::new();
    for round in 0..=hook.retries {
        if round > 0 {
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(MAX_PAUSE);
        }
        match attempt(&client, hook, &event, &body).await {
            Attempt::Delivered => return Ok(()),
            Attempt::Refused(why) => return Err(why),
            Attempt::Again(why) => last = why,
        }
    }
    Err(format!("{last} (after {} attempts)", hook.retries + 1))
}

/// Send `payload` to every webhook that wants its event, in the background.
pub fn send_all(hooks: &[EventWebhook], payload: &Value) {
    let event = payload["event"].as_str().unwrap_or_default();
    let wanted: Vec<EventWebhook> = hooks.iter().filter(|h| h.wants(event)).cloned().collect();
    if wanted.is_empty() {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    for hook in wanted {
        let payload = payload.clone();
        let flight = InFlight::start();
        runtime.spawn(async move {
            let _flight = flight;
            let Ok(_permit) = limiter().clone().acquire_owned().await else {
                return;
            };
            if let Err(why) = deliver(&hook, &payload).await {
                tracing::warn!(
                    "event webhook {}: {} not delivered: {why}",
                    shown_url(&hook.url),
                    payload["event"].as_str().unwrap_or("event")
                );
            }
        });
    }
}

/// `oscar doctor` lines.
pub fn report(home: &Path) -> Vec<(String, String)> {
    let (ready, problems) = load(home);
    if ready.is_empty() && problems.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![(
        "event hooks".to_string(),
        format!(
            "{} event webhook(s) send signed, redacted events",
            ready.len()
        ),
    )];
    for hook in &ready {
        lines.push((
            String::new(),
            format!(
                "{} ({}; {} retries)",
                shown_url(&hook.url),
                if hook.events.is_empty() {
                    "every event".to_string()
                } else {
                    hook.events.join(", ")
                },
                hook.retries
            ),
        ));
    }
    for problem in problems {
        lines.push((String::new(), format!("problem: {problem}")));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn hook(url: &str, retries: u64) -> EventWebhook {
        EventWebhook {
            url: url.into(),
            events: vec!["turn_end".into()],
            secret: Arc::new(oscar_core::Secret::new("hook-secret-1234567890")),
            retries,
            timeout: Duration::from_secs(5),
        }
    }

    /// A server answering `statuses` in turn; what it received comes back.
    fn server(statuses: Vec<u16>) -> (String, std::sync::mpsc::Receiver<(String, Vec<u8>)>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/events", listener.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for status in statuses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + len {
                            let _ = tx.send((head, buf[pos + 4..pos + 4 + len].to_vec()));
                            break;
                        }
                    }
                }
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                );
            }
        });
        (url, rx)
    }

    #[test]
    fn signatures_are_hmac_sha256_of_the_body() {
        // RFC 4231 test case 2.
        assert_eq!(
            signature(b"Jefe", b"what do ya want for nothing?"),
            "sha256=5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[tokio::test]
    async fn a_delivery_is_signed_redacted_and_retried_on_server_errors() {
        let (url, rx) = server(vec![503, 200]);
        let leak = "sk-proj-webhookleak0123456789abcdefghij";
        oscar_core::register_secret(leak);
        let payload = serde_json::json!({"event": "turn_end", "reply": format!("key {leak}")});
        let h = hook(&url, 2);
        deliver(&h, &payload).await.unwrap();
        let (_, first) = rx.recv().unwrap();
        let (head, body) = rx.recv().unwrap();
        assert_eq!(first, body, "the same body twice");
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(!text.contains("webhookleak"), "{text}");
        assert!(head.contains("x-oscar-event: turn_end"), "{head}");
        let expected = signature(b"hook-secret-1234567890", &body);
        assert!(
            head.contains(&format!("x-oscar-signature: {expected}")),
            "{head}"
        );
    }

    #[tokio::test]
    async fn client_errors_are_final_and_retries_run_out() {
        let (url, rx) = server(vec![404]);
        let err = deliver(&hook(&url, 3), &serde_json::json!({"event": "turn_end"}))
            .await
            .unwrap_err();
        assert!(err.contains("404"), "{err}");
        assert!(rx.recv().is_ok());
        let (url, _rx) = server(vec![500, 500]);
        let err = deliver(&hook(&url, 1), &serde_json::json!({"event": "turn_end"}))
            .await
            .unwrap_err();
        assert!(err.contains("after 2 attempts"), "{err}");
    }

    #[test]
    fn webhooks_without_their_secret_send_nothing() {
        let entry = EventWebhookEntry {
            url: "https://example.org/hook".into(),
            secret_env: "OSCAR_TEST_NO_SUCH_SECRET_VAR".into(),
            ..Default::default()
        };
        let lookup = crate::connectors::Lookup::load(Path::new("/nonexistent-oscar-home"));
        let err = EventWebhook::from_entry(&entry, &lookup).unwrap_err();
        assert!(err.contains("nothing is sent"), "{err}");
        assert_eq!(shown_url("https://x.org/h?token=abc"), "https://x.org/h");
    }
}

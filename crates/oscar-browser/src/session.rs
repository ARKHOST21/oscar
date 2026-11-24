//! One live browser session: a backend (local process, external CDP
//! endpoint, or Browserbase), a CDP connection, and the page being driven.

use crate::browserbase::{self, BbSession};
use crate::cdp::{CdpError, Connection, Event};
use crate::config::BrowserConfig;
use crate::detect::{Backend, NotUsable, redact_url, select_backend};
use crate::launch::{self, LocalBrowser};
use crate::scripts;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::broadcast::{self, error::RecvError};
use tokio::time::Instant;

enum Handle {
    Local(LocalBrowser),
    /// External browser: leave it running; close only what we opened.
    Cdp,
    Browserbase(BbSession),
}

pub(crate) struct Page {
    pub target_id: String,
    pub session_id: String,
    pub frame_id: String,
    /// We created this target (and so close it at the end).
    pub created: bool,
}

pub(crate) struct Session {
    pub conn: std::sync::Arc<Connection>,
    pub page: Page,
    handle: Handle,
    /// Messages for the model, shown with the next output.
    pub notes: Vec<String>,
    /// JavaScript dialogs: handled as they open (see [`crate::dialogs`]).
    pub dialogs: crate::dialogs::Dialogs,
    /// Values filled from the vault that are too short for the global
    /// redactor (a card's security code), scrubbed from every output of
    /// this session.
    pub sensitive: Vec<oscar_core::Secret>,
    /// A payment card was filled in this session: screenshots are refused
    /// (a card number field shows its digits).
    pub card_filled: bool,
}

#[derive(Debug, Default, Clone)]
pub(crate) struct PageState {
    pub url: String,
    pub title: String,
    pub ready: String,
}

/// What happened after an action that may navigate.
#[derive(Debug, Default)]
pub(crate) struct Settled {
    pub navigated: bool,
    pub new_tab: bool,
    pub load_timed_out: bool,
}

fn not_usable(reason: String, hint: &str) -> NotUsable {
    NotUsable {
        reason,
        hint: hint.to_string(),
    }
}

impl Session {
    /// Start the configured backend and attach to a page.
    pub(crate) async fn start(cfg: &BrowserConfig) -> Result<Session, NotUsable> {
        let backend = select_backend(cfg)?.ok_or_else(|| {
            not_usable(
                "the browser tool is off (BROWSER_MODE=off)".to_string(),
                "set BROWSER_MODE to auto, local, cdp or browserbase",
            )
        })?;
        let mut notes = Vec::new();
        let (conn, handle) = match backend {
            Backend::Local(exe) => {
                let (browser, ws) = launch::launch(&exe, cfg).await?;
                if let Some(copied) = &browser.copied {
                    notes.push(format!(
                        "This browser runs on a private copy of the user's own browser profile \
                         (cookies and local storage from {}, {} file(s)): sites see the user \
                         signed in. The copy is deleted when the session closes; saved passwords \
                         and cards were not copied.{}",
                        copied.from.display(),
                        copied.files,
                        if copied.skipped.is_empty() {
                            String::new()
                        } else {
                            format!(" Left out: {}.", copied.skipped.join(", "))
                        }
                    ));
                }
                let conn = Connection::connect(&ws).await.map_err(|e| {
                    not_usable(
                        format!("Chromium started but its DevTools endpoint refused us: {e}"),
                        "retry; if it persists, set BROWSER_EXECUTABLE to another Chromium",
                    )
                })?;
                (conn, Handle::Local(browser))
            }
            Backend::Cdp(url) => {
                if matches!(cfg.profile, crate::config::ProfileMode::Real { .. }) {
                    notes.push(
                        "browser_profile = real applies to a browser Oscar starts; this one \
                         was already running and keeps its own profile."
                            .to_string(),
                    );
                }
                let ws = resolve_ws_url(&url).await?;
                let conn = Connection::connect(&ws).await.map_err(|e| {
                    not_usable(
                        e,
                        "start the browser with --remote-debugging-port and check BROWSER_CDP_URL",
                    )
                })?;
                (conn, Handle::Cdp)
            }
            Backend::Browserbase(bb) => {
                let (session, bb_notes) = browserbase::create(&bb).await?;
                notes.extend(bb_notes);
                // If this fails, dropping `session` releases it.
                let conn = Connection::connect(&session.connect_url)
                    .await
                    .map_err(|e| {
                        not_usable(
                            format!(
                                "Browserbase session {} could not be reached: {e}",
                                session.id
                            ),
                            "retry; check the Browserbase status page",
                        )
                    })?;
                (conn, Handle::Browserbase(session))
            }
        };
        // Lets us follow links that open a new tab. Not fatal if refused.
        let _ = conn
            .call("Target.setDiscoverTargets", json!({"discover": true}), None)
            .await;
        // Our own browser (local, Browserbase): drive its first tab. Someone
        // else's browser (cdp): open a tab of our own instead of taking over
        // one of theirs.
        let reuse = !matches!(handle, Handle::Cdp);
        let page = attach_page(&conn, reuse).await.map_err(|e| {
            not_usable(
                format!("connected to the browser but could not open a page: {e}"),
                "the endpoint must be a browser-level CDP websocket (…/devtools/browser/<id>)",
            )
        })?;
        let conn = std::sync::Arc::new(conn);
        let dialogs = crate::dialogs::Dialogs::watch(&conn, cfg.dialogs, cfg.dialog_wait());
        Ok(Session {
            conn,
            page,
            handle,
            notes,
            dialogs,
            sensitive: Vec::new(),
            card_filled: false,
        })
    }

    pub(crate) fn alive(&self) -> bool {
        !self.conn.is_closed()
    }

    pub(crate) fn local_pid(&self) -> Option<u32> {
        match &self.handle {
            Handle::Local(b) => Some(b.pid()),
            _ => None,
        }
    }

    pub(crate) fn local_profile(&self) -> Option<std::path::PathBuf> {
        match &self.handle {
            Handle::Local(b) => Some(b.profile_dir().to_path_buf()),
            _ => None,
        }
    }

    /// Re-attach if our page went away (closed, crashed).
    pub(crate) async fn ensure_page(&mut self) -> Result<(), String> {
        if !self.conn.is_detached(&self.page.session_id) {
            return Ok(());
        }
        self.page = attach_page(&self.conn, false)
            .await
            .map_err(|e| format!("the page was closed and a new one could not be opened: {e}"))?;
        self.notes
            .push("The previous page was closed or crashed; opened a new blank page.".to_string());
        Ok(())
    }

    pub(crate) async fn page_call(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.conn
            .call(method, params, Some(&self.page.session_id))
            .await
    }

    /// Evaluate an expression and return its value. `Err` carries the
    /// exception text or the protocol error.
    pub(crate) async fn eval(&self, expression: &str) -> Result<Value, String> {
        let result = self
            .page_call(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true,
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        if let Some(details) = result.get("exceptionDetails") {
            return Err(exception_text(details));
        }
        Ok(remote_value(result.get("result").unwrap_or(&Value::Null)))
    }

    pub(crate) async fn state(&self) -> PageState {
        let call = tokio::time::timeout(Duration::from_secs(3), self.eval(&scripts::state())).await;
        match call {
            Ok(Ok(v)) => PageState {
                url: str_field(&v, "url"),
                title: str_field(&v, "title"),
                ready: str_field(&v, "readyState"),
            },
            _ => PageState::default(),
        }
    }

    fn is_main_frame_event(&self, ev: &Event) -> bool {
        if ev.session_id.as_deref() != Some(self.page.session_id.as_str()) {
            return false;
        }
        let frame = ev
            .params
            .get("frameId")
            .or_else(|| ev.params.get("frame").and_then(|f| f.get("id")))
            .and_then(Value::as_str);
        match frame {
            Some(id) => id == self.page.frame_id,
            None => true,
        }
    }

    /// Wait for the current navigation to finish: `Page.loadEventFired`, or
    /// a committed document reporting `readyState == "complete"`. Returns
    /// false if `deadline` passed first.
    pub(crate) async fn wait_for_load(
        &self,
        events: &mut broadcast::Receiver<Event>,
        deadline: Instant,
        mut committed: bool,
    ) -> bool {
        let started = Instant::now();
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => return false,
                ev = events.recv() => match ev {
                    Ok(ev) => {
                        if !self.is_main_frame_event(&ev) {
                            continue;
                        }
                        match ev.method.as_str() {
                            "Page.loadEventFired" => return true,
                            "Page.frameNavigated" => committed = true,
                            _ => {}
                        }
                    }
                    Err(RecvError::Lagged(_)) => committed = true,
                    Err(RecvError::Closed) => return false,
                },
                _ = tick.tick() => {
                    if !self.alive() {
                        return false;
                    }
                    // Missed events must not hang us: after a second, trust
                    // readyState alone.
                    if (committed || started.elapsed() > Duration::from_secs(1))
                        && self.state().await.ready == "complete"
                    {
                        return true;
                    }
                }
            }
        }
    }

    /// After an action that may navigate (click, Enter): give the page a
    /// moment to start a navigation or open a tab, and if it does, wait for
    /// it. Switches to a tab opened by our page.
    pub(crate) async fn settle(
        &mut self,
        events: &mut broadcast::Receiver<Event>,
        deadline: Instant,
    ) -> Settled {
        let mut out = Settled::default();
        let window_end = (Instant::now() + Duration::from_millis(350)).min(deadline);
        let mut committed = false;
        let mut started = false;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(window_end) => break,
                ev = events.recv() => match ev {
                    Ok(ev) => {
                        if ev.session_id.is_none() && ev.method == "Target.targetCreated" {
                            let info = &ev.params["targetInfo"];
                            if info["type"] == "page"
                                && info["openerId"].as_str() == Some(self.page.target_id.as_str())
                                && let Some(target) = info["targetId"].as_str()
                                && let Ok(page) = attach_target(&self.conn, target, false).await
                            {
                                self.page = page;
                                out.new_tab = true;
                                out.navigated = true;
                                out.load_timed_out = !self.wait_for_load(events, deadline_cap(deadline), false).await;
                                return out;
                            }
                            continue;
                        }
                        if !self.is_main_frame_event(&ev) {
                            continue;
                        }
                        match ev.method.as_str() {
                            "Page.loadEventFired" => {
                                out.navigated = true;
                                return out;
                            }
                            "Page.navigatedWithinDocument" => {
                                out.navigated = true;
                                return out;
                            }
                            "Page.frameNavigated" => {
                                committed = true;
                                started = true;
                                break;
                            }
                            "Page.frameRequestedNavigation"
                            | "Page.frameStartedLoading"
                            | "Page.frameStartedNavigating" => {
                                started = true;
                                break;
                            }
                            _ => {}
                        }
                    }
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return out,
                },
            }
        }
        if started {
            out.navigated = true;
            out.load_timed_out = !self
                .wait_for_load(events, deadline_cap(deadline), committed)
                .await;
        }
        out
    }

    /// End the session: close what we opened, stop or release the browser.
    pub(crate) async fn close(mut self) -> Result<(), String> {
        let mut problem = None;
        match &mut self.handle {
            Handle::Local(browser) => {
                // Graceful first, so a persistent profile is saved cleanly.
                let _ = tokio::time::timeout(
                    Duration::from_secs(2),
                    self.conn.call("Browser.close", json!({}), None),
                )
                .await;
                self.conn.wait_closed(Duration::from_secs(3)).await;
                browser.shutdown().await;
            }
            Handle::Cdp => {
                let call = if self.page.created {
                    self.conn.call(
                        "Target.closeTarget",
                        json!({"targetId": self.page.target_id}),
                        None,
                    )
                } else {
                    self.conn.call(
                        "Target.detachFromTarget",
                        json!({"sessionId": self.page.session_id}),
                        None,
                    )
                };
                let _ = tokio::time::timeout(Duration::from_secs(3), call).await;
                self.conn.close().await;
            }
            Handle::Browserbase(bb) => {
                self.conn.close().await;
                if let Err(e) = bb.release().await {
                    problem = Some(e);
                }
            }
        }
        match problem {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// Leave a little room under the caller's deadline, and never wait more than
/// 15s for a page triggered by a click.
fn deadline_cap(deadline: Instant) -> Instant {
    let cap = Instant::now() + Duration::from_secs(15);
    deadline
        .checked_sub(Duration::from_millis(300))
        .unwrap_or(deadline)
        .min(cap)
}

async fn attach_target(
    conn: &Connection,
    target_id: &str,
    created: bool,
) -> Result<Page, CdpError> {
    let attached = conn
        .call(
            "Target.attachToTarget",
            json!({"targetId": target_id, "flatten": true}),
            None,
        )
        .await?;
    let session_id = attached
        .get("sessionId")
        .and_then(Value::as_str)
        .ok_or(CdpError::Protocol {
            code: 0,
            message: "attachToTarget returned no sessionId".to_string(),
        })?
        .to_string();
    conn.call("Page.enable", json!({}), Some(&session_id))
        .await?;
    let frame_id = conn
        .call("Page.getFrameTree", json!({}), Some(&session_id))
        .await
        .ok()
        .and_then(|t| {
            t.pointer("/frameTree/frame/id")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| target_id.to_string());
    Ok(Page {
        target_id: target_id.to_string(),
        session_id,
        frame_id,
        created,
    })
}

/// Attach to the first ordinary page (when `reuse`), or create one.
async fn attach_page(conn: &Connection, reuse: bool) -> Result<Page, CdpError> {
    if reuse {
        let targets = conn.call("Target.getTargets", json!({}), None).await?;
        let existing = targets
            .get("targetInfos")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|t| {
                t["type"] == "page"
                    && !t["url"].as_str().is_some_and(|u| {
                        u.starts_with("devtools://") || u.starts_with("chrome-extension://")
                    })
            })
            .and_then(|t| t["targetId"].as_str())
            .map(str::to_string);
        if let Some(target) = existing {
            return attach_target(conn, &target, false).await;
        }
    }
    let created = conn
        .call("Target.createTarget", json!({"url": "about:blank"}), None)
        .await?;
    let target = created
        .get("targetId")
        .and_then(Value::as_str)
        .ok_or(CdpError::Protocol {
            code: 0,
            message: "createTarget returned no targetId".to_string(),
        })?
        .to_string();
    attach_target(conn, &target, true).await
}

/// `ws(s)://` as-is; `http(s)://host:port` through `GET /json/version`.
/// Some browsers report `ws://127.0.0.1/…` even when reached remotely, so the
/// host, port and any query (token) of the configured URL are kept.
pub(crate) async fn resolve_ws_url(cdp_url: &str) -> Result<String, NotUsable> {
    let shown = redact_url(cdp_url);
    let mut base = url::Url::parse(cdp_url).map_err(|e| {
        not_usable(
            format!("BROWSER_CDP_URL {shown} is not a valid URL: {e}"),
            "use ws://host:port/devtools/browser/<id> or http://host:port",
        )
    })?;
    match base.scheme() {
        "ws" | "wss" => return Ok(cdp_url.to_string()),
        "http" | "https" => {}
        other => {
            return Err(not_usable(
                format!("BROWSER_CDP_URL scheme '{other}' is not supported"),
                "use ws://, wss://, http:// or https://",
            ));
        }
    }
    let path = base.path().trim_end_matches('/').to_string();
    if !path.ends_with("/json/version") {
        base.set_path(&format!("{path}/json/version"));
    }
    let hint = "start the browser with --remote-debugging-port=<port> and check BROWSER_CDP_URL";
    let client = oscar_net::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|e| not_usable(format!("HTTP client: {e}"), hint))?;
    let response = client.get(base.clone()).send().await.map_err(|e| {
        let why = if e.is_timeout() {
            "timed out".to_string()
        } else if e.is_connect() {
            "connection refused or unreachable".to_string()
        } else {
            "request failed".to_string()
        };
        not_usable(
            format!("cannot reach the CDP endpoint {shown}: {why}"),
            hint,
        )
    })?;
    if !response.status().is_success() {
        return Err(not_usable(
            format!(
                "CDP endpoint {shown} answered /json/version with HTTP {}",
                response.status()
            ),
            hint,
        ));
    }
    let info: Value = response.json().await.map_err(|_| {
        not_usable(
            format!("CDP endpoint {shown} returned something other than JSON"),
            hint,
        )
    })?;
    let reported = info
        .get("webSocketDebuggerUrl")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            not_usable(
                format!("CDP endpoint {shown} did not report a webSocketDebuggerUrl"),
                hint,
            )
        })?;
    let mut ws = url::Url::parse(reported).map_err(|_| {
        not_usable(
            format!("CDP endpoint {shown} reported an invalid webSocketDebuggerUrl"),
            hint,
        )
    })?;
    let scheme = if base.scheme() == "https" {
        "wss"
    } else {
        "ws"
    };
    let _ = ws.set_scheme(scheme);
    let _ = ws.set_host(base.host_str());
    let _ = ws.set_port(base.port_or_known_default());
    if ws.query().is_none() && base.query().is_some() {
        ws.set_query(base.query());
    }
    Ok(ws.to_string())
}

fn str_field(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// A `Runtime.RemoteObject` returned by value, as JSON.
pub(crate) fn remote_value(obj: &Value) -> Value {
    if let Some(v) = obj.get("value") {
        return v.clone();
    }
    if let Some(u) = obj.get("unserializableValue").and_then(Value::as_str) {
        return Value::String(u.to_string());
    }
    match obj.get("type").and_then(Value::as_str) {
        Some("undefined") | None => Value::Null,
        Some(_) => obj.get("description").cloned().unwrap_or(Value::Null),
    }
}

/// Human text for `exceptionDetails`.
pub(crate) fn exception_text(details: &Value) -> String {
    details
        .pointer("/exception/description")
        .and_then(Value::as_str)
        .or_else(|| details.pointer("/exception/value").and_then(Value::as_str))
        .or_else(|| details.get("text").and_then(Value::as_str))
        .unwrap_or("uncaught exception")
        .to_string()
}

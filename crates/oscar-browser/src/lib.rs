//! Optional `browser` tool: drives a real Chromium over the Chrome DevTools
//! Protocol, with structured actions (open, snapshot, click, fill, …).
//!
//! Backends: a local Chromium-family browser (launched lazily on the first
//! call, in its own process group, with a throwaway profile by default), an
//! already running browser reached through `cdp_url`, or a Browserbase cloud
//! session. [`detect`] tells the CLI, without network I/O or launching
//! anything, whether to register the tool at all.
//!
//! One tool can drive several browsers at once: each named `session` is a
//! backend of its own (its own process and cookies for a local browser).
//! Sessions unused for `idle_timeout` are closed. A chat can attach the tool
//! to the user's running Chrome over CDP ([`BrowserTool::attach`]), and a
//! local browser can start on a private copy of the user's own profile
//! ([`ProfileMode::Real`]).
//!
//! No anti-bot evasion lives here: no fingerprint changes, no
//! `navigator.webdriver` patching, no challenge solving. The only "stealth" is
//! Browserbase's own `advancedStealth` option, passed through when configured.

#![forbid(unsafe_code)]

mod actions;
mod browserbase;
mod cdp;
mod config;
mod detect;
mod dialogs;
mod launch;
mod policy;
mod profile;
mod scripts;
mod session;
mod vault;
mod wallet_fill;

pub use config::{
    BrowserConfig, Browserbase, CONFIG_KEYS, DEFAULT_IDLE_TIMEOUT, Mode, ProfileMode, parse_bool,
};
pub use detect::{Availability, detect, find_chromium, redact_url};
pub use dialogs::{DEFAULT_DIALOG_TIMEOUT, DialogPolicy};
pub use launch::{ExitGuard, shutdown, sweep_stale};
pub use policy::check_url;
pub use vault::{BrowserVault, FillError, Filled, VAULT_NOTE};
pub use wallet_fill::FilledForm;

use actions::{Action, TOOL};
use async_trait::async_trait;
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::json;
use session::Session;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

/// The session a call uses when it names none.
pub const DEFAULT_SESSION: &str = "default";
/// Browser sessions one tool may have open at once.
pub const MAX_SESSIONS: usize = 4;

/// One named session: the browser (once started), when it was last used,
/// and whether the idle timeout closed it.
#[derive(Clone)]
struct Slot {
    session: Arc<Mutex<Option<Session>>>,
    used: Arc<std::sync::Mutex<Instant>>,
    reaped: Arc<AtomicBool>,
}

impl Slot {
    fn new() -> Self {
        Self {
            session: Arc::new(Mutex::new(None)),
            used: Arc::new(std::sync::Mutex::new(Instant::now())),
            reaped: Arc::new(AtomicBool::new(false)),
        }
    }

    fn touch(&self) {
        if let Ok(mut used) = self.used.lock() {
            *used = Instant::now();
        }
    }

    fn idle(&self) -> Duration {
        self.used.lock().map(|u| u.elapsed()).unwrap_or_default()
    }
}

type Slots = std::sync::Mutex<HashMap<String, Slot>>;

/// Close sessions unused for `timeout`, until the tool is gone. A session
/// in use (its lock held by a running action) is never idle.
fn spawn_reaper(slots: Weak<Slots>, timeout: Duration) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let period = (timeout / 4).clamp(Duration::from_millis(200), Duration::from_secs(30));
        loop {
            tokio::time::sleep(period).await;
            let Some(slots) = slots.upgrade() else { break };
            let stale: Vec<Slot> = slots
                .lock()
                .map(|map| {
                    map.values()
                        .filter(|slot| slot.idle() >= timeout)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            drop(slots);
            for slot in stale {
                let Ok(mut guard) = slot.session.try_lock() else {
                    continue;
                };
                if let Some(session) = guard.take() {
                    let _ = session.close().await;
                    slot.reaped.store(true, Ordering::SeqCst);
                }
            }
        }
    })
}

/// A session name from the arguments: letters, digits, `-` and `_`.
pub(crate) fn session_name(args: &serde_json::Value) -> Result<String, ToolError> {
    match args.get("session").filter(|v| !v.is_null()) {
        None => Ok(DEFAULT_SESSION.to_string()),
        Some(v) => {
            let name = v.as_str().map(str::trim).unwrap_or("");
            let ok = !name.is_empty()
                && name.len() <= 32
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
            if ok {
                Ok(name.to_string())
            } else {
                Err(ToolError::InvalidArgs {
                    tool: TOOL.to_string(),
                    message: "session must be a name of 1-32 letters, digits, - or _".into(),
                })
            }
        }
    }
}

/// `text` with every `secret` taken out. A value of digits only is taken
/// out where it stands alone (not inside a longer number).
pub(crate) fn scrub(text: &str, secrets: &[oscar_core::Secret]) -> String {
    let mut out = text.to_string();
    for secret in secrets {
        let value = secret.expose();
        if value.len() < 3 {
            continue;
        }
        let digits = value.chars().all(|c| c.is_ascii_digit());
        let mut result = String::with_capacity(out.len());
        let mut rest = out.as_str();
        while let Some(at) = rest.find(value) {
            let before = rest[..at].chars().next_back();
            let after = rest[at + value.len()..].chars().next();
            let alone = !digits
                || (!before.is_some_and(|c| c.is_ascii_digit())
                    && !after.is_some_and(|c| c.is_ascii_digit()));
            result.push_str(&rest[..at]);
            result.push_str(if alone { "[hidden]" } else { value });
            rest = &rest[at + value.len()..];
        }
        result.push_str(rest);
        out = result;
    }
    out
}

fn minutes(d: Duration) -> String {
    let secs = d.as_secs();
    if secs >= 120 {
        format!("{} minutes", secs / 60)
    } else {
        format!("{secs} seconds")
    }
}

/// Budget for starting a backend (launch or connect), separate from the
/// action's own timeout so a short `timeout_s` cannot cut a cold start.
const START_BUDGET: Duration = Duration::from_secs(45);

/// The `browser` tool. Each named session (`session` argument, default
/// `default`) is created on its first call and shared by every later call
/// that names it. Dropping the tool ends every session (kills a local
/// browser's process group, releases a Browserbase session).
pub struct BrowserTool {
    cfg: BrowserConfig,
    /// The running browser `/browser connect` attached to, in place of the
    /// configured backend.
    attached: std::sync::Mutex<Option<String>>,
    slots: Arc<Slots>,
    reaper: std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>,
}

impl Drop for BrowserTool {
    fn drop(&mut self) {
        if let Ok(mut reaper) = self.reaper.lock()
            && let Some(task) = reaper.take()
        {
            task.abort();
        }
    }
}

impl BrowserTool {
    pub fn new(cfg: BrowserConfig) -> Self {
        Self {
            cfg,
            attached: std::sync::Mutex::new(None),
            slots: Arc::default(),
            reaper: std::sync::Mutex::new(None),
        }
    }

    pub fn config(&self) -> &BrowserConfig {
        &self.cfg
    }

    /// The configuration sessions start with: the configured one, or the
    /// attached browser.
    fn start_config(&self) -> BrowserConfig {
        let mut cfg = self.cfg.clone();
        if let Some(url) = self.attached.lock().ok().and_then(|a| a.clone()) {
            cfg.mode = Mode::Cdp;
            cfg.cdp_url = Some(url);
            cfg.browserbase = None;
            cfg.profile = ProfileMode::Temporary;
        }
        cfg
    }

    fn existing(&self, name: &str) -> Option<Slot> {
        self.slots.lock().ok()?.get(name).cloned()
    }

    /// The named session's slot, made on first use (at most
    /// [`MAX_SESSIONS`]).
    fn slot(&self, name: &str) -> Result<Slot, String> {
        let mut map = self
            .slots
            .lock()
            .map_err(|_| "browser sessions are unavailable".to_string())?;
        if let Some(slot) = map.get(name) {
            return Ok(slot.clone());
        }
        if map.len() >= MAX_SESSIONS {
            let names: Vec<&String> = map.keys().collect();
            return Err(format!(
                "at most {MAX_SESSIONS} browser sessions at once (open: {}); close one with \
                 {{\"action\": \"close\", \"session\": <name>}} first",
                names
                    .iter()
                    .map(|n| n.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        let slot = Slot::new();
        map.insert(name.to_string(), slot.clone());
        Ok(slot)
    }

    fn ensure_reaper(&self) {
        let Some(timeout) = self.cfg.idle_timeout else {
            return;
        };
        if let Ok(mut reaper) = self.reaper.lock()
            && reaper.as_ref().is_none_or(|task| task.is_finished())
        {
            *reaper = Some(spawn_reaper(Arc::downgrade(&self.slots), timeout));
        }
    }

    /// End every session that is open (graceful: `Browser.close`, then the
    /// process group is killed and a temporary profile deleted; Browserbase
    /// sessions are released). Returns whether a session was open.
    pub async fn close_session(&self) -> bool {
        let slots: Vec<Slot> = self
            .slots
            .lock()
            .map(|mut map| map.drain().map(|(_, slot)| slot).collect())
            .unwrap_or_default();
        let mut any = false;
        for slot in slots {
            if let Some(session) = slot.session.lock().await.take() {
                let _ = session.close().await;
                any = true;
            }
        }
        any
    }

    /// End one named session; whether it was open.
    pub async fn close_named(&self, name: &str) -> bool {
        let slot = self.slots.lock().ok().and_then(|mut map| map.remove(name));
        match slot {
            Some(slot) => match slot.session.lock().await.take() {
                Some(session) => {
                    let _ = session.close().await;
                    true
                }
                None => false,
            },
            None => false,
        }
    }

    /// Process id of the local browser of the default session, when one is
    /// running.
    pub async fn browser_pid(&self) -> Option<u32> {
        self.browser_pid_in(DEFAULT_SESSION).await
    }

    /// Process id of a named session's local browser.
    pub async fn browser_pid_in(&self, name: &str) -> Option<u32> {
        let slot = self.existing(name)?;
        slot.session
            .lock()
            .await
            .as_ref()
            .and_then(Session::local_pid)
    }

    /// Profile directory of the default session's local browser, when one
    /// is running.
    pub async fn browser_profile_dir(&self) -> Option<std::path::PathBuf> {
        let slot = self.existing(DEFAULT_SESSION)?;
        slot.session
            .lock()
            .await
            .as_ref()
            .and_then(Session::local_profile)
    }

    /// The names of the sessions with a browser open.
    pub async fn open_sessions(&self) -> Vec<String> {
        let slots: Vec<(String, Slot)> = self
            .slots
            .lock()
            .map(|map| map.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
            .unwrap_or_default();
        let mut out = Vec::new();
        for (name, slot) in slots {
            let open = match slot.session.try_lock() {
                Ok(guard) => guard.is_some(),
                // Busy with an action: open.
                Err(_) => true,
            };
            if open {
                out.push(name);
            }
        }
        out.sort();
        out
    }

    /// Attach to a running browser over CDP (`http://host:port` or a
    /// `ws://…/devtools/browser/…` URL): the endpoint is checked first, then
    /// every open session is closed and new ones open tabs in that browser.
    pub async fn attach(&self, url: &str) -> Result<String, String> {
        let url = url.trim();
        let parsed = url::Url::parse(url).map_err(|e| format!("'{url}' is not a URL: {e}"))?;
        if !matches!(parsed.scheme(), "http" | "https" | "ws" | "wss") {
            return Err("use http://host:port (or a ws:// DevTools URL)".into());
        }
        session::resolve_ws_url(url)
            .await
            .map_err(|e| format!("{} ({})", e.reason, e.hint))?;
        self.close_session().await;
        if let Ok(mut attached) = self.attached.lock() {
            *attached = Some(url.to_string());
        }
        Ok(format!(
            "The browser tool now drives the browser at {} (in tabs of its own; your tabs are \
             left alone).",
            redact_url(url)
        ))
    }

    /// Stop using the attached browser (its tabs we opened are closed; the
    /// browser keeps running) and go back to the configured backend.
    pub async fn detach(&self) -> Option<String> {
        let was = self.attached.lock().ok().and_then(|mut a| a.take())?;
        self.close_session().await;
        Some(redact_url(&was))
    }

    /// The attached browser, if any (redacted).
    pub fn attached(&self) -> Option<String> {
        self.attached
            .lock()
            .ok()
            .and_then(|a| a.as_deref().map(redact_url))
    }

    /// A line for people: what the tool drives and which sessions are open.
    pub async fn status(&self) -> String {
        let backend = match self.attached() {
            Some(url) => format!("attached to the running browser at {url}"),
            None => match detect(&self.cfg) {
                Availability::Ready { backend, detail } => format!("{backend}: {detail}"),
                Availability::Off => "off".to_string(),
                Availability::Unavailable { reason, .. } => format!("not usable: {reason}"),
            },
        };
        let open = self.open_sessions().await;
        let idle = match self.cfg.idle_timeout {
            Some(t) => format!("idle sessions close after {}", minutes(t)),
            None => "idle sessions stay open".to_string(),
        };
        let sessions = if open.is_empty() {
            "no session open".to_string()
        } else {
            let described: Vec<String> = open
                .iter()
                .map(|name| match self.existing(name) {
                    Some(slot) => format!("{name} (used {} ago)", minutes(slot.idle())),
                    None => name.clone(),
                })
                .collect();
            format!("open: {}", described.join(", "))
        };
        format!("browser {backend} · {sessions} · {idle}")
    }
}

const DESCRIPTION: &str = "Drive a real web browser (Chromium over the DevTools Protocol). \
One action per call; the browser session persists between calls. \
Typical flow: open a URL, snapshot to list visible interactive elements with numbered refs, \
then click/fill by ref, and snapshot again after the page changes (refs are reassigned by every \
snapshot and lost on navigation). \
Actions: open{url} | snapshot | text{selector?,max_chars?} | click{ref | selector | x,y} | \
fill{ref | selector, text, submit?} | press{key} | scroll{direction?,amount?} | back | forward | \
js{expression} | screenshot{path?,full_page?} | cdp{method,params?} | dialog{accept?,text?} | close. \
Several browsers at once: name a `session` (default \"default\"); each is a browser of its own \
with its own cookies, and close ends only that one. Sessions unused for a while are closed. \
To run many steps in one go (a loop over pages, a form filled then checked), write a Lua script \
with execute_code that calls tools.browser{...} repeatedly. \
JavaScript dialogs do not block you: alerts are closed and reported; a confirm, prompt or \
\"leave page?\" dialog is reported and waits for dialog{accept: true|false, text for a prompt} \
(unanswered, it is dismissed after a timeout). \
Only http(s) URLs and about:blank; private, loopback and link-local hosts are refused. \
Every call has a timeout (timeout_s, default 30, max 120).";

#[async_trait]
impl Tool for BrowserTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL.to_string(),
            description: DESCRIPTION.to_string(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["open", "snapshot", "text", "click", "fill", "press", "scroll",
                                 "back", "forward", "js", "screenshot", "cdp", "dialog", "close"],
                        "description": "What to do."
                    },
                    "url": {"type": "string", "description": "open: http(s) URL (or about:blank)."},
                    "ref": {"type": "integer", "description": "click/fill: element number from the latest snapshot."},
                    "selector": {"type": "string", "description": "click/fill/text: CSS selector, instead of ref."},
                    "x": {"type": "number", "description": "click: viewport x in CSS pixels (with y)."},
                    "y": {"type": "number", "description": "click: viewport y in CSS pixels (with x)."},
                    "text": {"type": "string", "description": "fill: text to put in the field (replaces its content; for <select>, the option's label or value). dialog: the answer to a prompt()."},
                    "accept": {"type": "boolean", "description": "dialog: true = OK / leave the page (default), false = Cancel / stay."},
                    "submit": {"type": "boolean", "description": "fill: press Enter afterwards."},
                    "key": {"type": "string", "description": "press: Enter, Tab, Escape, Backspace, Delete, ArrowUp, ArrowDown, ArrowLeft, ArrowRight, PageUp, PageDown, Home, End or Space."},
                    "direction": {"type": "string", "enum": ["up", "down"], "description": "scroll: default down."},
                    "amount": {"type": "integer", "description": "scroll: pixels, default 800."},
                    "expression": {"type": "string", "description": "js: JavaScript expression evaluated in the page; promises are awaited; the result is returned as JSON."},
                    "path": {"type": "string", "description": "screenshot: file to write (.png, .jpg or .webp); default screenshots/<unix-ms>.png in the workspace."},
                    "full_page": {"type": "boolean", "description": "screenshot: capture the whole page, not just the viewport."},
                    "max_chars": {"type": "integer", "description": "text: maximum characters returned, default 12000."},
                    "method": {"type": "string", "description": "cdp: raw DevTools Protocol method on the page session, e.g. Page.reload."},
                    "params": {"type": "object", "description": "cdp: method parameters."},
                    "timeout_s": {"type": "integer", "description": "Seconds before this call gives up (default 30, max 120)."},
                    "session": {"type": "string", "description": "Which browser session (default \"default\"): a name of letters, digits, - or _. Each named session is a separate browser with its own cookies."}
                },
                "required": ["action"],
                "additionalProperties": false
            }),
            // A browser reaches the network outside any jail and can send
            // data anywhere (URLs, forms), so every call is a gated action,
            // like web_fetch.
            needs_approval: true,
        }
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let (action, timeout) = actions::parse(&args)?;
        let name = session_name(&args)?;
        let label = if name == DEFAULT_SESSION {
            String::new()
        } else {
            format!(" '{name}'")
        };

        if action == Action::Close {
            return Ok(if self.close_named(&name).await {
                ToolOutput::ok(format!("Browser session{label} closed."))
            } else {
                ToolOutput::ok(format!("No browser session{label} was open."))
            });
        }

        let slot = match self.slot(&name) {
            Ok(slot) => slot,
            Err(e) => return Ok(ToolOutput::error(e)),
        };
        slot.touch();
        self.ensure_reaper();
        let mut guard = slot.session.lock().await;
        let result = self
            .run_in(&mut guard, &slot, &label, action, timeout, ctx)
            .await;
        slot.touch();
        result
    }
}

impl BrowserTool {
    /// One action in a session (its lock held).
    async fn run_in(
        &self,
        guard: &mut Option<Session>,
        slot: &Slot,
        label: &str,
        action: Action,
        timeout: Duration,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        // Refuse a forbidden URL before starting anything.
        let action = match action {
            Action::Open { url } => match check_url(&url, self.cfg.allow_private).await {
                Ok(url) => Action::Open { url },
                Err(e) => return Ok(ToolOutput::error(e)),
            },
            other => other,
        };

        let mut notes = Vec::new();
        if guard.as_ref().is_some_and(|s| !s.alive()) {
            // Browser crashed, was closed, or the remote session expired.
            *guard = None;
            notes.push(format!(
                "The previous browser session{label} had ended; started a new one."
            ));
        }
        if guard.is_none() && slot.reaped.swap(false, Ordering::SeqCst) {
            notes.push(format!(
                "The browser session{label} was closed after {} unused (pages and sign-ins in \
                 it are gone); started a new one.",
                self.cfg.idle_timeout.map(minutes).unwrap_or_default()
            ));
        }
        if guard.is_none() {
            let cfg = self.start_config();
            let started = tokio::time::timeout(START_BUDGET, Session::start(&cfg)).await;
            match started {
                Ok(Ok(session)) => *guard = Some(session),
                Ok(Err(e)) => {
                    return Err(ToolError::Unavailable(format!(
                        "{}. Hint: {}",
                        e.reason, e.hint
                    )));
                }
                Err(_) => {
                    return Err(ToolError::Unavailable(format!(
                        "the browser did not start within {}s. Hint: retry; check `oscar doctor`",
                        START_BUDGET.as_secs()
                    )));
                }
            }
        }
        let Some(session) = guard.as_mut() else {
            return Err(ToolError::Failed("browser session missing".to_string()));
        };
        if let Err(e) = session.ensure_page().await {
            *guard = None;
            return Ok(ToolOutput::error(format!(
                "{e}; the session was reset, retry the action"
            )));
        }
        notes.append(&mut session.notes);

        // A dialog stops the page's scripts: until it is answered, only the
        // `dialog` action (and `close`) can do anything.
        if !matches!(action, Action::Dialog { .. })
            && let Some(open) = session.dialogs.open()
        {
            notes.extend(session.dialogs.take_notes());
            notes.push(open.describe());
            return Ok(ToolOutput::error(notes.join("\n")));
        }

        let name = action.name();
        let deadline = tokio::time::Instant::now() + timeout;
        // A dialog that opens while the action runs holds the page (and so
        // the action): report it at once instead of waiting it out.
        let opened = session.dialogs.opened();
        let dialog_opened = opened.notified();
        tokio::pin!(dialog_opened);
        dialog_opened.as_mut().enable();
        let allow_private = self.cfg.allow_private;
        let result = tokio::time::timeout(timeout, async {
            tokio::select! {
                out = actions::run(session, action, ctx, allow_private, deadline) => Some(out),
                _ = &mut dialog_opened => None,
            }
        })
        .await;
        let mut reported_dialog = false;
        let mut output = match result {
            Ok(Some(Ok(output))) => output,
            Ok(Some(Err(e))) => return Err(e),
            Ok(None) => {
                reported_dialog = true;
                ToolOutput::ok(match session.dialogs.open() {
                    Some(open) => format!(
                        "While '{name}' ran, the page opened a dialog. {}",
                        open.describe()
                    ),
                    None => format!("'{name}' was interrupted by a dialog that has since closed."),
                })
            }
            Err(_) => ToolOutput::error(format!(
                "browser action '{name}' timed out after {}s",
                timeout.as_secs()
            )),
        };
        let handled = session.dialogs.take_notes();
        if !handled.is_empty() {
            output.content.push('\n');
            output.content.push_str(&handled.join("\n"));
        }
        if !reported_dialog && let Some(open) = session.dialogs.open() {
            output.content.push('\n');
            output.content.push_str(&open.describe());
        }
        if !session.alive() {
            output.content.push_str(
                "\n(the browser connection has closed; the next call starts a new session)",
            );
        }
        if !notes.is_empty() {
            output.content = format!("{}\n{}", notes.join("\n"), output.content);
        }
        if let Some(session) = guard.as_ref()
            && !session.sensitive.is_empty()
        {
            output.content = scrub(&output.content, &session.sensitive);
        }
        Ok(output)
    }
}

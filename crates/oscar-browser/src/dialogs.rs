//! JavaScript dialogs: `alert`, `confirm`, `prompt` and `beforeunload`.
//!
//! A dialog stops the page's JavaScript until someone answers it, so a
//! watcher handles `Page.javascriptDialogOpening` as soon as it arrives:
//! - policy `ask` (default): an alert is closed at once and reported; a
//!   confirm, prompt or beforeunload is held for the model, which answers it
//!   with the `dialog` action. Unanswered, it is dismissed after the timeout,
//!   so a forgotten dialog never leaves the page stuck.
//! - policy `accept` / `dismiss`: every dialog is answered at once that way
//!   (a prompt gets its default text) and reported.
//!
//! Every dialog that was handled without the model shows up in the next
//! output of the `browser` tool.

use crate::cdp::{Connection, Event};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// What happens to a dialog nobody has answered yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DialogPolicy {
    /// Alerts are closed; other dialogs wait for the model (`dialog`
    /// action) and are dismissed after the timeout.
    #[default]
    Ask,
    /// Accept every dialog at once (a prompt gets its default text).
    Accept,
    /// Dismiss every dialog at once.
    Dismiss,
}

impl DialogPolicy {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "ask" | "model" | "wait" => Some(Self::Ask),
            "accept" | "ok" | "yes" => Some(Self::Accept),
            "dismiss" | "cancel" | "no" => Some(Self::Dismiss),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Accept => "accept",
            Self::Dismiss => "dismiss",
        }
    }
}

/// Default time a held dialog waits for the model.
pub const DEFAULT_DIALOG_TIMEOUT: Duration = Duration::from_secs(60);

/// A dialog waiting for an answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenDialog {
    pub id: u64,
    /// The page session it belongs to.
    pub session_id: String,
    /// `alert`, `confirm`, `prompt` or `beforeunload`.
    pub kind: String,
    pub message: String,
    pub default_prompt: String,
    pub url: String,
    pub deadline: Instant,
}

impl OpenDialog {
    /// The dialog as the model sees it, with how to answer.
    pub fn describe(&self) -> String {
        let what = match self.kind.as_str() {
            "beforeunload" => "a \"leave this page?\" (beforeunload) dialog".to_string(),
            kind => format!("a {kind} dialog"),
        };
        let mut out = format!("The page has {what} open");
        if !self.message.is_empty() {
            out.push_str(&format!(": \"{}\"", clip(&self.message)));
        }
        if self.kind == "prompt" && !self.default_prompt.is_empty() {
            out.push_str(&format!(
                " (default answer \"{}\")",
                clip(&self.default_prompt)
            ));
        }
        let left = span(self.deadline.saturating_duration_since(Instant::now()));
        out.push_str(&format!(
            ". It blocks the page until answered: use action dialog with accept true or false{}. \
             Unanswered, it is dismissed in about {left}.",
            if self.kind == "prompt" {
                " (and text for the answer)"
            } else {
                ""
            }
        ));
        out
    }
}

/// `45s`, or `300 ms` under a second.
fn span(d: Duration) -> String {
    if d < Duration::from_secs(1) {
        format!("{} ms", d.as_millis())
    } else {
        format!("{}s", d.as_secs())
    }
}

fn clip(text: &str) -> String {
    let one_line = text.replace(['\r', '\n'], " ");
    if one_line.chars().count() > 300 {
        format!("{}…", one_line.chars().take(300).collect::<String>())
    } else {
        one_line
    }
}

#[derive(Debug, Default)]
struct State {
    open: Option<OpenDialog>,
    /// Dialogs handled without the model since the last output.
    notes: Vec<String>,
    next_id: u64,
}

/// The dialog watcher of one browser session.
pub(crate) struct Dialogs {
    state: Arc<Mutex<State>>,
    opened: Arc<Notify>,
    task: JoinHandle<()>,
}

impl Drop for Dialogs {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn s(params: &Value, key: &str) -> String {
    params
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string()
}

async fn handle(conn: &Weak<Connection>, session_id: &str, accept: bool, prompt: Option<&str>) {
    let Some(conn) = conn.upgrade() else { return };
    let mut params = json!({ "accept": accept });
    if let Some(text) = prompt {
        params["promptText"] = json!(text);
    }
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        conn.call("Page.handleJavaScriptDialog", params, Some(session_id)),
    )
    .await;
}

impl Dialogs {
    /// Start watching `conn` for dialogs.
    pub(crate) fn watch(conn: &Arc<Connection>, policy: DialogPolicy, timeout: Duration) -> Self {
        let state: Arc<Mutex<State>> = Arc::default();
        let opened = Arc::new(Notify::new());
        let weak = Arc::downgrade(conn);
        let mut events = conn.subscribe();
        let task = {
            let state = state.clone();
            let opened = opened.clone();
            tokio::spawn(async move {
                loop {
                    let ev: Event = match events.recv().await {
                        Ok(ev) => ev,
                        Err(RecvError::Lagged(_)) => continue,
                        Err(RecvError::Closed) => break,
                    };
                    match ev.method.as_str() {
                        "Page.javascriptDialogOpening" => {
                            let Some(session_id) = ev.session_id.clone() else {
                                continue;
                            };
                            let kind = s(&ev.params, "type");
                            let message = s(&ev.params, "message");
                            let default_prompt = s(&ev.params, "defaultPrompt");
                            let answer = match policy {
                                DialogPolicy::Accept => Some(true),
                                DialogPolicy::Dismiss => Some(false),
                                DialogPolicy::Ask if kind == "alert" => Some(true),
                                DialogPolicy::Ask => None,
                            };
                            match answer {
                                Some(accept) => {
                                    let prompt = (accept && kind == "prompt")
                                        .then_some(default_prompt.as_str());
                                    // The note first: the action the dialog
                                    // held may finish the moment it closes.
                                    let note = if kind == "alert" && policy == DialogPolicy::Ask {
                                        format!(
                                            "The page showed an alert: \"{}\" (closed).",
                                            clip(&message)
                                        )
                                    } else {
                                        format!(
                                            "The page showed a {kind} dialog: \"{}\"; it was {} automatically (browser dialog policy: {}).",
                                            clip(&message),
                                            if accept { "accepted" } else { "dismissed" },
                                            policy.as_str()
                                        )
                                    };
                                    if let Ok(mut st) = state.lock() {
                                        st.notes.push(note);
                                    }
                                    handle(&weak, &session_id, accept, prompt).await;
                                }
                                None => {
                                    let id = {
                                        let Ok(mut st) = state.lock() else { continue };
                                        st.next_id += 1;
                                        let id = st.next_id;
                                        st.open = Some(OpenDialog {
                                            id,
                                            session_id: session_id.clone(),
                                            kind: kind.clone(),
                                            message: message.clone(),
                                            default_prompt,
                                            url: s(&ev.params, "url"),
                                            deadline: Instant::now() + timeout,
                                        });
                                        id
                                    };
                                    opened.notify_waiters();
                                    // Dismissed after the timeout if still open.
                                    let state = state.clone();
                                    let weak = weak.clone();
                                    tokio::spawn(async move {
                                        tokio::time::sleep(timeout).await;
                                        let expired = state.lock().ok().and_then(|mut st| {
                                            (st.open.as_ref().map(|d| d.id) == Some(id))
                                                .then(|| st.open.take())
                                                .flatten()
                                        });
                                        if let Some(dialog) = expired {
                                            if let Ok(mut st) = state.lock() {
                                                st.notes.push(format!(
                                                    "The {} dialog \"{}\" was not answered within {} and was dismissed.",
                                                    dialog.kind,
                                                    clip(&dialog.message),
                                                    span(timeout)
                                                ));
                                            }
                                            handle(&weak, &dialog.session_id, false, None).await;
                                        }
                                    });
                                }
                            }
                        }
                        // Answered (by us, by a navigation, or by a person in
                        // a headed browser): no longer open.
                        "Page.javascriptDialogClosed" => {
                            if let Ok(mut st) = state.lock()
                                && st.open.as_ref().map(|d| Some(d.session_id.as_str()))
                                    == Some(ev.session_id.as_deref())
                            {
                                st.open = None;
                            }
                        }
                        _ => {}
                    }
                }
            })
        };
        Self {
            state,
            opened,
            task,
        }
    }

    /// The dialog waiting for an answer, if any.
    pub(crate) fn open(&self) -> Option<OpenDialog> {
        self.state.lock().ok().and_then(|st| st.open.clone())
    }

    /// Notified when a dialog starts waiting for the model.
    pub(crate) fn opened(&self) -> Arc<Notify> {
        self.opened.clone()
    }

    /// Dialogs handled without the model since the last call.
    pub(crate) fn take_notes(&self) -> Vec<String> {
        self.state
            .lock()
            .map(|mut st| std::mem::take(&mut st.notes))
            .unwrap_or_default()
    }

    /// Forget dialog `id` (it was answered).
    pub(crate) fn answered(&self, id: u64) {
        if let Ok(mut st) = self.state.lock()
            && st.open.as_ref().map(|d| d.id) == Some(id)
        {
            st.open = None;
        }
    }
}

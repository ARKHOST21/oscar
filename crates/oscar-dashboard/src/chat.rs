//! A chat turn in the page: what streams to the browser, and the questions
//! (approvals, `clarify`) that wait for the owner's answer.
//!
//! The backend runs the turn with an [`Asker`]. Events go to the stream;
//! an approval or a question gets a random id, is sent as an event, and
//! waits until `POST /api/chat/answer` brings the answer back (or the page
//! goes away, which refuses it).

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::{mpsc, oneshot};

/// One question from `clarify`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClarifyQuestion {
    pub question: String,
    pub choices: Vec<String>,
    pub multi_select: bool,
}

/// An approval to ask in the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub tool: String,
    /// Why it needs approval (the gate's phrase).
    pub reason: String,
    /// What exactly would run (already masked by the backend).
    pub detail: String,
    pub dangerous: bool,
    /// What "allow for this session" would cover, when it is offered.
    pub scope: Option<String>,
}

/// The owner's answer to an approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalChoice {
    Once,
    Session,
    Deny,
}

/// The state of a tool call, for the activity line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    Done,
    Failed,
    Refused,
}

/// What streams to the page during a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatEvent {
    /// The session the turn runs in (sent first; new for a new chat).
    Session {
        id: String,
    },
    Delta {
        text: String,
    },
    Reasoning {
        text: String,
    },
    Tool {
        name: String,
        summary: String,
        state: ToolState,
    },
    Notice {
        text: String,
    },
    Approval {
        id: String,
        request: ApprovalRequest,
    },
    Clarify {
        id: String,
        questions: Vec<ClarifyQuestion>,
    },
    /// A question was answered (or withdrawn).
    Resolved {
        id: String,
    },
}

impl ChatEvent {
    /// The SSE event name and its data.
    pub fn frame(&self) -> (&'static str, Value) {
        match self {
            Self::Session { id } => ("session", json!({"session": id})),
            Self::Delta { text } => ("delta", json!({"text": text})),
            Self::Reasoning { text } => ("reasoning", json!({"text": text})),
            Self::Tool {
                name,
                summary,
                state,
            } => (
                "tool",
                json!({
                    "name": name,
                    "summary": summary,
                    "state": match state {
                        ToolState::Running => "running",
                        ToolState::Done => "done",
                        ToolState::Failed => "failed",
                        ToolState::Refused => "refused",
                    },
                }),
            ),
            Self::Notice { text } => ("notice", json!({"text": text})),
            Self::Approval { id, request } => (
                "approval",
                json!({
                    "id": id,
                    "tool": request.tool,
                    "reason": request.reason,
                    "detail": request.detail,
                    "dangerous": request.dangerous,
                    "scope": request.scope,
                }),
            ),
            Self::Clarify { id, questions } => (
                "clarify",
                json!({
                    "id": id,
                    "questions": questions.iter().map(|q| json!({
                        "question": q.question,
                        "choices": q.choices,
                        "multi_select": q.multi_select,
                    })).collect::<Vec<_>>(),
                }),
            ),
            Self::Resolved { id } => ("resolved", json!({"id": id})),
        }
    }
}

/// An answer from the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Approval(ApprovalChoice),
    /// `None`: the questions were dismissed.
    Clarify(Option<Vec<Option<String>>>),
}

enum Waiting {
    Approval {
        reply: oneshot::Sender<ApprovalChoice>,
        session_offered: bool,
    },
    Clarify {
        reply: oneshot::Sender<Option<Vec<Option<String>>>>,
        count: usize,
    },
}

/// Questions waiting for the owner, by id.
#[derive(Default)]
pub struct Pending(Mutex<HashMap<String, Waiting>>);

impl Pending {
    /// Deliver `answer` to question `id`.
    pub fn answer(&self, id: &str, answer: Answer) -> Result<(), String> {
        let mut map = self.0.lock().map_err(|_| "busy".to_string())?;
        let waiting = map
            .remove(id)
            .ok_or_else(|| "nothing is waiting for that answer (any more)".to_string())?;
        let delivered = match (waiting, answer) {
            (
                Waiting::Approval {
                    reply,
                    session_offered,
                },
                Answer::Approval(choice),
            ) => {
                if choice == ApprovalChoice::Session && !session_offered {
                    map.insert(
                        id.to_string(),
                        Waiting::Approval {
                            reply,
                            session_offered,
                        },
                    );
                    return Err("\"allow for this session\" is not offered for this one".into());
                }
                reply.send(choice).is_ok()
            }
            (Waiting::Clarify { reply, count }, Answer::Clarify(answers)) => {
                let answers = answers.map(|mut a| {
                    a.truncate(count);
                    a
                });
                reply.send(answers).is_ok()
            }
            (waiting, _) => {
                map.insert(id.to_string(), waiting);
                return Err("that answer does not fit the question".into());
            }
        };
        if delivered {
            Ok(())
        } else {
            Err("the turn that asked has ended".into())
        }
    }

    fn insert(&self, id: String, waiting: Waiting) {
        if let Ok(mut map) = self.0.lock() {
            map.insert(id, waiting);
        }
    }

    fn remove(&self, id: &str) {
        if let Ok(mut map) = self.0.lock() {
            map.remove(id);
        }
    }

    pub fn len(&self) -> usize {
        self.0.lock().map(|m| m.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Takes a question out of [`Pending`] when its asker stops waiting.
struct Withdraw<'a> {
    pending: &'a Pending,
    id: String,
    events: &'a mpsc::UnboundedSender<ChatEvent>,
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        self.pending.remove(&self.id);
        let _ = self.events.send(ChatEvent::Resolved {
            id: self.id.clone(),
        });
    }
}

/// How a turn talks to the page.
#[derive(Clone)]
pub struct Asker {
    events: mpsc::UnboundedSender<ChatEvent>,
    pending: Arc<Pending>,
}

impl Asker {
    pub fn new(events: mpsc::UnboundedSender<ChatEvent>, pending: Arc<Pending>) -> Self {
        Self { events, pending }
    }

    /// An asker whose events go to the returned receiver and whose
    /// questions are answered through the returned [`Pending`] (tests).
    pub fn detached() -> (Self, mpsc::UnboundedReceiver<ChatEvent>, Arc<Pending>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let pending = Arc::new(Pending::default());
        (Self::new(tx, pending.clone()), rx, pending)
    }

    /// Send an event; `false` when the page has gone.
    pub fn send(&self, event: ChatEvent) -> bool {
        self.events.send(event).is_ok()
    }

    /// Ask the owner to approve; a page that goes away denies.
    pub async fn approve(&self, request: ApprovalRequest) -> ApprovalChoice {
        let id = crate::random_hex(16);
        let (reply, answer) = oneshot::channel();
        self.pending.insert(
            id.clone(),
            Waiting::Approval {
                reply,
                session_offered: request.scope.is_some(),
            },
        );
        let _withdraw = Withdraw {
            pending: &self.pending,
            id: id.clone(),
            events: &self.events,
        };
        if !self.send(ChatEvent::Approval { id, request }) {
            return ApprovalChoice::Deny;
        }
        answer.await.unwrap_or(ApprovalChoice::Deny)
    }

    /// Ask `clarify` questions; `None` when dismissed or the page is gone.
    pub async fn clarify(&self, questions: Vec<ClarifyQuestion>) -> Option<Vec<Option<String>>> {
        let id = crate::random_hex(16);
        let (reply, answer) = oneshot::channel();
        self.pending.insert(
            id.clone(),
            Waiting::Clarify {
                reply,
                count: questions.len(),
            },
        );
        let _withdraw = Withdraw {
            pending: &self.pending,
            id: id.clone(),
            events: &self.events,
        };
        if !self.send(ChatEvent::Clarify { id, questions }) {
            return None;
        }
        answer.await.ok().flatten()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(scope: Option<&str>) -> ApprovalRequest {
        ApprovalRequest {
            tool: "bash".into(),
            reason: "changes files".into(),
            detail: "mkdir x".into(),
            dangerous: false,
            scope: scope.map(str::to_string),
        }
    }

    #[tokio::test]
    async fn approvals_wait_for_their_answer_and_are_withdrawn() {
        let (asker, mut rx, pending) = Asker::detached();
        let waiting = tokio::spawn({
            let asker = asker.clone();
            async move { asker.approve(request(None)).await }
        });
        let id = match rx.recv().await.unwrap() {
            ChatEvent::Approval { id, .. } => id,
            other => panic!("{other:?}"),
        };
        assert!(
            pending
                .answer(&id, Answer::Approval(ApprovalChoice::Session))
                .is_err(),
            "session not offered"
        );
        assert!(pending.answer(&id, Answer::Clarify(None)).is_err());
        pending
            .answer(&id, Answer::Approval(ApprovalChoice::Once))
            .unwrap();
        assert_eq!(waiting.await.unwrap(), ApprovalChoice::Once);
        assert_eq!(
            rx.recv().await.unwrap(),
            ChatEvent::Resolved { id: id.clone() }
        );
        assert!(
            pending
                .answer(&id, Answer::Approval(ApprovalChoice::Once))
                .is_err()
        );
        assert!(pending.is_empty());

        // The asker going away (the turn stopped) withdraws its question.
        let task = tokio::spawn({
            let asker = asker.clone();
            async move { asker.approve(request(Some("mkdir"))).await }
        });
        let _ = rx.recv().await.unwrap();
        assert_eq!(pending.len(), 1);
        task.abort();
        let _ = task.await;
        assert!(pending.is_empty());
    }

    #[tokio::test]
    async fn clarify_answers_are_trimmed_to_the_questions() {
        let (asker, mut rx, pending) = Asker::detached();
        let q = ClarifyQuestion {
            question: "Which?".into(),
            choices: vec!["a".into(), "b".into()],
            multi_select: false,
        };
        let waiting = tokio::spawn(async move { asker.clarify(vec![q]).await });
        let id = match rx.recv().await.unwrap() {
            ChatEvent::Clarify { id, .. } => id,
            other => panic!("{other:?}"),
        };
        pending
            .answer(
                &id,
                Answer::Clarify(Some(vec![Some("a".into()), Some("extra".into())])),
            )
            .unwrap();
        assert_eq!(waiting.await.unwrap(), Some(vec![Some("a".into())]));
    }
}

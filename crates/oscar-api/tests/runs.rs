//! Runs, sessions over REST, per-request models and response ids kept by
//! the backend, over real HTTP with a fake backend. No model, no network
//! beyond loopback.

use async_trait::async_trait;
use futures_util::StreamExt;
use oscar_api::{
    ApprovalAnswer, Backend, Options, Reply, RunLink, SessionSummary, SessionsQuery, Turn,
};
use oscar_core::clarify::{Answer, Clarifier, Question};
use oscar_core::{AgentEvent, Message, Usage};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

const KEY: &str = "test-key-0123456789abcdef";
const SECRET: &str = "sk-or-v1-abcdefghijklmnopqrstuvwxyz0123456789";

#[derive(Default)]
struct Fake {
    turns: Mutex<Vec<Turn>>,
    sessions: Mutex<HashMap<String, Vec<Message>>>,
    /// Response id → session, as a backend that keeps them would.
    kept: Arc<Mutex<HashMap<String, String>>>,
}

fn prompt(dangerous: bool) -> oscar_core::ApprovalPrompt {
    oscar_core::ApprovalPrompt {
        tool: "bash".into(),
        phrase: "shell command requires approval".into(),
        detail: format!("curl -H 'Authorization: Bearer {SECRET}' https://x"),
        depth: 0,
        dangerous,
        workspace: None,
    }
}

#[async_trait]
impl Backend for Fake {
    fn model(&self) -> String {
        "fake-model".into()
    }

    fn session_exists(&self, session: &str) -> bool {
        self.sessions.lock().unwrap().contains_key(session)
    }

    async fn turn(
        &self,
        turn: Turn,
        events: Option<UnboundedSender<AgentEvent>>,
    ) -> Result<Reply, String> {
        self.turns.lock().unwrap().push(turn.clone());
        self.sessions
            .lock()
            .unwrap()
            .entry(turn.session.clone())
            .or_default()
            .push(Message::user(turn.input.clone()));
        if let Some(tx) = &events {
            let _ = tx.send(AgentEvent::ToolCall {
                name: "bash".into(),
                summary: format!("echo {SECRET}"),
                arguments: serde_json::Value::Null,
            });
            let _ = tx.send(AgentEvent::ToolResult {
                name: "bash".into(),
                ok: true,
            });
            let _ = tx.send(AgentEvent::Delta {
                text: "done".into(),
            });
        }
        Ok(Reply {
            text: "done".into(),
            usage: Usage {
                prompt_tokens: 7,
                completion_tokens: 2,
                cached_tokens: 0,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
            },
            attachments: Vec::new(),
        })
    }

    async fn run_turn(
        &self,
        turn: Turn,
        events: UnboundedSender<AgentEvent>,
        link: RunLink,
    ) -> Result<Reply, String> {
        let input = turn.input.clone();
        // The session exists from the start of its first turn.
        self.sessions
            .lock()
            .unwrap()
            .entry(turn.session.clone())
            .or_default();
        // What "for the session" would cover, as the backend's grants say
        // it: an hour for a dangerous command, none for a payment card.
        let offer = |covers: &str, minutes| oscar_core::SessionOffer {
            covers: covers.into(),
            minutes,
        };
        let session = if input.contains("card") {
            None
        } else if input.contains("danger") {
            Some(offer("recursive delete in /srv/app", Some(60)))
        } else {
            Some(offer("this exact command", None))
        };
        let text = if input.contains("approve-me") {
            match link
                .approval(&prompt(input.contains("danger")), session.as_ref())
                .await
            {
                Some(ApprovalAnswer::Allow) => "approval: allow".to_string(),
                Some(ApprovalAnswer::AllowSession) => "approval: session".to_string(),
                Some(ApprovalAnswer::Deny(why)) => format!("approval: deny ({why})"),
                None => "approval: unattended".to_string(),
            }
        } else if input.contains("ask-me") {
            let (answers, outcome) = link
                .ask(&[Question {
                    question: "Which colour?".into(),
                    choices: vec!["red".into(), "blue".into()],
                    multi_select: false,
                }])
                .await;
            match answers.first() {
                Some(Answer::Answered(a)) => format!("answer: {a}"),
                other => format!("no answer: {other:?} {outcome:?}"),
            }
        } else if input.contains("slow") {
            for _ in 0..600 {
                let _ = events.send(AgentEvent::Delta { text: ".".into() });
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            "slow done".to_string()
        } else {
            return self.turn(turn, Some(events)).await;
        };
        self.turns.lock().unwrap().push(turn.clone());
        self.sessions
            .lock()
            .unwrap()
            .entry(turn.session.clone())
            .or_default()
            .push(Message::user(input));
        let _ = events.send(AgentEvent::Delta { text: text.clone() });
        Ok(Reply {
            text,
            ..Reply::default()
        })
    }

    fn resolve_model(&self, asked: &str) -> Option<Result<String, String>> {
        Some(if asked == "other-model" || asked == "cheap" {
            Ok("other-model".into())
        } else {
            Err(format!("no model {asked} here"))
        })
    }

    fn models(&self) -> Vec<String> {
        vec!["cheap".into()]
    }

    fn remember_response(&self, id: &str, session: &str) {
        self.kept
            .lock()
            .unwrap()
            .insert(id.to_string(), session.to_string());
    }

    fn response_session(&self, id: &str) -> Option<String> {
        self.kept.lock().unwrap().get(id).cloned()
    }

    fn list_sessions(&self, query: &SessionsQuery) -> Option<Result<Vec<SessionSummary>, String>> {
        let sessions = self.sessions.lock().unwrap();
        let mut ids: Vec<&String> = sessions.keys().collect();
        ids.sort();
        Some(Ok(ids
            .into_iter()
            .filter(|id| query.origin.as_deref().is_none_or(|o| id.starts_with(o)))
            .take(query.limit)
            .map(|id| SessionSummary {
                id: id.clone(),
                title: Some(format!("about {SECRET}")),
                messages: sessions[id].len() as u64,
                origin: if id.starts_with("api-") {
                    "api"
                } else {
                    "terminal"
                }
                .into(),
                ..SessionSummary::default()
            })
            .collect()))
    }

    fn session_summary(&self, id: &str) -> Option<Result<Option<SessionSummary>, String>> {
        let sessions = self.sessions.lock().unwrap();
        Some(Ok(sessions.get(id).map(|m| SessionSummary {
            id: id.into(),
            messages: m.len() as u64,
            ..SessionSummary::default()
        })))
    }

    fn session_messages(&self, id: &str) -> Option<Result<Option<Vec<Message>>, String>> {
        Some(Ok(self.sessions.lock().unwrap().get(id).cloned()))
    }

    fn delete_session(&self, id: &str) -> Option<Result<bool, String>> {
        Some(Ok(self.sessions.lock().unwrap().remove(id).is_some()))
    }
}

async fn start(fake: Arc<Fake>, options: Options) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(oscar_api::serve(
        listener,
        fake,
        options,
        std::future::pending(),
    ));
    url
}

fn keyed() -> Options {
    Options {
        key: Some(KEY.into()),
        ..Options::default()
    }
}

struct Api {
    url: String,
    c: reqwest::Client,
}

impl Api {
    fn new(url: String) -> Self {
        Self {
            url,
            c: reqwest::Client::new(),
        }
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let r = self
            .c
            .post(format!("{}{path}", self.url))
            .bearer_auth(KEY)
            .json(&body)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        let r = self
            .c
            .get(format!("{}{path}", self.url))
            .bearer_auth(KEY)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    async fn delete(&self, path: &str) -> (u16, Value) {
        let r = self
            .c
            .delete(format!("{}{path}", self.url))
            .bearer_auth(KEY)
            .send()
            .await
            .unwrap();
        let status = r.status().as_u16();
        (status, r.json().await.unwrap_or(Value::Null))
    }

    /// Poll the run until `done` says so (at most ten seconds).
    async fn wait_for(&self, run: &str, done: impl Fn(&Value) -> bool) -> Value {
        for _ in 0..200 {
            let (_, v) = self.get(&format!("/v1/runs/{run}")).await;
            if done(&v) {
                return v;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("run {run} never got there");
    }

    /// The whole event stream of a run (it ends with the run), as
    /// `(id, event, data)` triples.
    async fn events(&self, run: &str, after: Option<u64>) -> Vec<(u64, String, Value)> {
        let mut req = self
            .c
            .get(format!("{}/v1/runs/{run}/events", self.url))
            .bearer_auth(KEY);
        if let Some(after) = after {
            req = req.header("last-event-id", after.to_string());
        }
        let r = req.send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert_eq!(r.headers()["content-type"], "text/event-stream");
        let mut text = String::new();
        let mut stream = r.bytes_stream();
        let read = async {
            while let Some(chunk) = stream.next().await {
                text.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
            }
        };
        tokio::time::timeout(Duration::from_secs(20), read)
            .await
            .expect("the event stream ended with the run");
        text.split("\n\n")
            .filter(|f| f.starts_with("id: "))
            .map(|frame| {
                let mut id = 0;
                let mut event = String::new();
                let mut data = Value::Null;
                for line in frame.lines() {
                    if let Some(v) = line.strip_prefix("id: ") {
                        id = v.parse().unwrap();
                    } else if let Some(v) = line.strip_prefix("event: ") {
                        event = v.to_string();
                    } else if let Some(v) = line.strip_prefix("data: ") {
                        data = serde_json::from_str(v).unwrap();
                    }
                }
                (id, event, data)
            })
            .collect()
    }
}

#[tokio::test]
async fn a_run_waits_for_an_approval_answered_over_the_api() {
    let api = Api::new(start(Arc::default(), keyed()).await);
    let (status, started) = api
        .post("/v1/runs", json!({"input": "please approve-me"}))
        .await;
    assert_eq!(status, 202, "{started}");
    assert_eq!(started["status"], "started");
    assert_eq!(started["approvals"], "api");
    let run = started["run_id"].as_str().unwrap().to_string();
    assert!(started["session_id"].as_str().unwrap().starts_with("api-"));

    let waiting = api
        .wait_for(&run, |v| v["status"] == "waiting_for_approval")
        .await;
    let pending = &waiting["pending"][0];
    assert_eq!(pending["kind"], "approval");
    assert_eq!(pending["tool"], "bash");
    assert_eq!(pending["offer_session"], true);
    assert_eq!(pending["session_scope"], "this exact command");
    assert!(pending["session_minutes"].is_null(), "{pending}");
    // What is shown is redacted.
    assert!(
        !waiting.to_string().contains("abcdefghijklmnopqrstuvwxyz"),
        "{waiting}"
    );
    let request = pending["request_id"].as_str().unwrap().to_string();

    // A question answer is not an approval; an unknown item is refused.
    let (s, _) = api
        .post(&format!("/v1/runs/{run}/clarify"), json!({"answer": "x"}))
        .await;
    assert_eq!(s, 409);
    let (s, v) = api
        .post(
            &format!("/v1/runs/{run}/approve"),
            json!({"request_id": "apr-99"}),
        )
        .await;
    assert_eq!(s, 409, "{v}");

    let (s, v) = api
        .post(
            &format!("/v1/runs/{run}/approve"),
            json!({"request_id": request}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["status"], "approved");
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert_eq!(done["output"], "approval: allow");
    assert_eq!(done["pending"], json!([]));
    // Answering again: nothing is waiting.
    let (s, _) = api
        .post(&format!("/v1/runs/{run}/approve"), json!({}))
        .await;
    assert_eq!(s, 409);

    let events = api.events(&run, None).await;
    let kinds: Vec<&str> = events.iter().map(|(_, k, _)| k.as_str()).collect();
    assert_eq!(kinds.first(), Some(&"run.started"));
    assert_eq!(kinds.last(), Some(&"run.completed"));
    for wanted in ["approval.request", "approval.resolved", "message.delta"] {
        assert!(kinds.contains(&wanted), "{kinds:?}");
    }
    let resolved = events
        .iter()
        .find(|(_, k, _)| k == "approval.resolved")
        .unwrap();
    assert_eq!(resolved.2["decision"], "allow");
    assert_eq!(resolved.2["by"], "api");
    // Ids count up from 0; reading after one resumes there.
    assert!(events.windows(2).all(|w| w[1].0 == w[0].0 + 1));
    let later = api.events(&run, Some(1)).await;
    assert_eq!(later.first().map(|e| e.0), Some(2));
    assert_eq!(later.len(), events.len() - 2);
}

#[tokio::test]
async fn a_dangerous_call_can_be_allowed_for_the_session_over_the_api() {
    let api = Api::new(start(Arc::default(), keyed()).await);
    // A dangerous command is offered "for the session" too: the request
    // says what that covers and for how many minutes.
    let (_, v) = api
        .post("/v1/runs", json!({"input": "approve-me danger"}))
        .await;
    let run = v["run_id"].as_str().unwrap().to_string();
    let waiting = api
        .wait_for(&run, |v| v["status"] == "waiting_for_approval")
        .await;
    let pending = &waiting["pending"][0];
    assert_eq!(pending["dangerous"], true);
    assert_eq!(pending["offer_session"], true);
    assert_eq!(pending["session_scope"], "recursive delete in /srv/app");
    assert_eq!(pending["session_minutes"], 60);
    let (s, _) = api
        .post(
            &format!("/v1/runs/{run}/approve"),
            json!({"scope": "session"}),
        )
        .await;
    assert_eq!(s, 200);
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert_eq!(done["output"], "approval: session");
    let events = api.events(&run, None).await;
    let resolved = events
        .iter()
        .find(|(_, k, _)| k == "approval.resolved")
        .unwrap();
    assert_eq!(resolved.2["decision"], "allow_session");
}

#[tokio::test]
async fn denials_session_grants_and_the_wait_limit() {
    let api = Api::new(
        start(
            Arc::default(),
            Options {
                key: Some(KEY.into()),
                answer_timeout: Duration::from_millis(300),
                ..Options::default()
            },
        )
        .await,
    );
    // Denied with a reason.
    let (_, v) = api.post("/v1/runs", json!({"input": "approve-me"})).await;
    let run = v["run_id"].as_str().unwrap().to_string();
    api.wait_for(&run, |v| v["status"] == "waiting_for_approval")
        .await;
    let (s, _) = api
        .post(
            &format!("/v1/runs/{run}/deny"),
            json!({"reason": "not today"}),
        )
        .await;
    assert_eq!(s, 200);
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert!(
        done["output"].as_str().unwrap().contains("not today"),
        "{done}"
    );

    // Where the backend offers none (a payment card), "session" is not
    // taken.
    let (_, v) = api
        .post("/v1/runs", json!({"input": "approve-me danger card"}))
        .await;
    let run = v["run_id"].as_str().unwrap().to_string();
    let waiting = api
        .wait_for(&run, |v| v["status"] == "waiting_for_approval")
        .await;
    assert_eq!(waiting["pending"][0]["dangerous"], true);
    assert_eq!(waiting["pending"][0]["offer_session"], false);
    assert!(waiting["pending"][0]["session_scope"].is_null());
    let (s, _) = api
        .post(
            &format!("/v1/runs/{run}/approve"),
            json!({"scope": "session"}),
        )
        .await;
    assert_eq!(s, 400);
    // Nobody answers: refused when the wait ends.
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert!(
        done["output"].as_str().unwrap().contains("no answer"),
        "{done}"
    );
}

#[tokio::test]
async fn without_a_key_runs_take_no_approvals_over_the_api() {
    let api = Api::new(start(Arc::default(), Options::default()).await);
    let (s, v) = api.post("/v1/runs", json!({"input": "approve-me"})).await;
    assert_eq!(s, 202);
    assert_eq!(v["approvals"], "unattended");
    let run = v["run_id"].as_str().unwrap().to_string();
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert_eq!(done["output"], "approval: unattended");
    let (s, v) = api
        .post(&format!("/v1/runs/{run}/approve"), json!({}))
        .await;
    assert_eq!(s, 409);
    assert!(
        v["error"]["message"]
            .as_str()
            .unwrap()
            .contains("OSCAR_API_SERVER_KEY"),
        "{v}"
    );
    // A keyed server's client may ask for the unattended policy itself.
    let api = Api::new(start(Arc::default(), keyed()).await);
    let (_, v) = api
        .post(
            "/v1/runs",
            json!({"input": "approve-me", "approvals": "unattended"}),
        )
        .await;
    assert_eq!(v["approvals"], "unattended");
    let run = v["run_id"].as_str().unwrap().to_string();
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert_eq!(done["output"], "approval: unattended");
}

#[tokio::test]
async fn questions_are_answered_and_runs_stopped() {
    let api = Api::new(start(Arc::default(), Options::default()).await);
    let (_, v) = api.post("/v1/runs", json!({"input": "ask-me"})).await;
    let run = v["run_id"].as_str().unwrap().to_string();
    let waiting = api
        .wait_for(&run, |v| v["status"] == "waiting_for_input")
        .await;
    assert_eq!(waiting["pending"][0]["kind"], "clarify");
    assert_eq!(
        waiting["pending"][0]["questions"][0]["choices"],
        json!(["red", "blue"])
    );
    let (s, _) = api
        .post(&format!("/v1/runs/{run}/approve"), json!({}))
        .await;
    assert_eq!(s, 409);
    // "2" picks the second choice, as in a chat.
    let (s, _) = api
        .post(
            &format!("/v1/runs/{run}/clarify"),
            json!({"answers": ["2"]}),
        )
        .await;
    assert_eq!(s, 200);
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert_eq!(done["output"], "answer: blue");

    // Stopping a run cancels it; its stream ends with that.
    let (_, v) = api.post("/v1/runs", json!({"input": "slow"})).await;
    let run = v["run_id"].as_str().unwrap().to_string();
    let session = v["session_id"].as_str().unwrap().to_string();
    tokio::time::sleep(Duration::from_millis(200)).await;
    // One turn per session at a time.
    let (s, _) = api
        .post("/v1/runs", json!({"input": "x", "session_id": session}))
        .await;
    assert_eq!(s, 409);
    let (s, v) = api.post(&format!("/v1/runs/{run}/stop"), json!({})).await;
    assert_eq!(s, 200);
    assert_eq!(v["status"], "stopping");
    api.wait_for(&run, |v| v["status"] == "cancelled").await;
    let events = api.events(&run, None).await;
    assert_eq!(events.last().unwrap().1, "run.cancelled");
    let (s, _) = api.post(&format!("/v1/runs/{run}/stop"), json!({})).await;
    assert_eq!(s, 409);
    // The session is free again.
    let (s, _) = api
        .post("/v1/runs", json!({"input": "x", "session_id": session}))
        .await;
    assert_eq!(s, 202);

    let (s, _) = api.get("/v1/runs/run_nothing").await;
    assert_eq!(s, 404);
    let (s, list) = api.get("/v1/runs").await;
    assert_eq!(s, 200);
    assert!(list["data"].as_array().unwrap().len() >= 3);
}

#[tokio::test]
async fn run_events_are_redacted_and_runs_continue_sessions() {
    let api = Api::new(start(Arc::default(), keyed()).await);
    let (_, v) = api
        .post(
            "/v1/runs",
            json!({"input": "hello", "instructions": "Be brief.",
                   "conversation_history": [
                       {"role": "user", "content": "earlier"},
                       {"role": "assistant", "content": "answer"}]}),
        )
        .await;
    let run = v["run_id"].as_str().unwrap().to_string();
    let session = v["session_id"].as_str().unwrap().to_string();
    let done = api.wait_for(&run, |v| v["status"] == "completed").await;
    assert_eq!(done["output"], "done");
    assert_eq!(done["usage"]["input_tokens"], 7);
    let events = api.events(&run, None).await;
    let started = events.iter().find(|(_, k, _)| k == "tool.started").unwrap();
    assert_eq!(started.2["tool"], "bash");
    let all = serde_json::to_string(&events.iter().map(|e| &e.2).collect::<Vec<_>>()).unwrap();
    assert!(!all.contains("abcdefghijklmnopqrstuvwxyz"), "{all}");

    // The run id continues the session, like a response id.
    let (s, v) = api
        .post(
            "/v1/runs",
            json!({"input": "again", "previous_response_id": run}),
        )
        .await;
    assert_eq!(s, 202, "{v}");
    assert_eq!(v["session_id"], session);
    let (s, v) = api
        .post(
            "/v1/runs",
            json!({"input": "again", "session_id": "api-nothing"}),
        )
        .await;
    assert_eq!(s, 404, "{v}");
    let (s, _) = api.post("/v1/runs", json!({"nothing": true})).await;
    assert_eq!(s, 400);
    let (s, _) = api
        .post("/v1/runs", json!({"input": "x", "approvals": "maybe"}))
        .await;
    assert_eq!(s, 400);
}

#[tokio::test]
async fn previous_response_ids_survive_a_restart_through_the_backend() {
    let kept = Arc::new(Mutex::new(HashMap::new()));
    let fake = Arc::new(Fake {
        kept: kept.clone(),
        ..Fake::default()
    });
    let api = Api::new(start(fake.clone(), keyed()).await);
    let (s, first) = api.post("/v1/responses", json!({"input": "hello"})).await;
    assert_eq!(s, 200, "{first}");
    let id = first["id"].as_str().unwrap().to_string();
    let session = first["oscar"]["session"].as_str().unwrap().to_string();
    assert_eq!(kept.lock().unwrap().get(&id), Some(&session));

    // A new server (its memory empty) over the same backend.
    let api = Api::new(start(fake, keyed()).await);
    let (s, second) = api
        .post(
            "/v1/responses",
            json!({"input": "more", "previous_response_id": id}),
        )
        .await;
    assert_eq!(s, 200, "{second}");
    assert_eq!(second["oscar"]["session"], session);
    let (s, _) = api
        .post(
            "/v1/responses",
            json!({"input": "more", "previous_response_id": "resp_unknown"}),
        )
        .await;
    assert_eq!(s, 404);
}

#[tokio::test]
async fn a_request_may_name_another_model() {
    let fake = Arc::new(Fake::default());
    let api = Api::new(start(fake.clone(), keyed()).await);
    let (s, v) = api
        .post(
            "/v1/chat/completions",
            json!({"model": "cheap", "messages": [{"role": "user", "content": "hi"}]}),
        )
        .await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["model"], "other-model");
    assert_eq!(
        fake.turns.lock().unwrap().last().unwrap().model.as_deref(),
        Some("cheap")
    );
    let (s, v) = api
        .post("/v1/runs", json!({"model": "nonsense", "input": "hi"}))
        .await;
    assert_eq!(s, 404);
    assert!(v["error"]["message"].as_str().unwrap().contains("nonsense"));
    // The served model needs no resolving.
    let (_, v) = api
        .post("/v1/runs", json!({"model": "oscar", "input": "hi"}))
        .await;
    assert_eq!(v["model"], "fake-model");
    let (_, models) = api.get("/v1/models").await;
    let ids: Vec<&str> = models["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["fake-model", "cheap"]);
}

#[tokio::test]
async fn sessions_are_listed_read_and_api_ones_deleted() {
    let fake = Arc::new(Fake::default());
    fake.sessions.lock().unwrap().insert(
        "s-terminal".into(),
        vec![
            Message::user(format!("my key is {SECRET}")),
            Message::assistant(
                "noted",
                vec![oscar_core::ToolCall {
                    id: "c1".into(),
                    name: "bash".into(),
                    arguments: json!({"command": format!("echo {SECRET}")}),
                }],
            ),
        ],
    );
    let api = Api::new(start(fake.clone(), keyed()).await);
    let (_, v) = api.post("/v1/runs", json!({"input": "hi"})).await;
    let run = v["run_id"].as_str().unwrap().to_string();
    let api_session = v["session_id"].as_str().unwrap().to_string();
    api.wait_for(&run, |v| v["status"] == "completed").await;

    let (s, list) = api.get("/v1/sessions?limit=10").await;
    assert_eq!(s, 200);
    let ids: Vec<&str> = list["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"s-terminal") && ids.contains(&api_session.as_str()));
    assert!(!list.to_string().contains("abcdefghijklmnopqrstuvwxyz"));
    let (_, only) = api.get("/v1/sessions?origin=api-").await;
    assert_eq!(only["data"].as_array().unwrap().len(), 1);

    let (s, one) = api.get("/v1/sessions/s-terminal").await;
    assert_eq!(s, 200);
    assert_eq!(one["messages"], 2);
    let (s, messages) = api.get("/v1/sessions/s-terminal/messages").await;
    assert_eq!(s, 200);
    assert_eq!(messages["total"], 2);
    assert_eq!(messages["data"][1]["tool_calls"][0]["name"], "bash");
    assert!(
        !messages.to_string().contains("abcdefghijklmnopqrstuvwxyz"),
        "{messages}"
    );
    let (_, page) = api
        .get("/v1/sessions/s-terminal/messages?offset=1&limit=5")
        .await;
    assert_eq!(page["data"].as_array().unwrap().len(), 1);
    let (s, _) = api.get("/v1/sessions/nope").await;
    assert_eq!(s, 404);
    let (s, _) = api.get("/v1/sessions/nope/messages").await;
    assert_eq!(s, 404);

    // Only the API's own sessions are deleted here.
    let (s, v) = api.delete("/v1/sessions/s-terminal").await;
    assert_eq!(s, 403, "{v}");
    let (s, v) = api.delete(&format!("/v1/sessions/{api_session}")).await;
    assert_eq!(s, 200, "{v}");
    assert_eq!(v["deleted"], true);
    let (s, _) = api.delete(&format!("/v1/sessions/{api_session}")).await;
    assert_eq!(s, 404);
    // Its run id no longer continues anything.
    let (s, _) = api
        .post(
            "/v1/runs",
            json!({"input": "again", "previous_response_id": run}),
        )
        .await;
    assert_eq!(s, 404);

    // Like everything but /health, it needs the key.
    let r = reqwest::Client::new()
        .get(format!("{}/v1/sessions", api.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    let r = reqwest::Client::new()
        .get(format!("{}/v1/runs/{run}", api.url))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
}

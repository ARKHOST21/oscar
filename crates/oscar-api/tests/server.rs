//! The API server over real HTTP with a fake backend: authentication,
//! sessions, whole and streamed replies, limits, and a client leaving
//! mid-turn. No model, no network beyond loopback.

use async_trait::async_trait;
use futures_util::StreamExt;
use oscar_api::{Backend, Options, Reply, Turn};
use oscar_core::{AgentEvent, Usage};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;

const KEY: &str = "test-key-0123456789abcdef";

#[derive(Default)]
struct Fake {
    turns: Mutex<Vec<Turn>>,
    sessions: Mutex<HashSet<String>>,
    /// Set when a turn's future was dropped before it finished.
    cancelled: Arc<AtomicBool>,
}

struct OnDrop(Arc<AtomicBool>, bool);

impl Drop for OnDrop {
    fn drop(&mut self) {
        if self.1 {
            self.0.store(true, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl Backend for Fake {
    fn model(&self) -> String {
        "fake-model".into()
    }

    fn session_exists(&self, session: &str) -> bool {
        self.sessions.lock().unwrap().contains(session)
    }

    async fn turn(
        &self,
        turn: Turn,
        events: Option<UnboundedSender<AgentEvent>>,
    ) -> Result<Reply, String> {
        self.turns.lock().unwrap().push(turn.clone());
        self.sessions.lock().unwrap().insert(turn.session.clone());
        let send = |e: AgentEvent| {
            if let Some(tx) = &events {
                let _ = tx.send(e);
            }
        };
        if turn.input.contains("fail") {
            return Err(
                "the provider refused: sk-or-v1-abcdefghijklmnopqrstuvwxyz0123456789".into(),
            );
        }
        if turn.input.contains("slow") {
            // Busy for about three seconds, saying so as it goes (each
            // write is a chance for the server to notice a client left).
            let mut guard = OnDrop(self.cancelled.clone(), true);
            for _ in 0..30 {
                send(AgentEvent::Delta { text: ".".into() });
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            guard.1 = false;
        }
        send(AgentEvent::Delta {
            text: "Let me look.".into(),
        });
        send(AgentEvent::ToolCall {
            name: "bash".into(),
            summary: "curl -H 'Authorization: Bearer SECRET-ARGUMENT'".into(),
            arguments: serde_json::Value::Null,
        });
        send(AgentEvent::ToolResult {
            name: "bash".into(),
            ok: true,
        });
        send(AgentEvent::Delta {
            text: "Hello".into(),
        });
        send(AgentEvent::Delta {
            text: " world".into(),
        });
        Ok(Reply {
            text: "Hello world".into(),
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 3,
                cached_tokens: 0,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
            },
            attachments: Vec::new(),
        })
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

fn chat_body(stream: bool) -> Value {
    json!({
        "model": "fake-model",
        "stream": stream,
        "stream_options": {"include_usage": true},
        "messages": [
            {"role": "system", "content": "Answer in English."},
            {"role": "user", "content": "earlier question"},
            {"role": "assistant", "content": "earlier answer"},
            {"role": "user", "content": "hello?"}
        ]
    })
}

fn client() -> reqwest::Client {
    reqwest::Client::new()
}

/// The `data:` payloads of an SSE body, and its comment lines.
fn sse(text: &str) -> (Vec<String>, Vec<String>) {
    let mut data = Vec::new();
    let mut comments = Vec::new();
    for line in text.lines() {
        if let Some(d) = line.strip_prefix("data: ") {
            data.push(d.to_string());
        } else if let Some(c) = line.strip_prefix(": ") {
            comments.push(c.to_string());
        }
    }
    (data, comments)
}

#[tokio::test]
async fn the_key_guards_everything_but_health() {
    let url = start(Arc::default(), keyed()).await;
    let c = client();
    let health = c.get(format!("{url}/health")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    assert_eq!(
        health.json::<Value>().await.unwrap(),
        json!({"status": "ok"})
    );

    let none = c.get(format!("{url}/v1/models")).send().await.unwrap();
    assert_eq!(none.status(), 401);
    assert_eq!(
        none.json::<Value>().await.unwrap()["error"]["code"],
        "invalid_api_key"
    );
    let wrong = c
        .get(format!("{url}/v1/models"))
        .bearer_auth("test-key-0123456789abcdeX")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let models: Value = c
        .get(format!("{url}/v1/models"))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "fake-model");

    let lost = c
        .get(format!("{url}/v1/nothing"))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap();
    assert_eq!(lost.status(), 404);
}

#[tokio::test]
async fn a_whole_reply_starts_a_session_the_client_can_continue() {
    let fake = Arc::new(Fake::default());
    let url = start(fake.clone(), keyed()).await;
    let c = client();
    let response = c
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(KEY)
        .json(&chat_body(false))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let session = response.headers()["x-oscar-session"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(session.starts_with("api-"), "{session}");
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["object"], "chat.completion");
    assert_eq!(body["choices"][0]["message"]["content"], "Hello world");
    assert_eq!(body["choices"][0]["finish_reason"], "stop");
    assert_eq!(body["usage"]["total_tokens"], 13);
    assert_eq!(body["oscar"]["session"], session.as_str());
    assert!(
        body["choices"][0]["message"].get("tool_calls").is_none(),
        "Oscar's tool calls are not the client's"
    );
    {
        let turns = fake.turns.lock().unwrap();
        let first = &turns[0];
        assert!(!first.resume);
        assert_eq!(first.input, "hello?");
        assert_eq!(first.instructions.as_deref(), Some("Answer in English."));
        assert_eq!(first.history.len(), 2);
    }

    // Continue it: the stored history is used, not the request's.
    let response = c
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(KEY)
        .header("X-Oscar-Session", &session)
        .json(&chat_body(false))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["x-oscar-session"], session.as_str());
    {
        let turns = fake.turns.lock().unwrap();
        assert!(turns[1].resume);
        assert_eq!(turns[1].session, session);
        assert!(turns[1].history.is_empty());
    }

    let unknown = c
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(KEY)
        .header("X-Oscar-Session", "s-nope")
        .json(&chat_body(false))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);
    let bad = c
        .post(format!("{url}/v1/chat/completions"))
        .bearer_auth(KEY)
        .header("X-Oscar-Session", "../../etc")
        .json(&chat_body(false))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 400);
}

#[tokio::test]
async fn a_stream_carries_text_and_tool_progress_as_comments_only() {
    let url = start(Arc::default(), Options::default()).await;
    let response = client()
        .post(format!("{url}/v1/chat/completions"))
        .json(&chat_body(true))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    assert!(response.headers().contains_key("x-oscar-session"));
    let text = response.text().await.unwrap();
    assert!(!text.contains("SECRET-ARGUMENT"), "{text}");
    let (data, comments) = sse(&text);
    assert_eq!(data.last().map(String::as_str), Some("[DONE]"));
    let chunks: Vec<Value> = data[..data.len() - 1]
        .iter()
        .map(|d| serde_json::from_str(d).unwrap())
        .collect();
    assert_eq!(chunks[0]["choices"][0]["delta"]["role"], "assistant");
    let content: String = chunks
        .iter()
        .filter_map(|c| c["choices"][0]["delta"]["content"].as_str())
        .collect();
    assert_eq!(content, "Let me look.\n\nHello world");
    assert!(
        chunks
            .iter()
            .all(|c| c["choices"][0]["delta"].get("tool_calls").is_none())
    );
    let stop = chunks
        .iter()
        .find(|c| c["choices"][0]["finish_reason"] == "stop")
        .unwrap();
    assert!(
        stop["oscar"]["session"]
            .as_str()
            .unwrap()
            .starts_with("api-")
    );
    let usage = chunks.last().unwrap();
    assert_eq!(usage["usage"]["completion_tokens"], 3);
    assert_eq!(usage["choices"], json!([]));
    assert!(
        comments.contains(&"tool bash running".to_string()),
        "{comments:?}"
    );
    assert!(comments.contains(&"tool bash done".to_string()));
}

#[tokio::test]
async fn bad_requests_get_clear_errors() {
    let url = start(
        Arc::default(),
        Options {
            max_body: 1024,
            ..Options::default()
        },
    )
    .await;
    let c = client();
    let post = |body: String| {
        c.post(format!("{url}/v1/chat/completions"))
            .header("content-type", "application/json")
            .body(body)
            .send()
    };
    let r = post("{not json".into()).await.unwrap();
    assert_eq!(r.status(), 400);
    let r = post(
        json!({"model": "gpt-4o", "messages": [{"role": "user", "content": "x"}]}).to_string(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 404);
    let msg = r.json::<Value>().await.unwrap()["error"]["message"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(msg.contains("fake-model"), "{msg}");
    let r = post(
        json!({"model": "oscar", "messages": [{"role": "assistant", "content": "x"}]}).to_string(),
    )
    .await
    .unwrap();
    assert_eq!(r.status(), 400);
    let big = json!({"messages": [{"role": "user", "content": "x".repeat(4000)}]}).to_string();
    let r = post(big).await.unwrap();
    assert_eq!(r.status(), 413);
    let r = c
        .get(format!("{url}/v1/chat/completions"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 405);

    // A failed turn: an error, with keys masked.
    let r = post(json!({"messages": [{"role": "user", "content": "please fail"}]}).to_string())
        .await
        .unwrap();
    assert_eq!(r.status(), 500);
    let text = r.text().await.unwrap();
    assert!(text.contains("refused"), "{text}");
    assert!(
        !text.contains("abcdefghijklmnopqrstuvwxyz0123456789"),
        "{text}"
    );
}

#[tokio::test]
async fn turns_at_once_are_limited_and_a_session_answers_one_at_a_time() {
    let fake = Arc::new(Fake::default());
    fake.sessions.lock().unwrap().insert("s-busy".into());
    let url = start(
        fake.clone(),
        Options {
            max_concurrent: 2,
            ..Options::default()
        },
    )
    .await;
    let slow = json!({"messages": [{"role": "user", "content": "slow please"}]});
    let c = client();
    let first = tokio::spawn({
        let (c, url, slow) = (c.clone(), url.clone(), slow.clone());
        async move {
            c.post(format!("{url}/v1/chat/completions"))
                .header("X-Oscar-Session", "s-busy")
                .json(&slow)
                .send()
                .await
                .unwrap()
                .status()
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let same = c
        .post(format!("{url}/v1/chat/completions"))
        .header("X-Oscar-Session", "s-busy")
        .json(&slow)
        .send()
        .await
        .unwrap();
    assert_eq!(same.status(), 409);

    let second = tokio::spawn({
        let (c, url, slow) = (c.clone(), url.clone(), slow.clone());
        async move {
            c.post(format!("{url}/v1/chat/completions"))
                .json(&slow)
                .send()
                .await
                .unwrap()
                .status()
        }
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    let third = c
        .post(format!("{url}/v1/chat/completions"))
        .json(&slow)
        .send()
        .await
        .unwrap();
    assert_eq!(third.status(), 429);
    assert_eq!(first.await.unwrap(), 200);
    assert_eq!(second.await.unwrap(), 200);
    // Slots are given back.
    let again = c
        .post(format!("{url}/v1/chat/completions"))
        .json(&json!({"messages": [{"role": "user", "content": "hi"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(again.status(), 200);
}

#[tokio::test]
async fn a_client_that_leaves_a_stream_stops_the_turn() {
    let fake = Arc::new(Fake::default());
    let url = start(fake.clone(), Options::default()).await;
    let response = client()
        .post(format!("{url}/v1/chat/completions"))
        .json(&json!({"stream": true, "messages": [{"role": "user", "content": "slow"}]}))
        .send()
        .await
        .unwrap();
    let mut stream = response.bytes_stream();
    let first = stream.next().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(&first).contains("data: "));
    drop(stream);
    // The server notices when a write fails (the next progress dots, or a
    // keep-alive) and stops the turn before it ends by itself.
    for _ in 0..28 {
        if fake.cancelled.load(Ordering::SeqCst) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the turn kept running after the client left");
}

#[tokio::test]
async fn responses_api_whole_streamed_and_continued() {
    let fake = Arc::new(Fake::default());
    let url = start(fake.clone(), keyed()).await;
    let c = client();
    let whole: Value = c
        .post(format!("{url}/v1/responses"))
        .bearer_auth(KEY)
        .json(&json!({"model": "oscar", "input": "hi", "instructions": "Be brief."}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(whole["object"], "response");
    assert_eq!(whole["status"], "completed");
    assert_eq!(whole["output_text"], "Hello world");
    assert_eq!(whole["output"][0]["content"][0]["text"], "Hello world");
    assert_eq!(whole["usage"]["input_tokens"], 10);
    let id = whole["id"].as_str().unwrap().to_string();
    let session = whole["oscar"]["session"].as_str().unwrap().to_string();

    let streamed = c
        .post(format!("{url}/v1/responses"))
        .bearer_auth(KEY)
        .json(&json!({"input": "more", "stream": true, "previous_response_id": id}))
        .send()
        .await
        .unwrap();
    assert_eq!(streamed.headers()["x-oscar-session"], session.as_str());
    let text = streamed.text().await.unwrap();
    let kinds: Vec<&str> = text
        .lines()
        .filter_map(|l| l.strip_prefix("event: "))
        .collect();
    assert_eq!(kinds.first(), Some(&"response.created"));
    assert_eq!(kinds.last(), Some(&"response.completed"));
    assert!(kinds.contains(&"response.output_text.delta"));
    let (data, _) = sse(&text);
    let completed: Value = data
        .iter()
        .filter_map(|d| serde_json::from_str::<Value>(d).ok())
        .find(|v| v["type"] == "response.completed")
        .unwrap();
    assert_eq!(
        completed["response"]["output_text"],
        "Let me look.\n\nHello world"
    );
    {
        let turns = fake.turns.lock().unwrap();
        assert!(turns[1].resume);
        assert_eq!(turns[1].session, session);
        assert_eq!(turns[0].instructions.as_deref(), Some("Be brief."));
    }
    let unknown = c
        .post(format!("{url}/v1/responses"))
        .bearer_auth(KEY)
        .json(&json!({"input": "x", "previous_response_id": "resp_unknown"}))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), 404);
}

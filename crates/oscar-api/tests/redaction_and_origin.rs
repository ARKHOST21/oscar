//! Replies are redacted on every endpoint, whole and streamed, including a
//! secret the model's stream splits across deltas; and requests a web page
//! could send (a rebound Host, a foreign Origin, a body not declared JSON)
//! are refused. A fake backend over real loopback HTTP.

use async_trait::async_trait;
use oscar_api::{Backend, Options, Reply, Turn};
use oscar_core::{AgentEvent, Usage};
use serde_json::json;
use tokio::sync::mpsc::UnboundedSender;

const SECRET: &str = "sk-proj-abcdefghijklmnopqrstuvwxyz0123";

struct Leaky;

#[async_trait]
impl Backend for Leaky {
    fn model(&self) -> String {
        "fake-model".into()
    }

    fn session_exists(&self, _session: &str) -> bool {
        false
    }

    async fn turn(
        &self,
        _turn: Turn,
        events: Option<UnboundedSender<AgentEvent>>,
    ) -> Result<Reply, String> {
        // The key arrives in three deltas, none of which looks like a key.
        for piece in [
            "The key is sk-pr",
            "oj-abcdefghijklm",
            "nopqrstuvwxyz0123 ok.",
        ] {
            if let Some(tx) = &events {
                let _ = tx.send(AgentEvent::Delta { text: piece.into() });
            }
        }
        Ok(Reply {
            text: format!("The key is {SECRET} ok."),
            usage: Usage::default(),
            attachments: Vec::new(),
        })
    }
}

async fn start() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(oscar_api::serve(
        listener,
        std::sync::Arc::new(Leaky),
        Options::default(),
        std::future::pending(),
    ));
    url
}

fn ask(stream: bool) -> serde_json::Value {
    json!({"model": "fake-model", "stream": stream,
           "messages": [{"role": "user", "content": "hi"}]})
}

#[tokio::test]
async fn no_endpoint_sends_the_key_whole_or_split() {
    let url = start().await;
    let c = reqwest::Client::new();
    for (path, body) in [
        ("/v1/chat/completions", ask(false)),
        ("/v1/chat/completions", ask(true)),
        (
            "/v1/responses",
            json!({"model": "fake-model", "input": "hi"}),
        ),
        (
            "/v1/responses",
            json!({"model": "fake-model", "input": "hi", "stream": true}),
        ),
    ] {
        let text = c
            .post(format!("{url}{path}"))
            .json(&body)
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(!text.contains("abcdefghijklm"), "{path}: {text}");
        assert!(text.contains("<redacted:"), "{path}: {text}");
        assert!(text.contains("ok."), "{path}: {text}");
    }
}

#[tokio::test]
async fn a_run_s_events_mask_a_key_split_across_deltas() {
    let url = start().await;
    let c = reqwest::Client::new();
    let started: serde_json::Value = c
        .post(format!("{url}/v1/runs"))
        .json(&json!({"input": "hi"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let run = started["run_id"].as_str().unwrap().to_string();
    // The event stream ends with the run.
    let events = c
        .get(format!("{url}/v1/runs/{run}/events"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(events.contains("run.completed"), "{events}");
    assert!(!events.contains("abcdefghijklm"), "{events}");
    assert!(events.contains("<redacted:"), "{events}");
    let shown = c
        .get(format!("{url}/v1/runs/{run}"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(!shown.contains("abcdefghijklm"), "{shown}");
}

#[tokio::test]
async fn requests_a_web_page_could_send_are_refused() {
    let url = start().await;
    let c = reqwest::Client::new();
    let body = ask(false).to_string();
    let plain = c
        .post(format!("{url}/v1/chat/completions"))
        .header("content-type", "text/plain;charset=UTF-8")
        .body(body.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 415);
    let form = c
        .post(format!("{url}/v1/runs"))
        .header("content-type", "application/x-www-form-urlencoded")
        .body("input=hi")
        .send()
        .await
        .unwrap();
    assert_eq!(form.status(), 415);
    let foreign = c
        .post(format!("{url}/v1/chat/completions"))
        .header("origin", "http://evil.example")
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 403);
    let rebound = c
        .get(format!("{url}/v1/sessions"))
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), 403);
    // A plain client (no Origin, JSON) is served.
    let ok = c
        .post(format!("{url}/v1/chat/completions"))
        .json(&ask(false))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), 200);
}

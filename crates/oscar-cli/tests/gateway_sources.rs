//! Answering from a data source over a fake Matrix transport.
//!
//! Same agent, same source tool, same gateway path as the real thing; only the
//! Matrix transport is local. Asserts the three distinguishable outcomes and
//! that redelivery is silent.

use async_trait::async_trait;
use oscar_core::{
    Agent, Completion, CompletionRequest, Delta, Message, Provider, ProviderError, Role,
    StopReason, ToolCall, ToolContext, Usage,
};
use oscar_gateway::{Access, Gateway, GatewayError, Handler, Inbound, Ledger, Progress, Transport};
use oscar_tools::sources::{Source, SourceConfig, SourceQueryTool, Sources};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
struct FakeMatrix {
    sent: Arc<Mutex<Vec<(String, String)>>>,
}

impl FakeMatrix {
    fn new() -> Self {
        Self {
            sent: Arc::new(Mutex::new(Vec::new())),
        }
    }
    fn texts(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, t)| t.clone())
            .collect()
    }
}

#[async_trait]
impl Transport for FakeMatrix {
    async fn send(&self, room: &str, text: &str) -> Result<String, GatewayError> {
        self.sent
            .lock()
            .unwrap()
            .push((room.to_string(), text.to_string()));
        Ok("$evt".into())
    }
}

/// A fixture that serves one canned response and counts hits.
fn fixture(status: u16, body: &'static str) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { break };
            counter.fetch_add(1, Ordering::SeqCst);
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf);
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(response.as_bytes());
        }
    });
    (addr, hits)
}

/// Calls the source tool once, then answers with whatever the tool returned.
struct SourceDriver {
    path: String,
    call_tool: bool,
}

#[async_trait]
impl Provider for SourceDriver {
    fn name(&self) -> &str {
        "scripted"
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        _sink: tokio::sync::mpsc::UnboundedSender<Delta>,
    ) -> Result<Completion, ProviderError> {
        let last = request.messages.last();
        if let Some(msg) = last
            && msg.role == Role::Tool
        {
            return Ok(Completion {
                message: Message::assistant(format!("answer: {}", msg.content.trim()), vec![]),
                usage: Usage::default(),
                stop: StopReason::EndTurn,
            });
        }
        if !self.call_tool {
            return Ok(Completion {
                message: Message::assistant(
                    "Which schema do you mean — billing or auth?".to_string(),
                    vec![],
                ),
                usage: Usage::default(),
                stop: StopReason::EndTurn,
            });
        }
        Ok(Completion {
            message: Message::assistant(
                "",
                vec![ToolCall {
                    id: "call-1".into(),
                    name: "source_query".into(),
                    arguments: json!({"source": "billing", "path": self.path}),
                }],
            ),
            usage: Usage::default(),
            stop: StopReason::ToolUse,
        })
    }
}

struct TestHandler {
    provider: SourceDriver,
    sources: Arc<Sources>,
}

#[async_trait]
impl Handler for TestHandler {
    async fn respond(
        &self,
        inbound: &Inbound,
        progress: &Progress,
    ) -> Result<String, GatewayError> {
        let ws = oscar_testkit::TempDir::new("gw-sources-ws");
        let registry =
            oscar_core::tool::Registry::new().with(SourceQueryTool::new(self.sources.clone()));
        let mut agent = Agent::new(
            self.provider_ref(),
            registry,
            oscar_core::AlwaysAllow,
            "scripted",
            "system",
            ToolContext::new(ws.path()),
        );
        let outcome = agent
            .run(&inbound.text, None)
            .await
            .map_err(|e| GatewayError::Transport(e.to_string()))?;
        for message in &outcome.messages {
            for call in &message.tool_calls {
                progress.tool(&call.name);
            }
        }
        Ok(outcome.text)
    }
}

impl TestHandler {
    fn provider_ref(&self) -> SourceDriver {
        SourceDriver {
            path: self.provider.path.clone(),
            call_tool: self.provider.call_tool,
        }
    }
}

fn gateway(dir: &std::path::Path, transport: FakeMatrix) -> Gateway {
    Gateway::new(
        transport,
        Ledger::open(dir.join("deliveries.db")).unwrap(),
        1000,
    )
}

fn inbound(text: &str, event_id: &str) -> Inbound {
    Inbound {
        platform: "matrix".into(),
        room: "!dm:test".into(),
        sender: "@alice:test".into(),
        text: text.into(),
        thread: None,
        mentioned: true,
        event_id: Some(event_id.into()),
        media: None,
        meta: Default::default(),
    }
}

fn access() -> Access {
    let mut a = Access::default();
    a.allowed_users.insert("@alice:test".into());
    a
}

fn handler_for(url: &str, call_tool: bool) -> TestHandler {
    let mut config = SourceConfig::default();
    config.sources.insert(
        "billing".into(),
        Source {
            base_url: url.to_string(),
            allow: vec!["/schema/".into()],
        },
    );
    TestHandler {
        provider: SourceDriver {
            path: "/schema/billing/owner".into(),
            call_tool,
        },
        sources: Arc::new(Sources::new(config)),
    }
}

#[tokio::test]
async fn answered_tracks_the_fixture_not_the_binary() {
    let dir = oscar_testkit::TempDir::new("wf1-a");

    let (url, hits) = fixture(200, r#"{"owner":"platform-team"}"#);
    let transport = FakeMatrix::new();
    let gw = gateway(&dir, transport.clone());
    let out = gw
        .handle(
            &access(),
            &inbound("who owns billing?", "e1"),
            &handler_for(&url, true),
        )
        .await
        .unwrap();
    assert_eq!(out, Some(1));
    assert_eq!(hits.load(Ordering::SeqCst), 1, "source was not queried");
    let texts = transport.texts();
    assert!(
        texts[0].contains("source_query"),
        "no tool notice: {texts:?}"
    );
    assert!(texts.last().unwrap().contains("platform-team"), "{texts:?}");

    // A different fixture value, same handler code.
    let (url2, _) = fixture(200, r#"{"owner":"data-team"}"#);
    let transport2 = FakeMatrix::new();
    let gw2 = gateway(&dir, transport2.clone());
    gw2.handle(
        &access(),
        &inbound("who owns billing?", "e2"),
        &handler_for(&url2, true),
    )
    .await
    .unwrap();
    assert!(transport2.texts().last().unwrap().contains("data-team"));
}

#[tokio::test]
async fn unavailable_and_missing_record_are_different_answers() {
    let dir = oscar_testkit::TempDir::new("wf1-b");

    let (down, _) = fixture(503, "");
    let t = FakeMatrix::new();
    gateway(&dir, t.clone())
        .handle(
            &access(),
            &inbound("who owns billing?", "d1"),
            &handler_for(&down, true),
        )
        .await
        .unwrap();
    let unavailable = t.texts().last().unwrap().clone();
    assert!(unavailable.contains("unavailable"), "{unavailable}");
    assert!(!unavailable.contains("no record"), "{unavailable}");

    let (missing, _) = fixture(404, "");
    let t2 = FakeMatrix::new();
    gateway(&dir, t2.clone())
        .handle(
            &access(),
            &inbound("who owns billing?", "d2"),
            &handler_for(&missing, true),
        )
        .await
        .unwrap();
    let not_found = t2.texts().last().unwrap().clone();
    assert!(not_found.contains("no record"), "{not_found}");
    assert!(!not_found.contains("unavailable"), "{not_found}");
}

#[tokio::test]
async fn ambiguous_asks_once_and_redelivery_is_silent() {
    let dir = oscar_testkit::TempDir::new("wf1-c");

    let (url, hits) = fixture(200, r#"{"owner":"platform-team"}"#);
    let transport = FakeMatrix::new();
    let gw = gateway(&dir, transport.clone());
    let event = inbound("who owns the schema?", "amb-1");

    gw.handle(&access(), &event, &handler_for(&url, false))
        .await
        .unwrap();
    let first = transport.texts();
    assert_eq!(first.len(), 1);
    assert!(first[0].trim_end().ends_with('?'), "{first:?}");
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "asked a question and still queried"
    );

    // Same event id redelivered: nothing is sent.
    let again = gw
        .handle(&access(), &event, &handler_for(&url, false))
        .await
        .unwrap();
    assert_eq!(again, Some(0));
    assert_eq!(transport.texts().len(), 1);
}

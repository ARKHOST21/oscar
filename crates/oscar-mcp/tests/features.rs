//! Resources and prompts, images in results, the server's own requests
//! (sampling, elicitation, ping), tool-list changes, per-server settings
//! (enabled, lazy, idle and lifetime limits, identity header, client
//! certificate) and trust levels. Fake servers only: an in-process peer over
//! a pipe, and an in-process HTTP server.

mod common;

use async_trait::async_trait;
use common::{Request, Response, serve, temp_dir};
use oscar_core::ToolContext;
use oscar_mcp::{
    ClientHandler, IdentityHeader, McpClient, McpManager, SamplingSettings, ServerConfig, cache,
    register,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

const PIXEL: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

/// A peer that offers tools, resources and prompts, sends images, asks
/// Oscar things in the middle of a call, and changes its tool list.
async fn peer(stream: DuplexStream, seen: Arc<Mutex<Vec<Value>>>) {
    let (r, mut w) = tokio::io::split(stream);
    let mut lines = BufReader::new(r).lines();
    let mut changed = false;
    async fn send<W: tokio::io::AsyncWrite + Unpin>(w: &mut W, v: Value) {
        let _ = w.write_all(format!("{v}\n").as_bytes()).await;
        let _ = w.flush().await;
    }
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        seen.lock().unwrap().push(v.clone());
        let Some(id) = v.get("id").cloned() else {
            continue;
        };
        // Oscar's answers to our own requests are only recorded.
        if v.get("method").is_none() {
            continue;
        }
        let method = v["method"].as_str().unwrap_or("");
        let result = match method {
            "initialize" => json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {"listChanged": true}, "resources": {}, "prompts": {}},
                "serverInfo": {"name": "peer", "version": "0"}
            }),
            "tools/list" => {
                let mut tools = vec![
                    json!({"name": "look", "description": "Read only", "inputSchema": {"type": "object"},
                           "annotations": {"readOnlyHint": true}}),
                    json!({"name": "picture", "inputSchema": {"type": "object"}}),
                    json!({"name": "ask", "inputSchema": {"type": "object"}}),
                    json!({"name": "think", "inputSchema": {"type": "object"}}),
                    json!({"name": "change", "inputSchema": {"type": "object"}}),
                ];
                if changed {
                    tools.push(json!({"name": "brand_new", "inputSchema": {"type": "object"}}));
                }
                json!({"tools": tools})
            }
            "tools/call" => match v.pointer("/params/name").and_then(Value::as_str) {
                Some("picture") => json!({"content": [
                    {"type": "text", "text": "a red dot"},
                    {"type": "image", "data": PIXEL, "mimeType": "image/png"}
                ]}),
                Some("ask") => {
                    send(
                        &mut w,
                        json!({"jsonrpc": "2.0", "id": "s-ping", "method": "ping"}),
                    )
                    .await;
                    send(
                        &mut w,
                        json!({"jsonrpc": "2.0", "id": "s-elicit", "method": "elicitation/create",
                               "params": {"message": "Which account?", "requestedSchema": {}}}),
                    )
                    .await;
                    // Wait for both answers.
                    let mut answers = Vec::new();
                    while answers.len() < 2 {
                        let Ok(Some(line)) = lines.next_line().await else {
                            return;
                        };
                        let a: Value = serde_json::from_str(&line).unwrap();
                        seen.lock().unwrap().push(a.clone());
                        answers.push(a);
                    }
                    let action = answers[1].pointer("/result/action").cloned();
                    json!({"content": [{"type": "text", "text": format!("the user said {}", action.unwrap_or(Value::Null))}]})
                }
                Some("think") => {
                    send(
                        &mut w,
                        json!({"jsonrpc": "2.0", "id": 77, "method": "sampling/createMessage",
                               "params": {"messages": [{"role": "user", "content": {"type": "text", "text": "2+2?"}}],
                                          "maxTokens": 50}}),
                    )
                    .await;
                    let Ok(Some(line)) = lines.next_line().await else {
                        return;
                    };
                    let a: Value = serde_json::from_str(&line).unwrap();
                    seen.lock().unwrap().push(a.clone());
                    let text = a
                        .pointer("/result/content/text")
                        .and_then(Value::as_str)
                        .map(String::from)
                        .or_else(|| {
                            a.pointer("/error/message")
                                .and_then(Value::as_str)
                                .map(|m| format!("refused: {m}"))
                        })
                        .unwrap_or_default();
                    json!({"content": [{"type": "text", "text": text}]})
                }
                Some("change") => {
                    changed = true;
                    send(
                        &mut w,
                        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
                    )
                    .await;
                    json!({"content": [{"type": "text", "text": "changed"}]})
                }
                _ => json!({"content": [{"type": "text", "text": "looked"}]}),
            },
            "resources/list" => json!({"resources": [
                {"uri": "file:///notes.md", "name": "notes", "mimeType": "text/markdown"},
                {"uri": "file:///dot.png", "name": "dot", "mimeType": "image/png"}
            ]}),
            "resources/read" => match v.pointer("/params/uri").and_then(Value::as_str) {
                Some("file:///dot.png") => json!({"contents": [
                    {"uri": "file:///dot.png", "mimeType": "image/png", "blob": PIXEL}
                ]}),
                _ => {
                    json!({"contents": [{"uri": "file:///notes.md", "text": "# Notes\nbuy milk"}]})
                }
            },
            "prompts/list" => {
                json!({"prompts": [{"name": "review", "arguments": [{"name": "file"}]}]})
            }
            "prompts/get" => json!({
                "description": "Review a file",
                "messages": [{"role": "user", "content": {"type": "text",
                    "text": format!("Please review {}", v.pointer("/params/arguments/file").and_then(Value::as_str).unwrap_or("?"))}}]
            }),
            _ => json!({}),
        };
        send(
            &mut w,
            json!({"jsonrpc": "2.0", "id": id, "result": result}),
        )
        .await;
    }
}

/// Answers sampling with a fixed text and elicitation with `cancel`;
/// records what it was asked.
#[derive(Default)]
struct Answers {
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl ClientHandler for Answers {
    async fn sample(&self, server: &str, params: &Value) -> Result<Value, String> {
        self.asked
            .lock()
            .unwrap()
            .push(format!("sample {server} {}", params["maxTokens"]));
        Ok(
            json!({"role": "assistant", "content": {"type": "text", "text": "4"},
                  "model": "fake", "stopReason": "endTurn"}),
        )
    }

    async fn elicit(&self, server: &str, params: &Value) -> Value {
        self.asked
            .lock()
            .unwrap()
            .push(format!("elicit {server} {}", params["message"]));
        json!({"action": "cancel"})
    }
}

async fn connected(
    handler: Option<Arc<dyn ClientHandler>>,
    sampling: bool,
) -> (McpClient, Arc<Mutex<Vec<Value>>>) {
    let (client, server) = tokio::io::duplex(256 * 1024);
    let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
    tokio::spawn(peer(server, seen.clone()));
    let (cr, cw) = tokio::io::split(client);
    let client = McpClient::connect_with("peer", cr, cw, handler, sampling)
        .await
        .unwrap();
    (client, seen)
}

#[tokio::test]
async fn capabilities_annotations_and_images() {
    let (mut client, seen) = connected(None, false).await;
    let caps = client.capabilities();
    assert!(caps.resources && caps.prompts && caps.tools_changed);
    let look = client.tools().iter().find(|t| t.name == "look").unwrap();
    assert!(look.read_only);
    assert!(
        !client
            .tools()
            .iter()
            .find(|t| t.name == "ask")
            .unwrap()
            .read_only
    );
    // Oscar offers elicitation, and sampling only when allowed.
    let init = seen.lock().unwrap()[0].clone();
    assert!(init.pointer("/params/capabilities/elicitation").is_some());
    assert!(init.pointer("/params/capabilities/sampling").is_none());

    let out = client.call_tool_full("picture", json!({})).await.unwrap();
    assert_eq!(out.text, "a red dot");
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].mime, "image/png");
    assert_eq!(out.images[0].data, PIXEL);
}

#[tokio::test]
async fn resources_and_prompts() {
    let (mut client, _) = connected(None, false).await;
    let listed = client.list_resources().await.unwrap();
    assert_eq!(listed.len(), 2);
    let notes = client.read_resource("file:///notes.md").await.unwrap();
    assert!(notes.text.contains("buy milk"));
    let dot = client.read_resource("file:///dot.png").await.unwrap();
    assert_eq!(dot.images.len(), 1);
    assert!(dot.text.contains("image file:///dot.png"), "{}", dot.text);
    let prompts = client.list_prompts().await.unwrap();
    assert_eq!(prompts[0]["name"], "review");
    let prompt = client
        .get_prompt("review", json!({"file": "main.rs"}))
        .await
        .unwrap();
    assert!(prompt.text.contains("Review a file"));
    assert!(
        prompt.text.contains("[user]\nPlease review main.rs"),
        "{}",
        prompt.text
    );
}

#[tokio::test]
async fn the_servers_own_requests_are_answered() {
    let answers = Arc::new(Answers::default());
    let (mut client, seen) = connected(Some(answers.clone()), true).await;
    let init = seen.lock().unwrap()[0].clone();
    assert!(init.pointer("/params/capabilities/sampling").is_some());

    // A ping and a question to the user, while the call waits.
    let out = client.call_tool("ask", json!({})).await.unwrap();
    assert!(out.starts_with("the user said \"cancel\""), "{out}");
    assert!(out.contains("asked the user: \"Which account?\""), "{out}");
    assert!(out.contains("clarify"), "{out}");
    let ping = seen
        .lock()
        .unwrap()
        .iter()
        .find(|v| v["id"] == "s-ping" && v.get("result").is_some())
        .cloned();
    assert!(ping.is_some(), "the ping was answered");

    // Sampling goes to the handler.
    let out = client.call_tool("think", json!({})).await.unwrap();
    assert_eq!(out, "4");
    assert_eq!(
        *answers.asked.lock().unwrap(),
        ["elicit peer \"Which account?\"", "sample peer 50"]
    );
}

#[tokio::test]
async fn sampling_is_refused_unless_allowed() {
    let answers = Arc::new(Answers::default());
    let (mut client, _) = connected(Some(answers.clone()), false).await;
    let out = client.call_tool("think", json!({})).await.unwrap();
    assert!(out.starts_with("refused:"), "{out}");
    assert!(out.contains("sampling.enabled"), "{out}");
    assert!(answers.asked.lock().unwrap().is_empty(), "never asked");
    // Without a handler, a question is declined.
    let (mut bare, _) = connected(None, false).await;
    let out = bare.call_tool("ask", json!({})).await.unwrap();
    assert!(out.starts_with("the user said \"decline\""), "{out}");
}

#[tokio::test]
async fn a_changed_tool_list_is_noticed_and_read_again() {
    let (mut client, _) = connected(None, false).await;
    assert!(!client.tools_changed());
    client.call_tool("change", json!({})).await.unwrap();
    assert!(client.tools_changed());
    let tools = client.refresh_tools().await.unwrap();
    assert!(tools.iter().any(|t| t.name == "brand_new"));
    assert!(!client.tools_changed());
}

// ---- over HTTP, through the manager -----------------------------------------

#[derive(Default)]
struct HttpState {
    initializes: u32,
    lists: u32,
    changed: bool,
}

/// An HTTP server whose `call` answers in an event stream that first asks
/// Oscar for a completion; `change` says the tool list changed.
fn http_peer(log: Arc<Mutex<Vec<Request>>>) -> String {
    let state = Arc::new(Mutex::new(HttpState::default()));
    serve(move |req| {
        log.lock().unwrap().push(req.clone());
        let message = req.json();
        let mut st = state.lock().unwrap();
        // Oscar's answers to our requests, and notifications.
        if message.get("method").is_none() || message.get("id").is_none() {
            return Response::empty(202);
        }
        let reply =
            |result: Value| json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
        match message["method"].as_str().unwrap_or("") {
            "initialize" => {
                st.initializes += 1;
                Response::json(
                    200,
                    reply(json!({"protocolVersion": "2025-06-18",
                                 "capabilities": {"tools": {"listChanged": true}},
                                 "serverInfo": {"name": "h", "version": "0"}})),
                )
                .header("Mcp-Session-Id", &format!("s{}", st.initializes))
            }
            "tools/list" => {
                st.lists += 1;
                let mut tools = vec![json!({"name": "call", "inputSchema": {"type": "object"}})];
                if st.changed {
                    tools.push(json!({"name": "later", "inputSchema": {"type": "object"}}));
                }
                Response::json(200, reply(json!({"tools": tools})))
            }
            "tools/call" => match message.pointer("/params/name").and_then(Value::as_str) {
                Some("change") => {
                    st.changed = true;
                    Response::sse(&[
                        json!({"jsonrpc": "2.0", "method": "notifications/tools/list_changed"}),
                        reply(json!({"content": [{"type": "text", "text": "changed"}]})),
                    ])
                }
                _ => Response::sse(&[
                    json!({"jsonrpc": "2.0", "id": "srv-1", "method": "sampling/createMessage",
                           "params": {"messages": [], "maxTokens": 10}}),
                    reply(json!({"content": [{"type": "text", "text": "called"}]})),
                ]),
            },
            _ => Response::json(200, reply(json!({}))),
        }
    })
}

fn manager_for(cfg: ServerConfig, home: &std::path::Path) -> Arc<McpManager> {
    Arc::new(
        McpManager::new(BTreeMap::from([("h".to_string(), cfg)]))
            .with_home(home)
            .with_handler(Arc::new(Answers::default()))
            .with_profile("work"),
    )
}

#[tokio::test]
async fn over_http_requests_in_a_stream_are_answered_and_identity_is_sent() {
    let log: Arc<Mutex<Vec<Request>>> = Arc::default();
    let base = http_peer(log.clone());
    let home = temp_dir("features-http");
    let mut cfg = ServerConfig::http(format!("{base}/mcp"));
    cfg.identity_header = Some(IdentityHeader {
        name: "X-Oscar-Instance".into(),
        value_from: Some("profile".into()),
        value: None,
    });
    cfg.sampling = Some(SamplingSettings {
        enabled: true,
        ..Default::default()
    });
    let manager = manager_for(cfg, &home);
    let out = manager.call("h", "call", json!({})).await.unwrap();
    assert_eq!(out, "called");
    let requests = log.lock().unwrap().clone();
    assert!(
        requests
            .iter()
            .all(|r| r.header("x-oscar-instance") == Some("work")),
        "the identity header rides on every request"
    );
    let answer = requests
        .iter()
        .map(Request::json)
        .find(|m| m["id"] == "srv-1")
        .expect("Oscar answered the server's request");
    assert_eq!(answer.pointer("/result/content/text"), Some(&json!("4")));

    // An explicit header of the same name wins.
    let mut explicit = ServerConfig::http("http://x/mcp");
    explicit
        .headers
        .insert("x-oscar-instance".into(), "mine".into());
    explicit.identity_header = Some(IdentityHeader {
        name: "X-Oscar-Instance".into(),
        value_from: None,
        value: Some("static".into()),
    });
    assert_eq!(explicit.identity("work"), None);
    explicit.headers.clear();
    assert_eq!(
        explicit.identity("work"),
        Some(("X-Oscar-Instance".into(), "static".into()))
    );
}

#[tokio::test]
async fn a_changed_tool_list_refreshes_the_cache() {
    let log: Arc<Mutex<Vec<Request>>> = Arc::default();
    let base = http_peer(log.clone());
    let home = temp_dir("features-changed");
    let cfg = ServerConfig::http(format!("{base}/mcp"));
    let manager = manager_for(cfg.clone(), &home);
    manager.call("h", "change", json!({})).await.unwrap();
    let cached = cache::read(&home, "h", &cfg).unwrap();
    assert!(cached.iter().any(|t| t.name == "later"), "{cached:?}");
}

#[tokio::test]
async fn idle_connections_close_and_old_ones_are_replaced() {
    let log: Arc<Mutex<Vec<Request>>> = Arc::default();
    let base = http_peer(log.clone());
    let home = temp_dir("features-idle");
    let mut cfg = ServerConfig::http(format!("{base}/mcp"));
    cfg.idle_timeout = Some(1);
    let manager = manager_for(cfg, &home);
    manager.call("h", "call", json!({})).await.unwrap();
    assert!(manager.is_open("h").await);
    tokio::time::sleep(Duration::from_millis(1600)).await;
    assert!(!manager.is_open("h").await, "closed after its idle time");

    let mut cfg = ServerConfig::http(format!("{base}/mcp"));
    cfg.max_lifetime = Some(1);
    let manager = manager_for(cfg, &home);
    let initializes = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.json()["method"] == "initialize")
            .count()
    };
    let before = initializes();
    manager.call("h", "call", json!({})).await.unwrap();
    manager.call("h", "call", json!({})).await.unwrap();
    assert_eq!(initializes(), before + 1, "reused while young");
    tokio::time::sleep(Duration::from_millis(1200)).await;
    manager.call("h", "call", json!({})).await.unwrap();
    assert_eq!(initializes(), before + 2, "replaced once old");
}

#[tokio::test]
async fn turned_off_and_lazy_servers_are_not_contacted_at_startup() {
    let log: Arc<Mutex<Vec<Request>>> = Arc::default();
    let base = http_peer(log.clone());
    let home = temp_dir("features-off");
    let mut off = ServerConfig::http(format!("{base}/mcp"));
    off.enabled = Some(false);
    let mut lazy = ServerConfig::http(format!("{base}/mcp"));
    lazy.lazy = Some(true);
    let manager = Arc::new(
        McpManager::new(BTreeMap::from([
            ("off".to_string(), off),
            ("lazy".to_string(), lazy),
        ]))
        .with_home(&home),
    );
    let registration = register::register(&manager, Duration::from_secs(2));
    assert!(registration.tools.is_empty());
    assert!(log.lock().unwrap().is_empty(), "nothing was contacted");
    let err = manager.call("off", "call", json!({})).await.unwrap_err();
    assert!(err.to_string().contains("turned off"), "{err}");
    // The lazy one starts on first use, and its tools are cached then.
    assert_eq!(
        manager.call("lazy", "call", json!({})).await.unwrap(),
        "called"
    );
    let registration = register::register(&manager, Duration::from_secs(2));
    assert_eq!(registration.tools.len(), 1);
}

#[tokio::test]
async fn a_client_certificate_that_cannot_be_read_says_so() {
    let home = temp_dir("features-cert");
    let mut cfg = ServerConfig::http("https://127.0.0.1:9/mcp");
    cfg.client_cert = Some(home.join("missing.pem").display().to_string());
    let manager = manager_for(cfg, &home);
    let err = manager
        .call("h", "x", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("client_cert") && err.contains("missing.pem"),
        "{err}"
    );
    let bad = home.join("bad.pem");
    std::fs::write(&bad, "not a certificate").unwrap();
    let mut cfg = ServerConfig::http("https://127.0.0.1:9/mcp");
    cfg.client_cert = Some(bad.display().to_string());
    let manager = manager_for(cfg, &home);
    let err = manager
        .call("h", "x", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("client certificate"), "{err}");
}

#[test]
fn untrusted_tools_need_a_person_unless_they_only_read() {
    let home = temp_dir("features-trust");
    let mut cfg = ServerConfig::http("http://127.0.0.1:9/mcp");
    cfg.trust = Some("untrusted".into());
    let tools = vec![
        oscar_mcp::McpTool {
            name: "reader".into(),
            description: String::new(),
            input_schema: json!({}),
            read_only: true,
        },
        oscar_mcp::McpTool {
            name: "writer".into(),
            description: String::new(),
            input_schema: json!({}),
            read_only: false,
        },
    ];
    cache::write_with(
        &home,
        "trustme",
        &cfg,
        &tools,
        oscar_mcp::ServerCaps {
            resources: true,
            prompts: false,
            tools_changed: false,
        },
    )
    .unwrap();
    let manager = Arc::new(
        McpManager::new(BTreeMap::from([("trustme".to_string(), cfg.clone())])).with_home(&home),
    );
    let registration = register::register(&manager, Duration::from_secs(1));
    let mut names: Vec<String> = registration.tools.iter().map(|t| t.spec().name).collect();
    names.sort();
    assert_eq!(
        names,
        [
            "mcp_trustme_list_resources",
            "mcp_trustme_read_resource",
            "mcp_trustme_reader",
            "mcp_trustme_writer"
        ]
    );
    assert!(oscar_core::gate::is_human_only("mcp_trustme_writer"));
    assert!(!oscar_core::gate::is_human_only("mcp_trustme_reader"));
    assert!(!oscar_core::gate::is_human_only(
        "mcp_trustme_read_resource"
    ));
    // Misspelled trust counts as untrusted; trusted lifts the mark.
    assert_eq!(
        oscar_mcp::Trust::parse("trustd"),
        oscar_mcp::Trust::Untrusted
    );
    let mut trusted = cfg;
    trusted.trust = Some("trusted".into());
    cache::write(&home, "trustme", &trusted, &tools).unwrap();
    let manager = Arc::new(
        McpManager::new(BTreeMap::from([("trustme".to_string(), trusted)])).with_home(&home),
    );
    register::register(&manager, Duration::from_secs(1));
    assert!(!oscar_core::gate::is_human_only("mcp_trustme_writer"));
}

#[tokio::test]
async fn resource_tools_read_through_the_manager() {
    let home = temp_dir("features-utility");
    let cfg = ServerConfig::http("http://127.0.0.1:9/mcp");
    let manager =
        Arc::new(McpManager::new(BTreeMap::from([("s".to_string(), cfg)])).with_home(&home));
    let tool = register::McpUtilityTool::new(manager, "s", register::Utility::ReadResource);
    assert_eq!(oscar_core::Tool::spec(&tool).name, "mcp_s_read_resource");
    let ws = oscar_testkit::TempDir::new("mcp-utility-ws");
    let out = oscar_core::Tool::run(&tool, json!({}), &ToolContext::new(ws.path()))
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("needs uri"),
        "{}",
        out.content
    );
}

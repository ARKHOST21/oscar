//! Streamable HTTP against an in-process fake MCP server: JSON and event
//! stream answers, the session id, 404 re-initialization, `${NAME}` headers,
//! and per-tool registration from the schema cache.

mod common;

use common::{Request, Response, lookup, serve, temp_dir};
use oscar_core::ToolContext;
use oscar_mcp::{HttpOptions, McpClient, McpManager, ServerConfig, ToolFilter, cache, register};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq)]
enum Style {
    Json,
    Sse,
}

#[derive(Default)]
struct State {
    sessions: u32,
    live: Option<String>,
    /// Forget the session after each tools/call (the next request gets 404).
    forget_after_call: bool,
    /// Every request after the handshake gets 404.
    always_forget: bool,
    /// Answer tools/call with a 500 that echoes the request headers.
    echo_headers_in_error: bool,
}

struct Fake {
    base: String,
    log: Arc<Mutex<Vec<Request>>>,
}

impl Fake {
    fn url(&self) -> String {
        format!("{}/mcp", self.base)
    }

    fn requests(&self) -> Vec<Request> {
        self.log.lock().unwrap().clone()
    }

    fn methods(&self) -> Vec<String> {
        self.requests()
            .iter()
            .map(|r| r.json()["method"].as_str().unwrap_or("").to_string())
            .collect()
    }
}

fn answer(style: Style, message: &Value, result: Value) -> Response {
    let reply = json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
    match style {
        Style::Json => Response::json(200, reply),
        Style::Sse => Response::sse(&[
            json!({"jsonrpc":"2.0","method":"notifications/progress","params":{"progress":1}}),
            // An answer to some other request: not ours.
            json!({"jsonrpc":"2.0","id":987654,"result":{"wrong":true}}),
            reply,
        ])
        // The stream stays open: the client must stop at its answer.
        .hold(Duration::from_secs(30)),
    }
}

fn fake_mcp(style: Style, configure: impl FnOnce(&mut State)) -> Fake {
    let log: Arc<Mutex<Vec<Request>>> = Arc::default();
    let mut initial = State::default();
    configure(&mut initial);
    let state = Arc::new(Mutex::new(initial));
    let seen = log.clone();
    let base = serve(move |req| {
        seen.lock().unwrap().push(req.clone());
        if req.method != "POST" || req.path != "/mcp" {
            return Response::empty(404);
        }
        let message = req.json();
        let method = message["method"].as_str().unwrap_or("").to_string();
        let mut st = state.lock().unwrap();
        if method == "initialize" {
            st.sessions += 1;
            let sid = format!("sess-{}", st.sessions);
            st.live = Some(sid.clone());
            let result = json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "fake", "version": "0"}
            });
            return answer(style, &message, result).header("Mcp-Session-Id", &sid);
        }
        let Some(sent) = req.header("mcp-session-id") else {
            return Response::text(400, "missing session");
        };
        if Some(sent) != st.live.as_deref() {
            return Response::empty(404);
        }
        if message.get("id").is_none() {
            return Response::empty(202);
        }
        if st.always_forget {
            return Response::empty(404);
        }
        match method.as_str() {
            "tools/list" => {
                let page = if message.pointer("/params/cursor").is_none() {
                    json!({
                        "tools": [{
                            "name": "echo",
                            "description": "Echo the text back.",
                            "inputSchema": {
                                "type": "object",
                                "properties": {"text": {"type": "string"}},
                                "required": ["text"]
                            }
                        }],
                        "nextCursor": "page-2"
                    })
                } else {
                    json!({"tools": [{"name": "slow", "inputSchema": {"properties": {}}}]})
                };
                answer(style, &message, page)
            }
            "tools/call" => {
                if st.echo_headers_in_error {
                    let echoed = format!("{:?}", req.headers);
                    return Response::text(500, &echoed);
                }
                let text = message
                    .pointer("/params/arguments/text")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let session = sent.to_string();
                if st.forget_after_call {
                    st.live = None;
                }
                answer(
                    style,
                    &message,
                    json!({"content": [{"type": "text", "text": format!("echo: {text} via {session}")}]}),
                )
            }
            _ => Response::json(
                200,
                json!({"jsonrpc":"2.0","id":message["id"],"error":{"code":-32601,"message":"no such method"}}),
            ),
        }
    });
    Fake { base, log }
}

fn options(url: String, headers: Vec<(&str, &str)>) -> HttpOptions {
    HttpOptions {
        url,
        headers: headers
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        timeout: Duration::from_secs(10),
        bearer: None,
        identity: None,
        handler: None,
        sampling: false,
    }
}

#[tokio::test]
async fn json_answers_carry_the_session_and_protocol_version() {
    let fake = fake_mcp(Style::Json, |_| {});
    let mut client = McpClient::connect_http(
        "fake",
        options(fake.url(), vec![("X-Api-Key", "key-123456")]),
    )
    .await
    .unwrap();

    // Both pages of tools/list.
    let names: Vec<&str> = client.tools().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["echo", "slow"]);
    assert_eq!(client.session_id(), Some("sess-1"));

    let out = client
        .call_tool("echo", json!({"text": "hi"}))
        .await
        .unwrap();
    assert_eq!(out, "echo: hi via sess-1");

    let requests = fake.requests();
    assert_eq!(
        fake.methods(),
        vec![
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/list",
            "tools/call"
        ]
    );
    let init = &requests[0];
    assert!(init.header("mcp-session-id").is_none());
    assert!(init.header("mcp-protocol-version").is_none());
    for r in &requests {
        let accept = r.header("accept").unwrap();
        assert!(accept.contains("application/json") && accept.contains("text/event-stream"));
        assert!(r.header("user-agent").unwrap().starts_with("Oscar-Agent/"));
        assert_eq!(r.header("x-api-key"), Some("key-123456"));
        assert_eq!(r.header("content-type"), Some("application/json"));
    }
    for r in &requests[1..] {
        assert_eq!(r.header("mcp-session-id"), Some("sess-1"));
        assert_eq!(r.header("mcp-protocol-version"), Some("2025-06-18"));
    }
}

#[tokio::test]
async fn event_stream_answers_pick_the_matching_message_without_waiting_for_the_end() {
    let fake = fake_mcp(Style::Sse, |_| {});
    let started = std::time::Instant::now();
    let mut client = tokio::time::timeout(
        Duration::from_secs(8),
        McpClient::connect_http("fake", options(fake.url(), vec![])),
    )
    .await
    .expect("must not wait for the held-open stream")
    .unwrap();
    let out = tokio::time::timeout(
        Duration::from_secs(5),
        client.call_tool("echo", json!({"text": "sse"})),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(out, "echo: sse via sess-1");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[tokio::test]
async fn an_expired_session_is_reinitialized_once() {
    let fake = fake_mcp(Style::Json, |s| s.forget_after_call = true);
    let mut client = McpClient::connect_http("fake", options(fake.url(), vec![]))
        .await
        .unwrap();
    assert_eq!(
        client
            .call_tool("echo", json!({"text": "a"}))
            .await
            .unwrap(),
        "echo: a via sess-1"
    );
    // The server forgot sess-1: 404, a new session, then the retry.
    assert_eq!(
        client
            .call_tool("echo", json!({"text": "b"}))
            .await
            .unwrap(),
        "echo: b via sess-2"
    );
    assert_eq!(client.session_id(), Some("sess-2"));
    let inits = fake.methods().iter().filter(|m| *m == "initialize").count();
    assert_eq!(inits, 2);
}

#[tokio::test]
async fn a_server_that_keeps_dropping_sessions_fails_instead_of_looping() {
    let fake = fake_mcp(Style::Json, |s| s.always_forget = true);
    let err = match McpClient::connect_http("fake", options(fake.url(), vec![])).await {
        Ok(_) => panic!("connect must fail"),
        Err(e) => e.to_string(),
    };
    assert!(err.contains("dropped the new session"), "{err}");
    // tools/list → 404 → one new session → tools/list → 404 → give up.
    assert_eq!(
        fake.methods(),
        vec![
            "initialize",
            "notifications/initialized",
            "tools/list",
            "initialize",
            "notifications/initialized",
            "tools/list"
        ]
    );
}

fn http_config(url: &str) -> ServerConfig {
    ServerConfig::http(url)
}

#[tokio::test]
async fn unresolved_header_variables_are_errors_that_name_them() {
    let fake = fake_mcp(Style::Json, |_| {});
    let mut cfg = http_config(&fake.url());
    cfg.headers
        .insert("Authorization".into(), "Bearer ${MISSING_TOKEN}".into());
    let manager =
        McpManager::new(BTreeMap::from([("fake".to_string(), cfg)])).with_lookup(lookup(&[]));
    let err = manager
        .call("fake", "echo", json!({"text": "x"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("MISSING_TOKEN") && err.contains("Authorization"),
        "{err}"
    );
    assert!(
        fake.requests().is_empty(),
        "nothing is sent without the secret"
    );
}

#[tokio::test]
async fn resolved_secrets_reach_the_server_but_never_an_error_message() {
    let fake = fake_mcp(Style::Json, |s| s.echo_headers_in_error = true);
    let mut cfg = http_config(&fake.url());
    cfg.headers
        .insert("Authorization".into(), "Bearer ${CTX_KEY}".into());
    let manager = McpManager::new(BTreeMap::from([("fake".to_string(), cfg)]))
        .with_lookup(lookup(&[("CTX_KEY", "very-secret-value")]));
    let err = manager
        .call("fake", "echo", json!({"text": "x"}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("HTTP 500"), "{err}");
    assert!(!err.contains("very-secret-value"), "{err}");
    assert!(err.contains("[redacted]"), "{err}");
    assert_eq!(
        fake.requests()[0].header("authorization"),
        Some("Bearer very-secret-value")
    );
}

#[test]
fn tools_register_from_the_cache_and_servers_without_one_are_discovered() {
    let fake = fake_mcp(Style::Json, |_| {});
    let home = temp_dir("register");
    let mut cfg = http_config(&fake.url());
    cfg.tools = ToolFilter {
        include: None,
        exclude: vec!["sl*".into()],
    };
    // A server nobody answers for: skipped with a warning, not fatal.
    let dead = ServerConfig::http("http://127.0.0.1:9/mcp");
    let configs = BTreeMap::from([
        ("fake".to_string(), cfg.clone()),
        ("dead".to_string(), dead),
    ]);
    let manager = Arc::new(McpManager::new(configs.clone()).with_home(&home));

    let started = std::time::Instant::now();
    let first = register::register(&manager, Duration::from_secs(3));
    assert!(started.elapsed() < Duration::from_secs(6));
    let names: Vec<String> = first.tools.iter().map(|t| t.spec().name).collect();
    assert_eq!(names, vec!["mcp_fake_echo"]);
    assert!(
        first.warnings.iter().any(|w| w.contains("'dead'")),
        "{:?}",
        first.warnings
    );

    // The cache holds the full list (filters apply at registration).
    let cached = cache::read(&home, "fake", &cfg).unwrap();
    assert_eq!(cached.len(), 2);
    assert!(home.join("mcp/cache/fake.json").exists());

    let spec = first.tools[0].spec();
    assert!(spec.needs_approval);
    assert!(
        spec.description.starts_with("[fake] "),
        "{}",
        spec.description
    );
    assert_eq!(spec.parameters["required"], json!(["text"]));

    // Second start: from the cache, no network at all.
    let before = fake.requests().len();
    let second = register::register(
        &Arc::new(McpManager::new(configs).with_home(&home)),
        Duration::from_secs(3),
    );
    assert_eq!(second.tools.len(), 1);
    assert_eq!(fake.requests().len(), before);

    // A changed url invalidates the entry.
    let moved = http_config("http://127.0.0.1:9/elsewhere");
    assert!(cache::read(&home, "fake", &moved).is_none());
    assert_eq!(
        cache::state(&home, "fake", &moved),
        cache::CacheState::Stale
    );
}

#[test]
fn a_registered_tool_connects_lazily_and_calls_the_server() {
    let fake = fake_mcp(Style::Sse, |_| {});
    let home = temp_dir("lazy");
    let cfg = http_config(&fake.url());
    let manager = Arc::new(
        McpManager::new(BTreeMap::from([("fake".to_string(), cfg.clone())])).with_home(&home),
    );
    // Seed the cache: registering must not touch the server.
    let tools = vec![oscar_mcp::McpTool {
        name: "echo".into(),
        description: "Echo".into(),
        input_schema: json!({"type":"object","properties":{"text":{"type":"string"}}}),
        read_only: false,
    }];
    cache::write(&home, "fake", &cfg, &tools).unwrap();
    let registration = register::register(&manager, Duration::from_secs(2));
    assert!(fake.requests().is_empty());
    assert_eq!(registration.tools.len(), 1);

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let ws = oscar_testkit::TempDir::new("mcp-lazy-ws");
    let ctx = ToolContext::new(ws.path());
    let out = runtime
        .block_on(registration.tools[0].run(json!({"text": "lazy"}), &ctx))
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.content, "echo: lazy via sess-1");
    // A second call reuses the connection.
    let out = runtime
        .block_on(registration.tools[0].run(json!({"text": "again"}), &ctx))
        .unwrap();
    assert_eq!(out.content, "echo: again via sess-1");
}

#[test]
fn colliding_names_are_not_registered() {
    let home = temp_dir("collide");
    let cfg = ServerConfig::http("http://127.0.0.1:9/mcp");
    let tools = vec![
        oscar_mcp::McpTool {
            name: "read.file".into(),
            description: String::new(),
            input_schema: json!({}),
            read_only: false,
        },
        oscar_mcp::McpTool {
            name: "read file".into(),
            description: String::new(),
            input_schema: json!({}),
            read_only: false,
        },
        oscar_mcp::McpTool {
            name: "list".into(),
            description: String::new(),
            input_schema: json!({}),
            read_only: false,
        },
    ];
    cache::write(&home, "s", &cfg, &tools).unwrap();
    let manager =
        Arc::new(McpManager::new(BTreeMap::from([("s".to_string(), cfg)])).with_home(&home));
    let registration = register::register(&manager, Duration::from_secs(1));
    let names: Vec<String> = registration.tools.iter().map(|t| t.spec().name).collect();
    assert_eq!(names, vec!["mcp_s_list"]);
    assert!(
        registration
            .warnings
            .iter()
            .any(|w| w.contains("mcp_s_read_file")),
        "{:?}",
        registration.warnings
    );
    // Description falls back to the tool name.
    assert_eq!(
        registration.tools[0].spec().description,
        "[s] MCP tool list"
    );
}

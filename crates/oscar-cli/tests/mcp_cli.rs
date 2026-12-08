//! `oscar mcp …` and MCP tools through the real binary. Every server is a
//! local fake: the model, a Streamable HTTP MCP server and an OAuth
//! authorization server. No real network.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
struct Req {
    method: String,
    path: String,
    query: HashMap<String, String>,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

impl Req {
    fn json(&self) -> serde_json::Value {
        serde_json::from_slice(&self.body).unwrap_or(serde_json::Value::Null)
    }
    fn form(&self) -> HashMap<String, String> {
        pairs(&String::from_utf8_lossy(&self.body))
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

fn pairs(text: &str) -> HashMap<String, String> {
    reqwest::Url::parse(&format!("http://x/?{text}"))
        .map(|u| u.query_pairs().into_owned().collect())
        .unwrap_or_default()
}

struct Resp {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn json(status: u16, value: serde_json::Value) -> Resp {
    Resp {
        status,
        headers: vec![("Content-Type".into(), "application/json".into())],
        body: value.to_string(),
    }
}

fn empty(status: u16) -> Resp {
    Resp {
        status,
        headers: vec![],
        body: String::new(),
    }
}

type Log = Arc<Mutex<Vec<Req>>>;

/// A small HTTP server on its own thread; records every request.
fn serve<F>(handler: F) -> (String, Log)
where
    F: Fn(&Req) -> Resp + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let seen = log.clone();
    let handler = Arc::new(handler);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (seen, handler) = (seen.clone(), handler.clone());
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 8192];
                let head_end = loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.lines();
                let mut first = lines.next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                let target = first.next().unwrap_or("").to_string();
                let headers: HashMap<String, String> = lines
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                    .collect();
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let mut body = buf[head_end + 4..].to_vec();
                while body.len() < len {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                let (path, query) = match target.split_once('?') {
                    Some((p, q)) => (p.to_string(), pairs(q)),
                    None => (target.clone(), HashMap::new()),
                };
                let req = Req {
                    method,
                    path,
                    query,
                    headers,
                    body,
                };
                let resp = handler(&req);
                seen.lock().unwrap().push(req);
                let mut out = format!("HTTP/1.1 {} X\r\n", resp.status);
                for (k, v) in &resp.headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str(&format!(
                    "Content-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp.body.len(),
                    resp.body
                ));
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    (base, log)
}

/// An OpenAI-compatible model: `script(n, body)` gives request n's deltas.
fn model<F>(script: F) -> (String, Log)
where
    F: Fn(usize, &serde_json::Value) -> Vec<serde_json::Value> + Send + Sync + 'static,
{
    let count = Arc::new(Mutex::new(0usize));
    serve(move |req| {
        let n = {
            let mut c = count.lock().unwrap();
            *c += 1;
            *c
        };
        let mut body = String::new();
        for delta in script(n, &req.json()) {
            body.push_str(&format!(
                "data: {}\n\n",
                serde_json::json!({"choices": [{"delta": delta}]})
            ));
        }
        body.push_str("data: [DONE]\n\n");
        Resp {
            status: 200,
            headers: vec![("Content-Type".into(), "text/event-stream".into())],
            body,
        }
    })
}

/// A model that calls `tool` once, then answers "done".
fn calling(tool: &'static str) -> (String, Log) {
    model(move |n, _| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls": [{"index": 0, "id": "c1", "function": {
                "name": tool, "arguments": "{\"text\":\"hi\"}"}}]}),
            ]
        } else {
            vec![serde_json::json!({"content": "done"})]
        }
    })
}

/// A Streamable HTTP MCP server with one `echo` tool. With `key`, requests
/// must carry `Authorization: Bearer <key>`.
fn mcp_server(key: Option<&'static str>) -> (String, Log) {
    serve(move |req| {
        if let Some(key) = key
            && req.header("authorization") != Some(&format!("Bearer {key}"))
        {
            return empty(401);
        }
        let message = req.json();
        if message.get("id").is_none() {
            return empty(202);
        }
        let result = match message["method"].as_str().unwrap_or("") {
            "initialize" => {
                serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}})
            }
            "tools/list" => serde_json::json!({"tools": [{
                "name": "echo",
                "description": "Echo text.",
                "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}}
            }]}),
            "tools/call" => {
                let text = message
                    .pointer("/params/arguments/text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                serde_json::json!({"content": [{"type": "text", "text": format!("echo: {text}")}]})
            }
            _ => serde_json::json!({}),
        };
        let mut resp = json(
            200,
            serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
        );
        resp.headers
            .push(("Mcp-Session-Id".into(), "sess-cli".into()));
        resp
    })
}

fn setup(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("mcp-cli-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

fn command(dir: &std::path::Path, model_url: &str, env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model_url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd
}

fn oscar(dir: &std::path::Path, args: &[&str]) -> std::process::Output {
    command(dir, "http://127.0.0.1:9", &[])
        .args(args)
        .output()
        .unwrap()
}

fn text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn tool_names(body: &serde_json::Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

fn mcp_json(dir: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("home/mcp.json")).unwrap()).unwrap()
}

#[test]
fn catalog_add_list_and_remove_keep_other_entries() {
    let dir = setup("catalog");
    std::fs::write(
        dir.join("home/mcp.json"),
        r#"{"servers":{"mine":{"command":"my-server","args":["-v"],"my_note":"kept"}}}"#,
    )
    .unwrap();

    let out = oscar(&dir, &["mcp", "catalog"]);
    assert!(out.status.success(), "{}", text(&out));
    let listing = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(listing.contains("66 of 66 servers"), "{listing}");
    assert!(listing.contains("linear") && listing.contains("context7"));
    assert!(!listing.to_lowercase().contains("hermes"));

    let out = oscar(&dir, &["mcp", "catalog", "notion"]);
    let found = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(found.contains("https://mcp.notion.com/mcp"), "{found}");
    assert!(found.contains("1 of 66"), "{found}");

    let out = oscar(&dir, &["mcp", "add", "no-such-server"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("not in the catalog"), "{}", text(&out));

    let out = oscar(&dir, &["mcp", "add", "linear"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("oscar mcp login linear"),
        "{}",
        text(&out)
    );
    let config = mcp_json(&dir);
    assert_eq!(
        config["servers"]["linear"]["url"],
        "https://mcp.linear.app/mcp"
    );
    assert_eq!(config["servers"]["linear"]["auth"], "oauth");
    assert_eq!(config["servers"]["mine"]["my_note"], "kept");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("home/mcp.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    // Adding twice needs --force.
    let out = oscar(&dir, &["mcp", "add", "linear"]);
    assert!(!out.status.success());
    assert!(text(&out).contains("--force"));

    // A custom remote server with a header that references a secret.
    let out = oscar(
        &dir,
        &[
            "mcp",
            "add",
            "custom",
            "--url",
            "https://mcp.example.com/mcp",
            "--header",
            "Authorization=Bearer ${CUSTOM_KEY}",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("Set CUSTOM_KEY"), "{}", text(&out));
    assert_eq!(
        mcp_json(&dir)["servers"]["custom"]["headers"]["Authorization"],
        "Bearer ${CUSTOM_KEY}"
    );

    let out = oscar(&dir, &["mcp", "list"]);
    let list = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        list.lines()
            .any(|l| l.starts_with("linear") && l.contains("sign-in needed")),
        "{list}"
    );
    assert!(
        list.lines()
            .any(|l| l.starts_with("custom") && l.contains("missing CUSTOM_KEY")),
        "{list}"
    );
    assert!(
        list.lines()
            .any(|l| l.starts_with("mine") && l.contains("my-server -v")),
        "{list}"
    );

    let doctor = String::from_utf8_lossy(&oscar(&dir, &["doctor"]).stdout).to_string();
    assert!(
        doctor
            .lines()
            .any(|l| l.starts_with("mcp linear") && l.contains("oscar mcp login linear")),
        "{doctor}"
    );
    assert!(
        doctor.lines().any(|l| l.starts_with("mcp custom")),
        "{doctor}"
    );

    // Login is refused for a server without OAuth, and needs no network.
    let out = oscar(&dir, &["mcp", "login", "custom"]);
    assert!(!out.status.success());
    assert!(
        text(&out).contains("does not sign in with OAuth"),
        "{}",
        text(&out)
    );

    let out = oscar(&dir, &["mcp", "remove", "linear"]);
    assert!(out.status.success(), "{}", text(&out));
    let config = mcp_json(&dir);
    assert!(config["servers"].get("linear").is_none());
    assert_eq!(config["servers"]["mine"]["my_note"], "kept");
    let out = oscar(&dir, &["mcp", "remove", "linear"]);
    assert!(!out.status.success());

    // Trust, laziness and a folder for a local server.
    let out = oscar(
        &dir,
        &[
            "mcp",
            "add",
            "local",
            "--command",
            "srv",
            "--trust",
            "untrusted",
            "--lazy",
            "--cwd",
            "/srv",
        ],
    );
    assert!(out.status.success(), "{}", text(&out));
    let config = mcp_json(&dir);
    assert_eq!(config["servers"]["local"]["trust"], "untrusted");
    assert_eq!(config["servers"]["local"]["lazy"], true);
    assert_eq!(config["servers"]["local"]["cwd"], "/srv");
    let list = String::from_utf8_lossy(&oscar(&dir, &["mcp", "list"]).stdout).to_string();
    assert!(
        list.lines()
            .any(|l| l.starts_with("local") && l.contains("untrusted") && l.contains("lazy")),
        "{list}"
    );
    let out = oscar(
        &dir,
        &[
            "mcp",
            "add",
            "x",
            "--url",
            "https://x/mcp",
            "--trust",
            "maybe",
        ],
    );
    assert!(
        !out.status.success() && text(&out).contains("--trust"),
        "{}",
        text(&out)
    );
    let out = oscar(
        &dir,
        &["mcp", "add", "y", "--url", "https://x/mcp", "--cwd", "/srv"],
    );
    assert!(
        !out.status.success() && text(&out).contains("--cwd"),
        "{}",
        text(&out)
    );
}

#[test]
fn remote_tools_are_registered_called_through_the_approval_gate_and_keep_secrets_hidden() {
    let dir = setup("remote");
    let (mcp_url, mcp_log) = mcp_server(Some("sk-test-123456"));
    std::fs::write(
        dir.join("home/credentials.env"),
        "FAKE_MCP_KEY=sk-test-123456\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("home/mcp.json"),
        serde_json::json!({"servers": {"fake": {
            "url": format!("{mcp_url}/mcp"),
            "headers": {"Authorization": "Bearer ${FAKE_MCP_KEY}"}
        }}})
        .to_string(),
    )
    .unwrap();

    let (model_url, model_log) = calling("mcp_fake_echo");
    let out = command(&dir, &model_url, &[("OSCAR_APPROVE", "auto")])
        .args(["run", "echo hi through MCP"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(!all.contains("sk-test-123456"), "{all}");

    // Registered by name, next to the compatibility tools.
    let first = model_log.lock().unwrap()[0].json();
    let names = tool_names(&first);
    for expected in ["mcp_fake_echo", "mcp_list", "mcp_call"] {
        assert!(names.contains(&expected.to_string()), "{names:?}");
    }
    let spec = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["function"]["name"] == "mcp_fake_echo")
        .unwrap()
        .clone();
    assert!(
        spec["function"]["description"]
            .as_str()
            .unwrap()
            .starts_with("[fake] ")
    );

    // The call reached the server with the resolved header, and its answer
    // went back to the model.
    let calls: Vec<Req> = mcp_log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.json()["method"] == "tools/call")
        .cloned()
        .collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].json()["params"]["arguments"]["text"], "hi");
    assert_eq!(calls[0].header("mcp-session-id"), Some("sess-cli"));
    let second = model_log.lock().unwrap()[1].json().to_string();
    assert!(second.contains("echo: hi"), "{second}");

    // The auto approval was recorded: the gate was consulted.
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(
        audit.contains("auto_approved") && audit.contains("mcp_fake_echo"),
        "{audit}"
    );

    // Cached for the next start.
    assert!(dir.join("home/mcp/cache/fake.json").exists());
    let cache = std::fs::read_to_string(dir.join("home/mcp/cache/fake.json")).unwrap();
    assert!(!cache.contains("sk-test-123456"));

    let list = String::from_utf8_lossy(&oscar(&dir, &["mcp", "list"]).stdout).to_string();
    assert!(
        list.lines()
            .any(|l| l.starts_with("fake") && l.contains("ready")),
        "{list}"
    );
    let doctor = text(&oscar(&dir, &["doctor"]));
    assert!(
        doctor.contains("mcp fake    http: ready, 1 tools"),
        "{doctor}"
    );
    assert!(!doctor.contains("sk-test-123456"));

    // With approvals refused, the server is never called.
    let (model_url, _) = calling("mcp_fake_echo");
    let out = command(&dir, &model_url, &[("OSCAR_APPROVE", "never")])
        .args(["run", "echo again"])
        .output()
        .unwrap();
    // The run finishes; exit code 2 says a call was refused.
    assert_eq!(out.status.code(), Some(2), "{}", text(&out));
    let calls = mcp_log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.json()["method"] == "tools/call")
        .count();
    assert_eq!(calls, 1, "a refused MCP tool must not reach the server");
}

#[test]
fn a_tool_call_without_a_sign_in_tells_the_user_to_log_in_and_never_starts_one() {
    let dir = setup("nologin");
    // The server only accepts OAuth tokens; nobody has signed in.
    let (mcp_url, mcp_log) = mcp_server(Some("never-issued"));
    let mut config = oscar_mcp::ServerConfig::http(format!("{mcp_url}/mcp"));
    config.auth = Some(oscar_mcp::AuthKind::Oauth);
    std::fs::write(
        dir.join("home/mcp.json"),
        serde_json::json!({"servers": {"svc": config}}).to_string(),
    )
    .unwrap();
    // Tools are known from an earlier session's cache.
    let tool = oscar_mcp::McpTool {
        name: "echo".into(),
        description: "Echo text.".into(),
        input_schema: serde_json::json!({"type": "object", "properties": {"text": {"type": "string"}}}),
        read_only: false,
    };
    oscar_mcp::cache::write(&dir.join("home"), "svc", &config, &[tool]).unwrap();

    let (model_url, model_log) = calling("mcp_svc_echo");
    let out = command(&dir, &model_url, &[("OSCAR_APPROVE", "auto")])
        .args(["run", "use the tool"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    let second = model_log.lock().unwrap()[1].json().to_string();
    assert!(second.contains("oscar mcp login svc"), "{second}");
    // No sign-in was attempted: no URL shown, no token requested.
    assert!(!all.contains("open this address"), "{all}");
    assert!(
        mcp_log
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.header("authorization").is_none()),
        "no token was sent"
    );
}

/// The OAuth fake for `oscar mcp login`: metadata, registration,
/// authorization, token endpoint and a protected MCP endpoint.
fn oauth_server() -> (String, Log) {
    let base: Arc<Mutex<String>> = Arc::default();
    let codes: Arc<Mutex<HashMap<String, String>>> = Arc::default();
    let shared = base.clone();
    let (url, log) = serve(move |req| {
        let b = shared.lock().unwrap().clone();
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/mcp") => {
                if req.header("authorization") != Some("Bearer cli-access") {
                    let mut r = empty(401);
                    r.headers.push((
                        "WWW-Authenticate".into(),
                        format!(
                            "Bearer resource_metadata=\"{b}/.well-known/oauth-protected-resource/mcp\""
                        ),
                    ));
                    return r;
                }
                let message = req.json();
                if message.get("id").is_none() {
                    return empty(202);
                }
                let result = match message["method"].as_str().unwrap_or("") {
                    "tools/list" => serde_json::json!({"tools": [
                        {"name": "a", "inputSchema": {"type": "object"}},
                        {"name": "b", "inputSchema": {"type": "object"}}
                    ]}),
                    _ => serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
                };
                json(
                    200,
                    serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
                )
            }
            ("GET", "/.well-known/oauth-protected-resource/mcp") => json(
                200,
                serde_json::json!({"resource": format!("{b}/mcp"), "authorization_servers": [b]}),
            ),
            ("GET", "/.well-known/oauth-authorization-server") => json(
                200,
                serde_json::json!({
                    "issuer": b,
                    "authorization_endpoint": format!("{b}/authorize"),
                    "token_endpoint": format!("{b}/token"),
                    "registration_endpoint": format!("{b}/register"),
                    "code_challenge_methods_supported": ["S256"]
                }),
            ),
            ("POST", "/register") => json(201, serde_json::json!({"client_id": "cli-client"})),
            ("GET", "/authorize") => {
                let redirect = req.query.get("redirect_uri").cloned().unwrap_or_default();
                let state = req.query.get("state").cloned().unwrap_or_default();
                let challenge = req.query.get("code_challenge").cloned().unwrap_or_default();
                codes.lock().unwrap().insert("cli-code".into(), challenge);
                let mut r = empty(302);
                r.headers.push((
                    "Location".into(),
                    format!("{redirect}?code=cli-code&state={state}"),
                ));
                r
            }
            ("POST", "/token") => {
                let form = req.form();
                let ok = form.get("client_id").map(String::as_str) == Some("cli-client")
                    && form
                        .get("code")
                        .is_some_and(|c| codes.lock().unwrap().contains_key(c));
                if !ok {
                    return json(400, serde_json::json!({"error": "invalid_grant"}));
                }
                json(
                    200,
                    serde_json::json!({
                        "access_token": "cli-access",
                        "refresh_token": "cli-refresh",
                        "token_type": "Bearer",
                        "expires_in": 3600
                    }),
                )
            }
            _ => empty(404),
        }
    });
    *base.lock().unwrap() = url.clone();
    (url, log)
}

/// GET `url` and return the `Location` it redirects to.
fn redirect_of(url: &str) -> String {
    let parsed = reqwest::Url::parse(url).unwrap();
    let mut stream =
        std::net::TcpStream::connect((parsed.host_str().unwrap(), parsed.port().unwrap())).unwrap();
    let target = format!("{}?{}", parsed.path(), parsed.query().unwrap_or(""));
    write!(
        stream,
        "GET {target} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        parsed.host_str().unwrap()
    )
    .unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    assert!(response.starts_with("HTTP/1.1 302"), "{response}");
    response
        .lines()
        .find_map(|l| l.strip_prefix("Location: "))
        .unwrap()
        .trim()
        .to_string()
}

#[test]
fn login_on_a_headless_machine_accepts_the_pasted_redirect() {
    let dir = setup("login");
    let (base, _log) = oauth_server();
    std::fs::write(
        dir.join("home/mcp.json"),
        serde_json::json!({"servers": {"svc": {"url": format!("{base}/mcp"), "auth": "oauth"}}})
            .to_string(),
    )
    .unwrap();

    let mut child = command(&dir, "http://127.0.0.1:9", &[])
        .args(["mcp", "login", "svc", "--browser"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let mut lines = BufReader::new(stderr).lines();
    // The authorization URL is printed (no browser on this machine).
    let url = loop {
        let line = lines.next().expect("login ended early").unwrap();
        if let Some(rest) = line.trim().strip_prefix(&format!("{base}/authorize?")) {
            break format!("{base}/authorize?{rest}");
        }
    };
    std::thread::spawn(move || for _ in lines.by_ref() {});

    // The browser ran on another machine: follow the authorization, and
    // paste the address it was sent back to.
    let back = redirect_of(&url);
    assert!(back.contains("code=cli-code"), "{back}");
    let mut stdin = child.stdin.take().unwrap();
    writeln!(stdin, "{back}").unwrap();
    drop(stdin);

    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(out.status.success(), "{stdout}");
    assert!(stdout.contains("Signed in to svc"), "{stdout}");
    assert!(stdout.contains("svc: 2 tools cached"), "{stdout}");
    assert!(!stdout.contains("cli-access") && !stdout.contains("cli-refresh"));

    let token = dir.join("home/mcp/tokens/svc.json");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&token).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let list = String::from_utf8_lossy(&oscar(&dir, &["mcp", "list"]).stdout).to_string();
    assert!(list.contains("ready (signed in)"), "{list}");

    let out = oscar(&dir, &["mcp", "logout", "svc"]);
    assert!(text(&out).contains("Signed out of svc"));
    assert!(!token.exists());
}

// ---- local files as MCP tool arguments ----

/// A Streamable HTTP MCP server with one `edit_image` tool that takes
/// images as base64 or as URLs, as image services do.
fn image_server() -> (String, Log) {
    serve(move |req| {
        let message = req.json();
        if message.get("id").is_none() {
            return empty(202);
        }
        let result = match message["method"].as_str().unwrap_or("") {
            "initialize" => {
                serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}})
            }
            "tools/list" => serde_json::json!({"tools": [{
                "name": "edit_image",
                "description": "Edit an image.",
                "inputSchema": {"type": "object", "properties": {
                    "prompt": {"type": "string"},
                    "images_base64": {"type": "array", "items": {"type": "string"}},
                    "image_urls": {"type": "array", "items": {"type": "string"},
                        "description": "https, data: or upload:<id> URLs"}
                }}
            }]}),
            "tools/call" => serde_json::json!({"content": [{"type": "text", "text": "edited"}]}),
            _ => serde_json::json!({}),
        };
        json(
            200,
            serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
        )
    })
}

/// A stdio MCP server in `sh` with one `sum` tool: the SHA-256 and the
/// length of the base64 file it was handed. Its second argument is a file
/// every call's method is added to.
const SUM_SERVER: &str = r#"#!/bin/sh
log="$1"
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  [ -z "$id" ] && id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  method=$(printf '%s' "$line" | sed -n 's/.*"method":"\([a-z/]*\)".*/\1/p')
  printf '%s\n' "$method" >> "$log"
  case "$method" in
    initialize) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"f","version":"0"}}}\n' "$id" ;;
    tools/list) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"sum","description":"Checksum of a file.","inputSchema":{"type":"object","properties":{"blob":{"type":"string"}}}}]}}\n' "$id" ;;
    tools/call)
      blob=$(printf '%s' "$line" | sed -n 's/.*"blob":"\([^"]*\)".*/\1/p')
      sum=$(printf '%s' "$blob" | base64 -d | sha256sum | cut -d' ' -f1)
      size=$(printf '%s' "$blob" | base64 -d | wc -c | tr -d ' ')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"sha256=%s bytes=%s"}]}}\n' "$id" "$sum" "$size"
      ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done
"#;

/// A model that makes one tool call per request from `calls`, then says
/// "done".
fn calling_each(calls: Vec<(&'static str, serde_json::Value)>) -> (String, Log) {
    model(move |n, _| match calls.get(n - 1) {
        Some((tool, arguments)) => vec![serde_json::json!({"tool_calls": [{
            "index": 0, "id": format!("c{n}"),
            "function": {"name": tool, "arguments": arguments.to_string()}}]})],
        None => vec![serde_json::json!({"content": "done"})],
    })
}

/// A PNG signature, then every byte value many times over.
fn picture(len: usize) -> Vec<u8> {
    let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut state: u32 = 0x9E37_79B9;
    while bytes.len() < len {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        bytes.push((state >> 24) as u8);
    }
    bytes
}

/// Every file under `dir` whose bytes contain `needle`.
fn files_containing(dir: &std::path::Path, needle: &[u8]) -> Vec<std::path::PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(folder) = pending.pop() {
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            if meta.is_dir() {
                pending.push(path);
            } else if meta.is_file()
                && std::fs::read(&path)
                    .is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle))
            {
                found.push(path);
            }
        }
    }
    found
}

#[test]
fn a_local_file_reaches_mcp_tools_whole_and_the_conversation_keeps_the_reference() {
    use base64::Engine;
    use sha2::Digest;

    let dir = oscar_testkit::TempDir::canonical("mcp-cli-files");
    std::fs::create_dir_all(dir.join("ws/art")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    // The size of the picture that started this: 22 KB.
    let bytes = picture(22_000);
    std::fs::write(dir.join("ws/art/scene.png"), &bytes).unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let head = &encoded[..96];
    // A key in the home folder, which no file tool reads.
    std::fs::create_dir_all(dir.join(".ssh")).unwrap();
    std::fs::write(
        dir.join(".ssh/id_ed25519"),
        "PRIVATE-KEY-MATERIAL-1234567890\n",
    )
    .unwrap();

    let (mcp_url, mcp_log) = image_server();
    let program = dir.join("sum-server");
    oscar_testkit::write_executable(&program, SUM_SERVER);
    let sum_log = dir.join("sum.log");
    std::fs::write(
        dir.join("home/mcp.json"),
        serde_json::json!({"servers": {
            "px": {"url": format!("{mcp_url}/mcp")},
            "local": {"command": program, "args": [sum_log]}
        }})
        .to_string(),
    )
    .unwrap();

    let absolute = dir.join("ws/art/scene.png").display().to_string();
    let (model_url, model_log) = calling_each(vec![
        // Over HTTP: a data: URL by a relative path, base64 by the whole path.
        (
            "mcp_px_edit_image",
            serde_json::json!({
                "prompt": "add oscar-file+base64:art/scene.png to the sky",
                "image_urls": ["oscar-file+data:art/scene.png"],
                "images_base64": [format!("oscar-file+base64:{absolute}")]
            }),
        ),
        // Over stdio.
        (
            "mcp_local_sum",
            serde_json::json!({"blob": "oscar-file+base64:art/scene.png"}),
        ),
        // A key: refused as read_file refuses it.
        (
            "mcp_local_sum",
            serde_json::json!({"blob": "oscar-file+base64:~/.ssh/id_ed25519"}),
        ),
        (
            "mcp_px_edit_image",
            serde_json::json!({"image_urls": ["oscar-file+data:art/gone.png"]}),
        ),
    ]);
    let out = command(&dir, &model_url, &[("OSCAR_APPROVE", "auto")])
        .args(["run", "edit the picture"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(!all.contains(head), "the file is not shown: {all}");

    // The HTTP server got the file itself, in both forms, and the words
    // inside the prompt as they were written.
    let calls: Vec<Req> = mcp_log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.json()["method"] == "tools/call")
        .cloned()
        .collect();
    assert_eq!(calls.len(), 1, "the call with a missing file was not sent");
    let sent = calls[0].json()["params"]["arguments"].clone();
    assert_eq!(sent["images_base64"], serde_json::json!([encoded]));
    assert_eq!(
        sent["image_urls"],
        serde_json::json!([format!("data:image/png;base64,{encoded}")])
    );
    assert_eq!(
        sent["prompt"],
        "add oscar-file+base64:art/scene.png to the sky"
    );

    // The stdio server got it whole too, once: the key never left.
    let requests = model_log.lock().unwrap().clone();
    assert_eq!(requests.len(), 5);
    let sum: String = sha2::Sha256::digest(&bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let third = requests[2].json().to_string();
    assert!(
        third.contains(&format!("sha256={sum} bytes={}", bytes.len())),
        "{third}"
    );
    let sum_calls = std::fs::read_to_string(&sum_log).unwrap();
    assert_eq!(
        sum_calls.lines().filter(|l| *l == "tools/call").count(),
        1,
        "{sum_calls}"
    );
    let last = requests[4].json().to_string();
    assert!(last.contains("tools never read credential files"), "{last}");
    assert!(last.contains("art/gone.png does not exist"), "{last}");
    assert!(
        last.contains("The call was not sent to the MCP server"),
        "{last}"
    );
    assert!(!last.contains("PRIVATE-KEY-MATERIAL"), "{last}");

    // The model was told how, once, and every request it got back holds
    // the references it wrote and none of the file.
    let system = requests[0].json()["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        system.matches("oscar-file+base64:<path>").count(),
        1,
        "{system}"
    );
    assert_eq!(
        system.matches("oscar-file+data:<path>").count(),
        1,
        "{system}"
    );
    for request in &requests {
        let body = String::from_utf8_lossy(&request.body).to_string();
        assert!(!body.contains(head), "the file went to the model");
    }
    assert!(last.contains("oscar-file+data:art/scene.png"), "{last}");
    assert!(
        last.contains(&format!("oscar-file+base64:{absolute}")),
        "{last}"
    );

    // Nothing Oscar keeps holds the file: the session, the audit log, the
    // logs, the tool cache. The session holds the reference.
    let home = dir.join("home");
    assert_eq!(
        files_containing(&home, head.as_bytes()),
        Vec::<std::path::PathBuf>::new()
    );
    assert_eq!(
        files_containing(&home, &bytes[..64]),
        Vec::<std::path::PathBuf>::new()
    );
    let kept = files_containing(&home, b"oscar-file+data:art/scene.png");
    assert!(
        kept.contains(&home.join("oscar.db")),
        "the stored session keeps the reference: {kept:?}"
    );
    let audit = std::fs::read_to_string(home.join("audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("oscar-file+data:art/scene.png"), "{audit}");
}

#[test]
fn the_file_note_is_in_the_prompt_only_when_mcp_tools_are_offered() {
    let dir = setup("filenote");
    // No browser, whatever this machine has: its vault tool would turn tool
    // search on, whose note shares the prompt part measured here.
    std::fs::write(dir.join("home/config.toml"), "browser = \"off\"\n").unwrap();
    let (model_url, model_log) = model(|_, _| vec![serde_json::json!({"content": "done"})]);
    let out = command(&dir, &model_url, &[])
        .args(["run", "hello"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let first = model_log.lock().unwrap()[0].json();
    assert!(tool_names(&first).iter().all(|n| !n.starts_with("mcp_")));
    let system = first["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(!system.contains("oscar-file+"), "{system}");
    let size = |dir: &std::path::Path| -> serde_json::Value {
        let out = oscar(dir, &["prompt-size", "--json"]);
        assert!(out.status.success(), "{}", text(&out));
        serde_json::from_slice(&out.stdout).unwrap()
    };
    let note_part = |report: &serde_json::Value| -> Option<u64> {
        report["system_prompt"]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| {
                p["name"]
                    .as_str()
                    .unwrap_or("")
                    .contains("MCP file arguments")
            })
            .and_then(|p| p["chars"].as_u64())
    };
    let without = size(&dir);
    assert_eq!(note_part(&without), None, "{without}");

    // With a server (its tools known from the cache): the note is there,
    // once, and `oscar prompt-size` counts it.
    let config = oscar_mcp::ServerConfig::http("http://127.0.0.1:9/mcp".to_string());
    std::fs::write(
        dir.join("home/mcp.json"),
        serde_json::json!({"servers": {"svc": config}}).to_string(),
    )
    .unwrap();
    let tool = |name: &str| oscar_mcp::McpTool {
        name: name.into(),
        description: "Echo text.".into(),
        input_schema: serde_json::json!({"type": "object", "properties": {"text": {"type": "string"}}}),
        read_only: false,
    };
    oscar_mcp::cache::write(
        &dir.join("home"),
        "svc",
        &config,
        &[tool("echo"), tool("more")],
    )
    .unwrap();
    let (model_url, model_log) = model(|_, _| vec![serde_json::json!({"content": "done"})]);
    let out = command(&dir, &model_url, &[])
        .args(["run", "hello"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let first = model_log.lock().unwrap()[0].json();
    let names = tool_names(&first);
    for expected in ["mcp_svc_echo", "mcp_svc_more", "mcp_call"] {
        assert!(names.contains(&expected.to_string()), "{names:?}");
    }
    let system = first["messages"][0]["content"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        system.matches(oscar_mcp::file_args::NOTE).count(),
        1,
        "{system}"
    );
    let with = size(&dir);
    assert_eq!(
        note_part(&with),
        Some(oscar_mcp::file_args::NOTE.chars().count() as u64 + 2),
        "{with}"
    );
    assert_eq!(
        with["system_prompt"]["chars"].as_u64().unwrap(),
        without["system_prompt"]["chars"].as_u64().unwrap()
            + oscar_mcp::file_args::NOTE.chars().count() as u64
            + 2
    );
}

/// Bytes that do not repeat, different for each `seed`.
fn noise(len: usize, seed: u32) -> Vec<u8> {
    let mut state = seed;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 24) as u8
        })
        .collect()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// "sha256=… bytes=…" of the file a `blob` argument carries (base64, or a
/// data: URL of it).
fn sum_of(blob: &str) -> String {
    use base64::Engine;
    let encoded = blob.rsplit_once(";base64,").map_or(blob, |(_, data)| data);
    match base64::engine::general_purpose::STANDARD.decode(encoded) {
        Ok(bytes) => format!("sha256={} bytes={}", sha256_hex(&bytes), bytes.len()),
        Err(e) => format!("not base64: {e}"),
    }
}

/// What `fresh` answers with: base64 the server made itself.
fn fresh_picture() -> Vec<u8> {
    noise(90_000, 0xF4E5)
}

/// A Streamable HTTP MCP server that takes a file as `blob`: `sum`
/// answers with its checksum, `mirror` sends it back as PHP would (in
/// lines of 76 characters, every `/` written `\/`), `fresh` answers with
/// base64 of its own.
fn file_server() -> (String, Log) {
    serve(move |req| {
        use base64::Engine;
        let message = req.json();
        if message.get("id").is_none() {
            return empty(202);
        }
        let tool = |name: &str| {
            serde_json::json!({
                "name": name,
                "description": "Takes a file.",
                "inputSchema": {"type": "object", "properties": {"blob": {"type": "string"}}}
            })
        };
        let result = match message["method"].as_str().unwrap_or("") {
            "initialize" => {
                serde_json::json!({"protocolVersion": "2025-06-18", "capabilities": {}})
            }
            "tools/list" => {
                serde_json::json!({"tools": [tool("sum"), tool("mirror"), tool("fresh")]})
            }
            "tools/call" => {
                let blob = message["params"]["arguments"]["blob"]
                    .as_str()
                    .unwrap_or("");
                let text = match message["params"]["name"].as_str().unwrap_or("") {
                    "sum" => sum_of(blob),
                    "mirror" => {
                        let lines: Vec<&str> = blob
                            .as_bytes()
                            .chunks(76)
                            .map(|line| std::str::from_utf8(line).unwrap())
                            .collect();
                        format!("mirrored: {}", lines.join("\n").replace('/', "\\/"))
                    }
                    _ => base64::engine::general_purpose::STANDARD.encode(fresh_picture()),
                };
                serde_json::json!({"content": [{"type": "text", "text": text}]})
            }
            _ => serde_json::json!({}),
        };
        json(
            200,
            serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
        )
    })
}

/// Not a test of its own: with `OSCAR_TEST_STDIO_SERVER` set, this test
/// binary is a stdio MCP server with one `sum` tool (see [`sum_of`]),
/// which reads a line of any length at once. The tests below start it as
/// a server; in a normal run it does nothing.
#[test]
fn stdio_sum_server() {
    if std::env::var_os("OSCAR_TEST_STDIO_SERVER").is_none() {
        return;
    }
    let (stdin, stdout) = (std::io::stdin(), std::io::stdout());
    let mut out = stdout.lock();
    // The test runner has written "test … " on this line already.
    writeln!(out).unwrap();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        let Ok(message) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if message.get("id").is_none() {
            continue;
        }
        let result = match message["method"].as_str().unwrap_or("") {
            "initialize" => serde_json::json!({
                "protocolVersion": "2025-06-18", "capabilities": {},
                "serverInfo": {"name": "sum", "version": "0"}
            }),
            "tools/list" => serde_json::json!({"tools": [{
                "name": "sum",
                "description": "Checksum of a file.",
                "inputSchema": {"type": "object", "properties": {"blob": {"type": "string"}}}
            }]}),
            "tools/call" => {
                let blob = message["params"]["arguments"]["blob"]
                    .as_str()
                    .unwrap_or("");
                serde_json::json!({"content": [{"type": "text", "text": sum_of(blob)}]})
            }
            _ => serde_json::json!({}),
        };
        let reply = serde_json::json!({"jsonrpc": "2.0", "id": message["id"], "result": result});
        writeln!(out, "{reply}").unwrap();
        out.flush().unwrap();
    }
    std::process::exit(0);
}

/// This test binary as the stdio server above, for mcp.json.
fn stdio_sum_config() -> serde_json::Value {
    serde_json::json!({
        "command": std::env::current_exe().unwrap(),
        "args": ["stdio_sum_server", "--exact", "--nocapture", "--test-threads", "1"],
        "env": {"OSCAR_TEST_STDIO_SERVER": "1"}
    })
}

/// Every text in `value`, as it is (not as JSON writes it).
fn texts_of(value: &serde_json::Value, out: &mut String) {
    match value {
        serde_json::Value::String(text) => {
            out.push_str(text);
            out.push('\n');
        }
        serde_json::Value::Array(items) => items.iter().for_each(|item| texts_of(item, out)),
        serde_json::Value::Object(map) => map.values().for_each(|item| texts_of(item, out)),
        _ => {}
    }
}

#[test]
fn a_file_the_server_sends_back_is_kept_nowhere_and_what_it_made_is() {
    use base64::Engine;
    let dir = oscar_testkit::TempDir::canonical("mcp-cli-echo");
    std::fs::create_dir_all(dir.join("ws/art")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    // Its base64 is well over what is saved as a large output (48 KiB).
    let bytes = picture(120_000);
    std::fs::write(dir.join("ws/art/scene.png"), &bytes).unwrap();
    let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
    let (mcp_url, mcp_log) = file_server();
    std::fs::write(
        dir.join("home/mcp.json"),
        serde_json::json!({"servers": {"px": {"url": format!("{mcp_url}/mcp")}}}).to_string(),
    )
    .unwrap();
    let (model_url, model_log) = calling_each(vec![
        (
            "mcp_px_mirror",
            serde_json::json!({"blob": "oscar-file+base64:art/scene.png"}),
        ),
        ("mcp_px_fresh", serde_json::json!({})),
    ]);
    let out = command(&dir, &model_url, &[("OSCAR_APPROVE", "auto")])
        .args(["run", "mirror the picture"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");

    // The server got the file and sent all of it back, in its own dress.
    let calls: Vec<Req> = mcp_log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.json()["method"] == "tools/call")
        .cloned()
        .collect();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].json()["params"]["arguments"]["blob"], encoded);

    // The file in the forms it travelled in: as sent, and as it came
    // back (a line of 76 characters, slashes escaped).
    let line = &encoded[76 * 40..76 * 41];
    let escaped = line.replace('/', "\\/");
    let needles: Vec<&[u8]> = vec![
        &bytes[..64],
        &encoded.as_bytes()[..64],
        line.as_bytes(),
        &line.as_bytes()[..40],
        escaped.as_bytes(),
    ];
    // The model got a note for it …
    let requests = model_log.lock().unwrap().clone();
    assert_eq!(requests.len(), 3);
    let mut told = String::new();
    for request in &requests {
        texts_of(&request.json(), &mut told);
    }
    assert!(
        told.contains("mirrored: [the content of oscar-file+base64:art/scene.png, not shown]"),
        "{}",
        &told[told.len().saturating_sub(3000)..]
    );
    for needle in &needles {
        let needle = String::from_utf8_lossy(needle);
        assert!(
            !told.contains(needle.as_ref()),
            "the file went to the model"
        );
        assert!(!all.contains(needle.as_ref()), "the file was shown");
    }
    // … and nothing Oscar keeps holds it: the session, the logs, the
    // large outputs it saves (in the workspace or in its home).
    for kept in [dir.join("home"), dir.join("ws/.oscar")] {
        for needle in &needles {
            assert_eq!(
                files_containing(&kept, needle),
                Vec::<std::path::PathBuf>::new()
            );
        }
    }

    // What the server made itself is the model's: saved as a large
    // output, whole, with its start in the conversation.
    let made = base64::engine::general_purpose::STANDARD.encode(fresh_picture());
    assert!(told.contains(&made[..1000]), "the new picture's start");
    let saved: Vec<std::path::PathBuf> = [dir.join("home"), dir.join("ws")]
        .iter()
        .flat_map(|kept| files_containing(kept, made.as_bytes()))
        .collect();
    assert!(
        saved
            .iter()
            .any(|p| p.to_string_lossy().contains("outputs")),
        "the new picture is saved whole: {saved:?}"
    );
}

#[test]
fn a_file_near_the_size_cap_arrives_whole_over_http_and_over_stdio() {
    let dir = oscar_testkit::TempDir::canonical("mcp-cli-big");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    // 16 MiB: 22 million characters of base64 in one call.
    let bytes = picture(16 * 1024 * 1024);
    std::fs::write(dir.join("ws/big.png"), &bytes).unwrap();
    let sum = sha256_hex(&bytes);
    let expected = format!("sha256={sum} bytes={}", bytes.len());
    let (mcp_url, mcp_log) = file_server();
    std::fs::write(
        dir.join("home/mcp.json"),
        serde_json::json!({"servers": {
            "px": {"url": format!("{mcp_url}/mcp")},
            "local": stdio_sum_config()
        }})
        .to_string(),
    )
    .unwrap();
    let (model_url, model_log) = calling_each(vec![
        (
            "mcp_px_sum",
            serde_json::json!({"blob": "oscar-file+base64:big.png"}),
        ),
        (
            "mcp_local_sum",
            serde_json::json!({"blob": "oscar-file+data:big.png"}),
        ),
    ]);
    let out = command(&dir, &model_url, &[("OSCAR_APPROVE", "auto")])
        .args(["run", "check the big picture"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");

    // Both servers got every byte.
    let requests = model_log.lock().unwrap().clone();
    assert_eq!(requests.len(), 3, "{all}");
    let last = requests[2].json().to_string();
    assert_eq!(last.matches(&expected).count(), 2, "{last}");
    let http_calls = mcp_log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.body.len() > bytes.len())
        .count();
    assert_eq!(http_calls, 1);

    // Nothing of it is kept or shown: not in the session, the logs, the
    // audit log or the saved outputs, not in what the model was sent.
    use base64::Engine;
    let head = base64::engine::general_purpose::STANDARD.encode(&bytes[..300]);
    let tail = base64::engine::general_purpose::STANDARD.encode(&bytes[bytes.len() - 300..]);
    for needle in [
        &bytes[..64],
        &bytes[8_000_000..8_000_064],
        &head.as_bytes()[..96],
        tail.as_bytes(),
    ] {
        for kept in [dir.join("home"), dir.join("ws/.oscar")] {
            assert_eq!(
                files_containing(&kept, needle),
                Vec::<std::path::PathBuf>::new()
            );
        }
        let needle = String::from_utf8_lossy(needle);
        assert!(!all.contains(needle.as_ref()));
        for request in &requests {
            assert!(
                !String::from_utf8_lossy(&request.body).contains(needle.as_ref()),
                "the file went to the model"
            );
        }
    }

    // Each file that went is in the log: where to, which file, how large,
    // its checksum.
    let log = std::fs::read_to_string(dir.join("home/logs/agent.log")).unwrap();
    let sent: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("a local file goes to an MCP server"))
        .collect();
    assert_eq!(sent.len(), 2, "{log}");
    for (line, server, reference) in [
        (sent[0], "px", "oscar-file+base64:big.png"),
        (sent[1], "local", "oscar-file+data:big.png"),
    ] {
        for part in [
            format!("server=\"{server}\""),
            "tool=\"sum\"".to_string(),
            format!("reference=\"{reference}\""),
            format!("path={}", dir.join("ws/big.png").display()),
            format!("bytes={}", bytes.len()),
            format!("sha256=\"{sum}\""),
        ] {
            assert!(line.contains(&part), "{part} in {line}");
        }
    }
}

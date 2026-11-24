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

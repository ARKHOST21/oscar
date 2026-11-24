//! `oscar mcp serve`: the real binary speaking MCP on stdio, with a scripted
//! model server. Sessions are listed, searched and read (redacted); a prompt
//! sent to a session runs under the approval rules with nobody asked:
//! dangerous commands are refused, and with approvals `ask` it never runs.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const KEY: &str = "sk-or-v1-MCPSERVE0000000000000000000000000001";

/// A prompt naming "danger" asks for a recursive delete; after a tool
/// result the server reports it; anything else is echoed back.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find(&buf, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            let start = find(&buf, b"\r\n\r\n").map(|p| p + 4).unwrap_or(0);
            let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or(Value::Null);
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let last = messages.last().cloned().unwrap_or(Value::Null);
            let user = messages
                .iter()
                .rev()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_string();
            let delta = if last["role"] == "tool" {
                json!({"content": format!("tool said: {}", last["content"].as_str().unwrap_or(""))})
            } else if user.contains("make the folder") {
                json!({"tool_calls": [{"index": 0, "id": "c2", "function": {
                    "name": "bash", "arguments": "{\"command\": \"mkdir made-by-mcp\"}"}}]})
            } else if user.contains("danger") {
                json!({"tool_calls": [{"index": 0, "id": "c1", "function": {
                    "name": "bash", "arguments": "{\"command\": \"rm -r build\"}"}}]})
            } else {
                json!({"content": format!("echo: {user}")})
            };
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {}\n\ndata: [DONE]\n\n",
                json!({"choices": [{"delta": delta}]})
            );
            let _ = stream.write_all(out.as_bytes());
        }
    });
    addr
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

struct Peer {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next: u64,
}

impl Peer {
    /// `approve`: the `--approve` flag, or "" for none (the built-in
    /// default).
    fn start(dir: &std::path::Path, url: &str, approve: &str) -> Self {
        let flag: &[&str] = if approve.is_empty() {
            &[]
        } else {
            &["--approve", approve]
        };
        let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
            .current_dir(dir.join("ws"))
            .env("OSCAR_HOME", dir.join("home"))
            .env_remove("OSCAR_APPROVE")
            .env_remove("OSCAR_UNATTENDED_APPROVE")
            .env_remove("OSCAR_WORKSPACE")
            .env("OPENAI_API_KEY", "test")
            .env("OPENAI_BASE_URL", url)
            .env("OPENAI_MODEL", "fake")
            .env("OSCAR_REVIEW", "0")
            .args(flag)
            .args(["mcp", "serve"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Self {
            child,
            stdin,
            stdout,
            next: 1,
        }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next;
        self.next += 1;
        let line = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        writeln!(self.stdin, "{line}").unwrap();
        self.stdin.flush().unwrap();
        let mut answer = String::new();
        self.stdout.read_line(&mut answer).unwrap();
        let answer: Value = serde_json::from_str(&answer).expect(&answer);
        assert_eq!(answer["id"], id, "{answer}");
        answer
    }

    fn call(&mut self, tool: &str, arguments: Value) -> (String, bool) {
        let answer = self.request("tools/call", json!({"name": tool, "arguments": arguments}));
        let result = &answer["result"];
        (
            result["content"][0]["text"]
                .as_str()
                .unwrap_or_default()
                .to_string(),
            result["isError"] == true,
        )
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn setup(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("mcp-serve-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    dir
}

#[test]
fn sessions_are_listed_searched_read_and_prompted() {
    let url = model();
    let dir = setup("auto");
    let mut peer = Peer::start(&dir, &url, "auto");
    let init = peer.request(
        "initialize",
        json!({"protocolVersion": "2025-06-18", "capabilities": {},
               "clientInfo": {"name": "test", "version": "0"}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["serverInfo"]["name"], "oscar");
    // A notification gets no answer; the next request is answered next.
    writeln!(
        peer.stdin,
        "{}",
        json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
    )
    .unwrap();
    let tools = peer.request("tools/list", json!({}));
    let names: Vec<&str> = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "sessions_list",
            "sessions_search",
            "session_messages",
            "session_send"
        ]
    );

    // A new session, with a key in it.
    let (text, error) = peer.call(
        "session_send",
        json!({"prompt": format!("remember zebra {KEY}")}),
    );
    assert!(!error, "{text}");
    assert!(text.contains("echo: remember zebra"), "{text}");
    assert!(!text.contains(KEY), "{text}");
    let session = text
        .split("[session ")
        .nth(1)
        .and_then(|t| t.split(';').next())
        .unwrap()
        .to_string();

    let (list, _) = peer.call("sessions_list", json!({}));
    assert!(list.contains(&session), "{list}");
    let (found, _) = peer.call("sessions_search", json!({"query": "zebra"}));
    assert!(found.contains(&session), "{found}");
    let (read, error) = peer.call("session_messages", json!({"session": session}));
    assert!(!error, "{read}");
    assert!(
        read.contains("remember zebra") && read.contains("echo:"),
        "{read}"
    );
    assert!(!read.contains(KEY), "the key must be redacted: {read}");

    // The same session again, then a dangerous command: refused, no person.
    let (text, _) = peer.call(
        "session_send",
        json!({"session": session, "prompt": "danger: clean the build"}),
    );
    assert!(text.contains("outcome refused"), "{text}");
    assert!(text.contains("dangerous command refused"), "{text}");
    let (read, _) = peer.call("session_messages", json!({"session": session, "limit": 50}));
    assert!(
        read.contains("remember zebra") && read.contains("danger"),
        "{read}"
    );

    let (missing, error) = peer.call("session_messages", json!({"session": "nope-nope"}));
    assert!(error && missing.contains("no session matches"), "{missing}");
    let unknown = peer.request("bogus/method", json!({}));
    assert_eq!(unknown["error"]["code"], -32601);
    drop(peer);
}

#[test]
fn ask_mode_prompts_are_refused_without_a_terminal() {
    let url = model();
    let dir = setup("ask");
    let mut peer = Peer::start(&dir, &url, "ask");
    peer.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    let (text, error) = peer.call("session_send", json!({"prompt": "hello"}));
    assert!(error, "{text}");
    assert!(text.contains("needs a person at a terminal"), "{text}");
    // Nothing ran: no session was made.
    let (list, _) = peer.call("sessions_list", json!({}));
    assert_eq!(list.trim(), "[]");
    drop(peer);
}

#[test]
fn prompts_follow_the_unattended_policy_not_the_interactive_mode() {
    let url = model();
    // The built-in default (`auto` for people) is `never` for nobody.
    let dir = setup("default");
    let mut peer = Peer::start(&dir, &url, "");
    peer.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    let (text, _) = peer.call("session_send", json!({"prompt": "make the folder"}));
    assert!(text.contains("refused"), "{text}");
    assert!(!dir.join("ws/made-by-mcp").exists(), "{text}");
    drop(peer);

    // `approve = auto` chosen, but `unattended_approve = never` wins.
    let dir = setup("unattended-never");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "unattended_approve = \"never\"\n",
    )
    .unwrap();
    let mut peer = Peer::start(&dir, &url, "auto");
    peer.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    let (text, _) = peer.call("session_send", json!({"prompt": "make the folder"}));
    assert!(text.contains("refused"), "{text}");
    assert!(!dir.join("ws/made-by-mcp").exists(), "{text}");
    drop(peer);

    // `approve = auto` chosen and nothing else said: auto, as for cron.
    let dir = setup("chosen-auto");
    let mut peer = Peer::start(&dir, &url, "auto");
    peer.request("initialize", json!({"protocolVersion": "2025-06-18"}));
    let (text, error) = peer.call("session_send", json!({"prompt": "make the folder"}));
    assert!(!error, "{text}");
    assert!(dir.join("ws/made-by-mcp").is_dir(), "{text}");
    drop(peer);
}

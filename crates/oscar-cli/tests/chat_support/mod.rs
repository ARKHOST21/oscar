//! Shared by the chat gateway tests: scripted models and the gateway
//! process.

#![allow(dead_code)]

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

/// A model server: `script` maps each request body to the delta to stream.
pub fn scripted(script: fn(&Value) -> Value) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= p + 4 + len {
                            break;
                        }
                    }
                }
                let start = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_default();
                let delta = script(&body);
                let chunk = json!({"choices": [{"delta": delta}]});
                let out = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    url
}

/// The last user message's text.
pub fn last_user(body: &Value) -> String {
    body["messages"]
        .as_array()
        .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

/// "echo: <text>"; a message with "long" gets a reply of about 9000
/// characters in paragraphs; "slow" waits 8 s first.
pub fn echo_model() -> String {
    scripted(|body| {
        let last = last_user(body);
        if last.contains("slow") {
            std::thread::sleep(Duration::from_secs(8));
        }
        if last.contains("long") {
            let paragraph = format!("{}\n\n", "lorem ipsum ".repeat(60).trim_end());
            return json!({"content": format!("start {}end", paragraph.repeat(13))});
        }
        json!({"content": format!("echo: {last}")})
    })
}

/// Asks for `write_file` a.txt, then b.txt, then answers "done".
pub fn two_writes_model() -> String {
    scripted(|body| {
        let tools = body["messages"]
            .as_array()
            .map(|m| m.iter().filter(|x| x["role"] == "tool").count())
            .unwrap_or(0);
        match tools {
            0 => json!({"tool_calls":[{"index":0,"id":"w1","function":{
                "name":"write_file","arguments":"{\"path\":\"a.txt\",\"content\":\"a\"}"}}]}),
            1 => json!({"tool_calls":[{"index":0,"id":"w2","function":{
                "name":"write_file","arguments":"{\"path\":\"b.txt\",\"content\":\"b\"}"}}]}),
            _ => json!({"content": "done"}),
        }
    })
}

/// Calls `clarify` once, then answers with what the user chose.
/// Runs one dangerous command for what it is asked ("build": `rm -rf
/// build`, "dist": `rm -rf dist`, "permissions": `chmod -R`), then says
/// what the tool said ("tool said: …").
pub fn dangerous_model() -> String {
    scripted(|body| {
        if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
            return json!({"content": "Cleaning"});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        if let Some(last) = messages.last().filter(|m| m["role"] == "tool") {
            return json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )});
        }
        let command = match last_user(body) {
            asked if asked.contains("build") => "rm -rf build",
            asked if asked.contains("dist") => "rm -rf dist",
            asked if asked.contains("permissions") => "chmod -R 755 .",
            asked => return json!({"content": format!("echo: {asked}")}),
        };
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
            "function": {"name": "bash",
                "arguments": json!({"command": command}).to_string()}}]})
    })
}

/// The three buttons under an approval that may be allowed for the
/// session.
pub const THREE_BUTTONS: [&str; 3] = ["✅ Allow once", "🔁 Allow for this session", "❌ Deny"];

/// What a room is told when a dangerous call ran under a session grant
/// given just before.
pub const GRANT_NOTE: &str = "🔁 bash: allowed by your session approval, 60 min left";

/// Wait until `found`, or fail with `what` and the gateway's log.
pub fn until(what: &str, gw: &Proc, found: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + Duration::from_secs(40);
    while !found() {
        assert!(
            std::time::Instant::now() < deadline,
            "{what}; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A folder with a file in it under the workspace of `dir`.
pub fn work_folder(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join("ws").join(name);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("out.o"), "x").unwrap();
    path
}

pub fn clarify_model() -> String {
    scripted(|body| {
        let tool_result = body["messages"]
            .as_array()
            .and_then(|m| m.last().filter(|x| x["role"] == "tool").cloned());
        match tool_result {
            None => json!({"tool_calls":[{"index":0,"id":"q1","function":{
                "name":"clarify","arguments":"{\"questions\":[{\"question\":\"Deploy where?\",\"choices\":[\"staging\",\"production\"]}]}"}}]}),
            Some(t) => {
                let v: Value =
                    serde_json::from_str(t["content"].as_str().unwrap_or("{}")).unwrap_or_default();
                json!({"content": format!(
                    "answer: {} ({})",
                    v["responses"][0]["user_response"].as_str().unwrap_or("-"),
                    v["outcome"].as_str().unwrap_or("-")
                )})
            }
        }
    })
}

/// Requests the media services received: (path, body).
pub type Log = std::sync::Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>;

/// One server for everything Oscar calls besides the chat platform:
/// - `/chat/completions`: the model. It answers "echo: <last user text> |
///   images: <n>"; "speak" makes it call `text_to_speech` first, "chart"
///   makes it call `send_file` on `chart.png`; after a tool it says "done".
/// - `/audio/speech`: TTS, answers fake MP3 bytes.
/// - `/audio/transcriptions`: STT, answers "turn on the lights".
pub fn media_services() -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Default::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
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
                let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + 4 + len {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let path = head
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split(' ')
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let body = buf[head_end + 4..].to_vec();
                seen.lock().unwrap().push((path.clone(), body.clone()));
                let (kind, reply): (&str, Vec<u8>) = if path.ends_with("/audio/speech") {
                    ("audio/mpeg", b"ID3-fake-speech".to_vec())
                } else if path.ends_with("/audio/transcriptions") {
                    (
                        "application/json",
                        br#"{"text":"turn on the lights"}"#.to_vec(),
                    )
                } else {
                    ("text/event-stream", media_model(&body).into_bytes())
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        reply.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.write_all(&reply);
            });
        }
    });
    (url, log)
}

fn media_model(body: &[u8]) -> String {
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let chunk = |delta: Value, finish: Option<&str>| {
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": delta, "finish_reason": finish}]})
        )
    };
    if messages.last().is_some_and(|m| m["role"] == "tool") {
        return chunk(json!({"content": "done"}), Some("stop"));
    }
    let last = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .cloned()
        .unwrap_or_default();
    let (text, images) = match &last["content"] {
        Value::String(s) => (s.clone(), 0),
        Value::Array(parts) => (
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(" "),
            parts.iter().filter(|p| p["type"] == "image_url").count(),
        ),
        _ => (String::new(), 0),
    };
    let call = |name: &str, args: Value| {
        chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": name, "arguments": args.to_string()}}]}),
            Some("tool_calls"),
        )
    };
    if text.contains("speak") {
        return call("text_to_speech", json!({"text": "hello there"}));
    }
    if text.contains("chart") {
        return call("send_file", json!({"path": "chart.png"}));
    }
    chunk(
        json!({"content": format!("echo: {text} | images: {images}")}),
        Some("stop"),
    )
}

/// The gateway process; killed on drop.
pub struct Proc {
    pub child: Child,
    pub dir: PathBuf,
}

impl Proc {
    pub fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("serve.log")).unwrap_or_default()
    }

    pub fn stop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A fresh test directory (home and workspace inside).
pub fn fresh_dir(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("chat-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    dir
}

/// Run `oscar <args>` to completion: (success, stdout, stderr).
pub fn run(dir: &Path, env: &[(&str, String)], args: &[&str]) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_MODEL", "fake");
    for (k, v) in env {
        command.env(k, v);
    }
    let out = command.args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Run `oscar <args>` in `dir` with only `env` (plus the model) set.
pub fn spawn(dir: &Path, model: &str, env: &[(&str, String)], args: &[&str]) -> Proc {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0");
    for (k, v) in env {
        command.env(k, v);
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("serve.log"))
        .unwrap();
    let child = command
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::from(log))
        .spawn()
        .unwrap();
    Proc {
        child,
        dir: dir.to_path_buf(),
    }
}

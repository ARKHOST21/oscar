//! Gemini on its OpenAI-compatible endpoint, through the real binary: tool
//! calls come whole and unnumbered (parallel ones too), the first carries a
//! thought signature in `extra_content`, and every later request of the
//! task must send each signature back on its call or Gemini refuses it with
//! a 400. A fake server holds Oscar to that.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<Value>>>;

/// The signatures this fake hands out, by call id.
fn signature(id: &str) -> String {
    format!("SIG-{id}")
}

/// Why a request would be refused: a call made earlier in this turn whose
/// signature did not come back unchanged.
fn missing_signature(messages: &[Value]) -> Option<String> {
    let start = messages
        .iter()
        .rposition(|m| m["role"] == "user")
        .map(|i| i + 1)
        .unwrap_or(0);
    for m in &messages[start..] {
        let Some(calls) = m["tool_calls"].as_array() else {
            continue;
        };
        // Gemini signs the first call of each step.
        if let Some(first) = calls.first() {
            let id = first["id"].as_str().unwrap_or_default();
            if first["extra_content"]["google"]["thought_signature"].as_str()
                != Some(signature(id).as_str())
            {
                return Some(id.to_string());
            }
        }
    }
    None
}

fn gemini() -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let head_end = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(p);
                }
            };
            let Some(head_end) = head_end else { continue };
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
            let body: Value = serde_json::from_slice(&buf[head_end + 4..]).unwrap_or_default();
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let reply = |status: &str, kind: &str, out: String| {
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                )
            };
            if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
                let out = format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    json!({"choices": [{"delta": {"content": "Server check"}, "finish_reason": "stop"}]})
                );
                let _ = stream.write_all(reply("200 OK", "text/event-stream", out).as_bytes());
                continue;
            }
            log.lock().unwrap().push(body.clone());
            if let Some(id) = missing_signature(&messages) {
                let error = json!({"error": {"code": 400, "status": "INVALID_ARGUMENT",
                    "message": format!("Function call is missing a thought_signature in functionCall parts. Call {id}.")}})
                .to_string();
                let _ = stream
                    .write_all(reply("400 Bad Request", "application/json", error).as_bytes());
                continue;
            }
            let start = messages
                .iter()
                .rposition(|m| m["role"] == "user")
                .map(|i| i + 1)
                .unwrap_or(0);
            let results = messages[start..]
                .iter()
                .filter(|m| m["role"] == "tool")
                .count();
            let call = |id: &str, path: &str, signed: bool| {
                let mut c = json!({"id": id, "type": "function",
                    "function": {"name": "read_file", "arguments": format!("{{\"path\":\"{path}\"}}")}});
                if signed {
                    c["extra_content"] = json!({"google": {"thought_signature": signature(id)}});
                }
                json!({"choices": [{"delta": {"tool_calls": [c]}}]})
            };
            // As Gemini streams: each call whole, no `index`, "stop" at the end.
            let chunks: Vec<Value> = match results {
                0 => vec![
                    call("c1", "uptime.txt", true),
                    call("c2", "disk.txt", false),
                    json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
                ],
                2 => vec![
                    call("c3", "memory.txt", true),
                    json!({"choices": [{"delta": {}, "finish_reason": "stop"}]}),
                ],
                _ => vec![
                    json!({"choices": [{"delta": {"content": "gemini done"}, "finish_reason": "stop"}]}),
                ],
            };
            let mut out = String::new();
            for c in chunks {
                out.push_str(&format!("data: {c}\n\n"));
            }
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(reply("200 OK", "text/event-stream", out).as_bytes());
        }
    });
    (url, seen)
}

#[test]
fn a_gemini_task_sends_each_thought_signature_back_and_keeps_parallel_calls_apart() {
    let dir = oscar_testkit::TempDir::new("gemini-signatures");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    for (file, text) in [
        ("uptime.txt", "up 10 days"),
        ("disk.txt", "40% used"),
        ("memory.txt", "5G of 16G"),
    ] {
        std::fs::write(dir.join("ws").join(file), text).unwrap();
    }
    let (url, seen) = gemini();
    // GEMINI_TEST_BIN: another oscar binary to run the same (an older
    // release, to see the fake refuse it).
    let bin = std::env::var("GEMINI_TEST_BIN").unwrap_or(env!("CARGO_BIN_EXE_oscar").into());
    let out = Command::new(bin)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &*dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OSCAR_PROVIDER", "gemini")
        .env("GEMINI_API_KEY", "test")
        .env("GEMINI_BASE_URL", &url)
        .env("OSCAR_MODEL", "gemini-3-flash")
        .env("OSCAR_REVIEW", "0")
        .args([
            "run",
            "--format",
            "json",
            "check the server from the three files",
        ])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let reply: Value = serde_json::from_str(stdout.trim()).unwrap_or_default();
    assert_eq!(reply["text"], "gemini done", "{stdout}\n{stderr}");
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(bodies.len(), 3, "two steps and the answer, none refused");
    // The parallel pair stayed two calls, the signature on its own call.
    let step = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m.get("tool_calls").is_some())
        .cloned()
        .unwrap();
    let calls = step["tool_calls"].as_array().unwrap();
    assert_eq!(calls.len(), 2, "{step}");
    assert_eq!(
        calls[0]["function"]["arguments"],
        "{\"path\":\"uptime.txt\"}"
    );
    assert_eq!(calls[1]["function"]["arguments"], "{\"path\":\"disk.txt\"}");
    assert_eq!(
        calls[0]["extra_content"]["google"]["thought_signature"],
        "SIG-c1"
    );
    assert!(calls[1].get("extra_content").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

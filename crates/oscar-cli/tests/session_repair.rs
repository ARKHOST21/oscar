//! A session interrupted while a tool call was pending is repaired before its
//! history reaches the provider. The fake endpoint below rejects the broken
//! shape with HTTP 400, exactly as OpenAI-compatible APIs do.

use oscar_core::{Message, ToolCall};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// OpenAI's rule: an assistant message with `tool_calls` must be followed by
/// a `tool` message for every call id before any other message.
fn shape_error(messages: &[serde_json::Value]) -> Option<String> {
    let mut i = 0;
    while i < messages.len() {
        let calls: Vec<String> = messages[i]["tool_calls"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|c| c["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        if messages[i]["role"] == "assistant" && !calls.is_empty() {
            let mut j = i + 1;
            let mut answered = Vec::new();
            while j < messages.len() && messages[j]["role"] == "tool" {
                answered.push(
                    messages[j]["tool_call_id"]
                        .as_str()
                        .unwrap_or("")
                        .to_string(),
                );
                j += 1;
            }
            if let Some(missing) = calls.iter().find(|id| !answered.contains(id)) {
                return Some(format!(
                    "An assistant message with 'tool_calls' must be followed by tool messages \
                     responding to each 'tool_call_id'. The following tool_call_ids did not have \
                     response messages: {missing}"
                ));
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

/// Fake chat-completions endpoint: 400 for an invalid history, otherwise a
/// one-line answer. Records every request body.
fn strict_provider() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let body_start = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    while buf.len() < pos + 4 + len {
                        let n = stream.read(&mut tmp).unwrap_or(0);
                        if n == 0 {
                            break;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    break Some(pos + 4);
                }
            };
            let Some(start) = body_start else { continue };
            let body: serde_json::Value =
                serde_json::from_slice(&buf[start..]).unwrap_or(serde_json::Value::Null);
            log.lock().unwrap().push(body.clone());
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let reply = match shape_error(&messages) {
                Some(error) => {
                    let payload = serde_json::json!({"error": {"message": error, "type": "invalid_request_error"}})
                        .to_string();
                    format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{payload}",
                        payload.len()
                    )
                }
                None => {
                    let delta =
                        serde_json::json!({"choices":[{"delta":{"content":"Created test.txt."}}]});
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\ndata: {delta}\n\ndata: [DONE]\n\n"
                    )
                }
            };
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, seen)
}

#[test]
fn an_interrupted_session_is_repaired_and_the_next_turn_succeeds() {
    let dir = oscar_testkit::TempDir::new("repair-e2e");
    let home = dir.join("home");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let session = "matrix-ca47bcea2513c8cc";

    // The poisoned session: a write_file call that never got a result,
    // followed by the user's next messages.
    {
        let store = oscar_state::Store::open(home.join("oscar.db")).unwrap();
        store
            .create_session_with_id(session, "fake", "/ws")
            .unwrap();
        store
            .append(session, &Message::user("create test.txt"))
            .unwrap();
        store
            .append(
                session,
                &Message::assistant(
                    "",
                    vec![ToolCall {
                        id: "call_dBMDIUEVU2eOcFCWon9IB900".into(),
                        name: "write_file".into(),
                        arguments: serde_json::json!({"path":"test.txt","content":"ok"}),
                    }],
                ),
            )
            .unwrap();
        for text in ["✅️", "done?"] {
            store.append(session, &Message::user(text)).unwrap();
        }
        // Without the repair, this history is what the provider would get.
        let raw: Vec<serde_json::Value> = store
            .messages(session)
            .unwrap()
            .iter()
            .map(|m| serde_json::to_value(m).unwrap())
            .collect();
        assert!(
            shape_error(&raw).is_some(),
            "the fixture must be rejected by the strict provider before repair"
        );
    }

    let (url, seen) = strict_provider();
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", &home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args([
            "run",
            "create a file called test.txt with the text ok",
            "--session",
            session,
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "run failed:\n{stderr}");
    assert!(
        stderr.contains("repaired 1 interrupted tool call"),
        "repair not reported: {stderr}"
    );
    let v: serde_json::Value =
        serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap();
    assert_eq!(v["text"], "Created test.txt.");

    // The provider got a valid history with the synthetic result in place.
    let requests = seen.lock().unwrap().clone();
    assert_eq!(requests.len(), 1, "one provider call, accepted first time");
    let sent = requests[0]["messages"].as_array().unwrap();
    assert!(shape_error(sent).is_none());
    let synthetic = sent
        .iter()
        .find(|m| m["tool_call_id"] == "call_dBMDIUEVU2eOcFCWon9IB900")
        .expect("synthetic tool result sent");
    assert_eq!(synthetic["role"], "tool");
    assert!(
        synthetic["content"]
            .as_str()
            .unwrap()
            .starts_with("interrupted before completion")
    );

    // A second turn on the same session repairs nothing more.
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", &home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(["run", "thanks", "--session", session, "--json"])
        .args(["--workspace", ws.to_str().unwrap()])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(!stderr.contains("repaired"), "repaired twice: {stderr}");
    let store = oscar_state::Store::open(home.join("oscar.db")).unwrap();
    let tools = store
        .messages(session)
        .unwrap()
        .iter()
        .filter(|m| m.tool_call_id.as_deref() == Some("call_dBMDIUEVU2eOcFCWon9IB900"))
        .count();
    assert_eq!(tools, 1, "synthetic result duplicated");
    let _ = std::fs::remove_dir_all(&dir);
}

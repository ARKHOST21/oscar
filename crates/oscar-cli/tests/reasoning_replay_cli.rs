//! Through the real binary: a thinking model (reasoning streamed as
//! `reasoning_content`, as GLM and DeepSeek do) gets the reasoning of each
//! of its replies back on the next steps, so it keeps its plan, and on
//! later turns too, also when the conversation is continued from the saved
//! session in a new process.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Seen = Arc<Mutex<Vec<Value>>>;

/// Three `read_file` calls per task (each after its own reasoning), then
/// an answer; every request body is kept. Requests without tools (a title)
/// get words.
fn thinking_model() -> (String, Seen) {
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
            let chunks: Vec<Value> = if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
                vec![json!({"choices": [{"delta": {"content": "Notes"}, "finish_reason": "stop"}]})]
            } else {
                log.lock().unwrap().push(body.clone());
                let start = messages
                    .iter()
                    .rposition(|m| m["role"] == "user")
                    .map(|i| i + 1)
                    .unwrap_or(0);
                let made = messages[start..]
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .count();
                let task = messages.iter().filter(|m| m["role"] == "user").count();
                if made < 3 {
                    let step = made + 1;
                    vec![
                        json!({"choices": [{"delta": {"reasoning_content":
                            format!("task {task} plan: read part {step}, then part {}", step + 1)}}]}),
                        json!({"choices": [{"delta": {"tool_calls": [{"index": 0,
                            "id": format!("t{task}s{step}"), "type": "function",
                            "function": {"name": "read_file",
                                "arguments": format!("{{\"path\":\"part{step}.txt\"}}")}}]}}]}),
                        json!({"choices": [{"finish_reason": "tool_calls", "delta": {}}]}),
                    ]
                } else {
                    vec![
                        json!({"choices": [{"delta": {"reasoning_content": "all three read"}}]}),
                        json!({"choices": [{"delta": {"content": format!("task {task} done")},
                            "finish_reason": "stop"}]}),
                    ]
                }
            };
            let mut out = String::new();
            for c in chunks {
                out.push_str(&format!("data: {c}\n\n"));
            }
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                )
                .as_bytes(),
            );
        }
    });
    (url, seen)
}

fn run(dir: &std::path::Path, url: &str, args: &[&str]) -> (bool, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "glm-5.3-flash")
        .env("OSCAR_REVIEW", "0")
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// The reasoning each assistant tool-call message carried back.
fn carried(body: &Value) -> Vec<Option<String>> {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "assistant" && m.get("tool_calls").is_some())
        .map(|m| {
            m.get("reasoning_content")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect()
}

#[test]
fn a_task_keeps_its_reasoning_between_tool_calls_and_across_a_reloaded_session() {
    let dir = oscar_testkit::TempDir::new("reasoning-replay");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    for i in 1..=3 {
        std::fs::write(dir.join(format!("ws/part{i}.txt")), format!("part {i}\n")).unwrap();
    }
    let (url, seen) = thinking_model();
    let (ok, out, err) = run(
        &dir,
        &url,
        &[
            "run",
            "--new-session-id",
            "replay-1",
            "--format",
            "json",
            "read the three parts",
        ],
    );
    assert!(ok, "{out}{err}");
    let reply: Value = serde_json::from_str(out.trim()).unwrap_or_default();
    assert_eq!(reply["text"], "task 1 done", "{out}");
    let bodies = seen.lock().unwrap().clone();
    assert_eq!(bodies.len(), 4, "three steps and the answer");
    assert_eq!(carried(&bodies[0]), Vec::<Option<String>>::new());
    let plan = |step: usize| {
        Some(format!(
            "task 1 plan: read part {step}, then part {}",
            step + 1
        ))
    };
    assert_eq!(carried(&bodies[1]), [plan(1)]);
    assert_eq!(carried(&bodies[3]), [plan(1), plan(2), plan(3)]);
    // Stored with the session: each tool call's reasoning, not the answer's.
    {
        let store = oscar_state::Store::open(dir.join("home").join("oscar.db")).unwrap();
        let saved = store.messages("replay-1").unwrap();
        let kept: Vec<Option<String>> = saved
            .iter()
            .filter(|m| m.role == oscar_core::Role::Assistant)
            .map(|m| {
                m.provider_items
                    .as_ref()
                    .and_then(|p| p.items.first())
                    .and_then(|i| i["reasoning_content"].as_str())
                    .map(str::to_string)
            })
            .collect();
        assert_eq!(
            kept,
            [
                plan(1),
                plan(2),
                plan(3),
                Some("all three read".to_string())
            ],
            "{kept:?}"
        );
    }

    // The saved session, continued in a new process: the first task's
    // reasoning was stored with it and goes back too, with the new task's.
    seen.lock().unwrap().clear();
    let (ok, out, err) = run(
        &dir,
        &url,
        &[
            "run",
            "--session",
            "replay-1",
            "--format",
            "json",
            "read them again",
        ],
    );
    assert!(ok, "{out}{err}");
    let bodies = seen.lock().unwrap().clone();
    let last = carried(bodies.last().unwrap());
    assert_eq!(last.len(), 6, "{last:?}");
    assert_eq!(
        last[..3].to_vec(),
        [plan(1), plan(2), plan(3)],
        "old turn: {last:?}"
    );
    assert_eq!(
        last[3..].to_vec(),
        (1..=3)
            .map(|s| Some(format!("task 2 plan: read part {s}, then part {}", s + 1)))
            .collect::<Vec<_>>()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_matrix_task_keeps_its_reasoning_between_tool_calls() {
    use fake_homeserver::FakeHomeserver;
    const ROOM: &str = "!room:test";
    const OSCAR: &str = "@oscar:test";
    const YURI: &str = "@yuri:test";
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = oscar_testkit::TempDir::new("reasoning-replay-matrix");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    for i in 1..=3 {
        std::fs::write(dir.join(format!("ws/part{i}.txt")), format!("part {i}\n")).unwrap();
    }
    let (url, seen) = thinking_model();
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &*dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "glm-5.3-flash")
        .env("OSCAR_REVIEW", "0")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "read the three parts"}),
    );
    let deadline = Instant::now() + Duration::from_secs(40);
    let done = loop {
        let replied = hs
            .timeline(ROOM)
            .iter()
            .any(|e| e["sender"] == OSCAR && e["content"]["body"].as_str() == Some("task 1 done"));
        if replied {
            break true;
        }
        if Instant::now() > deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        done,
        "no answer; log:\n{}",
        std::fs::read_to_string(dir.join("serve.log")).unwrap_or_default()
    );
    let bodies = seen.lock().unwrap().clone();
    let plan = |step: usize| {
        Some(format!(
            "task 1 plan: read part {step}, then part {}",
            step + 1
        ))
    };
    assert_eq!(
        carried(bodies.last().unwrap()),
        [plan(1), plan(2), plan(3)],
        "each step keeps its plan in the gateway too"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

//! `oscar api serve` runs through the real binary: a run on a keyed server
//! asks its caller for approvals (dangerous commands included) through the
//! approval gate, its events are redacted, sessions are listed over REST,
//! and response ids survive a restart of the server. Without a key, runs
//! follow the unattended policy. Local fakes only; ephemeral ports only.

use futures_util::StreamExt;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

const KEY: &str = "api-key-0123456789abcdef";

/// The model: with no tool result yet, run `command` with bash; after one,
/// say the tool's output back.
fn provider(command: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            let body = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break Value::Null;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break serde_json::from_slice(&buf[pos + 4..]).unwrap_or(Value::Null);
                    }
                }
            };
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let delta = match messages.last() {
                Some(last) if last["role"] == "tool" => {
                    json!({"content": format!("tool said: {}", last["content"].as_str().unwrap_or(""))})
                }
                _ => json!({"tool_calls": [{"index": 0, "id": format!("c{}", messages.len()),
                    "function": {"name": "bash", "arguments": json!({"command": command}).to_string()}}]}),
            };
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 data: {}\n\ndata: [DONE]\n\n",
                json!({"choices": [{"delta": delta}]})
            );
            let _ = stream.write_all(out.as_bytes());
        }
    });
    url
}

struct Server {
    child: Child,
    url: String,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn root(tag: &str, key: bool) -> oscar_testkit::TempDir {
    let root = oscar_testkit::TempDir::new(&format!("api-runs-{tag}"));
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    if key {
        std::fs::write(
            root.join("home/credentials.env"),
            format!("OSCAR_API_SERVER_KEY={KEY}\n"),
        )
        .unwrap();
    }
    root
}

fn start(root: &std::path::Path, model_url: &str, approve: &str) -> Server {
    // Without a configured key the server would make one; `--no-key` keeps
    // the keyless case these tests check.
    let keyed = std::fs::read_to_string(root.join("home/credentials.env"))
        .is_ok_and(|t| t.contains("OSCAR_API_SERVER_KEY"));
    let no_key: &[&str] = if keyed { &[] } else { &["--no-key"] };
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("OSCAR_HOME", root.join("home"))
        .env("OPENAI_API_KEY", "sk-model-key-not-for-clients")
        .env("OPENAI_BASE_URL", model_url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .env("OSCAR_APPROVE", approve)
        .args(["--workspace", root.join("ws").to_str().unwrap()])
        .args(["api", "serve", "--listen", "127.0.0.1:0"])
        .args(no_key)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut tx = Some(tx);
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if let Some(rest) = line.split("Oscar API on ").nth(1)
                && let Some(tx) = tx.take()
            {
                let url = rest.split_whitespace().next().unwrap_or("").to_string();
                let _ = tx.send(url);
            }
        }
    });
    let url = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the server did not start");
    Server {
        child,
        url: url.trim_end_matches('/').to_string(),
    }
}

async fn post(server: &Server, path: &str, body: Value) -> (u16, Value) {
    let r = reqwest::Client::new()
        .post(format!("{}{path}", server.url))
        .bearer_auth(KEY)
        .json(&body)
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

async fn get(server: &Server, path: &str) -> Value {
    reqwest::Client::new()
        .get(format!("{}{path}", server.url))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap()
}

async fn wait_for(server: &Server, run: &str, status: &str) -> Value {
    for _ in 0..400 {
        let v = get(server, &format!("/runs/{run}")).await;
        if v["status"] == status {
            return v;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("run {run} never got to {status}");
}

async fn events(server: &Server, run: &str) -> String {
    let r = reqwest::Client::new()
        .get(format!("{}/runs/{run}/events", server.url))
        .bearer_auth(KEY)
        .send()
        .await
        .unwrap();
    let mut text = String::new();
    let mut stream = r.bytes_stream();
    tokio::time::timeout(Duration::from_secs(20), async {
        while let Some(chunk) = stream.next().await {
            text.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        }
    })
    .await
    .unwrap();
    text
}

#[tokio::test]
async fn a_keyed_run_asks_its_caller_and_sessions_outlive_the_server() {
    let model = provider("mkdir made-by-run");
    let dir = root("ask", true);
    let server = start(&dir, &model, "ask");
    let (status, started) = post(&server, "/runs", json!({"input": "make the folder"})).await;
    assert_eq!(status, 202, "{started}");
    assert_eq!(started["approvals"], "api");
    let run = started["run_id"].as_str().unwrap().to_string();
    let session = started["session_id"].as_str().unwrap().to_string();
    let waiting = wait_for(&server, &run, "waiting_for_approval").await;
    assert_eq!(waiting["pending"][0]["tool"], "bash");
    assert!(
        waiting["pending"][0]["detail"]
            .as_str()
            .unwrap()
            .contains("mkdir made-by-run"),
        "{waiting}"
    );
    // The whole command, and saying so: how long it is, not cut.
    let detail = waiting["pending"][0]["detail"].as_str().unwrap();
    assert_eq!(
        waiting["pending"][0]["detail_chars"],
        detail.chars().count(),
        "{waiting}"
    );
    assert_eq!(waiting["pending"][0]["detail_cut"], false, "{waiting}");
    assert!(!dir.join("ws/made-by-run").exists());
    let (status, _) = post(&server, &format!("/runs/{run}/approve"), json!({})).await;
    assert_eq!(status, 200);
    let done = wait_for(&server, &run, "completed").await;
    assert!(dir.join("ws/made-by-run").is_dir(), "{done}");
    assert!(done["output"].as_str().unwrap().contains("tool said"));
    // The person's answer is in the audit log, like any approval.
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("mkdir made-by-run"), "{audit}");
    let stream = events(&server, &run).await;
    for kind in [
        "event: run.started",
        "event: approval.request",
        "event: approval.resolved",
        "event: tool.started",
        "event: run.completed",
    ] {
        assert!(stream.contains(kind), "{kind}: {stream}");
    }
    assert!(!stream.contains("sk-model-key"), "{stream}");

    // Sessions over REST.
    let list = get(&server, "/sessions?origin=api").await;
    assert!(
        list["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == session.as_str()),
        "{list}"
    );
    let messages = get(&server, &format!("/sessions/{session}/messages")).await;
    assert!(messages["total"].as_u64().unwrap() >= 3, "{messages}");

    // A new server over the same home: the run id still continues the
    // session (kept in the database).
    drop(server);
    let server = start(&dir, &model, "ask");
    let (status, reply) = post(
        &server,
        "/responses",
        json!({"input": "and now?", "previous_response_id": run}),
    )
    .await;
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply["oscar"]["session"], session.as_str());
}

#[tokio::test]
async fn a_dangerous_command_waits_for_the_owner_even_in_auto() {
    let model = provider("rm -r keep");
    let dir = root("danger", true);
    std::fs::create_dir_all(dir.join("ws/keep/inner")).unwrap();
    let server = start(&dir, &model, "auto");
    let (_, started) = post(&server, "/runs", json!({"input": "clean up"})).await;
    let run = started["run_id"].as_str().unwrap().to_string();
    let waiting = wait_for(&server, &run, "waiting_for_approval").await;
    assert_eq!(waiting["pending"][0]["dangerous"], true);
    let (status, _) = post(
        &server,
        &format!("/runs/{run}/deny"),
        json!({"reason": "keep it"}),
    )
    .await;
    assert_eq!(status, 200);
    wait_for(&server, &run, "completed").await;
    assert!(dir.join("ws/keep/inner").is_dir());
}

/// A dangerous command allowed "for the session" over the API: the
/// request says what that covers and for how long, the next call of that
/// kind in the session runs without waiting, another kind waits again, and
/// another session has no grant.
#[tokio::test]
async fn a_dangerous_command_is_allowed_for_the_session_over_the_api() {
    let dir = root("danger-session", true);
    let ws = dir.join("ws").display().to_string();
    std::fs::create_dir_all(dir.join("ws/keep/inner")).unwrap();
    let server = start(&dir, &provider("rm -r keep"), "auto");
    let (_, started) = post(&server, "/runs", json!({"input": "clean up"})).await;
    let run = started["run_id"].as_str().unwrap().to_string();
    let session = started["session_id"].as_str().unwrap().to_string();
    let waiting = wait_for(&server, &run, "waiting_for_approval").await;
    let pending = &waiting["pending"][0];
    assert_eq!(pending["dangerous"], true, "{pending}");
    assert_eq!(
        pending["reason"], "dangerous: recursive delete — a human must approve",
        "{pending}"
    );
    assert_eq!(pending["offer_session"], true, "{pending}");
    assert_eq!(
        pending["session_scope"],
        format!("recursive delete in {ws}"),
        "{pending}"
    );
    assert_eq!(pending["session_minutes"], 60, "{pending}");
    let (status, _) = post(
        &server,
        &format!("/runs/{run}/approve"),
        json!({"scope": "session"}),
    )
    .await;
    assert_eq!(status, 200);
    wait_for(&server, &run, "completed").await;
    assert!(!dir.join("ws/keep").exists(), "it ran");
    assert!(
        events(&server, &run)
            .await
            .contains("\"decision\":\"allow_session\""),
        "the decision is in the events"
    );

    // The same again in the session: it never waits.
    std::fs::create_dir_all(dir.join("ws/keep/inner")).unwrap();
    let (_, again) = post(
        &server,
        "/runs",
        json!({"input": "clean up again", "session_id": session}),
    )
    .await;
    let run = again["run_id"].as_str().unwrap().to_string();
    assert_eq!(again["session_id"], session.as_str());
    wait_for(&server, &run, "completed").await;
    assert!(!dir.join("ws/keep").exists(), "covered by the grant");
    assert!(
        !events(&server, &run).await.contains("approval.request"),
        "nobody was asked"
    );
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("\"session_approved\""), "{audit}");

    // Another session has no grant.
    std::fs::create_dir_all(dir.join("ws/keep/inner")).unwrap();
    let (_, other) = post(&server, "/runs", json!({"input": "clean up"})).await;
    let run = other["run_id"].as_str().unwrap().to_string();
    assert_ne!(other["session_id"], session.as_str());
    let waiting = wait_for(&server, &run, "waiting_for_approval").await;
    assert_eq!(waiting["pending"][0]["offer_session"], true);
    let (status, _) = post(&server, &format!("/runs/{run}/deny"), json!({})).await;
    assert_eq!(status, 200);
    wait_for(&server, &run, "completed").await;
    assert!(dir.join("ws/keep/inner").is_dir(), "denied: it did not run");
}

#[tokio::test]
async fn without_a_key_a_run_follows_the_unattended_policy() {
    let model = provider("mkdir not-made");
    let dir = root("nokey", false);
    let server = start(&dir, &model, "ask");
    let (_, started) = post(&server, "/runs", json!({"input": "make the folder"})).await;
    assert_eq!(started["approvals"], "unattended");
    let run = started["run_id"].as_str().unwrap().to_string();
    let done = wait_for(&server, &run, "completed").await;
    assert!(
        done["output"].as_str().unwrap().contains("no one to ask"),
        "{done}"
    );
    assert!(!dir.join("ws/not-made").exists());
}

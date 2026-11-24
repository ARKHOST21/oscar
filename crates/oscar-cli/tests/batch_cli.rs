//! `oscar batch`: the real binary against a scripted model server. Each
//! prompt runs in its own temporary workspace, approvals are `never` unless
//! `--approve auto` is given, dangerous commands are refused either way, and
//! a second run resumes instead of starting over.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// An OpenAI-compatible SSE server: a prompt naming "write" asks for a file
/// write, "danger" for a recursive delete; after a tool result it reports
/// what came back; anything else is greeted.
fn serve() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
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
            seen.fetch_add(1, Ordering::SeqCst);
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let last = messages.last().cloned().unwrap_or(Value::Null);
            let user = messages
                .iter()
                .rev()
                .find(|m| m["role"] == "user")
                .and_then(|m| m["content"].as_str())
                .unwrap_or("")
                .to_string();
            let call = |name: &str, args: Value| {
                json!({"tool_calls": [{"index": 0, "id": "c1", "function": {
                    "name": name, "arguments": args.to_string()}}]})
            };
            let delta = if last["role"] == "tool" {
                let content = last["content"].as_str().unwrap_or("").replace('\n', " ");
                json!({"content": format!("after the tool: {}", content.chars().take(80).collect::<String>())})
            } else if user.contains("write") {
                call(
                    "write_file",
                    json!({"path": "made-by-batch.txt", "content": "x\n"}),
                )
            } else if user.contains("danger") {
                call("bash", json!({"command": "rm -r build"}))
            } else {
                json!({"content": format!("hi: {user}")})
            };
            let mut out =
                String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
            out.push_str(&format!(
                "data: {}\n\n",
                json!({"choices": [{"delta": delta}]})
            ));
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, count)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn batch(dir: &std::path::Path, url: &str, extra: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.current_dir(dir.join("real"))
        .env("OSCAR_HOME", dir.join("home"))
        .env_remove("OSCAR_WORKSPACE")
        .env_remove("OSCAR_APPROVE")
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OPENAI_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(["batch", "prompts.jsonl", "--out"])
        .arg(dir.join("out"))
        .args(extra)
        .stdin(std::process::Stdio::null());
    cmd.output().unwrap()
}

fn results(dir: &std::path::Path) -> Vec<Value> {
    std::fs::read_to_string(dir.join("out").join("results.jsonl"))
        .unwrap_or_default()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn by_id<'a>(results: &'a [Value], id: &str) -> &'a Value {
    results.iter().find(|r| r["id"] == id).unwrap()
}

fn setup(tag: &str, prompts: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("batch-{tag}"));
    std::fs::create_dir_all(dir.join("real")).unwrap();
    std::fs::write(dir.join("real").join("prompts.jsonl"), prompts).unwrap();
    dir
}

#[test]
fn approvals_are_never_by_default_and_a_rerun_resumes() {
    let (url, count) = serve();
    let dir = setup(
        "never",
        "{\"id\": \"w\", \"prompt\": \"write a file\"}\n\"hello there\"\n",
    );
    let out = batch(&dir, &url, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("approvals never"), "{stderr}");
    let lines = results(&dir);
    assert_eq!(lines.len(), 2, "{lines:?}");
    let write = by_id(&lines, "w");
    assert_eq!(write["outcome"], "refused", "{write}");
    assert_eq!(write["tool_calls"][0]["name"], "write_file");
    assert!(
        write["refused_calls"][0]
            .as_str()
            .unwrap()
            .contains("approvals: never"),
        "{write}"
    );
    let hello = by_id(&lines, "2");
    assert_eq!(hello["outcome"], "done");
    assert_eq!(hello["text"], "hi: hello there");
    assert!(hello["usage"].is_object() && hello["conversation"].is_array());
    // Each prompt had a workspace of its own, never the folder it ran from.
    let workspace = hello["workspace"].as_str().unwrap();
    assert!(!workspace.contains("/real"), "{workspace}");
    assert_ne!(write["workspace"], hello["workspace"]);
    assert!(!dir.join("real").join("made-by-batch.txt").exists());
    let summary: Value =
        serde_json::from_str(&std::fs::read_to_string(dir.join("out/summary.json")).unwrap())
            .unwrap();
    assert_eq!(summary["outcomes"]["done"], 1);
    assert_eq!(summary["outcomes"]["refused"], 1);
    assert_eq!(summary["approvals"], "never");

    // The same command again: nothing left to run, nothing asked.
    let asked = count.load(Ordering::SeqCst);
    let out = batch(&dir, &url, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("2 already done, 0 to run"), "{stderr}");
    assert_eq!(results(&dir).len(), 2);
    assert_eq!(count.load(Ordering::SeqCst), asked);
}

#[test]
fn auto_runs_writes_in_the_temporary_workspace_but_never_dangerous_commands() {
    let (url, _count) = serve();
    let dir = setup(
        "auto",
        "{\"id\": \"w\", \"prompt\": \"write a file\"}\n{\"id\": \"d\", \"prompt\": \"danger zone\"}\n",
    );
    let out = batch(
        &dir,
        &url,
        &["--approve", "auto", "--workers", "2", "--keep-workspaces"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let lines = results(&dir);
    let write = by_id(&lines, "w");
    assert_eq!(write["outcome"], "done", "{write}");
    assert_eq!(write["tool_calls"][0]["ok"], true, "{write}");
    // Kept on request, inside the results folder; the real folder untouched.
    assert!(dir.join("out/workspaces/w/made-by-batch.txt").exists());
    assert!(!dir.join("real").join("made-by-batch.txt").exists());
    let danger = by_id(&lines, "d");
    assert_eq!(danger["outcome"], "refused", "{danger}");
    assert!(
        danger["refused_calls"][0]
            .as_str()
            .unwrap()
            .contains("dangerous"),
        "{danger}"
    );
    // Ask needs a person: refused before anything runs.
    let out = batch(&dir, &url, &["--approve", "ask"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("never (the default) or auto"));
}

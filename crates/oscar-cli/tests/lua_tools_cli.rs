//! Lua tools through the real binary: offered to the model, run in the
//! sandbox, and gated by approval when they can write.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

/// Minimal OpenAI-compatible SSE responder. `script(n)` returns the JSON
/// `choices[0].delta` for request n.
fn serve<F>(script: F) -> (String, std::thread::JoinHandle<()>)
where
    F: Fn(usize, &serde_json::Value) -> Vec<serde_json::Value> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let handle = std::thread::spawn(move || {
        let mut count = 0usize;
        for stream in listener.incoming() {
            let mut stream = match stream {
                Ok(s) => s,
                Err(_) => break,
            };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            // Read headers + body (Content-Length is enough for our client).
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
            let body_start = find(&buf, b"\r\n\r\n").map(|p| p + 4).unwrap_or(0);
            let body: serde_json::Value =
                serde_json::from_slice(&buf[body_start..]).unwrap_or(serde_json::Value::Null);
            count += 1;

            let mut out =
                String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
            for delta in script(count, &body) {
                out.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({"choices":[{"delta": delta}]})
                ));
            }
            out.push_str("data: [DONE]\n\n");
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, handle)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

const WORD_COUNT: &str = r#"
return {
  name = "word_count",
  description = "Count the words in a workspace file.",
  parameters = { type = "object", properties = { path = { type = "string" } }, required = { "path" } },
  capabilities = { "fs.read" },
  run = function(args)
    local n = 0
    for _ in oscar.fs.read(args.path):gmatch("%S+") do n = n + 1 end
    return { words = n }
  end,
}
"#;

const STAMP: &str = r#"
return {
  name = "stamp",
  description = "Write a stamp file.",
  capabilities = { "fs.write" },
  run = function(args) oscar.fs.write("stamp.txt", "stamped") return "ok" end,
}
"#;

fn setup(tag: &str) -> (oscar_testkit::TempDir, std::path::PathBuf) {
    let dir = oscar_testkit::TempDir::new(&format!("lua-cli-{tag}"));
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(dir.join("home/tools")).unwrap();
    std::fs::write(ws.join("demo.txt"), "hello lua world\n").unwrap();
    std::fs::write(dir.join("home/tools/word_count.lua"), WORD_COUNT).unwrap();
    std::fs::write(dir.join("home/tools/stamp.lua"), STAMP).unwrap();
    std::fs::write(dir.join("home/tools/broken.lua"), "return {").unwrap();
    (dir, ws)
}

fn oscar(dir: &std::path::Path, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn a_lua_tool_is_offered_and_its_result_reaches_the_model() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            let tools: Vec<&str> = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect();
            assert!(tools.contains(&"word_count"), "offered: {tools:?}");
            assert!(!tools.contains(&"broken"));
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"word_count","arguments":"{\"path\":\"demo.txt\"}"}}]}),
            ]
        } else {
            let last = body["messages"].as_array().unwrap().last().unwrap().clone();
            assert_eq!(last["role"], "tool");
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });
    let (dir, ws) = setup("read");
    let out = oscar(
        &dir,
        &url,
        &[
            "run",
            "count",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "never",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert_eq!(
        v["text"], "{\"words\":3}",
        "read tools need no approval, even in never mode"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_lua_tool_that_writes_goes_through_the_approval_gate() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"stamp","arguments":"{}"}}]}),
            ]
        } else {
            let last = body["messages"].as_array().unwrap().last().unwrap().clone();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });
    let (dir, ws) = setup("write");
    let out = oscar(
        &dir,
        &url,
        &[
            "run",
            "stamp it",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "never",
        ],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert!(
        v["text"].as_str().unwrap().contains("denied"),
        "{}",
        v["text"]
    );
    assert!(
        !ws.join("stamp.txt").exists(),
        "never mode must not run a writing tool"
    );

    // Approved (auto mode, audited), the same tool writes inside the workspace.
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"stamp","arguments":"{}"}}]}),
            ]
        } else {
            let last = body["messages"].as_array().unwrap().last().unwrap().clone();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });
    let out = oscar(
        &dir,
        &url,
        &[
            "run",
            "stamp it",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ],
    );
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("stamp.txt")).unwrap(),
        "stamped"
    );
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("\"tool\":\"stamp\""), "{audit}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_lists_lua_tools_and_why_others_did_not_load() {
    let (dir, ws) = setup("doctor");
    let out = oscar(
        &dir,
        "http://127.0.0.1:9",
        &["doctor", "--workspace", ws.to_str().unwrap()],
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("lua tools   2 in"), "{stdout}");
    assert!(
        stdout.contains("stamp (asks)") && stdout.contains("word_count"),
        "{stdout}"
    );
    assert!(
        stdout.contains("not loaded:") && stdout.contains("broken.lua"),
        "{stdout}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

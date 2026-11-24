//! The stale-file guard and saved large outputs, through the real binary.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

/// A scripted model: `script(n, body)` is the delta for request n.
fn serve<F>(script: F) -> String
where
    F: Fn(usize, &Value) -> Value + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut count = 0usize;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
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
            let start = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(0);
            let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_default();
            count += 1;
            let chunk = json!({"choices": [{"delta": script(count, &body)}]});
            let out = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                )
                .as_bytes(),
            );
        }
    });
    url
}

fn call(name: &str, args: Value) -> Value {
    json!({"tool_calls": [{"index": 0, "id": format!("c-{name}"), "function": {
        "name": name, "arguments": args.to_string()}}]})
}

fn last_tool_result(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

fn dirs(
    tag: &str,
) -> (
    oscar_testkit::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let root = oscar_testkit::TempDir::new(&format!("guards-{tag}"));
    let (ws, home) = (root.join("ws"), root.join("home"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    (root, ws, home)
}

fn oscar(
    ws: &std::path::Path,
    home: &std::path::Path,
    url: &str,
    extra: &[(&str, &str)],
) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.parent().unwrap())
        .env("OSCAR_HOME", home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0");
    for (k, v) in extra {
        cmd.env(k, v);
    }
    let out = cmd
        .args(["run", "go", "--json", "--approve", "auto", "--workspace"])
        .arg(ws)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    v["text"].as_str().unwrap_or("").to_string()
}

#[test]
fn a_write_to_a_file_changed_since_it_was_read_is_refused() {
    let (_root, ws, home) = dirs("stale");
    std::fs::write(ws.join("a.txt"), "original\n").unwrap();
    let url = serve(|n, body| match n {
        1 => call("read_file", json!({"path": "a.txt"})),
        // Something else changes the file after the read.
        2 => call("bash", json!({"command": "echo changed elsewhere > a.txt"})),
        3 => call(
            "edit_file",
            json!({"path": "a.txt", "old": "original", "new": "mine"}),
        ),
        4 => json!({"content": last_tool_result(body)}),
        // A new file and a re-read file are written as asked.
        5 => call("read_file", json!({"path": "a.txt"})),
        6 => call("write_file", json!({"path": "a.txt", "content": "mine\n"})),
        7 => call(
            "write_file",
            json!({"path": "new.txt", "content": "fresh\n"}),
        ),
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&ws, &home, &url, &[]);
    assert!(
        text.contains("the file changed since you read it; read it again"),
        "{text}"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "changed elsewhere\n",
        "nothing was written"
    );
    let text = oscar(&ws, &home, &url, &[]);
    assert!(text.contains("wrote"), "{text}");
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "mine\n");
    assert_eq!(
        std::fs::read_to_string(ws.join("new.txt")).unwrap(),
        "fresh\n"
    );
}

#[test]
fn the_guard_can_be_turned_off() {
    let (_root, ws, home) = dirs("guard-off");
    std::fs::write(ws.join("a.txt"), "original\n").unwrap();
    let url = serve(|n, body| match n {
        1 => call("read_file", json!({"path": "a.txt"})),
        2 => call("bash", json!({"command": "echo changed elsewhere > a.txt"})),
        3 => call("write_file", json!({"path": "a.txt", "content": "mine\n"})),
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&ws, &home, &url, &[("OSCAR_STALE_FILE_GUARD", "off")]);
    assert!(text.contains("wrote"), "{text}");
    assert_eq!(std::fs::read_to_string(ws.join("a.txt")).unwrap(), "mine\n");
}

#[test]
fn a_large_output_is_saved_and_readable_with_read_file() {
    let (_root, ws, home) = dirs("big");
    let url = serve(|n, body| match n {
        1 => call("bash", json!({"command": "seq 1 60000"})),
        2 => {
            // The shortened result names the saved file; read its middle.
            let result = last_tool_result(body);
            assert!(
                result.starts_with("1\n2\n3\n"),
                "head kept: {}",
                &result[..40]
            );
            assert!(result.trim_end().ends_with("60000"), "tail kept");
            assert!(result.len() < 30_000, "shortened: {}", result.len());
            let path = result
                .split("saved at ")
                .nth(1)
                .and_then(|rest| rest.split(':').next())
                .expect("the note names the file")
                .to_string();
            call(
                "read_file",
                json!({"path": path, "offset": 30000, "limit": 2}),
            )
        }
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&ws, &home, &url, &[]);
    assert!(text.contains("30000\t30000"), "{text}");
    let saved: Vec<_> = std::fs::read_dir(ws.join(".oscar/outputs"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "txt"))
        .collect();
    assert_eq!(saved.len(), 1);
    let full = std::fs::read_to_string(saved[0].path()).unwrap();
    assert_eq!(full.lines().count(), 60000);
}

#[test]
fn started_inside_oscars_home_outputs_go_to_a_folder_tools_may_read() {
    let root = oscar_testkit::TempDir::new("guards-homews");
    // The workspace is the user's home directory and Oscar's home is
    // `.oscar` inside it: `.oscar/outputs` would be Oscar's own data.
    let user_home = root.join("user");
    let home = user_home.join(".oscar");
    std::fs::create_dir_all(&home).unwrap();
    let url = serve(|n, body| match n {
        1 => call("bash", json!({"command": "seq 1 60000"})),
        2 => {
            let result = last_tool_result(body);
            let path = result
                .split("saved at ")
                .nth(1)
                .and_then(|rest| rest.split(':').next())
                .unwrap()
                .to_string();
            call("read_file", json!({"path": path, "offset": 5, "limit": 1}))
        }
        _ => json!({"content": last_tool_result(body)}),
    });
    let text = oscar(&user_home, &home, &url, &[]);
    assert!(text.contains("5\t5"), "{text}");
    assert!(home.join("outputs").is_dir());
}

//! Toolsets through the real binary: what a surface offers the model is
//! what config.toml and the flags say, and `oscar tools list` explains it.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// A model that answers "done" and keeps every request body.
fn recording_model() -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
    let keep = seen.clone();
    std::thread::spawn(move || {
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
            if let Ok(body) = serde_json::from_slice(&buf[start..]) {
                keep.lock().unwrap().push(body);
            }
            let chunk = serde_json::json!({"choices": [{"delta": {"content": "done"}}]});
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
    (url, seen)
}

fn dirs(
    tag: &str,
) -> (
    oscar_testkit::TempDir,
    std::path::PathBuf,
    std::path::PathBuf,
) {
    let root = oscar_testkit::TempDir::new(&format!("toolsets-{tag}"));
    let (ws, home) = (root.join("ws"), root.join("home"));
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    (root, ws, home)
}

fn oscar(
    ws: &std::path::Path,
    home: &std::path::Path,
    url: &str,
    args: &[&str],
) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.parent().unwrap())
        .env("OSCAR_HOME", home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(args)
        .args(["--workspace", ws.to_str().unwrap()])
        .output()
        .unwrap()
}

fn offered(seen: &Arc<Mutex<Vec<serde_json::Value>>>) -> Vec<String> {
    let bodies = seen.lock().unwrap();
    let body = bodies.last().expect("the model was called");
    let mut names: Vec<String> = body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn config_and_flags_decide_what_the_model_is_offered() {
    let (_root, ws, home) = dirs("run");
    std::fs::write(
        home.join("config.toml"),
        "tools = \"-web\"\ntools_cli = \"-checkpoint\"\ntools_matrix = \"files\"\n",
    )
    .unwrap();
    let (url, seen) = recording_model();

    let out = oscar(&ws, &home, &url, &["run", "hi", "--json"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = offered(&seen);
    assert!(names.contains(&"bash".to_string()), "{names:?}");
    assert!(names.contains(&"read_file".to_string()), "{names:?}");
    assert!(
        !names.contains(&"web_fetch".to_string()),
        "global -web: {names:?}"
    );
    assert!(
        !names.contains(&"checkpoint".to_string()),
        "tools_cli: {names:?}"
    );

    // The flags come after the config: an allow-list, then exceptions.
    let out = oscar(
        &ws,
        &home,
        &url,
        &[
            "run",
            "hi",
            "--json",
            "--tools",
            "files,shell",
            "--no-tools",
            "process_manage,patch",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = offered(&seen);
    assert_eq!(
        names,
        [
            "bash",
            "checkpoint",
            "edit_file",
            "read_file",
            "search_files",
            "write_file"
        ],
        "only files and shell, minus the exceptions; task and execute_code too are gone"
    );
}

#[test]
fn tools_list_explains_each_surface() {
    let (_root, ws, home) = dirs("list");
    std::fs::write(
        home.join("config.toml"),
        "tools = \"-web\"\ntools_matrix = \"files, +web_fetch, nosuchtool\"\n",
    )
    .unwrap();
    let (url, _) = recording_model();
    let out = oscar(&ws, &home, &url, &["tools", "list", "--surface", "matrix"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let line = |tool: &str| {
        text.lines()
            .find(|l| l.split_whitespace().next() == Some(tool))
            .unwrap_or_else(|| panic!("{tool} missing from:\n{text}"))
            .to_string()
    };
    assert!(line("read_file").contains(" on "), "{text}");
    assert!(
        line("web_fetch").contains("`+web_fetch` in `tools_matrix`"),
        "{text}"
    );
    assert!(
        line("bash").contains("off") && line("bash").contains("not listed in `tools_matrix`"),
        "{text}"
    );
    assert!(text.contains("matrix — "), "{text}");
    assert!(
        text.contains("nosuchtool"),
        "unknown names are warned about: {text}"
    );

    let out = oscar(&ws, &home, &url, &["tools", "list", "--surface", "cli"]);
    let text = String::from_utf8_lossy(&out.stdout);
    let web = text
        .lines()
        .find(|l| l.starts_with("web_fetch"))
        .unwrap_or_default();
    assert!(
        web.contains("off") && web.contains("`-web` in `tools`"),
        "{text}"
    );

    let out = oscar(&ws, &home, &url, &["tools", "list", "--surface", "nowhere"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("unknown surface"));
}

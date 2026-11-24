//! The real binary offers session_search, todo_list, execute_code and task,
//! wires them to the session store, and reads max_spawn_depth.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Minimal OpenAI-compatible SSE responder. `script(n, body)` returns the
/// `choices[0].delta` list for request n.
fn serve<F>(script: F) -> String
where
    F: Fn(usize, &serde_json::Value) -> Vec<serde_json::Value> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut count = 0usize;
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
            let body: serde_json::Value =
                serde_json::from_slice(&buf[start..]).unwrap_or(serde_json::Value::Null);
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
    addr
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn dirs(name: &str) -> (PathBuf, PathBuf, oscar_testkit::TempDir) {
    let dir = oscar_testkit::TempDir::new(&format!("features-{name}"));
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    (dir.join("home"), ws, dir)
}

fn tool_call(name: &str, args: serde_json::Value) -> Vec<serde_json::Value> {
    vec![
        serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
        "name": name, "arguments": args.to_string()}}]}),
    ]
}

fn last_tool_result(body: &serde_json::Value) -> String {
    let last = body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(last["role"], "tool");
    last["content"].as_str().unwrap().to_string()
}

/// `oscar run` in `session`: a new one with this id the first time
/// (`--new-session-id`), the same one after (`--session`).
fn run(home: &Path, ws: &Path, url: &str, task: &str, session: &str) -> serde_json::Value {
    let exists = oscar_state::Store::open(home.join("oscar.db"))
        .and_then(|s| s.session_exists(session))
        .unwrap_or(false);
    let flag = if exists {
        "--session"
    } else {
        "--new-session-id"
    };
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OPENAI_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args([
            "run",
            task,
            "--json",
            flag,
            session,
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_str(String::from_utf8_lossy(&out.stdout).trim()).unwrap()
}

#[test]
fn the_new_tools_are_offered_and_the_task_list_outlives_the_process() {
    let (home, ws, _root) = dirs("todo");
    let url = serve(|n, body| {
        if n == 1 {
            let names: Vec<&str> = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect();
            for wanted in ["session_search", "todo_list", "execute_code", "task"] {
                assert!(names.contains(&wanted), "{wanted} not offered: {names:?}");
            }
            tool_call(
                "todo_list",
                serde_json::json!({"todos": [{"id": "1", "content": "ship the parser", "status": "in_progress"}]}),
            )
        } else {
            assert!(last_tool_result(body).contains("ship the parser"));
            vec![serde_json::json!({"content": "planned"})]
        }
    });
    let first = run(&home, &ws, &url, "plan the work", "s-plan");
    assert_eq!(first["text"], "planned");

    // A second process on the same session reads the same list.
    let url = serve(|n, body| {
        if n == 1 {
            tool_call("todo_list", serde_json::json!({}))
        } else {
            let result = last_tool_result(body);
            assert!(result.contains("ship the parser"), "{result}");
            assert!(result.contains("\"in_progress\":1"), "{result}");
            vec![serde_json::json!({"content": "still planned"})]
        }
    });
    let second = run(&home, &ws, &url, "what is left?", "s-plan");
    assert_eq!(second["text"], "still planned");
}

#[test]
fn session_search_recalls_an_earlier_session() {
    let (home, ws, _root) = dirs("recall");
    let url = serve(|_, _| vec![serde_json::json!({"content": "noted, periwinkle it is"})]);
    run(&home, &ws, &url, "the code word is periwinkle", "s-earlier");

    let url = serve(|n, body| {
        if n == 1 {
            tool_call("session_search", serde_json::json!({"query": "periwinkle"}))
        } else {
            let result = last_tool_result(body);
            assert!(result.contains("s-earlier"), "{result}");
            assert!(result.contains(">>>periwinkle<<<"), "{result}");
            assert!(
                !result.contains("what was the code word"),
                "current turn leaked: {result}"
            );
            vec![serde_json::json!({"content": "periwinkle"})]
        }
    });
    let out = run(&home, &ws, &url, "what was the code word?", "s-later");
    assert_eq!(out["text"], "periwinkle");
}

fn doctor(home: &Path, ws: &Path, depth: Option<&str>) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env("OSCAR_HOME", home)
        .env_remove("OSCAR_MAX_SPAWN_DEPTH")
        .args(["doctor", "--workspace", ws.to_str().unwrap()]);
    if let Some(depth) = depth {
        cmd.env("OSCAR_MAX_SPAWN_DEPTH", depth);
    }
    let out = cmd.output().unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn max_spawn_depth_comes_from_the_environment_or_config_and_is_capped() {
    let (home, ws, _root) = dirs("depth");
    assert!(
        doctor(&home, &ws, None).contains("max_spawn_depth 1 (helpers cannot delegate further)")
    );
    assert!(doctor(&home, &ws, Some("2")).contains("max_spawn_depth 2"));
    let capped = doctor(&home, &ws, Some("7"));
    assert!(capped.contains("max_spawn_depth 3"), "{capped}");
    assert!(capped.contains("above the cap"), "{capped}");
    let bad = doctor(&home, &ws, Some("lots"));
    assert!(bad.contains("max_spawn_depth 1"), "{bad}");
    assert!(bad.contains("not a number"), "{bad}");

    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("config.toml"), "max_spawn_depth = \"2\"\n").unwrap();
    assert!(doctor(&home, &ws, None).contains("max_spawn_depth 2"));
    // The environment wins over the file.
    assert!(doctor(&home, &ws, Some("3")).contains("max_spawn_depth 3"));
}

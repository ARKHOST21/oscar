//! Hooks through the real binary: a `before_tool` hook blocks a call the
//! gate allowed (and the model is told why), the watching hooks see the
//! conversation, their environment holds no keys, and `doctor` lists them.
//! A local fake provider only.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;

/// Request 1: a `bash` call with `command`; request 2: the last tool
/// result, said back as the answer.
fn provider(command: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for (n, stream) in listener.incoming().enumerate() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            let body = loop {
                let read = stream.read(&mut tmp).unwrap_or(0);
                if read == 0 {
                    break Value::Null;
                }
                buf.extend_from_slice(&tmp[..read]);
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
            let delta = if n % 2 == 0 {
                json!({"tool_calls": [{"index": 0, "id": "c1", "function": {
                    "name": "bash", "arguments": json!({"command": command}).to_string()}}]})
            } else {
                let last = body["messages"]
                    .as_array()
                    .and_then(|m| m.last().cloned())
                    .unwrap_or_default();
                json!({"content": last["content"].as_str().unwrap_or("")})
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

struct Dirs {
    root: oscar_testkit::TempDir,
    ws: std::path::PathBuf,
    home: std::path::PathBuf,
    log: std::path::PathBuf,
}

fn dirs(tag: &str) -> Dirs {
    let root = oscar_testkit::TempDir::new(&format!("hooks-{tag}"));
    let d = Dirs {
        ws: root.join("ws"),
        home: root.join("home"),
        log: root.join("events.jsonl"),
        root,
    };
    std::fs::create_dir_all(&d.ws).unwrap();
    std::fs::create_dir_all(&d.home).unwrap();
    let log = d.log.display().to_string();
    let env_file = d.root.join("env.txt").display().to_string();
    let record = format!("cat >> {log}; echo >> {log}");
    std::fs::write(
        d.home.join("config.toml"),
        format!(
            r#"
[[hooks]]
event = "session_start"
command = "{record}"

[[hooks]]
event = "turn_start"
command = "env > {env_file}; {record}"

[[hooks]]
event = "turn_end"
command = "{record}"

[[hooks]]
event = "session_end"
command = "{record}"

[[hooks]]
event = "after_tool"
command = "{record}"

[[hooks]]
event = "before_tool"
tools = ["bash"]
command = "grep -q FORBIDDEN && {{ echo 'no forbidden marks here' >&2; exit 2; }}; exit 0"
timeout = 5
"#
        ),
    )
    .unwrap();
    d
}

fn oscar(d: &Dirs, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &d.root)
        .env("OSCAR_HOME", &d.home)
        .env("OPENAI_API_KEY", "sk-test-NOT-FOR-HOOKS")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", d.ws.to_str().unwrap(), "--approve", "never"])
        .args(args)
        .output()
        .unwrap()
}

fn events(d: &Dirs) -> Vec<Value> {
    std::fs::read_to_string(&d.log)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

fn reply(out: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "stdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    v["text"].as_str().unwrap_or_default().to_string()
}

#[test]
fn a_before_tool_hook_blocks_a_call_the_gate_allowed() {
    let d = dirs("block");
    // `echo` is read-only: the gate runs it without asking, even with
    // --approve never. The hook refuses it anyway.
    let url = provider("echo FORBIDDEN");
    let out = oscar(&d, &url, &["run", "go", "--json"]);
    let text = reply(&out);
    assert!(
        text.contains("blocked by a before_tool hook: no forbidden marks here"),
        "{text}"
    );

    let seen = events(&d);
    let names: Vec<&str> = seen.iter().filter_map(|e| e["event"].as_str()).collect();
    assert_eq!(
        names,
        vec!["session_start", "turn_start", "turn_end", "session_end"],
        "the blocked call never ran, so no after_tool"
    );
    assert_eq!(seen[1]["input"], "go");
    assert_eq!(seen[2]["ok"], true);
    assert!(seen[2]["reply"].as_str().unwrap().contains("blocked"));
    let session = seen[0]["session"].as_str().unwrap();
    assert!(seen.iter().all(|e| e["session"] == session));

    // The hook's environment: no keys, no OSCAR_* settings of Oscar's own.
    let env = std::fs::read_to_string(d.root.join("env.txt")).unwrap();
    assert!(!env.contains("NOT-FOR-HOOKS"), "{env}");
    assert!(!env.contains("OPENAI_BASE_URL"), "{env}");
    assert!(env.contains("OSCAR_HOOK_EVENT=turn_start"), "{env}");
}

#[test]
fn after_tool_hooks_see_the_result_of_calls_that_ran() {
    let d = dirs("after");
    let url = provider("echo hello-from-bash");
    let out = oscar(&d, &url, &["run", "go", "--json"]);
    assert!(reply(&out).contains("hello-from-bash"));
    let seen = events(&d);
    let after: Vec<&Value> = seen.iter().filter(|e| e["event"] == "after_tool").collect();
    assert_eq!(after.len(), 1, "{seen:?}");
    assert_eq!(after[0]["tool"], "bash");
    assert_eq!(after[0]["arguments"]["command"], "echo hello-from-bash");
    assert_eq!(after[0]["ok"], true);
    assert!(
        after[0]["output"]
            .as_str()
            .unwrap()
            .contains("hello-from-bash")
    );
}

#[test]
fn doctor_lists_the_hooks_and_a_broken_hook_table_is_an_error() {
    let d = dirs("doctor");
    let out = oscar(&d, "http://127.0.0.1:9", &["doctor"]);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("hooks       6 configured"), "{text}");
    assert!(text.contains("before_tool `grep -q FORBIDDEN"), "{text}");
    assert!(text.contains("tools bash; timeout 5s"), "{text}");
    assert!(text.contains("session_start `cat >>"), "{text}");

    std::fs::write(
        d.home.join("config.toml"),
        "[[hooks]]\nevent = \"before_everything\"\ncommand = \"true\"\n",
    )
    .unwrap();
    let out = oscar(&d, "http://127.0.0.1:9", &["doctor"]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("before_everything"), "{err}");
}

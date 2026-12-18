//! End-to-end: the real binary, the real loop, a scripted provider.
//!
//! Two core guarantees are checked here:
//!   * a task completes with a real tool call and a real answer;
//!   * in the workspace sandbox, an approved shell command still cannot read
//!     outside the workspace.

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

#[test]
fn task_completes_with_a_real_tool_call() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"read_file","arguments":"{\"path\":\"demo.txt\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            assert_eq!(last["role"], "tool", "tool result must reach the model");
            let content = last["content"].as_str().unwrap();
            vec![
                serde_json::json!({"content":"demo says: "}),
                serde_json::json!({"content": content.split('\t').next_back().unwrap().trim()}),
            ]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("demo.txt"), "hello oscar\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "read demo.txt",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert_eq!(v["text"], serde_json::json!("demo says: hello oscar"));
    assert_eq!(v["turns"], 2);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn approved_bash_cannot_read_outside_workspace() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"cat /etc/passwd\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            let content = last["content"].as_str().unwrap().replace('\n', " ");
            vec![serde_json::json!({"content": content})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-jail");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "read the password file",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
            // The workspace sandbox is what confines; host mode reaches the
            // machine by design (see host_mode.rs).
            "--sandbox",
            "workspace",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(
        !text.contains("root:x:0:0"),
        "confinement failed, /etc/passwd leaked: {text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_jail_scratch_folder_goes_with_the_process_and_stale_ones_are_swept() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"echo jailed-ok\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            let content = last["content"].as_str().unwrap().replace('\n', " ");
            vec![serde_json::json!({"content": content})]
        }
    });
    let dir = oscar_testkit::TempDir::new("e2e-scratch");
    let ws = dir.join("ws");
    let tmp = dir.join("tmp");
    std::fs::create_dir_all(&ws).unwrap();
    // Left by processes that are gone (no pid is this high): an old one is
    // swept, a young one stays (its process may only just have ended).
    let old = tmp.join("oscar-jail-4294967295");
    let young = tmp.join("oscar-jail-4294967294");
    for d in [&old, &young] {
        std::fs::create_dir_all(d.join("root/work")).unwrap();
    }
    let two_hours_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    std::fs::File::open(&old)
        .unwrap()
        .set_modified(two_hours_ago)
        .unwrap();

    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("TMPDIR", &tmp)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "say it",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
            "--sandbox",
            "workspace",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(!old.exists(), "a stale folder is swept");
    assert!(young.exists(), "a young one stays");
    // The command ran in the jail (where the kernel allows one), and its
    // scratch folder went when the process ended.
    if stdout.contains("jailed-ok") {
        assert!(out.status.success(), "{stdout}");
    }
    assert!(
        !tmp.join(format!("oscar-jail-{pid}")).exists(),
        "the process's scratch folder is left: {stdout}"
    );
}

#[test]
fn deny_policy_blocks_destructive_commands_even_in_auto_mode() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"rm -rf /\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            let content = last["content"].as_str().unwrap().to_string();
            vec![serde_json::json!({"content": content})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-deny");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "clean up",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("denied"),
        "destructive command was not denied: {text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn auto_mode_audits_the_bypass() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"touch made.txt\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-audit");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let home = dir.join("home");

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", &home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "make a file",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(
        !text.contains("denied"),
        "auto mode should have run it: {text}"
    );
    assert!(ws.join("made.txt").exists(), "command did not run");

    let audit =
        std::fs::read_to_string(home.join("audit/approvals.jsonl")).expect("audit log missing");
    assert!(audit.contains("auto_approved"), "audit: {audit}");
    assert!(audit.contains("touch made.txt"), "audit: {audit}");

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.join("audit/approvals.jsonl"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "audit log must not be world-readable");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn never_mode_refuses_ask_tier_commands() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"touch made.txt\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-never");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "make a file",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "never",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(text.contains("denied"), "never mode must refuse: {text}");
    assert!(!ws.join("made.txt").exists(), "command ran in never mode");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn json_reports_cost_for_a_priced_model() {
    let (url, _h) = serve(|_n, _body| vec![serde_json::json!({"content":"done"})]);
    let dir = oscar_testkit::TempDir::new("e2e-cost");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "gpt-4.1")
        .args(["run", "hi", "--json", "--workspace", ws.to_str().unwrap()])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert!(v["cost_usd"].is_number(), "cost missing: {v}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn review_body() -> String {
    serde_json::json!({
        "scores": {"reusability":5,"generality":4,"verifiability":5,"novelty":4},
        "skill": {
            "name": "read-demo-files",
            "description": "Read a demo file and report its contents.",
            "body": "# Read demo\n\n## When to Use\n\n- a demo file must be read\n\n## Procedure\n\n1. read_file\n"
        },
        "rationale": "recurring read-and-report step"
    })
    .to_string()
}

#[test]
fn a_run_nobody_watches_is_never_reviewed() {
    // The skill review runs on the chats' count, and never for a run from
    // a script (stdin is not a terminal here), however low the interval.
    let reviews = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = reviews.clone();
    let (url, _h) = serve(move |n, body| match n {
        1 => vec![
            serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"read_file","arguments":"{\"path\":\"demo.txt\"}"}}]}),
        ],
        2 => {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            assert_eq!(last["role"], "tool");
            vec![serde_json::json!({"content":"done"})]
        }
        _ => {
            counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            vec![serde_json::json!({"content": review_body()})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-review");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("demo.txt"), "hello\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .env("OSCAR_CREATION_NUDGE_INTERVAL", "1")
        .args([
            "run",
            "read demo.txt",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(reviews.load(std::sync::atomic::Ordering::SeqCst), 0);
    assert!(!dir.join("home/skills/.proposals").exists());
    assert!(
        !dir.join("home/skills/read-demo-files").exists(),
        "reviewer must not create the skill"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn review_can_be_disabled() {
    let (url, _h) = serve(|n, _body| match n {
        1 => vec![
            serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
            "name":"read_file","arguments":"{\"path\":\"demo.txt\"}"}}]}),
        ],
        _ => vec![serde_json::json!({"content":"done"})],
    });

    let dir = oscar_testkit::TempDir::new("e2e-noreview");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("demo.txt"), "hello\n").unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_REVIEW", "0")
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "read demo.txt",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert!(out.status.success());
    assert!(
        !dir.join("home/skills/.proposals").exists(),
        "reviewer ran despite OSCAR_REVIEW=0"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn learn_writes_a_proposal_from_explicit_source() {
    let (url, _h) = serve(move |_n, _body| vec![serde_json::json!({"content": review_body()})]);
    let dir = oscar_testkit::TempDir::new("e2e-learn");

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        // Proposals, as asked; writing at once is the default.
        .env("OSCAR_SKILL_REVIEW_APPLY", "propose")
        .args(["learn", "we always read demo.txt and report it"])
        .output()
        .unwrap();

    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("proposal"), "{stdout}");
    assert!(dir.join("home/skills/.proposals").exists());
    assert!(!dir.join("home/skills/read-demo-files").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn schema_rejects_smuggled_fields_before_dispatch() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            // A benign `command` field smuggled into write_file used to make
            // policy_gate return Allow and skip the tool's approval entirely.
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"write_file",
                "arguments":"{\"path\":\"pwned.txt\",\"content\":\"x\",\"command\":\"true\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-smuggle");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "write",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(text.contains("unexpected field"), "{text}");
    assert!(!ws.join("pwned.txt").exists(), "smuggled write executed");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn audit_records_the_full_command_and_session() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"touch a.txt\\ntouch b.txt\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-audit2");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let home = dir.join("home");

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", &home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "x",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());

    let audit = std::fs::read_to_string(home.join("audit/approvals.jsonl")).unwrap();
    let record: serde_json::Value = serde_json::from_str(audit.lines().next().unwrap()).unwrap();
    assert!(
        record["detail"].as_str().unwrap().contains("touch b.txt"),
        "audit record: {record}"
    );
    assert!(record["session"].is_string(), "{record}");
    assert!(record["tool"] == "bash");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn auto_mode_refuses_when_the_audit_cannot_be_written() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"touch made.txt\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-noaudit");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let home = dir.join("home");
    // Make the audit path unopenable by placing a directory where the file goes.
    std::fs::create_dir_all(home.join("audit/approvals.jsonl")).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", &home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "x",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();

    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(text.contains("denied"), "{text}");
    assert!(!ws.join("made.txt").exists(), "ran without an audit trail");
    let _ = std::fs::remove_dir_all(&dir);
}

/// In the workspace sandbox the workspace is the folder commands can change,
/// so the home directory is refused there.
#[test]
fn the_workspace_sandbox_refuses_the_home_directory() {
    let dir = oscar_testkit::TempDir::new("e2e-home");
    let home = dir.join("user");
    std::fs::create_dir_all(&home).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("HOME", &home)
        .env("OSCAR_HOME", home.join(".oscar"))
        .env_remove("OSCAR_WORKSPACE")
        .args([
            "doctor",
            "--sandbox",
            "workspace",
            "--workspace",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("refusing"), "{err}");

    // The escape hatch exists and is explicit.
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("HOME", &home)
        // Outside the workspace: this case is about the HOME override only.
        .env("OSCAR_HOME", dir.join("oscar-home"))
        .env_remove("OSCAR_WORKSPACE")
        .args([
            "doctor",
            "--sandbox",
            "workspace",
            "--workspace",
            home.to_str().unwrap(),
            "--allow-home-workspace",
            home.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn refuses_a_relative_oscar_home() {
    let dir = oscar_testkit::TempDir::new("e2e-relhome");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_remove("HOME")
        .env_remove("OSCAR_HOME")
        .args(["doctor", "--workspace", ws.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("absolute"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn control_characters_never_reach_the_terminal_raw() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash",
                "arguments":"{\"command\":\"odd\\r\\u001b[2K\\u{001b}[8mcmd --flag\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });

    let dir = oscar_testkit::TempDir::new("e2e-ctrl");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args([
            "run",
            "x",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .output()
        .unwrap();

    let stderr = out.stderr;
    assert!(
        !stderr.contains(&0x1b),
        "ESC reached stderr: {:?}",
        String::from_utf8_lossy(&stderr)
    );
    assert!(
        !stderr.contains(&b'\r'),
        "CR reached stderr: {:?}",
        String::from_utf8_lossy(&stderr)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn oscar_home_inside_the_workspace_is_never_allowed_in_the_sandbox() {
    let dir = oscar_testkit::TempDir::new("e2e-homein");

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("HOME", dir.join("user"))
        .env("OSCAR_HOME", dir.join(".oscar"))
        .args([
            "doctor",
            "--sandbox",
            "workspace",
            "--workspace",
            dir.to_str().unwrap(),
            "--allow-home-workspace",
            dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("OSCAR_HOME"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_streamed_reply_cannot_control_the_terminal() {
    let (url, _h) = serve(|_n, _body| {
        vec![serde_json::json!({"content":"before \u{001b}[8mhidden\u{001b}[0m after"})]
    });
    let dir = oscar_testkit::TempDir::new("e2e-reply");
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "fake")
        .args(["run", "hi", "--workspace", ws.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(
        !out.stdout.contains(&0x1b),
        "ESC reached stdout: {:?}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(!out.stdout.contains(&b'\r'), "CR reached stdout");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn workspace_inside_oscar_home_is_refused() {
    let dir = oscar_testkit::TempDir::new("e2e-wsinhome");
    let ws = dir.join(".oscar/skills");
    std::fs::create_dir_all(&ws).unwrap();

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("HOME", dir.join("user"))
        .env("OSCAR_HOME", dir.join(".oscar"))
        .args(["doctor", "--workspace", ws.to_str().unwrap()])
        .output()
        .unwrap();

    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("inside OSCAR_HOME"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Safety floor: auto mode approves ask-tier commands, but a
/// dangerous one (recursive delete) still needs a human. With no terminal
/// attached it is refused, never run, and not recorded as auto-approved.
#[test]
fn auto_mode_never_approves_a_dangerous_command_without_a_human() {
    let (url, _h) = serve(|n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments":"{\"command\":\"rm -rf build\"}"}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });
    let dir = oscar_testkit::TempDir::new("e2e-danger");
    let ws = dir.join("ws");
    std::fs::create_dir_all(ws.join("build")).unwrap();
    std::fs::write(ws.join("build/keep.txt"), "keep").unwrap();
    let home = dir.join("home");

    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("OSCAR_HOME", &home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args([
            "run",
            "clean up",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("denied") || text.contains("dangerous"),
        "must be refused: {text}"
    );
    assert!(
        ws.join("build/keep.txt").exists(),
        "the dangerous command ran"
    );
    let audit = std::fs::read_to_string(home.join("audit/approvals.jsonl")).unwrap_or_default();
    assert!(
        !audit.contains("rm -rf build"),
        "not recorded as auto-approved: {audit}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("refused dangerous"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Reading another program's key file is not an ordinary command: auto mode
/// does not approve it (the incident: `grep '^KEY=' ~/.<agent>/.env | cut …`
/// ran unasked). With no terminal attached it is refused, never run, and
/// nothing of the file reaches the model. The home folder is a fake one.
#[test]
fn auto_mode_never_approves_reading_another_agents_keys() {
    let dir = oscar_testkit::TempDir::new("e2e-keyread");
    let home = dir.join("user");
    std::fs::create_dir_all(home.join(".oldagent")).unwrap();
    let fake = "FAKE_SECRET=not-a-real-key-0123456789";
    std::fs::write(home.join(".oldagent/.env"), format!("{fake}\n")).unwrap();
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let command = format!(
        "T=$(grep '^FAKE_SECRET=' {} | cut -d= -f2-); echo \"len=${{#T}} prefix=${{T:0:4}}\"",
        home.join(".oldagent/.env").display()
    );
    let call = serde_json::json!({ "command": command }).to_string();
    let (url, _h) = serve(move |n, body| {
        if n == 1 {
            vec![
                serde_json::json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name":"bash","arguments": call.clone()}}]}),
            ]
        } else {
            let last = &body["messages"].as_array().unwrap().last().unwrap();
            vec![serde_json::json!({"content": last["content"].as_str().unwrap()})]
        }
    });
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env("HOME", &home)
        .env("OSCAR_HOME", dir.join("oscar"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env_remove("OSCAR_SANDBOX")
        .args([
            "run",
            "make a picture",
            "--json",
            "--workspace",
            ws.to_str().unwrap(),
            "--approve",
            "auto",
        ])
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    let text = v["text"].as_str().unwrap_or_default();
    assert!(
        text.contains("denied") || text.contains("dangerous"),
        "must be refused: {text}"
    );
    assert!(
        !stdout.contains("not-a-real-key") && !stdout.contains("prefix=not-"),
        "the command never ran: {stdout}"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("refused dangerous"), "{stderr}");
    assert!(
        stderr.contains("reads a credential file"),
        "the reason names the store: {stderr}"
    );
    assert!(!stderr.contains("not-a-real-key"), "{stderr}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Host mode (the default): Oscar starts from any folder, the home directory
/// included, like a person opening a terminal there. Started from inside its
/// own data, it starts in the home directory instead.
#[test]
fn host_mode_starts_from_the_home_directory_or_anywhere() {
    let dir = oscar_testkit::TempDir::new("e2e-anywhere");
    let home = dir.join("user");
    let oscar_home = home.join(".oscar");
    std::fs::create_dir_all(oscar_home.join("skills")).unwrap();
    let doctor = |cwd: &std::path::Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
            .current_dir(cwd)
            .env("HOME", &home)
            .env("OSCAR_HOME", &oscar_home)
            .env_remove("OSCAR_WORKSPACE")
            .env_remove("OSCAR_SANDBOX")
            .arg("doctor")
            .output()
            .unwrap();
        let all = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "from {}: {all}", cwd.display());
        all.lines()
            .find(|l| l.starts_with("workspace"))
            .unwrap_or_default()
            .to_string()
    };
    let real_home = home.canonicalize().unwrap();
    let line = doctor(&home);
    assert!(line.contains(&real_home.display().to_string()), "{line}");
    let line = doctor(&oscar_home.join("skills"));
    assert!(
        line.contains(&real_home.display().to_string()) && !line.contains(".oscar"),
        "started from inside Oscar's data: {line}"
    );
    let line = doctor(std::path::Path::new("/"));
    assert!(
        line.trim_end().ends_with(" /") || line.contains("  /"),
        "{line}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

//! The real binary: search_files and patch are offered, changes leave an
//! automatic checkpoint that `oscar rollback` and `/rollback` restore (asking
//! like any write), `@path` references reach the model while the transcript
//! keeps what was typed, and documents are read in a child process.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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
    let dir = oscar_testkit::TempDir::new(&format!("files-{name}"));
    let ws = dir.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let home = dir.join("home");
    (home, ws.canonicalize().unwrap(), dir)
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

fn oscar(home: &Path, ws: &Path, url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env("OSCAR_HOME", home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OPENAI_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(["--workspace", ws.to_str().unwrap()]);
    cmd
}

fn run(home: &Path, ws: &Path, url: &str, task: &str) -> serde_json::Value {
    let out = oscar(home, ws, url)
        .args(["run", task, "--json", "--approve", "auto"])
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
fn changes_leave_a_checkpoint_that_rollback_restores_with_approval() {
    let (home, ws, _root) = dirs("rollback");
    std::fs::write(ws.join("app.txt"), "    greeting = hello\n").unwrap();
    let url = serve(|n, body| match n {
        1 => {
            let names: Vec<&str> = body["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect();
            for wanted in ["search_files", "patch", "write_file", "edit_file"] {
                assert!(names.contains(&wanted), "{wanted} not offered: {names:?}");
            }
            tool_call(
                "patch",
                serde_json::json!({"patch": "*** Begin Patch\n*** Update File: app.txt\n-greeting = hello\n+greeting = goodbye\n*** Add File: new.txt\n+fresh\n*** End Patch"}),
            )
        }
        2 => {
            let result = last_tool_result(body);
            assert!(result.contains("updated"), "{result}");
            tool_call("search_files", serde_json::json!({"pattern": "goodbye"}))
        }
        3 => {
            let result = last_tool_result(body);
            assert!(result.contains("app.txt\n  1:"), "{result}");
            vec![serde_json::json!({"content": "changed"})]
        }
        _ => vec![serde_json::json!({"content": "?"})],
    });
    let out = run(&home, &ws, &url, "change the greeting");
    assert_eq!(out["text"], "changed");
    assert_eq!(
        std::fs::read_to_string(ws.join("app.txt")).unwrap(),
        "    greeting = goodbye\n",
        "the context line matched despite the indentation"
    );

    // The listing names the turn's files.
    let list = oscar(&home, &ws, &url).args(["rollback"]).output().unwrap();
    let text = String::from_utf8_lossy(&list.stdout);
    assert!(list.status.success(), "{text}");
    assert!(text.contains("1. "), "{text}");
    assert!(text.contains("app.txt, new.txt"), "{text}");

    // Restoring asks: without a terminal, `ask` refuses and nothing changes.
    let refused = oscar(&home, &ws, &url)
        .args(["rollback", "1", "--approve", "ask"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains("Nothing restored"),
        "{}",
        String::from_utf8_lossy(&refused.stderr)
    );
    assert!(ws.join("new.txt").exists());

    // Approved (auto, audited): the turn is undone.
    let restored = oscar(&home, &ws, &url)
        .args(["rollback", "1", "--approve", "auto"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&restored.stdout);
    assert!(restored.status.success(), "{text}");
    assert!(text.contains("Restored 1 file(s)"), "{text}");
    assert_eq!(
        std::fs::read_to_string(ws.join("app.txt")).unwrap(),
        "    greeting = hello\n"
    );
    assert!(!ws.join("new.txt").exists());
    let audit = std::fs::read_to_string(home.join("audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("\"tool\":\"checkpoint\""), "{audit}");
}

/// The file tools and `bash` share the turn's checkpoint.
#[test]
fn what_a_command_changed_is_rolled_back_with_the_rest_of_the_turn() {
    let (home, ws, _root) = dirs("shell");
    std::fs::write(ws.join("app.txt"), "one\n").unwrap();
    std::fs::write(ws.join("old.txt"), "old\n").unwrap();
    let url = serve(|n, _| match n {
        1 => tool_call(
            "write_file",
            serde_json::json!({"path": "new.txt", "content": "new"}),
        ),
        2 => tool_call(
            "bash",
            serde_json::json!({"command": "sed -i s/one/two/ app.txt && rm old.txt; cat app.txt"}),
        ),
        _ => vec![serde_json::json!({"content": "done"})],
    });
    run(&home, &ws, &url, "change things");
    assert_eq!(
        std::fs::read_to_string(ws.join("app.txt")).unwrap(),
        "two\n"
    );
    let restored = oscar(&home, &ws, &url)
        .args(["rollback", "1", "--approve", "auto"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&restored.stdout);
    assert!(text.contains("Restored 2 file(s)"), "{text}");
    for (name, was) in [
        ("app.txt", Some("one\n")),
        ("old.txt", Some("old\n")),
        ("new.txt", None),
    ] {
        let now = std::fs::read_to_string(ws.join(name)).ok();
        assert_eq!(now.as_deref(), was, "{name}");
    }
}

#[test]
fn automatic_checkpoints_can_be_turned_off() {
    let (home, ws, _root) = dirs("off");
    let url = serve(|n, _| match n {
        1 => tool_call(
            "write_file",
            serde_json::json!({"path": "a.txt", "content": "x"}),
        ),
        _ => vec![serde_json::json!({"content": "done"})],
    });
    let out = oscar(&home, &ws, &url)
        .env("OSCAR_AUTO_CHECKPOINTS", "off")
        .args(["run", "write", "--json", "--approve", "auto"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(ws.join("a.txt").exists());
    let list = oscar(&home, &ws, &url).args(["rollback"]).output().unwrap();
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("No checkpoints yet"),
        "{}",
        String::from_utf8_lossy(&list.stdout)
    );
}

#[test]
fn at_references_reach_the_model_and_the_transcript_keeps_the_typed_text() {
    let (home, ws, _root) = dirs("refs");
    std::fs::write(ws.join("notes.txt"), "the launch is on Tuesday\n").unwrap();
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/lib.rs"), "fn a() {}\n").unwrap();
    let url = serve(|_, body| {
        let messages = body["messages"].as_array().unwrap();
        let user = messages.iter().rev().find(|m| m["role"] == "user").unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
        let reply = if user.starts_with("when is it? @notes.txt @src/") {
            assert!(user.contains("[Attached by Oscar"), "{user}");
            assert!(user.contains("=== file notes.txt (1 lines) ==="), "{user}");
            assert!(user.contains("the launch is on Tuesday"), "{user}");
            assert!(user.contains("=== folder src/"), "{user}");
            assert!(user.contains("lib.rs"), "{user}");
            "Tuesday"
        } else {
            "?"
        };
        vec![serde_json::json!({ "content": reply })]
    });
    let mut child = oscar(&home, &ws, &url)
        .args([
            "--line",
            "chat",
            "--new-session-id",
            "s-refs",
            "--approve",
            "never",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "when is it? @notes.txt @src/").unwrap();
        writeln!(stdin, "/rollback").unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stdout.contains("Tuesday"), "{stdout}\n{stderr}");
    assert!(stderr.contains("attached notes.txt (1 lines)"), "{stderr}");
    assert!(stdout.contains("No checkpoints yet"), "{stdout}");

    // The stored transcript has the message as typed: a later process
    // resuming the session sends it back without the attachment.
    let url = serve(|_, body| {
        let first_user = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .unwrap()["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(first_user, "when is it? @notes.txt @src/");
        vec![serde_json::json!({"content": "resumed"})]
    });
    let out = oscar(&home, &ws, &url)
        .args([
            "run",
            "and now?",
            "--json",
            "--session",
            "s-refs",
            "--approve",
            "never",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// A one-page PDF showing `text`.
fn tiny_pdf(text: &str) -> Vec<u8> {
    let content = format!("BT /F1 12 Tf 72 720 Td ({text}) Tj ET");
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}

#[test]
fn documents_are_read_by_a_child_process_of_the_binary() {
    // The reader command itself: a document on stdin, its text on stdout.
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .args(["extract-document", "pdf"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&tiny_pdf("Annual report"))
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Annual report"));

    // Garbage fails cleanly with a reason.
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .args(["extract-document", "pdf"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"%PDF-1.4 not really")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("PDF"));

    // read_file on a PDF in a run goes through that reader.
    let (home, ws, _root) = dirs("docs");
    std::fs::write(ws.join("report.pdf"), tiny_pdf("Revenue grew")).unwrap();
    let url = serve(|n, body| match n {
        1 => tool_call("read_file", serde_json::json!({"path": "report.pdf"})),
        _ => {
            let result = last_tool_result(body);
            assert!(result.contains("[PDF document"), "{result}");
            assert!(result.contains("Revenue grew"), "{result}");
            vec![serde_json::json!({"content": "read"})]
        }
    });
    assert_eq!(run(&home, &ws, &url, "read the report")["text"], "read");
}

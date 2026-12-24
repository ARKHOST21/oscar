//! Smart approvals with a fake judge, allow and deny rules, the unattended
//! policy and the doctor lines, through the real binary.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

/// What the fake server answers: SSE deltas, or an HTTP error status.
enum Answer {
    Deltas(Vec<Value>),
    Status(u16),
}

type Seen = Arc<Mutex<Vec<Value>>>;

/// An OpenAI-compatible server: `script(body)` answers each request; every
/// request body is kept.
fn serve<F>(script: F) -> (String, Seen)
where
    F: Fn(&Value) -> Answer + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let kept = seen.clone();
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
            kept.lock().unwrap().push(body.clone());
            let out = match script(&body) {
                Answer::Deltas(deltas) => {
                    let mut out =
                        String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
                    for delta in deltas {
                        out.push_str(&format!(
                            "data: {}\n\n",
                            json!({"choices":[{"delta": delta}]})
                        ));
                    }
                    out.push_str("data: [DONE]\n\n");
                    out
                }
                Answer::Status(code) => format!(
                    "HTTP/1.1 {code} Error\r\nContent-Type: application/json\r\nContent-Length: 27\r\n\r\n{{\"error\":\"judge is down\"}}"
                ),
            };
            let _ = stream.write_all(out.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, seen)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn say(text: &str) -> Answer {
    Answer::Deltas(vec![json!({"content": text})])
}

fn bash(command: &str) -> Answer {
    Answer::Deltas(vec![json!({"tool_calls":[{"index":0,"id":"c1","function":{
        "name": "bash", "arguments": json!({"command": command}).to_string()}}]})])
}

fn last_tool(body: &Value) -> Option<String> {
    let last = body["messages"].as_array()?.last()?;
    (last["role"] == "tool").then(|| last["content"].as_str().unwrap_or("").to_string())
}

/// The main model runs `command` once, then reports the tool result. The
/// judge (model `judge-model`) answers `verdict`.
fn agent_with_judge(command: &'static str, verdict: Option<&'static str>) -> (String, Seen) {
    serve(move |body| {
        if body["model"] == "judge-model" {
            return match verdict {
                Some(v) => say(v),
                None => Answer::Status(500),
            };
        }
        match last_tool(body) {
            Some(result) => say(&format!("tool said: {result}")),
            None => bash(command),
        }
    })
}

fn root(name: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("approvals-{name}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

fn oscar(dir: &Path, url: &str, env: &[(&str, &str)], args: &[&str]) -> (bool, String, String) {
    let (code, out, err) = oscar_status(dir, url, env, args);
    (code == Some(0), out, err)
}

/// [`oscar`] with the exit code: `oscar run` exits 2 when a call needed an
/// approval nobody could give.
fn oscar_status(
    dir: &Path,
    url: &str,
    env: &[(&str, &str)],
    args: &[&str],
) -> (Option<i32>, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "sk-test-key-not-real")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "main-model")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn judge_requests(seen: &Seen) -> Vec<Value> {
    seen.lock()
        .unwrap()
        .iter()
        .filter(|b| b["model"] == "judge-model")
        .cloned()
        .collect()
}

fn audit(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap_or_default()
}

const SMART: [(&str, &str); 1] = [("OSCAR_APPROVAL_MODEL", "judge-model")];

#[test]
fn the_judge_approves_routine_commands_with_an_audit_line() {
    let dir = root("smart-ok");
    let (url, seen) = agent_with_judge(
        "mkdir made-by-smart",
        Some("{\"decision\": \"approve\", \"reason\": \"creates the folder the user asked for\"}"),
    );
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &SMART,
        &["run", "make the made-by-smart folder", "--approve", "smart"],
    );
    assert!(ok, "{err}");
    assert!(dir.join("ws/made-by-smart").is_dir(), "{out}\n{err}");
    let judged = judge_requests(&seen);
    assert_eq!(judged.len(), 1);
    // The judge saw the exact command, the workspace and the request.
    let shown = judged[0]["messages"].to_string();
    assert!(shown.contains("mkdir made-by-smart"), "{shown}");
    assert!(shown.contains("make the made-by-smart folder"), "{shown}");
    assert!(shown.contains(dir.join("ws").to_str().unwrap()), "{shown}");
    let log = audit(&dir);
    assert!(log.contains("\"event\":\"smart_approved\""), "{log}");
    assert!(log.contains("openai-compatible:judge-model"), "{log}");
    assert!(err.contains("[approve:smart]"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_judge_refuses_with_its_reason_shown_to_the_model() {
    let dir = root("smart-deny");
    let (url, _) = agent_with_judge(
        "mkdir not-made",
        Some("{\"decision\": \"deny\", \"reason\": \"nothing in the request asks for it\"}"),
    );
    // Refused with nobody to ask: the run says so with exit code 2.
    let (code, out, err) =
        oscar_status(&dir, &url, &SMART, &["run", "hello", "--approve", "smart"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(!dir.join("ws/not-made").exists());
    assert!(out.contains("refused by the approval reviewer"), "{out}");
    assert!(out.contains("nothing in the request asks for it"), "{out}");
    assert!(audit(&dir).contains("smart_denied"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unsure_or_failing_judges_and_dangerous_commands_go_to_a_person() {
    // Unsure: asked of a person; there is no terminal, so refused.
    let dir = root("smart-ask");
    let (url, _) = agent_with_judge(
        "mkdir maybe",
        Some("{\"decision\": \"ask\", \"reason\": \"not sure\"}"),
    );
    // Refused with nobody to ask: exit code 2 each time.
    let (code, out, err) = oscar_status(&dir, &url, &SMART, &["run", "x", "--approve", "smart"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(!dir.join("ws/maybe").exists());
    assert!(out.contains("no interactive approver"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);

    // The judge fails: the same.
    let dir = root("smart-down");
    let (url, seen) = agent_with_judge("mkdir maybe", None);
    let (code, out, err) = oscar_status(&dir, &url, &SMART, &["run", "x", "--approve", "smart"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(!dir.join("ws/maybe").exists());
    assert!(out.contains("no interactive approver"), "{out}");
    assert!(!judge_requests(&seen).is_empty());
    let _ = std::fs::remove_dir_all(&dir);

    // Dangerous: the judge is never asked, even one that approves all.
    let dir = root("smart-danger");
    std::fs::create_dir_all(dir.join("ws/keep/inner")).unwrap();
    let (url, seen) = agent_with_judge(
        "rm -r keep",
        Some("{\"decision\": \"approve\", \"reason\": \"fine\"}"),
    );
    let (code, out, err) = oscar_status(&dir, &url, &SMART, &["run", "x", "--approve", "smart"]);
    assert_eq!(code, Some(2), "{err}");
    assert!(dir.join("ws/keep/inner").is_dir(), "{out}");
    assert!(judge_requests(&seen).is_empty());
    let _ = std::fs::remove_dir_all(&dir);

    // Deny-tier: refused before anyone is asked.
    let dir = root("smart-denytier");
    let (url, seen) = agent_with_judge(
        "rm -rf /",
        Some("{\"decision\": \"approve\", \"reason\": \"fine\"}"),
    );
    let (ok, out, err) = oscar(&dir, &url, &SMART, &["run", "x", "--approve", "smart"]);
    assert!(ok, "{err}");
    assert!(out.contains("denied by policy"), "{out}");
    assert!(judge_requests(&seen).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn allow_and_deny_rules_are_managed_and_applied() {
    let dir = root("rules");
    let (url, _) = agent_with_judge("mkdir by-rule", None);
    let none: [(&str, &str); 0] = [];
    let (ok, out, err) = oscar(&dir, &url, &none, &["approvals", "add", "mkdir by-rule"]);
    assert!(ok, "{err}");
    assert!(out.contains("allow `mkdir by-rule`"), "{out}");
    // Too broad, judged by content, or not a pattern: refused.
    for bad in ["*", "bash", "rm x; ls"] {
        let (ok, _, err) = oscar(&dir, &url, &none, &["approvals", "add", bad]);
        assert!(!ok, "{bad} should be refused");
        assert!(!err.is_empty());
    }
    // No terminal and `ask`: the allow rule lets it run anyway.
    let (ok, out, err) = oscar(&dir, &url, &none, &["run", "x"]);
    assert!(ok, "{err}");
    assert!(dir.join("ws/by-rule").is_dir(), "{out}");
    std::fs::remove_dir(dir.join("ws/by-rule")).unwrap();

    // A deny rule beats the allow rule and auto mode.
    let (ok, _, err) = oscar(
        &dir,
        &url,
        &none,
        &["approvals", "add", "--deny", "mkdir *"],
    );
    assert!(ok, "{err}");
    let (ok, out, err) = oscar(&dir, &url, &none, &["run", "x", "--approve", "auto"]);
    assert!(ok, "{err}");
    assert!(!dir.join("ws/by-rule").exists());
    assert!(out.contains("matches your deny rule `mkdir *`"), "{out}");

    let (ok, out, _) = oscar(&dir, &url, &none, &["approvals", "list"]);
    assert!(ok);
    assert!(out.contains("allow (1):\n  mkdir by-rule"), "{out}");
    assert!(out.contains("deny (1):\n  mkdir *"), "{out}");
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(config.contains("allow = [\"mkdir by-rule\"]"), "{config}");
    let (ok, out, err) = oscar(&dir, &url, &none, &["config", "check"]);
    assert!(ok, "{out}{err}");
    let (ok, _, err) = oscar(&dir, &url, &none, &["config", "set", "allow", "x y"]);
    assert!(!ok && err.contains("oscar approvals add"), "{err}");

    let (ok, out, _) = oscar(&dir, &url, &none, &["approvals", "remove", "mkdir *"]);
    assert!(ok && out.contains("from deny"), "{out}");
    let (ok, _, _) = oscar(&dir, &url, &none, &["approvals", "remove", "nothing here"]);
    assert!(!ok);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn suggestions_come_from_the_audit_log_and_are_added_when_picked() {
    let dir = root("suggest");
    let (url, _) = agent_with_judge("true", None);
    std::fs::create_dir_all(dir.join("home/audit")).unwrap();
    let line = |event: &str, detail: &str| {
        json!({"event": event, "tool": "bash", "detail": detail, "session": "s"}).to_string()
    };
    let log = [
        line("approved", "cargo test"),
        line("auto_approved", "cargo test --release"),
        line("smart_approved", "cargo test -p core"),
        line("approved", "npm run lint"),
    ]
    .join("\n");
    std::fs::write(dir.join("home/audit/approvals.jsonl"), log).unwrap();
    let none: [(&str, &str); 0] = [];
    let (ok, out, err) = oscar(&dir, &url, &none, &["approvals", "suggest"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("1. allow `cargo test` — approved 3 times"),
        "{out}"
    );
    assert!(!out.contains("npm run lint"), "{out}");
    assert!(out.contains("--add"), "{out}");
    // Only numbers from the list.
    let (ok, _, _) = oscar(&dir, &url, &none, &["approvals", "suggest", "--add", "7"]);
    assert!(!ok);
    let (ok, out, err) = oscar(&dir, &url, &none, &["approvals", "suggest", "--add", "1"]);
    assert!(ok, "{err}");
    assert!(out.contains("allow `cargo test` added"), "{out}");
    let (_, out, _) = oscar(&dir, &url, &none, &["approvals", "suggest"]);
    assert!(out.contains("Nothing to suggest"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_shows_the_unattended_policy_the_timeout_the_judge_and_the_rules() {
    let dir = root("doctor");
    let (url, _) = agent_with_judge("true", None);
    let (ok, out, err) = oscar(
        &dir,
        &url,
        &[
            ("OSCAR_APPROVE", "smart"),
            ("OSCAR_APPROVAL_MODEL", "judge-model"),
            ("OSCAR_APPROVAL_TIMEOUT", "90"),
        ],
        &["doctor"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("approve     smart"), "{out}");
    assert!(out.contains("unattended  never (default)"), "{out}");
    assert!(
        out.contains("judge       openai-compatible:judge-model (approval_model)"),
        "{out}"
    );
    assert!(
        out.contains(
            "timeout     approvals wait 90 s in chats and the terminal, then count as denied; \
             most chat questions can still be answered for 24 h (every prompt says so)"
        ),
        "{out}"
    );
    // Unset: five minutes in chats, half an hour in the terminal.
    let (ok, out, err) = oscar(&root("doctor-default-wait"), &url, &[], &["doctor"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(
            "timeout     approvals wait 5 min in chats and 30 min in the terminal chats, then \
             count as denied; most chat questions can still be answered for 24 h; `oscar run` \
             waits until answered (approval_timeout)"
        ),
        "{out}"
    );
    // How long a dangerous call allowed for the session stays allowed.
    assert!(
        out.contains(
            "grants      a dangerous call allowed for the session stays allowed until the \
             session ends (dangerous_session_minutes)"
        ),
        "{out}"
    );
    for (set, said) in [
        (
            "0",
            "stays allowed until the session ends (dangerous_session_minutes)",
        ),
        (
            "90",
            "stays allowed for 1 h 30 min (dangerous_session_minutes)",
        ),
        (
            "a while",
            "stays allowed until the session ends (dangerous_session_minutes); `a while` is \
             not a number of minutes from 0 to 10080, so the default holds",
        ),
    ] {
        let (ok, out, err) = oscar(
            &root("doctor-grants"),
            &url,
            &[("OSCAR_DANGEROUS_SESSION_MINUTES", set)],
            &["doctor"],
        );
        assert!(ok, "{err}");
        assert!(out.contains(said), "{set}: {out}");
    }
    assert!(out.contains("rules       0 allow, 0 deny"), "{out}");
    assert!(
        out.contains("helpers     helpers run on main-model (the main model)"),
        "{out}"
    );
    assert!(out.contains("worktrees   off:"), "{out}");

    // approve = auto keeps auto for unattended runs unless told otherwise.
    let (_, out, _) = oscar(&dir, &url, &[("OSCAR_APPROVE", "auto")], &["doctor"]);
    assert!(
        out.contains("unattended  auto (from approve = auto"),
        "{out}"
    );
    let (_, out, _) = oscar(
        &dir,
        &url,
        &[
            ("OSCAR_APPROVE", "auto"),
            ("OSCAR_UNATTENDED_APPROVE", "never"),
        ],
        &["doctor"],
    );
    assert!(
        out.contains("unattended  never (OSCAR_UNATTENDED_APPROVE)"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_default_is_auto_routine_calls_run_audited_and_dangerous_ones_never_do() {
    // No --approve, no config: `auto`. A routine command runs, with an
    // audit line written before it does.
    let dir = root("default-auto");
    let (url, _) = agent_with_judge("mkdir made-by-default", None);
    let (ok, out, err) = oscar(&dir, &url, &[], &["run", "make a folder"]);
    assert!(ok, "{err}");
    assert!(dir.join("ws/made-by-default").is_dir(), "{out}{err}");
    assert!(err.contains("[approve:auto]"), "{err}");
    let log = audit(&dir);
    assert!(
        log.contains("\"event\":\"auto_approved\"") && log.contains("mkdir made-by-default"),
        "{log}"
    );

    // A dangerous command needs a human: with nobody to ask, refused.
    let dir = root("default-dangerous");
    std::fs::create_dir_all(dir.join("ws/keep/inner")).unwrap();
    let (url, _) = agent_with_judge("rm -r keep", None);
    let (_, out, err) = oscar(&dir, &url, &[], &["run", "remove keep"]);
    assert!(dir.join("ws/keep/inner").is_dir(), "{out}{err}");
    assert!(err.contains("refused dangerous"), "{err}");

    // The deny tier stays refused.
    let dir = root("default-deny");
    let (url, _) = agent_with_judge("mkfs.ext4 /dev/sda", None);
    let (_, out, err) = oscar(&dir, &url, &[], &["run", "format it"]);
    assert!(out.contains("denied by policy"), "{out}{err}");

    // `oscar doctor` says where the mode came from, and runs nobody watches
    // still refuse what needs approval unless that is configured.
    let (ok, out, err) = oscar(&dir, &url, &[], &["doctor"]);
    assert!(ok, "{err}");
    assert!(out.contains("approve     auto (built-in default)"), "{out}");
    assert!(out.contains("unattended  never (default)"), "{out}");
}

#[test]
fn off_is_auto_never_more_and_manual_is_ask() {
    // `--approve off`: a routine command runs, with an audit line.
    let dir = root("off-routine");
    let (url, _) = agent_with_judge("mkdir made-by-off", None);
    let (ok, out, err) = oscar(&dir, &url, &[], &["run", "x", "--approve", "off"]);
    assert!(ok, "{out}\n{err}");
    assert!(dir.join("ws/made-by-off").is_dir(), "{out}");
    assert!(audit(&dir).contains("made-by-off"), "{}", audit(&dir));
    let _ = std::fs::remove_dir_all(&dir);

    // A dangerous one still needs a person: with nobody to ask, refused.
    let dir = root("off-danger");
    std::fs::create_dir_all(dir.join("ws/keep/inner")).unwrap();
    let (url, _) = agent_with_judge("rm -r keep", None);
    let (code, out, err) = oscar_status(&dir, &url, &[], &["run", "x", "--approve", "off"]);
    assert_eq!(code, Some(2), "{out}\n{err}");
    assert!(dir.join("ws/keep/inner").is_dir(), "{out}");
    let _ = std::fs::remove_dir_all(&dir);

    // `approve = "manual"` in config.toml is ask: nobody to ask, refused.
    let dir = root("manual");
    std::fs::write(dir.join("home/config.toml"), "approve = \"manual\"\n").unwrap();
    let (url, _) = agent_with_judge("mkdir made-by-manual", None);
    let (code, out, err) = oscar_status(&dir, &url, &[], &["run", "x"]);
    assert_eq!(code, Some(2), "{out}\n{err}");
    assert!(!dir.join("ws/made-by-manual").exists());
    assert!(out.contains("no interactive approver"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

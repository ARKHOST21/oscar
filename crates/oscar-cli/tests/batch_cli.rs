//! `oscar batch`: the real binary against a scripted model server. Each
//! prompt runs in its own temporary workspace, approvals are `never` unless
//! `--approve auto` is given, dangerous commands are refused either way
//! (only `--approve yolo` on the command line runs them), and a second run
//! resumes instead of starting over. A line's `setup` and `check` commands
//! run in the prompt's workspace around the turn and say whether the task
//! was solved; each is over when it exits, and what it left running is
//! stopped then, at its time limit and with the batch.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

/// An OpenAI-compatible SSE server: a prompt naming "write" asks for a file
/// write, "danger" for a recursive delete; after a tool result it reports
/// what came back; "model down" is answered with an error; anything else
/// is greeted.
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
            if user.contains("model down") {
                let body = json!({"error": {"message": "the model is down",
                    "type": "invalid_request_error"}})
                .to_string();
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.flush();
                continue;
            }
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
    command(dir, url, extra).output().unwrap()
}

/// `oscar batch prompts.jsonl --out <dir>/out` with `extra`, not yet run.
fn command(dir: &std::path::Path, url: &str, extra: &[&str]) -> Command {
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
    cmd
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

fn summary(dir: &std::path::Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(dir.join("out/summary.json")).unwrap()).unwrap()
}

/// The names of an object's fields, sorted.
fn keys(value: &Value) -> Vec<String> {
    let mut keys: Vec<String> = value.as_object().unwrap().keys().cloned().collect();
    keys.sort();
    keys
}

/// The prompts file made of these lines.
fn lines_of(lines: &[Value]) -> String {
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// `--approve yolo` is a choice for the batch: the dangerous command is
/// not refused, and it is on record as the mode's doing. A yolo that is
/// only configured does not count, like any configured mode.
#[test]
fn yolo_on_the_command_line_runs_dangerous_commands_and_a_configured_one_does_not() {
    let (url, _count) = serve();
    let prompts = "{\"id\": \"d\", \"prompt\": \"danger zone\"}\n";
    let dir = setup("yolo", prompts);
    let out = batch(&dir, &url, &["--approve", "yolo"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stderr.contains("approvals yolo, dangerous commands run too"),
        "{stderr}"
    );
    let lines = results(&dir);
    let danger = by_id(&lines, "d");
    assert_eq!(danger["outcome"], "done", "{danger}");
    assert!(
        danger["refused_calls"]
            .as_array()
            .is_none_or(|r| r.is_empty())
    );
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(
        audit
            .lines()
            .any(|l| l.contains("\"yolo_approved\"") && l.contains("rm -r build")),
        "{audit}"
    );

    // Only in config.toml: the batch stays at never.
    let dir = setup("yolo-configured", prompts);
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(dir.join("home/config.toml"), "approve = \"yolo\"\n").unwrap();
    let out = batch(&dir, &url, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("approvals never"), "{stderr}");
    let lines = results(&dir);
    assert_eq!(by_id(&lines, "d")["outcome"], "refused");
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap_or_default();
    assert!(!audit.contains("yolo_approved"), "{audit}");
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
    let summary = summary(&dir);
    assert_eq!(summary["outcomes"]["done"], 1);
    assert_eq!(summary["outcomes"]["refused"], 1);
    assert_eq!(summary["approvals"], "never");
    // A file without `setup` or `check` gets the fields it always had, and
    // nothing about checks.
    assert_eq!(
        keys(&summary),
        [
            "approvals",
            "completion_tokens",
            "cost_usd",
            "finished_at",
            "interrupted",
            "model",
            "outcomes",
            "prompt_tokens",
            "prompts",
            "results",
            "skipped"
        ]
    );
    assert_eq!(
        keys(hello),
        [
            "conversation",
            "cost_usd",
            "duration_ms",
            "finished_at",
            "id",
            "line",
            "model",
            "outcome",
            "prompt",
            "provider",
            "refused_calls",
            "session",
            "started_at",
            "stopped_at_limit",
            "text",
            "tool_calls",
            "turns",
            "usage",
            "workspace"
        ]
    );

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
    assert!(String::from_utf8_lossy(&out.stderr).contains("never (the default), auto or yolo"));
}

#[test]
fn a_check_says_whether_each_task_was_solved() {
    let (url, count) = serve();
    // Something shaped like a key, as a check might print one.
    let token = format!("sk-{}", "a1b2c3".repeat(4));
    let dir = setup(
        "check",
        &lines_of(&[
            // The agent writes the file the check looks for.
            json!({"id": "solved", "prompt": "write a file",
            "setup": "echo seeded > seed.txt",
            "check": format!(
                "grep -q seeded seed.txt && grep -q x made-by-batch.txt && pwd \
                 && echo \"key=[$OPENAI_API_KEY]\" && echo {token}"
            )}),
            // The agent only answers: the same kind of check does not pass.
            json!({"id": "idle", "prompt": "hello there",
                "setup": "echo seeded > seed.txt",
                "check": "echo looking; test -f made-by-batch.txt"}),
            // A turn that ended refused is checked all the same.
            json!({"id": "refused", "prompt": "danger zone",
                "setup": "mkdir build",
                "check": "test ! -d build"}),
            json!({"id": "plain", "prompt": "hello again"}),
        ]),
    );
    let out = batch(&dir, &url, &["--approve", "auto"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let lines = results(&dir);
    assert_eq!(lines.len(), 4, "{lines:?}");

    let solved = by_id(&lines, "solved");
    assert_eq!(solved["outcome"], "done", "{solved}");
    assert_eq!(solved["passed"], true, "{solved}");
    assert_eq!(solved["check"]["exit_status"], 0, "{solved}");
    assert_eq!(solved["check"]["timed_out"], false, "{solved}");
    assert!(solved["check"]["duration_ms"].is_u64(), "{solved}");
    let printed = solved["check"]["output"].as_str().unwrap();
    // It ran in the prompt's own workspace, after the setup and the turn.
    assert_eq!(
        printed.lines().next().unwrap(),
        solved["workspace"].as_str().unwrap(),
        "{printed}"
    );
    // Oscar's keys are not handed to it, and what it prints is redacted.
    assert!(printed.contains("key=[]"), "{printed}");
    assert!(
        !solved.to_string().contains(&token) && printed.contains("<redacted:"),
        "{solved}"
    );
    assert!(solved.get("setup").is_none(), "{solved}");

    let idle = by_id(&lines, "idle");
    assert_eq!(idle["outcome"], "done", "{idle}");
    assert_eq!(idle["text"], "hi: hello there");
    assert_eq!(idle["passed"], false, "{idle}");
    assert_eq!(idle["check"]["exit_status"], 1, "{idle}");
    assert_eq!(idle["check"]["output"], "looking", "{idle}");

    let refused = by_id(&lines, "refused");
    assert_eq!(refused["outcome"], "refused", "{refused}");
    assert_eq!(refused["passed"], false, "{refused}");

    // No check: the line it always was.
    let plain = by_id(&lines, "plain");
    assert_eq!(plain["outcome"], "done", "{plain}");
    for field in ["passed", "check", "setup"] {
        assert!(plain.get(field).is_none(), "{field}: {plain}");
    }

    let summary = summary(&dir);
    assert_eq!(
        summary["checks"],
        json!({"passed": 1, "failed": 2, "unchecked": 1}),
        "{summary}"
    );
    assert_eq!(summary["outcomes"], json!({"done": 3, "refused": 1}));
    assert!(stderr.contains("idle: done, failed"), "{stderr}");
    assert!(stderr.contains("solved: done, passed"), "{stderr}");

    // A failed check is a result, not an error: nothing runs again.
    let asked = count.load(Ordering::SeqCst);
    let out = batch(&dir, &url, &["--approve", "auto", "--retry-failed"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("4 already done, 0 to run"), "{stderr}");
    assert_eq!(count.load(Ordering::SeqCst), asked);
}

#[test]
fn a_failed_setup_is_an_error_and_the_turn_does_not_run() {
    let (url, count) = serve();
    let dir = setup(
        "setup",
        &lines_of(&[
            json!({"id": "broken", "prompt": "hello there",
                "setup": "echo cannot prepare >&2; exit 3", "check": "true"}),
            // A check that could never run (it names Oscar's own data) is
            // found before the model is asked anything.
            json!({"id": "own", "prompt": "hello there",
                "check": "ls \"$OSCAR_HOME\""}),
        ]),
    );
    let out = batch(&dir, &url, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let lines = results(&dir);
    assert_eq!(lines.len(), 2, "{lines:?}");

    let broken = by_id(&lines, "broken");
    assert_eq!(broken["outcome"], "error", "{broken}");
    assert_eq!(broken["error"], "setup failed: exit status 3", "{broken}");
    assert_eq!(broken["setup"]["exit_status"], 3, "{broken}");
    assert_eq!(broken["setup"]["output"], "cannot prepare", "{broken}");
    for field in ["passed", "check", "text", "conversation"] {
        assert!(broken.get(field).is_none(), "{field}: {broken}");
    }

    let own = by_id(&lines, "own");
    assert_eq!(own["outcome"], "error", "{own}");
    assert!(
        own["error"].as_str().unwrap().starts_with("check not run"),
        "{own}"
    );
    assert!(own.get("passed").is_none(), "{own}");

    assert_eq!(count.load(Ordering::SeqCst), 0, "no turn ran");
    let summary = summary(&dir);
    assert_eq!(summary["outcomes"], json!({"error": 2}), "{summary}");
    assert_eq!(
        summary["checks"],
        json!({"passed": 0, "failed": 0, "unchecked": 2}),
        "{summary}"
    );

    // Errors are what --retry-failed runs again.
    let out = batch(&dir, &url, &["--retry-failed"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("0 already done, 2 to run"), "{stderr}");
    assert_eq!(results(&dir).len(), 4);
}

#[test]
fn a_command_past_its_time_limit_is_stopped_with_what_it_started() {
    let (url, count) = serve();
    let dir = setup("limit", "");
    let late = dir.join("late.txt");
    std::fs::write(
        dir.join("real").join("prompts.jsonl"),
        lines_of(&[
            json!({"id": "slow", "prompt": "hello there",
                "check": format!(
                    "(sleep 6; touch '{}') & echo started; sleep 300",
                    late.display()
                ),
                "check_timeout": 2}),
            json!({"id": "stuck", "prompt": "hello there",
                "setup": "echo preparing; sleep 300", "setup_timeout": 2,
                "check": "true"}),
        ]),
    )
    .unwrap();
    let started = std::time::Instant::now();
    let out = batch(&dir, &url, &["--workers", "2"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(started.elapsed().as_secs() < 120, "the limits were kept");
    let lines = results(&dir);

    let slow = by_id(&lines, "slow");
    assert_eq!(slow["outcome"], "done", "{slow}");
    assert_eq!(slow["passed"], false, "{slow}");
    assert_eq!(slow["check"]["timed_out"], true, "{slow}");
    assert!(slow["check"]["exit_status"].is_null(), "{slow}");
    assert_eq!(slow["check"]["output"], "started", "{slow}");

    let stuck = by_id(&lines, "stuck");
    assert_eq!(stuck["outcome"], "error", "{stuck}");
    assert_eq!(
        stuck["error"], "setup failed: timed out after 2s",
        "{stuck}"
    );
    assert_eq!(stuck["setup"]["timed_out"], true, "{stuck}");
    assert_eq!(stuck["setup"]["output"], "preparing", "{stuck}");
    assert!(stuck.get("passed").is_none(), "{stuck}");
    assert_eq!(count.load(Ordering::SeqCst), 1, "only `slow` had a turn");

    // What the check left running was stopped with it: it never gets to
    // write its file.
    assert!(!late.exists());
    std::thread::sleep(std::time::Duration::from_millis(5000));
    assert!(!late.exists(), "the check's background command survived");
}

#[test]
fn with_a_named_workspace_setup_and_check_run_there() {
    let (url, _count) = serve();
    let dir = setup(
        "shared",
        &lines_of(&[json!({"id": "s", "prompt": "hello there",
            "setup": "echo seeded > seed.txt", "check": "grep -q seeded seed.txt"})]),
    );
    let shared = dir.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let out = batch(&dir, &url, &["--workspace", shared.to_str().unwrap()]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let lines = results(&dir);
    assert_eq!(by_id(&lines, "s")["passed"], true, "{lines:?}");
    assert!(shared.join("seed.txt").exists());
}

#[test]
fn setup_and_check_are_refused_when_the_work_is_on_another_machine() {
    let (url, count) = serve();
    let dir = setup(
        "remote",
        &lines_of(&[json!({"id": "r", "prompt": "hello there", "check": "true"})]),
    );
    let out = batch(&dir, &url, &["--sandbox", "ssh"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{stderr}");
    assert!(
        stderr.contains("\"setup\" and \"check\" run on this machine"),
        "{stderr}"
    );
    assert!(results(&dir).is_empty());
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn a_command_is_over_when_it_exits_and_what_it_left_running_is_stopped() {
    let (url, count) = serve();
    let dir = setup("left", "");
    let late = dir.join("late.txt");
    std::fs::write(
        dir.join("real").join("prompts.jsonl"),
        lines_of(&[
            // The check leaves two helpers running, one of them holding its
            // output: its own exit status is the verdict all the same.
            json!({"id": "helper", "prompt": "hello there",
                "check": format!(
                    "sleep 300 & (sleep 4; touch '{}') >/dev/null 2>&1 & echo asked",
                    late.display()
                ),
                "check_timeout": 20}),
            // So does the setup: the turn runs.
            json!({"id": "fixture", "prompt": "hello there",
                "setup": "sleep 300 & echo ready", "setup_timeout": 20,
                "check": "true"}),
        ]),
    )
    .unwrap();
    let out = batch(&dir, &url, &["--workers", "2"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let lines = results(&dir);

    let helper = by_id(&lines, "helper");
    assert_eq!(helper["passed"], true, "{helper}");
    assert_eq!(helper["check"]["exit_status"], 0, "{helper}");
    assert_eq!(helper["check"]["timed_out"], false, "{helper}");
    assert_eq!(helper["check"]["output"], "asked", "{helper}");
    assert!(
        helper["check"]["duration_ms"].as_u64().unwrap() < 15_000,
        "it was not waited for until its limit: {helper}"
    );

    let fixture = by_id(&lines, "fixture");
    assert_eq!(fixture["outcome"], "done", "{fixture}");
    assert_eq!(fixture["passed"], true, "{fixture}");
    assert!(fixture.get("setup").is_none(), "{fixture}");
    assert_eq!(count.load(Ordering::SeqCst), 2, "both had their turn");

    // What the check left running was stopped when it ended.
    std::thread::sleep(std::time::Duration::from_millis(5000));
    assert!(!late.exists(), "the check's helper lived on");
}

#[test]
fn a_turn_that_ended_in_an_error_is_checked_too() {
    let (url, _count) = serve();
    let dir = setup(
        "errored",
        &lines_of(&[json!({"id": "down", "prompt": "model down",
            "setup": "echo seeded > seed.txt",
            "check": "grep -q seeded seed.txt && test -f made-by-batch.txt"})]),
    );
    let out = batch(&dir, &url, &["--approve", "auto"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    let lines = results(&dir);
    let down = by_id(&lines, "down");
    assert_eq!(down["outcome"], "error", "{down}");
    assert!(down["error"].is_string(), "{down}");
    // The task was not solved: failed, not left out of the count.
    assert_eq!(down["passed"], false, "{down}");
    assert_eq!(down["check"]["exit_status"], 1, "{down}");
    let summary = summary(&dir);
    assert_eq!(summary["outcomes"], json!({"error": 1}), "{summary}");
    assert_eq!(
        summary["checks"],
        json!({"passed": 0, "failed": 1, "unchecked": 0}),
        "{summary}"
    );
    assert!(stderr.contains("down: error, failed"), "{stderr}");
}

#[test]
fn stopping_the_batch_stops_a_running_check_and_leaves_no_result() {
    let (url, _count) = serve();
    let dir = setup("stop", "");
    let (begun, late) = (dir.join("begun.txt"), dir.join("late.txt"));
    std::fs::write(
        dir.join("real").join("prompts.jsonl"),
        lines_of(&[json!({"id": "long", "prompt": "hello there",
            "check": format!(
                "touch '{}'; (sleep 4; touch '{}') & sleep 300",
                begun.display(),
                late.display()
            ),
            "check_timeout": 300})]),
    )
    .unwrap();
    let mut child = command(&dir, &url, &[])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let patience = std::time::Duration::from_secs(60);
    let pause = std::time::Duration::from_millis(50);
    let started = std::time::Instant::now();
    while !begun.exists() {
        if started.elapsed() > patience {
            let _ = child.kill();
            panic!("the check never started");
        }
        std::thread::sleep(pause);
    }
    // Ctrl-C, while the check runs.
    let asked = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(asked.success());
    let asked = std::time::Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if asked.elapsed() > patience {
            let _ = child.kill();
            panic!("the batch went on waiting for the check");
        }
        std::thread::sleep(pause);
    };
    assert_eq!(status.code(), Some(130));
    // No verdict, so no result: the prompt runs again next time.
    assert!(results(&dir).is_empty());
    assert_eq!(summary(&dir)["interrupted"], true);
    // The check was stopped with what it had started.
    std::thread::sleep(std::time::Duration::from_millis(5000));
    assert!(!late.exists(), "the check ran on after the batch");
}

#[test]
fn a_time_limit_without_its_command_stops_the_batch_before_it_starts() {
    let (url, count) = serve();
    // `check` misspelt: the prompt would run unchecked without a word.
    let dir = setup(
        "nameless",
        &lines_of(&[
            json!({"id": "a", "prompt": "hello there", "check": "true"}),
            json!({"id": "b", "prompt": "hello there", "chek": "true", "check_timeout": 30}),
        ]),
    );
    let out = batch(&dir, &url, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("line 2: \"check_timeout\" without \"check\""),
        "{stderr}"
    );
    assert!(results(&dir).is_empty());
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

#[test]
fn without_bash_a_batch_with_a_check_does_not_start() {
    let (url, count) = serve();
    let dir = setup(
        "shell",
        &lines_of(&[json!({"id": "c", "prompt": "hello there", "check": "true"})]),
    );
    // Nothing to be found: no bash.
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let out = command(&dir, &url, &[])
        .env("PATH", &empty)
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("bash could not be started"), "{stderr}");
    // Not found out by a check after its turn was paid for.
    assert!(results(&dir).is_empty());
    assert_eq!(count.load(Ordering::SeqCst), 0);
}

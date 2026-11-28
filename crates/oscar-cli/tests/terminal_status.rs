//! Terminal status (OSC 7501, the Program Status Protocol) on a
//! pseudo-terminal with a scripted model: in a Herdr terminal
//! (`HC_TERMINAL_ID` set) the line chat and the full-screen chat report
//! idle, working, blocked on an approval, working again once it is
//! answered, done, and clear on leaving, in that order. Without Herdr, with
//! `terminal_status = off`, or into a pipe, nothing is reported;
//! `terminal_status = on` reports in any terminal.
//!
//! On the same pseudo-terminal, approvals in the terminal: the prompt says
//! its time limit, an unanswered one is refused and said (the full-screen
//! chat closes its box), and a dangerous command can be allowed for the
//! session in the line chat.

#![cfg(target_os = "linux")]

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted};
use serde_json::json;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);
/// What every report starts with.
const OSC: &str = "\u{1b}]7501;";

/// "make it" runs `mkdir made-dir` (an approval under `approve = ask`),
/// then says what the tool said; anything else is echoed.
fn model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": "tool said: finished"}),
            _ if last_user(body).contains("slow") => {
                std::thread::sleep(Duration::from_secs(5));
                json!({"content": "slow reply"})
            }
            _ if last_user(body).contains("make it") => json!({"tool_calls":[{"index":0,
                "id": format!("m{}", messages.len()),
                "function":{"name":"bash","arguments":"{\"command\":\"mkdir made-dir\"}"}}]}),
            // A dangerous command (a recursive delete).
            _ if last_user(body).contains("wipe it") => json!({"tool_calls":[{"index":0,
                "id": format!("m{}", messages.len()),
                "function":{"name":"bash","arguments":"{\"command\":\"rm -rf made-dir\"}"}}]}),
            _ => json!({"content": format!("echo: {}", last_user(body))}),
        }
    })
}

/// The screen's text: escape sequences out (an OSC ends at BEL or ST).
fn plain(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                while let Some(c) = chars.next() {
                    if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// The OSC 7501 payloads in what was written, in order.
fn reports(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = raw;
    while let Some(at) = rest.find(OSC) {
        rest = &rest[at + OSC.len()..];
        let end = rest
            .find(['\u{1b}', '\u{7}'])
            .expect("a report is terminated");
        assert!(
            rest[end..].starts_with("\u{1b}\\"),
            "ended with ST: {:?}",
            &rest[..(end + 2).min(rest.len())]
        );
        out.push(rest[..end].to_string());
        rest = &rest[end..];
    }
    out
}

struct Screen {
    raw: Arc<Mutex<Vec<u8>>>,
    pty: pty_process::blocking::Pty,
}

impl Screen {
    fn raw(&self) -> String {
        String::from_utf8_lossy(&self.raw.lock().unwrap()).into_owned()
    }

    fn text(&self) -> String {
        plain(&self.raw())
    }

    /// Wait until `what` is on screen (blanks left out on both sides: the
    /// full screen moves the cursor over them).
    fn wait_for(&self, what: &str) {
        let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let what = squeeze(what);
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if squeeze(&self.text()).contains(&what) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("`{what}` never showed; the screen:\n{}", self.text());
    }

    /// Wait until the last report is `payload`.
    fn wait_report(&self, payload: &str) {
        let deadline = Instant::now() + WAIT;
        while Instant::now() < deadline {
            if reports(&self.raw()).last().is_some_and(|r| r == payload) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!(
            "never reported {payload}: {:?}; the screen:\n{}",
            reports(&self.raw()),
            self.text()
        );
    }

    fn send(&mut self, bytes: &[u8]) {
        self.pty.write_all(bytes).unwrap();
        self.pty.flush().unwrap();
        std::thread::sleep(Duration::from_millis(150));
    }

    fn typed(&mut self, text: &str) {
        for c in text.chars() {
            let mut buf = [0u8; 4];
            self.send(c.encode_utf8(&mut buf).as_bytes());
        }
    }
}

/// Start `oscar <args>` on a pseudo-terminal in `dir` with `env` besides
/// the usual test settings (asking for approvals).
fn start(
    dir: &std::path::Path,
    model: &str,
    env: &[(&str, &str)],
    args: &[&str],
) -> (Screen, std::process::Child) {
    let (pty, pts) = pty_process::blocking::open().unwrap();
    pty.resize(pty_process::Size::new(40, 140)).unwrap();
    let mut command = pty_process::blocking::Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off")
        .env("OSCAR_APPROVE", "ask");
    for (k, v) in env {
        command = command.env(k, v);
    }
    let child = command.args(args).spawn(pts).unwrap();
    let raw = Arc::new(Mutex::new(Vec::new()));
    {
        let raw = raw.clone();
        let mut file = std::fs::File::from({
            use std::os::fd::AsFd;
            pty.as_fd().try_clone_to_owned().unwrap()
        });
        std::thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n) = file.read(&mut buf) {
                if n == 0 {
                    break;
                }
                raw.lock().unwrap().extend_from_slice(&buf[..n]);
            }
        });
    }
    (Screen { raw, pty }, child)
}

fn wait_exit(child: &mut std::process::Child, screen: &Screen) {
    let status = wait_end(child, screen);
    assert!(status.success(), "{status}: {}", screen.text());
}

/// Wait until the child ends (and the pty has given what it had).
fn wait_end(child: &mut std::process::Child, screen: &Screen) -> std::process::ExitStatus {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            std::thread::sleep(Duration::from_millis(200));
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "did not leave:\n{}",
            screen.text()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The reports a session with one approval answered `y` sends, in order.
const APPROVED_TURN: [&str; 6] = [
    "state=idle:app=oscar",
    "state=working:app=oscar",
    "state=blocked:kind=permission:app=oscar",
    "state=working:app=oscar",
    "state=done:app=oscar",
    "state=clear:app=oscar",
];

#[test]
fn the_line_chat_reports_its_state_in_a_herdr_terminal() {
    let dir = fresh_dir("status-line");
    let model = model();
    let (mut screen, mut child) = start(
        &dir,
        &model,
        &[("HC_TERMINAL_ID", "t9")],
        &["--line", "chat"],
    );
    screen.wait_for("you ›");
    screen.typed("make it");
    screen.send(b"\r");
    screen.wait_for("? allow bash");
    assert_eq!(
        reports(&screen.raw()).last().map(String::as_str),
        Some("state=blocked:kind=permission:app=oscar"),
        "blocked while the approval waits"
    );
    screen.send(b"y\r");
    screen.wait_for("tool said: finished");
    screen.wait_report("state=done:app=oscar");
    // Ctrl+D on the empty prompt leaves.
    screen.wait_for("you ›");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    assert_eq!(reports(&screen.raw()), APPROVED_TURN, "{}", screen.text());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `/compress` in the line chat calls the model outside a turn: working
/// while it runs, idle when the prompt is back.
#[test]
fn line_chat_compress_counts_as_working() {
    let dir = fresh_dir("status-compress");
    let model = model();
    let (mut screen, mut child) = start(
        &dir,
        &model,
        &[("HC_TERMINAL_ID", "t9")],
        &["--line", "chat"],
    );
    screen.wait_for("you ›");
    screen.typed("/compress");
    screen.send(b"\r");
    screen.wait_for("compressing the conversation");
    screen.wait_for("you ›");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    assert_eq!(
        reports(&screen.raw()),
        [
            "state=idle:app=oscar",
            "state=working:app=oscar",
            "state=idle:app=oscar",
            "state=clear:app=oscar",
        ],
        "{}",
        screen.text()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_full_screen_chat_reports_its_state_in_a_herdr_terminal() {
    let dir = fresh_dir("status-tui");
    let model = model();
    let (mut screen, mut child) = start(&dir, &model, &[("HC_TERMINAL_ID", "t9")], &["chat"]);
    screen.wait_for("Ask Oscar anything");
    screen.typed("make it");
    screen.send(b"\r");
    screen.wait_for("answer the approval above");
    screen.send(b"y");
    screen.wait_for("tool said: finished");
    screen.wait_report("state=done:app=oscar");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    assert_eq!(reports(&screen.raw()), APPROVED_TURN, "{}", screen.text());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn sigterm_and_ctrl_c_during_a_line_chat_turn_clear_the_status_on_the_way_out() {
    let dir = fresh_dir("status-signals");
    let model = model();
    let herdr = [("HC_TERMINAL_ID", "t9")];
    // SIGTERM in the full screen: cleared, the screen left, 128 + 15.
    let (screen, mut child) = start(&dir, &model, &herdr, &["chat"]);
    screen.wait_for("Ask Oscar anything");
    screen.wait_report("state=idle:app=oscar");
    let _ = std::process::Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status();
    let status = wait_end(&mut child, &screen);
    assert_eq!(status.code(), Some(143), "{}", screen.text());
    let raw = screen.raw();
    assert_eq!(
        reports(&raw),
        ["state=idle:app=oscar", "state=clear:app=oscar"]
    );
    assert!(
        raw.rfind("\u{1b}[?1049l") > raw.rfind("\u{1b}[?1049h"),
        "the screen was given back"
    );
    // Ctrl+C while a line chat turn runs ends Oscar there, as it always
    // did: cleared first, 128 + 2.
    let (mut screen, mut child) = start(&dir, &model, &herdr, &["--line", "chat"]);
    screen.wait_for("you ›");
    screen.typed("slow");
    screen.send(b"\r");
    screen.wait_report("state=working:app=oscar");
    screen.send(b"\x03");
    let status = wait_end(&mut child, &screen);
    assert_eq!(status.code(), Some(130), "{}", screen.text());
    assert_eq!(
        reports(&screen.raw()),
        [
            "state=idle:app=oscar",
            "state=working:app=oscar",
            "state=clear:app=oscar",
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A line chat that says hello and leaves: what it wrote.
fn hello(dir: &std::path::Path, model: &str, env: &[(&str, &str)]) -> String {
    let (mut screen, mut child) = start(dir, model, env, &["--line", "chat"]);
    screen.wait_for("you ›");
    screen.typed("hello");
    screen.send(b"\r");
    screen.wait_for("echo: hello");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    screen.raw()
}

#[test]
fn nothing_is_reported_outside_herdr_when_off_or_into_a_pipe_and_on_reports_anywhere() {
    let dir = fresh_dir("status-gate");
    let model = model();
    // Not in Herdr: nothing.
    let raw = hello(&dir, &model, &[]);
    assert!(raw.contains("echo: hello"));
    assert!(!raw.contains(OSC), "{raw:?}");
    // In Herdr, but `terminal_status = off`.
    let raw = hello(
        &dir,
        &model,
        &[("HC_TERMINAL_ID", "t9"), ("OSCAR_TERMINAL_STATUS", "off")],
    );
    assert!(!raw.contains(OSC), "{raw:?}");
    // `terminal_status = on` in config.toml: any terminal.
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home").join("config.toml"),
        "terminal_status = \"on\"\n",
    )
    .unwrap();
    let raw = hello(&dir, &model, &[]);
    assert_eq!(
        reports(&raw),
        [
            "state=idle:app=oscar",
            "state=working:app=oscar",
            "state=done:app=oscar",
            "state=clear:app=oscar",
        ]
    );
    // Pipes, not a terminal: nothing, in Herdr and with `on` (from the
    // file above) alike, for `oscar run` and the line chat.
    let herdr = [("HC_TERMINAL_ID", "t9".to_string())];
    let env = [herdr[0].clone(), ("OPENAI_BASE_URL", model.clone())];
    let (ok, out, err) = chat_support::run(&dir, &env, &["run", "hello"]);
    assert!(ok, "{err}");
    assert!(out.contains("echo: hello"), "{out}");
    assert!(!out.contains(OSC) && !err.contains(OSC), "{out:?} {err:?}");
    let mut chat = std::process::Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off")
        .env("HC_TERMINAL_ID", "t9")
        .args(["--line", "chat"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    chat.stdin
        .take()
        .unwrap()
        .write_all(b"hello piped\n")
        .unwrap();
    let out = chat.wait_with_output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    assert!(stdout.contains("echo: hello piped"), "{stdout} {stderr}");
    assert!(
        !stdout.contains(OSC) && !stderr.contains(OSC),
        "{stdout:?} {stderr:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- approvals in the terminal: the time limit and the session grant -------

/// The line chat's prompt says how long there is to answer (half an hour
/// unless set); when nobody answers the call is refused, said in the
/// terminal, and the turn goes on.
#[test]
fn the_line_chat_says_the_time_limit_and_says_when_it_ran_out() {
    let dir = fresh_dir("approval-line-limit");
    let model = model();
    // Unset: half an hour.
    let (mut screen, mut child) = start(&dir, &model, &[], &["--line", "chat"]);
    screen.wait_for("you ›");
    screen.typed("make it");
    screen.send(b"\r");
    screen.wait_for("? allow bash");
    screen.wait_for("⏳ 30 min to answer, then it counts as denied");
    screen.send(b"n\r");
    screen.wait_for("tool said: finished");
    screen.wait_for("you ›");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    assert!(!dir.join("ws/made-dir").exists(), "denied");

    // Five seconds, and nobody answers.
    let (mut screen, mut child) = start(
        &dir,
        &model,
        &[("OSCAR_APPROVAL_TIMEOUT", "5")],
        &["--line", "chat"],
    );
    screen.wait_for("you ›");
    screen.typed("make it");
    screen.send(b"\r");
    screen.wait_for("? allow bash");
    screen.wait_for("⏳ 5 s to answer, then it counts as denied");
    screen.wait_for("⌛ No answer within 5 s: bash was not run.");
    screen.wait_for("tool said: finished");
    assert!(!dir.join("ws/made-dir").exists(), "it was not run");
    screen.wait_for("you ›");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The full-screen chat's approval box says the limit, and closes when it
/// ran out: the notice says so and the next message is typed as usual.
#[test]
fn the_full_screen_chat_closes_an_approval_nobody_answered() {
    let dir = fresh_dir("approval-tui-limit");
    let model = model();
    let (mut screen, mut child) =
        start(&dir, &model, &[("OSCAR_APPROVAL_TIMEOUT", "5")], &["chat"]);
    screen.wait_for("Ask Oscar anything");
    screen.typed("make it");
    screen.send(b"\r");
    screen.wait_for("answer the approval above");
    screen.wait_for("⏳ 5 s to answer, then it counts as denied.");
    // The notice (the screen is redrawn cell by cell, so the record has
    // it in pieces).
    screen.wait_for("⌛ No answer within");
    screen.wait_for("bash was not run.");
    assert!(!dir.join("ws/made-dir").exists(), "it was not run");
    // The box is gone: what is typed now is a message, not an answer to it.
    std::thread::sleep(Duration::from_millis(1500));
    screen.typed("hello there");
    screen.send(b"\r");
    screen.wait_for("echo: hello there");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A dangerous command in the line chat: `s` is offered and says what it
/// covers, and the same command then runs again without asking.
#[test]
fn the_line_chat_allows_a_dangerous_command_for_the_session() {
    let dir = fresh_dir("approval-line-session");
    let model = model();
    let (mut screen, mut child) = start(&dir, &model, &[], &["--line", "chat"]);
    screen.wait_for("you ›");
    let made = dir.join("ws/made-dir");
    std::fs::create_dir_all(&made).unwrap();
    screen.typed("wipe it");
    screen.send(b"\r");
    screen.wait_for("? allow bash");
    screen.wait_for("dangerous: recursive delete — a human must approve");
    // What `s` covers, with the folder it is for.
    screen.wait_for(&format!(
        "s = allow this exact dangerous command in {} for the rest of the session: it then \
         runs again without asking",
        dir.join("ws").display()
    ));
    assert!(made.exists(), "nothing ran before the answer");
    screen.send(b"s\r");
    screen.wait_for("tool said: finished");
    assert!(!made.exists());
    screen.wait_for("you ›");
    // Again: it runs without a second question.
    std::fs::create_dir_all(&made).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    screen.typed("wipe it again");
    screen.send(b"\r");
    // Nobody answers anything this time: it runs on the grant, on record.
    let audit =
        || std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap_or_default();
    let deadline = Instant::now() + WAIT;
    while made.exists() || !audit().contains("\"session_approved\"") {
        assert!(
            Instant::now() < deadline,
            "it did not run again on the grant:\n{}\n{}",
            audit(),
            screen.text()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let audit = audit();
    assert_eq!(
        audit.matches("\"event\":\"approved\"").count(),
        1,
        "asked once: {audit}"
    );
    assert_eq!(
        audit.matches("\"event\":\"session_approved\"").count(),
        1,
        "{audit}"
    );
    screen.wait_for("you ›");
    // The grant does not outlive the mode: with approvals at `never` the
    // same command is refused.
    std::fs::create_dir_all(&made).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    screen.typed("/approvals never");
    screen.send(b"\r");
    screen.wait_for("approvals never for this session");
    std::thread::sleep(Duration::from_millis(300));
    screen.typed("wipe it a third time");
    screen.send(b"\r");
    screen.wait_for("[approve:never] refused bash");
    std::thread::sleep(Duration::from_millis(1500));
    assert!(made.exists(), "refused in never mode: {}", screen.text());
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert_eq!(
        audit.matches("\"event\":\"session_approved\"").count(),
        1,
        "{audit}"
    );
    screen.wait_for("you ›");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `oscar run` has no line reader of its own, so a prompt that ran out
/// would leave a read behind that takes the next line typed: there the
/// wait has a limit only when `approval_timeout` is set. Unset, the prompt
/// names none and waits, as before.
#[test]
fn oscar_run_waits_for_its_answer_unless_a_limit_is_set() {
    let dir = fresh_dir("approval-run-no-limit");
    let model = model();
    let (mut screen, mut child) = start(&dir, &model, &[], &["run", "make it"]);
    screen.wait_for("? allow bash");
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !screen
            .text()
            .contains("to answer, then it counts as denied"),
        "no limit is named where none applies:\n{}",
        screen.text()
    );
    screen.send(b"y\r");
    wait_exit(&mut child, &screen);
    assert!(dir.join("ws/made-dir").exists(), "approved: it ran");

    // Set: the prompt says it.
    let (mut screen, mut child) = start(
        &dir,
        &model,
        &[("OSCAR_APPROVAL_TIMEOUT", "600")],
        &["run", "make it"],
    );
    screen.wait_for("? allow bash");
    screen.wait_for("⏳ 10 min to answer, then it counts as denied");
    screen.send(b"n\r");
    wait_end(&mut child, &screen);
    let _ = std::fs::remove_dir_all(&dir);
}

/// "go" hands `git clean -fdx` to a helper in a worktree of its own;
/// "again" runs the same words in the checkout itself.
fn worktree_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let helper = messages.iter().any(|m| {
            m["role"] == "system"
                && m["content"]
                    .as_str()
                    .is_some_and(|c| c.contains("You are a helper handling one delegated task"))
        });
        let since_asked = messages
            .iter()
            .rev()
            .take_while(|m| m["role"] != "user")
            .filter(|m| m["role"] == "tool")
            .count();
        let clean = || {
            json!({"tool_calls":[{"index":0, "id": format!("c{}", messages.len()),
                "function":{"name":"bash","arguments":"{\"command\":\"git clean -fdx\"}"}}]})
        };
        if helper {
            return if messages.iter().any(|m| m["role"] == "tool") {
                json!({"content": "helper done"})
            } else {
                clean()
            };
        }
        let asked = last_user(body);
        match (asked.contains("again"), asked.contains("go"), since_asked) {
            (true, _, 0) => clean(),
            (true, _, _) => json!({"content": "main cleaned"}),
            (false, true, 0) => json!({"tool_calls":[{"index":0,
                "id": format!("t{}", messages.len()),
                "function":{"name":"task",
                    "arguments":"{\"task\":\"tidy the tree\",\"worktree\":true}"}}]}),
            (false, true, _) => json!({"content": "delegated"}),
            _ => json!({"content": format!("echo: {asked}")}),
        }
    })
}

/// A dangerous command a helper was allowed "for this session" in its own
/// worktree is not allowed in the checkout: the same words there ask again
/// (they would delete other files), and the prompt names the folder.
#[test]
fn a_grant_given_in_a_helpers_worktree_does_not_cover_the_checkout() {
    let dir = fresh_dir("approval-worktree");
    let ws = dir.join("ws");
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .arg("-C")
            .arg(&ws)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .output()
            .unwrap();
        assert!(done.status.success(), "git {args:?}: {done:?}");
    };
    git(&["init", "-q"]);
    std::fs::write(ws.join("tracked.txt"), "x\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "one"]);
    let precious = ws.join("precious-notes.txt");
    std::fs::write(&precious, "untracked work\n").unwrap();

    let model = worktree_model();
    let (mut screen, mut child) = start(&dir, &model, &[], &["--line", "chat"]);
    let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    // Answer the prompts until `until` shows: `s` for the helper's
    // `git clean -fdx` when `grant`, `n` for it otherwise, `y` for the rest.
    // How often the clean was asked about.
    // Prompts answered so far (one may be up before the first look).
    let answered = std::cell::Cell::new(0usize);
    let answer = |screen: &mut Screen, until: &str, grant: bool| -> usize {
        let (mut seen, mut cleans) = (answered.get(), 0);
        let deadline = Instant::now() + Duration::from_secs(90);
        while !squeeze(&screen.text()).contains(&squeeze(until)) {
            assert!(
                Instant::now() < deadline,
                "{until} never showed:\n{}",
                screen.text()
            );
            let text = squeeze(&screen.text());
            let now = text.matches("?allow").count();
            if now > seen {
                std::thread::sleep(Duration::from_millis(500));
                let text = squeeze(&screen.text());
                let tail = &text[text.rfind("?allow").unwrap()..];
                seen = text.matches("?allow").count();
                answered.set(seen);
                if tail.contains("gitclean-fdx") {
                    cleans += 1;
                    if grant {
                        // The grant names the folder it is for: the
                        // helper's worktree, not the checkout.
                        assert!(tail.contains("thisexactdangerouscommandin"), "{tail}");
                        assert!(
                            !tail.contains(&squeeze(&format!(
                                "command in {} for the rest",
                                ws.display()
                            ))),
                            "{tail}"
                        );
                        screen.send(b"s\r");
                    } else {
                        screen.send(b"n\r");
                    }
                } else {
                    screen.send(b"y\r");
                }
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        cleans
    };
    screen.wait_for("you ›");
    screen.typed("go");
    screen.send(b"\r");
    assert_eq!(
        answer(&mut screen, "delegated", true),
        1,
        "{}",
        screen.text()
    );
    screen.wait_for("you ›");
    assert!(
        precious.exists(),
        "the helper cleaned its own worktree only"
    );
    std::thread::sleep(Duration::from_millis(500));
    screen.typed("again");
    screen.send(b"\r");
    let asked = answer(&mut screen, "main cleaned", false);
    assert_eq!(asked, 1, "the checkout asks for itself:\n{}", screen.text());
    assert!(
        precious.exists(),
        "untracked work in the checkout was deleted on a grant given for the helper's worktree"
    );
    screen.wait_for("you ›");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x04");
    wait_exit(&mut child, &screen);
    let _ = std::fs::remove_dir_all(&dir);
}

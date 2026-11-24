//! Terminal status (OSC 7501, the Program Status Protocol) on a
//! pseudo-terminal with a scripted model: in a Herdr terminal
//! (`HC_TERMINAL_ID` set) the line chat and the full-screen chat report
//! idle, working, blocked on an approval, working again once it is
//! answered, done, and clear on leaving, in that order. Without Herdr, with
//! `terminal_status = off`, or into a pipe, nothing is reported;
//! `terminal_status = on` reports in any terminal.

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

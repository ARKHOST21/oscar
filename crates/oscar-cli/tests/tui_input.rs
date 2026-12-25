//! The full-screen chat on a pseudo-terminal, with a scripted model and a
//! terminal that answers like kitty: the extended keyboard is pushed and
//! always popped, Shift+Enter makes a new line, Ctrl+G edits the draft in
//! `$EDITOR`, `!command` runs a command, Ctrl+R searches the history,
//! Ctrl+Z gives the terminal back and takes it again, what was sent is in
//! `$OSCAR_HOME/history` (0600), and dragging the mouse over a reply copies
//! it through the terminal (OSC 52).

#![cfg(target_os = "linux")]

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted};
use serde_json::json;
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The messages the model was sent, as typed.
static SENT: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Echoes the last message on one line (new lines as ` | `), and keeps it.
fn model() -> String {
    scripted(|body| {
        let last = last_user(body);
        let first = last.split("\n\n[").next().unwrap_or("").to_string();
        SENT.lock().unwrap().push(first.clone());
        json!({"content": format!("echo: {}", first.replace('\n', " | "))})
    })
}

/// Wait until the model was sent `text` (and its reply has had a moment
/// to arrive).
fn wait_sent(text: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if SENT.lock().unwrap().iter().any(|m| m == text) {
            std::thread::sleep(Duration::from_millis(500));
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("never sent: {text:?}; sent: {:?}", SENT.lock().unwrap());
}

/// Wait until `path` holds `text`.
fn wait_file(path: &std::path::Path, text: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if std::fs::read_to_string(path).is_ok_and(|t| t.contains(text)) {
            std::thread::sleep(Duration::from_millis(300));
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("{} never held {text:?}", path.display());
}

/// The screen's text, escape sequences removed.
fn plain(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                for c in chars.by_ref() {
                    if c == '\u{7}' {
                        break;
                    }
                }
            }
            _ => {
                chars.next();
            }
        }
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
        plain(&self.raw.lock().unwrap())
    }

    /// Wait until `what` is on screen. Blanks are left out on both sides:
    /// the screen moves the cursor over them instead of writing them.
    fn wait_for(&self, what: &str, within: Duration) {
        let squeeze = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
        let what = squeeze(what);
        let deadline = Instant::now() + within;
        while Instant::now() < deadline {
            if squeeze(&self.text()).contains(&what) {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("`{what}` never showed; the screen:\n{}", self.text());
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

#[test]
fn the_full_screen_chat_edits_runs_suspends_and_gives_the_terminal_back() {
    let dir = fresh_dir("tui-input");
    let model = model();
    let editor = dir.join("fake-editor");
    let edited = dir.join("edited");
    oscar_testkit::write_executable(
        &editor,
        format!(
            "#!/bin/sh\nprintf 'from-editor\\n' >> \"$1\"\ntouch '{}'\n",
            edited.display()
        ),
    );
    let (pty, pts) = pty_process::blocking::open().unwrap();
    pty.resize(pty_process::Size::new(40, 140)).unwrap();
    let mut child = pty_process::blocking::Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off")
        .env("EDITOR", &editor)
        .arg("chat")
        .spawn(pts)
        .unwrap();
    let raw = Arc::new(Mutex::new(Vec::new()));
    // Read the screen; answer the keyboard query like a kitty-protocol
    // terminal (flags, then the device attributes).
    let reader = {
        let raw = raw.clone();
        let fd = pty.as_fd_owned();
        std::thread::spawn(move || {
            let mut file = std::fs::File::from(fd);
            let mut answered = false;
            let mut buf = [0u8; 8192];
            loop {
                match file.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut raw = raw.lock().unwrap();
                        raw.extend_from_slice(&buf[..n]);
                        if !answered && String::from_utf8_lossy(&raw).contains("\u{1b}[?u") {
                            answered = true;
                            let _ = file.write_all(b"\x1b[?0u\x1b[?62;22c");
                        }
                    }
                }
            }
        })
    };
    let mut screen = Screen { raw, pty };
    screen.wait_for("Ask Oscar anything", Duration::from_secs(20));
    assert!(
        screen.raw().contains("\u{1b}[>5u"),
        "the extended keyboard was pushed"
    );

    // Shift+Enter (as kitty sends it) makes a new line.
    screen.typed("line one");
    screen.send(b"\x1b[13;2u");
    screen.typed("line two");
    screen.send(b"\r");
    wait_sent("line one\nline two", Duration::from_secs(20));
    screen.wait_for("echo: line one | line two", Duration::from_secs(10));

    // Ctrl+G: the draft in $EDITOR, back in the input box; Enter sends it.
    screen.typed("draft");
    screen.send(b"\x07");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !edited.exists() {
        assert!(Instant::now() < deadline, "the editor never ran");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    screen.send(b"\r");
    wait_sent("draft\nfrom-editor", Duration::from_secs(20));

    // `!command` runs it yourself; no model turn.
    screen.typed("!echo shell-ok-$((40+2))");
    screen.send(b"\r");
    let audit = dir.join("home").join("audit").join("commands.jsonl");
    wait_file(&audit, "user_command", Duration::from_secs(20));
    assert!(
        !SENT.lock().unwrap().iter().any(|m| m.contains("shell-ok")),
        "no model turn"
    );

    // `!steer …`, as the chat gateways write Oscar's commands: not run as a
    // shell command; the command waits in the input instead.
    screen.typed("!steer hold on");
    screen.send(b"\r");
    screen.wait_for("Nothing was run", Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        !std::fs::read_to_string(&audit)
            .unwrap()
            .contains("steer hold on"),
        "not run"
    );
    // Enter sends what waits in the input, `/steer hold on`: with no turn
    // running, a message.
    screen.send(b"\r");
    wait_sent("hold on", Duration::from_secs(20));

    // Ctrl+R finds it again; Esc leaves the draft alone.
    screen.send(b"\x12");
    screen.typed("shell-ok");
    screen.wait_for("history search", Duration::from_secs(5));
    screen.send(b"\x1b");

    // Ctrl+Z gives the terminal back (keyboard popped, screen left) and
    // takes it again when running on. Here the signal is not acted on (no
    // shell does job control for this session); SIGCONT covers the case
    // where it is.
    let before = screen.raw().matches("\u{1b}[<1u").count();
    screen.send(b"\x1a");
    std::thread::sleep(Duration::from_millis(500));
    let _ = std::process::Command::new("kill")
        .args(["-CONT", &child.id().to_string()])
        .status();
    screen.wait_for("Oscar is suspended", Duration::from_secs(5));
    assert!(screen.raw().matches("\u{1b}[<1u").count() > before);
    screen.typed("after");
    screen.send(b"\r");
    wait_sent("after", Duration::from_secs(20));

    // Ctrl+D on an empty prompt leaves.
    screen.send(b"\x04");
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "did not leave:\n{}",
            screen.text()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.success());
    drop(screen.pty);
    let _ = reader.join();
    let raw = String::from_utf8_lossy(&screen.raw.lock().unwrap()).into_owned();
    // Every push of the extended keyboard was popped.
    let pushed = raw.matches("\u{1b}[>5u").count();
    let popped = raw.matches("\u{1b}[<1u").count();
    assert!(
        pushed >= 3,
        "pushed at start, after the editor and after Ctrl+Z"
    );
    assert_eq!(pushed, popped, "always popped");
    assert!(raw.ends_with_alt_screen_left(), "the screen was given back");

    // What was sent is in the shared history, privately.
    let history = dir.join("home").join("history");
    let saved = std::fs::read_to_string(&history).unwrap();
    for entry in [
        "line one\\nline two",
        "draft\\nfrom-editor",
        "!echo shell-ok-$((40+2))",
        "after",
    ] {
        assert!(saved.lines().any(|l| l == entry), "{entry} in\n{saved}");
    }
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&history).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    // The draft file the editor saw is gone.
    let tmp = dir.join("home").join("tmp");
    assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), 0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Start `oscar <args>` on a pseudo-terminal in `dir`, with `model`; the
/// screen and the child.
fn start(dir: &std::path::Path, model: &str, args: &[&str]) -> (Screen, std::process::Child) {
    let (pty, pts) = pty_process::blocking::open().unwrap();
    pty.resize(pty_process::Size::new(40, 140)).unwrap();
    let child = pty_process::blocking::Command::new(env!("CARGO_BIN_EXE_oscar"))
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
        .args(args)
        .spawn(pts)
        .unwrap();
    let raw = Arc::new(Mutex::new(Vec::new()));
    {
        let raw = raw.clone();
        let mut file = std::fs::File::from(pty.as_fd_owned());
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

fn wait_exit(child: &mut std::process::Child, screen: &Screen) -> std::process::ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = child.try_wait().unwrap() {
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

#[test]
fn the_line_chat_edits_with_shared_history_completion_and_multi_line_input() {
    let dir = fresh_dir("line-editor");
    let model = model();
    // What the full-screen chat sent earlier.
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(dir.join("home").join("history"), "an earlier question\n").unwrap();
    let (mut screen, mut child) = start(&dir, &model, &["--line", "chat"]);
    screen.wait_for("you ›", Duration::from_secs(20));
    // ↑ brings back the shared history.
    screen.send(b"\x1b[A");
    screen.send(b"\r");
    wait_sent("an earlier question", Duration::from_secs(20));
    // A trailing backslash, Alt+Enter and Ctrl+J continue on a new line.
    screen.typed("first\\");
    screen.send(b"\r");
    screen.typed("second");
    screen.send(b"\r");
    wait_sent("first\nsecond", Duration::from_secs(20));
    screen.typed("alpha");
    screen.send(b"\x1b\r");
    screen.typed("beta");
    screen.send(b"\n");
    screen.typed("gamma");
    screen.send(b"\r");
    wait_sent("alpha\nbeta\ngamma", Duration::from_secs(20));
    // Tab completes commands (a prefix only one command has: `/hel` also
    // starts the bundled skill helixnotes).
    screen.typed("/sugg");
    screen.send(b"\t");
    screen.send(b"\r");
    screen.wait_for("Suggestions are off", Duration::from_secs(10));
    // Ctrl+R finds an earlier line; Enter sends it.
    screen.send(b"\x12");
    screen.typed("alph");
    screen.send(b"\r");
    let deadline = Instant::now() + Duration::from_secs(20);
    while SENT
        .lock()
        .unwrap()
        .iter()
        .filter(|m| *m == "alpha\nbeta\ngamma")
        .count()
        < 2
    {
        assert!(Instant::now() < deadline, "Ctrl+R did not send it again");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    // Shell mode works here too.
    screen.typed("!echo line-shell-$((6*7))");
    screen.send(b"\r");
    screen.wait_for("line-shell-42", Duration::from_secs(20));
    // `!steer …` as the chat gateways write it is not run.
    screen.typed("!steer hold on");
    screen.send(b"\r");
    screen.wait_for("Oscar's command is /steer", Duration::from_secs(10));
    // Ctrl+C clears a line; on an empty line, twice leaves.
    screen.typed("not sent");
    screen.send(b"\x03");
    screen.send(b"\x03");
    screen.wait_for("Ctrl-C again leaves", Duration::from_secs(5));
    screen.send(b"\x03");
    let status = wait_exit(&mut child, &screen);
    assert!(status.success(), "{}", screen.text());
    assert!(!SENT.lock().unwrap().iter().any(|m| m.contains("not sent")));
    // What was typed went to the shared history, the old entry kept.
    let saved = std::fs::read_to_string(dir.join("home").join("history")).unwrap();
    for entry in [
        "an earlier question",
        "first\\nsecond",
        "alpha\\nbeta\\ngamma",
        "/suggestions",
        "!echo line-shell-$((6*7))",
    ] {
        assert!(saved.lines().any(|l| l == entry), "{entry} in\n{saved}");
    }
    assert!(!saved.contains("not sent"));
    // `/quit` leaves too.
    let (mut screen, mut child) = start(&dir, &model, &["--line", "chat"]);
    screen.wait_for("you ›", Duration::from_secs(20));
    screen.typed("/quit");
    screen.send(b"\r");
    assert!(wait_exit(&mut child, &screen).success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The screen the output drew, as rows of characters: cursor moves (`CSI
/// row;col H`), clears and printed characters are followed; colours and
/// modes are skipped. Enough for the full screen's cell-by-cell drawing.
fn grid(raw: &str, rows: usize, cols: usize) -> Vec<Vec<char>> {
    let mut grid = vec![vec![' '; cols]; rows];
    let (mut row, mut col) = (0usize, 0usize);
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                Some('[') => {
                    let mut params = String::new();
                    let mut last = ' ';
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            last = c;
                            break;
                        }
                        params.push(c);
                    }
                    let numbers: Vec<usize> =
                        params.split(';').map(|n| n.parse().unwrap_or(1)).collect();
                    match last {
                        'H' | 'f' if !params.starts_with('?') => {
                            row = numbers.first().copied().unwrap_or(1).max(1) - 1;
                            col = numbers.get(1).copied().unwrap_or(1).max(1) - 1;
                        }
                        'J' if params == "2" => grid = vec![vec![' '; cols]; rows],
                        'h' if params == "?1049" => grid = vec![vec![' '; cols]; rows],
                        _ => {}
                    }
                }
                Some(']') => {
                    while let Some(c) = chars.next() {
                        if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
                            break;
                        }
                    }
                }
                Some('(') | Some(')') => {
                    chars.next();
                }
                _ => {}
            },
            '\r' => col = 0,
            '\n' => row += 1,
            c if c.is_control() => {}
            c => {
                if row < rows && col < cols {
                    grid[row][col] = c;
                }
                col += 1;
            }
        }
    }
    grid
}

/// Where `needle` starts in `grid` (column, row; 0-based).
fn find_in(grid: &[Vec<char>], needle: &str) -> Option<(usize, usize)> {
    grid.iter().enumerate().find_map(|(y, row)| {
        let line: String = row.iter().collect();
        line.find(needle).map(|at| (line[..at].chars().count(), y))
    })
}

/// An SGR mouse report: `button` (0 left, +32 while moving) at a 0-based
/// cell; `press` or release.
fn sgr(button: u8, (x, y): (usize, usize), press: bool) -> Vec<u8> {
    format!(
        "\u{1b}[<{button};{};{}{}",
        x + 1,
        y + 1,
        if press { 'M' } else { 'm' }
    )
    .into_bytes()
}

#[test]
fn dragging_over_a_reply_copies_it_through_the_terminal() {
    use base64::Engine;
    let dir = fresh_dir("tui-select");
    let model = model();
    let (mut screen, mut child) = start(&dir, &model, &["chat"]);
    screen.wait_for("Ask Oscar anything", Duration::from_secs(20));
    // A reply longer than a row (140 columns): it wraps.
    let words: Vec<String> = (1..=60).map(|i| format!("w{i:02}")).collect();
    let message = words.join(" ");
    // Typed in one go (each byte is a key).
    screen.send(message.as_bytes());
    screen.send(b"\r");
    wait_sent(&message, Duration::from_secs(20));
    screen.wait_for("echo: w01", Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(500));
    let shown = grid(&screen.raw(), 40, 140);
    let start = find_in(&shown, "oscar › echo:")
        .map(|(x, y)| (x + "oscar › ".chars().count(), y))
        .unwrap_or_else(|| panic!("no reply on the screen:\n{}", screen.text()));
    // `w60` of the reply (below the start), its last character.
    let end = shown
        .iter()
        .enumerate()
        .skip(start.1 + 1)
        .find_map(|(y, row)| {
            let line: String = row.iter().collect();
            line.find("w60")
                .map(|at| (line[..at].chars().count() + 2, y))
        })
        .expect("the reply wraps onto a row of its own");
    // Press on `echo:`, drag down, let go after `w60`.
    screen.send(&sgr(0, start, true));
    screen.send(&sgr(32, (start.0 + 5, start.1), true));
    screen.send(&sgr(32, end, true));
    screen.send(&sgr(0, end, false));
    screen.wait_for("copied", Duration::from_secs(10));
    // The wrapped reply comes back as the one line it was, through OSC 52
    // (no desktop clipboard here).
    let expected = format!("echo: {message}");
    let encoded = base64::engine::general_purpose::STANDARD.encode(expected.as_bytes());
    let raw = screen.raw();
    assert!(
        raw.contains(&format!("\u{1b}]52;c;{encoded}\u{7}")),
        "no OSC 52 with {expected:?}; sent: {:?}",
        raw.split("\u{1b}]52;c;")
            .nth(1)
            .and_then(|rest| rest.split('\u{7}').next())
            .map(|b64| base64::engine::general_purpose::STANDARD.decode(b64))
    );
    screen.wait_for(
        &format!("copied {} characters", expected.chars().count()),
        Duration::from_secs(5),
    );
    // A plain click copies nothing more.
    let before = raw.matches("\u{1b}]52;").count();
    std::thread::sleep(Duration::from_millis(600));
    screen.send(&sgr(0, start, true));
    screen.send(&sgr(0, start, false));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(screen.raw().matches("\u{1b}]52;").count(), before);
    screen.send(b"\x04");
    assert!(wait_exit(&mut child, &screen).success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Answers with how many pictures came with the last message and how its
/// text ends; a message with "slow" waits 4 s first.
fn eyes() -> String {
    scripted(|body| {
        let content = body["messages"]
            .as_array()
            .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
            .map(|m| m["content"].clone())
            .unwrap_or_default();
        let (text, pictures) = match content.as_array() {
            Some(parts) => (
                parts[0]["text"].as_str().unwrap_or("").to_string(),
                parts.iter().filter(|p| p["type"] == "image_url").count(),
            ),
            None => (content.as_str().unwrap_or("").to_string(), 0),
        };
        let text = text.split("\n\n[").next().unwrap_or("").to_string();
        if text.contains("slow") {
            std::thread::sleep(Duration::from_secs(4));
        }
        let tail: String = {
            let chars: Vec<char> = text.chars().collect();
            chars[chars.len().saturating_sub(8)..].iter().collect()
        };
        json!({"content": format!("{pictures} picture(s) with {}", tail.trim())})
    })
}

/// A paste as a terminal sends it (bracketed), then Enter.
fn paste_and_send(screen: &mut Screen, text: &str) {
    screen.send(format!("\u{1b}[200~{text}\u{1b}[201~").as_bytes());
    screen.send(b"\r");
}

/// Wait until a row of the screen as it is drawn holds `what` (a line
/// drawn over another is written cell by cell, so the stream alone does
/// not have it in one piece).
fn wait_drawn(screen: &Screen, what: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if find_in(&grid(&screen.raw(), 40, 140), what).is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("`{what}` never drawn; the screen:\n{}", screen.text());
}

/// Like [`wait_drawn`], for a line that may be long enough to wrap (a
/// path in the temp folder): found without blanks and case.
fn wait_drawn_wrapped(screen: &Screen, what: &str, within: Duration) {
    let squeeze = |text: &str| -> String {
        text.chars()
            .filter(|c| !c.is_whitespace())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let want = squeeze(what);
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        let shown: String = grid(&screen.raw(), 40, 140)
            .iter()
            .map(|row| row.iter().collect::<String>())
            .collect();
        if squeeze(&shown).contains(&want) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("`{what}` never drawn; the screen:\n{}", screen.text());
}

/// A pasted (or dropped) image path alone is a message with that picture,
/// however the terminal wrote the path, although it starts with `/` like a
/// command; commands and paths to nothing stay what they were.
#[test]
fn a_pasted_image_path_alone_is_sent_as_a_picture() {
    let dir = fresh_dir("tui-paste-image");
    let model = eyes();
    let shots = dir.join("shots");
    std::fs::create_dir_all(&shots).unwrap();
    let png = oscar_tools::image_prep::test_png(30, 20);
    for name in [
        "one.png",
        "Screenshot 2026-12-12 at 10.00.02.png",
        "Screenshot 2026-12-12 at 10.00.03.png",
        "Screenshot 2026-12-12 at 10.00.04.png",
        "five.png",
        "six.png",
    ] {
        std::fs::write(shots.join(name), &png).unwrap();
    }
    std::fs::write(shots.join("notes.txt"), "not a picture").unwrap();
    let at = |name: &str| shots.join(name).display().to_string();
    let (mut screen, mut child) = start(&dir, &model, &["chat"]);
    screen.wait_for("Ask Oscar anything", Duration::from_secs(20));

    // The path alone.
    paste_and_send(&mut screen, &at("one.png"));
    wait_drawn(
        &screen,
        "1 picture(s) with /one.png",
        Duration::from_secs(20),
    );
    // Blanks escaped, as a shell would write them.
    paste_and_send(
        &mut screen,
        &at("Screenshot 2026-12-12 at 10.00.02.png").replace(' ', "\\ "),
    );
    wait_drawn(
        &screen,
        "1 picture(s) with 0.02.png",
        Duration::from_secs(20),
    );
    // Blanks as they are.
    paste_and_send(&mut screen, &at("Screenshot 2026-12-12 at 10.00.03.png"));
    wait_drawn(
        &screen,
        "1 picture(s) with 0.03.png",
        Duration::from_secs(20),
    );
    // In quotes.
    paste_and_send(
        &mut screen,
        &format!("'{}'", at("Screenshot 2026-12-12 at 10.00.04.png")),
    );
    wait_drawn(
        &screen,
        "1 picture(s) with .04.png'",
        Duration::from_secs(20),
    );
    // With words after it.
    paste_and_send(&mut screen, &format!("{} what is this", at("five.png")));
    wait_drawn(
        &screen,
        "1 picture(s) with is this",
        Duration::from_secs(20),
    );

    // A path to nothing, and to a file that is no picture: commands nobody
    // knows, as before.
    screen.send(at("gone.png").as_bytes());
    screen.send(b"\r");
    wait_drawn_wrapped(
        &screen,
        &format!(
            "unknown command {}; Tab or /help lists them",
            at("gone.png")
        ),
        Duration::from_secs(10),
    );
    screen.send(at("notes.txt").as_bytes());
    screen.send(b"\r");
    wait_drawn_wrapped(
        &screen,
        &format!(
            "unknown command {}; Tab or /help lists them",
            at("notes.txt")
        ),
        Duration::from_secs(10),
    );
    // `/image <path>` still attaches for the next message.
    screen.send(format!("/image {}", at("six.png")).as_bytes());
    screen.send(b"\r");
    wait_drawn(&screen, "six.png (", Duration::from_secs(10));
    screen.send(b"and this one");
    screen.send(b"\r");
    wait_drawn(
        &screen,
        "1 picture(s) with this one",
        Duration::from_secs(20),
    );

    // While a turn runs, the pasted path waits for the next turn with its
    // picture.
    screen.send(b"go slow");
    screen.send(b"\r");
    wait_drawn(&screen, "you › go slow", Duration::from_secs(10));
    paste_and_send(&mut screen, &at("six.png"));
    wait_drawn(
        &screen,
        "pictures wait for the next turn",
        Duration::from_secs(10),
    );
    wait_drawn(
        &screen,
        "1 picture(s) with /six.png",
        Duration::from_secs(20),
    );

    screen.send(b"\x04");
    assert!(wait_exit(&mut child, &screen).success());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The line chat: an image path pasted while a turn runs waits for the
/// next turn as a message with its picture, not as a command.
#[test]
fn the_line_chat_takes_a_pasted_image_path_while_a_turn_runs() {
    let dir = fresh_dir("line-paste-image");
    let model = eyes();
    let shot = dir.join("Shots").join("six.png");
    std::fs::create_dir_all(shot.parent().unwrap()).unwrap();
    std::fs::write(&shot, oscar_tools::image_prep::test_png(30, 20)).unwrap();
    let (mut screen, mut child) = start(&dir, &model, &["--line", "chat"]);
    screen.wait_for("you ›", Duration::from_secs(20));
    screen.send(b"go slow");
    screen.send(b"\r");
    std::thread::sleep(Duration::from_secs(1));
    screen.send(shot.display().to_string().as_bytes());
    screen.send(b"\r");
    screen.wait_for("queued for after this turn", Duration::from_secs(10));
    screen.wait_for("0 picture(s) with go slow", Duration::from_secs(20));
    screen.wait_for("1 picture(s) with /six.png", Duration::from_secs(20));
    screen.send(b"/quit\r");
    assert!(wait_exit(&mut child, &screen).success());
    assert!(
        !screen.text().contains("unknown command"),
        "{}",
        screen.text()
    );
    let _ = std::fs::remove_dir_all(&dir);
}

trait AltScreen {
    fn ends_with_alt_screen_left(&self) -> bool;
}

impl AltScreen for String {
    /// The last alternate-screen switch is the one leaving it.
    fn ends_with_alt_screen_left(&self) -> bool {
        let left = self.rfind("\u{1b}[?1049l");
        let entered = self.rfind("\u{1b}[?1049h");
        matches!((left, entered), (Some(l), Some(e)) if l > e)
    }
}

trait OwnedFd {
    fn as_fd_owned(&self) -> std::os::fd::OwnedFd;
}

impl OwnedFd for pty_process::blocking::Pty {
    fn as_fd_owned(&self) -> std::os::fd::OwnedFd {
        use std::os::fd::AsFd;
        self.as_fd().try_clone_to_owned().unwrap()
    }
}

/// What the model that proposes the next message was shown, by the test
/// that asked (its first message).
static PROPOSALS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Answers each message with a line of its own; asked for the user's next
/// message, proposes one, or for "nothing" none.
fn proposing_model() -> String {
    scripted(|body| {
        let last = last_user(body);
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        if system.starts_with("You predict the next message") {
            PROPOSALS.lock().unwrap().push(last.clone());
            let next = if last.contains("reply to: nothing") {
                ""
            } else {
                "run the tests"
            };
            return json!({"content": json!({"message": next}).to_string()});
        }
        let first = last.split("\n\n[").next().unwrap_or("").to_string();
        SENT.lock().unwrap().push(first.clone());
        json!({"content": format!("reply to: {first}")})
    })
}

fn proposals_for(text: &str) -> usize {
    let proposals = PROPOSALS.lock().unwrap();
    proposals.iter().filter(|p| p.contains(text)).count()
}

#[test]
fn the_next_message_is_proposed_when_switched_on_and_sent_only_by_the_user() {
    let dir = fresh_dir("next-message");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home").join("config.toml"),
        "suggest_next_message = \"on\"\n",
    )
    .unwrap();
    let (mut screen, mut child) = start(&dir, &proposing_model(), &["chat"]);
    screen.wait_for("Ask Oscar anything", Duration::from_secs(20));
    screen.typed("fix the parser");
    screen.send(b"\r");
    screen.wait_for(
        "run the tests · → or Tab fills it in",
        Duration::from_secs(20),
    );
    // Enter alone sends nothing; Tab fills it in, Enter then sends it.
    screen.send(b"\r");
    std::thread::sleep(Duration::from_millis(500));
    assert!(!SENT.lock().unwrap().iter().any(|m| m == "run the tests"));
    screen.send(b"\t");
    screen.send(b"\r");
    wait_sent("run the tests", Duration::from_secs(20));
    // None for a reply with no clear next step: the usual hint.
    screen.typed("nothing");
    screen.send(b"\r");
    wait_sent("nothing", Duration::from_secs(20));
    let deadline = Instant::now() + Duration::from_secs(10);
    while proposals_for("reply to: nothing") == 0 {
        assert!(Instant::now() < deadline, "never asked");
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    screen.send(b"\t");
    screen.send(b"\r");
    std::thread::sleep(Duration::from_millis(500));
    let sent = SENT
        .lock()
        .unwrap()
        .iter()
        .filter(|m| *m == "run the tests")
        .count();
    assert_eq!(sent, 1, "nothing was filled in");
    screen.send(b"\x04");
    assert!(wait_exit(&mut child, &screen).success());
}

#[test]
fn no_next_message_is_asked_for_unless_switched_on() {
    let dir = fresh_dir("next-message-off");
    let (mut screen, mut child) = start(&dir, &proposing_model(), &["chat"]);
    screen.wait_for("Ask Oscar anything", Duration::from_secs(20));
    screen.typed("left alone");
    screen.send(b"\r");
    screen.wait_for("reply to: left alone", Duration::from_secs(20));
    std::thread::sleep(Duration::from_secs(1));
    assert_eq!(proposals_for("left alone"), 0);
    screen.send(b"\x04");
    assert!(wait_exit(&mut child, &screen).success());
}

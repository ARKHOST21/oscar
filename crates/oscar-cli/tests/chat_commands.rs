//! The chats' commands on a pseudo-terminal with a scripted model: quick
//! commands through the gate, an unknown command's suggestion, `/status`,
//! the transcript browser forking a session, the transcript left in the
//! scrollback on leaving, aliases in any case, the per-turn footer, and
//! `/plan` with read-only tools only.

#![cfg(target_os = "linux")]

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The messages the model was sent, as typed.
static SENT: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// The tools offered with each request whose message asks for a plan.
static PLAN_TOOLS: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());

/// Echoes the last message, and keeps it (and, for a plan, the tools).
fn model() -> String {
    scripted(|body: &Value| {
        let last = last_user(body);
        let first = last.split("\n\n[").next().unwrap_or("").to_string();
        if first.contains("Plan only") {
            let tools: Vec<String> = body["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                .collect();
            PLAN_TOOLS.lock().unwrap().push(tools);
        }
        SENT.lock().unwrap().push(first.clone());
        if first == "open the page"
            && body["messages"].as_array().unwrap().last().unwrap()["role"] == "user"
        {
            return json!({"tool_calls": [{"index": 0, "id": "b1", "function": {"name": "browser",
                "arguments": "{\"action\":\"open\",\"url\":\"https://example.com/\"}"}}]});
        }
        json!({"content": format!("echo: {}", first.replace('\n', " | "))})
    })
}

fn wait_sent(text: &str, within: Duration) {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if SENT.lock().unwrap().iter().any(|m| m.contains(text)) {
            std::thread::sleep(Duration::from_millis(500));
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("never sent: {text:?}; sent: {:?}", SENT.lock().unwrap());
}

/// The screen's text, escape sequences removed.
fn plain(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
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
        plain(&self.raw())
    }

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

fn start(dir: &std::path::Path, model: &str, args: &[&str]) -> (Screen, std::process::Child) {
    std::fs::create_dir_all(dir.join("tmp")).unwrap();
    let (pty, pts) = pty_process::blocking::open().unwrap();
    pty.resize(pty_process::Size::new(40, 140)).unwrap();
    let child = pty_process::blocking::Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("TERM", "xterm-256color")
        .env("HOME", dir)
        .env("TMPDIR", dir.join("tmp"))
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

fn home_with(dir: &std::path::Path, config: &str) {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::write(dir.join("home").join("config.toml"), config).unwrap();
}

#[test]
fn the_full_screen_chat_runs_quick_commands_forks_from_the_browser_and_leaves_a_transcript() {
    let dir = fresh_dir("tui-commands");
    let model = model();
    home_with(
        &dir,
        "approve = \"auto\"\nexit_transcript = \"3\"\n\n[[quick_commands]]\nname = \"hello\"\n\
         type = \"exec\"\ncommand = \"echo quick-$((6*7))\"\ndescription = \"says hello\"\n",
    );
    let (mut screen, mut child) = start(&dir, &model, &["chat"]);
    screen.wait_for("Ask Oscar anything", Duration::from_secs(20));

    screen.typed("first question");
    screen.send(b"\r");
    wait_sent("first question", Duration::from_secs(20));
    screen.typed("second question");
    screen.send(b"\r");
    wait_sent("second question", Duration::from_secs(20));
    screen.wait_for("echo: second question", Duration::from_secs(10));

    // A quick command runs through the gate (auto: approved and audited);
    // no model turn.
    screen.typed("/hello");
    screen.send(b"\r");
    screen.wait_for("quick-42", Duration::from_secs(20));
    assert!(!SENT.lock().unwrap().iter().any(|m| m.contains("quick")));
    let audit = std::fs::read_to_string(dir.join("home").join("audit").join("approvals.jsonl"))
        .unwrap_or_default();
    assert!(audit.contains("echo quick"), "audited: {audit}");

    // A typo gets the closest command; any case works.
    screen.typed("/stauts");
    screen.send(b"\r");
    screen.wait_for("did you mean /status", Duration::from_secs(10));
    screen.typed("/STATUS");
    screen.send(b"\r");
    screen.wait_for("Folder", Duration::from_secs(10));

    // Esc Esc: the browser; `f` forks before the newest message.
    screen.send(b"\x1b");
    std::thread::sleep(Duration::from_millis(300));
    screen.send(b"\x1b");
    screen.wait_for("earlier messages", Duration::from_secs(10));
    screen.send(b"f");
    screen.wait_for("Forked", Duration::from_secs(10));

    // Leave (the prefilled draft cleared first): the last exchanges stay
    // in the scrollback.
    screen.send(b"\x03");
    screen.send(b"\x04");
    let status = wait_exit(&mut child, &screen);
    assert!(status.success(), "{}", screen.text());
    let raw = screen.raw();
    let after = &raw[raw.rfind("\u{1b}[?1049l").expect("left the screen")..];
    let after = plain(after);
    assert!(after.contains("you › first question"), "{after}");
    assert!(after.contains("echo: first question"), "{after}");
    assert!(
        !after.contains("second question"),
        "the fork has only the first: {after}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_line_chat_takes_aliases_shows_the_footer_and_plans_with_read_only_tools() {
    let dir = fresh_dir("line-commands");
    let model = model();
    home_with(&dir, "approve = \"auto\"\n");
    let (mut screen, mut child) = start(&dir, &model, &["--line", "chat"]);
    screen.wait_for("you ›", Duration::from_secs(20));

    // `/Q <text>` is `/queue <text>`: with nothing running, it is sent.
    screen.typed("/Q later please");
    screen.send(b"\r");
    wait_sent("later please", Duration::from_secs(20));
    // The footer says how long the turn took and what it cost.
    screen.wait_for("─", Duration::from_secs(10));
    screen.wait_for("tokens", Duration::from_secs(10));

    // A typo gets the closest command.
    screen.typed("/stauts");
    screen.send(b"\r");
    screen.wait_for("did you mean /status", Duration::from_secs(10));

    // `/plan`: read-only tools only, then asked whether to carry it out.
    screen.typed("/plan tidy the notes");
    screen.send(b"\r");
    wait_sent(
        "Plan only, change nothing: tidy the notes",
        Duration::from_secs(20),
    );
    screen.wait_for("Carry out this plan now?", Duration::from_secs(10));
    screen.send(b"n\r");
    screen.wait_for("not carried out", Duration::from_secs(10));
    let offered = PLAN_TOOLS.lock().unwrap().clone();
    assert!(!offered.is_empty());
    for tools in &offered {
        for tool in tools {
            assert!(
                [
                    "read_file",
                    "search_files",
                    "skill_view",
                    "skills_list",
                    "web_search"
                ]
                .contains(&tool.as_str()),
                "a plan offers only read-only tools: {tools:?}"
            );
        }
    }
    assert!(
        !SENT
            .lock()
            .unwrap()
            .iter()
            .any(|m| m.contains("Carry out the plan")),
        "not carried out"
    );

    // `/loop` sets a repeating prompt; `/loop stop` ends it.
    screen.typed("/loop 1m ping");
    screen.send(b"\r");
    screen.wait_for("Loop set: every 1m", Duration::from_secs(10));
    screen.typed("/loop stop");
    screen.send(b"\r");
    screen.wait_for("Loop stopped", Duration::from_secs(10));

    screen.typed("/quit");
    screen.send(b"\r");
    assert!(wait_exit(&mut child, &screen).success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_chat_cut_off_by_its_terminal_is_named_at_the_next_start_in_that_folder() {
    let dir = fresh_dir("tui-hangup");
    let model = model();
    home_with(&dir, "approve = \"auto\"\n");
    let (mut screen, mut child) = start(&dir, &model, &["chat"]);
    screen.wait_for("Ask Oscar anything", Duration::from_secs(20));
    screen.typed("remember the hangup");
    screen.send(b"\r");
    wait_sent("remember the hangup", Duration::from_secs(20));
    screen.wait_for("echo: remember the hangup", Duration::from_secs(10));

    // The terminal hangs up, as when an SSH connection drops.
    let killed = std::process::Command::new("kill")
        .args(["-HUP", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let status = wait_exit(&mut child, &screen);
    assert_eq!(status.code(), Some(129), "{}", screen.text());
    let notes = std::fs::read_to_string(dir.join("home").join("hangups.json")).unwrap();
    let notes: Value = serde_json::from_str(&notes).unwrap();
    let ws = std::fs::canonicalize(dir.join("ws")).unwrap();
    let cut = notes
        .as_object()
        .unwrap()
        .iter()
        .find(|(folder, _)| std::fs::canonicalize(folder).ok().as_ref() == Some(&ws))
        .map(|(_, cut)| cut["session"].as_str().unwrap().to_string())
        .unwrap_or_else(|| panic!("no note for the folder: {notes}"));
    assert!(cut.starts_with("s-"), "{cut}");

    // The next chat there names it and the way back, once.
    let (mut screen, mut child) = start(&dir, &model, &["chat"]);
    screen.wait_for("cut off when its terminal closed", Duration::from_secs(20));
    screen.wait_for(&format!("/resume {cut}"), Duration::from_secs(5));
    screen.send(b"\x04");
    let status = wait_exit(&mut child, &screen);
    assert!(status.success(), "{}", screen.text());
    assert!(!dir.join("home").join("hangups.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Oscar's browser and its temporary profile (which can hold logins) end
/// with the chat, also when that ends without a word: a closed terminal, a
/// kill.
#[test]
fn a_browser_ends_with_a_chat_that_is_cut_off() {
    use std::os::unix::fs::PermissionsExt;
    for (signal, code) in [("-HUP", 129), ("-TERM", 143)] {
        let dir = fresh_dir("tui-browser");
        let model = model();
        // A browser that never reports its port: it starts, and stays.
        let browser = dir.join("browser.sh");
        let pid_file = dir.join("browser.pid");
        std::fs::write(
            &browser,
            format!(
                "#!/bin/sh\necho $$ > {}\nexec sleep 300\n",
                pid_file.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&browser, std::fs::Permissions::from_mode(0o755)).unwrap();
        home_with(
            &dir,
            &format!(
                "approve = \"auto\"\nbrowser = \"local\"\nbrowser_executable = \"{}\"\n",
                browser.display()
            ),
        );
        let (mut screen, mut child) = start(&dir, &model, &["chat"]);
        screen.wait_for("Ask Oscar anything", Duration::from_secs(20));
        screen.typed("open the page");
        screen.send(b"\r");
        let profiles = || {
            std::fs::read_dir(dir.join("tmp"))
                .unwrap()
                .filter(|e| {
                    let name = e.as_ref().unwrap().file_name();
                    name.to_string_lossy().starts_with("oscar-browser-")
                })
                .count()
        };
        let deadline = Instant::now() + Duration::from_secs(20);
        let pid = loop {
            let text = std::fs::read_to_string(&pid_file).unwrap_or_default();
            if let Ok(pid) = text.trim().parse::<u32>() {
                break pid;
            }
            assert!(Instant::now() < deadline, "no browser:\n{}", screen.text());
            std::thread::sleep(Duration::from_millis(50));
        };
        assert_eq!(profiles(), 1);

        let killed = std::process::Command::new("kill")
            .args([signal, &child.id().to_string()])
            .status()
            .unwrap();
        assert!(killed.success());
        assert_eq!(
            wait_exit(&mut child, &screen).code(),
            Some(code),
            "{signal}"
        );
        // Gone, or dead and not yet collected by init.
        let runs = || {
            std::fs::read_to_string(format!("/proc/{pid}/stat"))
                .is_ok_and(|stat| !stat.contains(") Z "))
        };
        let deadline = Instant::now() + Duration::from_secs(5);
        while runs() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        let left = (runs(), profiles());
        if left.0 {
            let _ = std::process::Command::new("kill")
                .arg(pid.to_string())
                .status();
        }
        assert_eq!(left, (false, 0), "{signal}: (browser runs, profiles left)");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

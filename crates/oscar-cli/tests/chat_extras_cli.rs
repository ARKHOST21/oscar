//! `/personality` and `/worktree` in the line chat, `-w` on `oscar chat`,
//! and `!personality` in a chat gateway, through the real binary with
//! scripted models (and the fake Telegram Bot API); nothing leaves the
//! machine.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{Proc, fresh_dir, last_user, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Says which personality the system prompt carries and where it says the
/// workspace is.
fn reporter(body: &Value) -> Value {
    let system = body["messages"][0]["content"].as_str().unwrap_or("");
    let personality = system
        .split("# Personality for this conversation: ")
        .nth(1)
        .and_then(|rest| rest.lines().next())
        .unwrap_or("none");
    let workspace = system
        .lines()
        .find_map(|l| l.strip_prefix("Workspace: "))
        .unwrap_or("?");
    json!({"content": format!(
        "personality={personality} workspace={workspace} said={}",
        last_user(body)
    )})
}

fn line_chat(dir: &Path, model: &str, args: &[&str], input: &str) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn session_of(stderr: &str) -> String {
    stderr
        .split("session ")
        .nth(1)
        .and_then(|rest| rest.split(['.', ' ', '\n']).next())
        .unwrap_or_else(|| panic!("no session in {stderr}"))
        .to_string()
}

#[test]
fn personality_is_picked_listed_kept_with_the_session_and_turned_off() {
    let model = scripted(reporter);
    let dir = fresh_dir("chat-personality");
    let (stdout, stderr) = line_chat(
        &dir,
        &model,
        &["--line", "chat"],
        "/personality\n/personality list\n/personality teacher\nhello\n/personality nosuch\n",
    );
    assert!(stdout.contains("No personality"), "{stdout}\n{stderr}");
    assert!(stdout.contains("skeptic"), "the list: {stdout}");
    assert!(
        stdout.contains("Personality for this session: teacher"),
        "{stdout}"
    );
    assert!(stdout.contains("personality=teacher"), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("There is no personality `nosuch`"),
        "{stdout}"
    );
    let session = session_of(&stderr);
    // Resumed, the session keeps it; off takes it away.
    let (stdout, stderr) = line_chat(
        &dir,
        &model,
        &["--line", "chat", "--session", &session],
        "again\n/personality off\nonce more\n",
    );
    let said = |what: &str| {
        stdout
            .split("personality=")
            .find(|part| part.contains(&format!("said={what}")))
            .map(|part| part.split_whitespace().next().unwrap_or("").to_string())
            .unwrap_or_else(|| panic!("no reply to {what}: {stdout}\n{stderr}"))
    };
    assert_eq!(said("again"), "teacher");
    assert_eq!(said("once more"), "none");
    let store = oscar_state::Store::open(dir.join("home").join("oscar.db")).unwrap();
    assert_eq!(
        store.session_setting(&session, "personality").unwrap(),
        None
    );
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .current_dir(dir)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn repo(tag: &str) -> oscar_testkit::TempDir {
    let dir = fresh_dir(tag);
    let ws = dir.join("ws");
    git(&ws, &["init", "-q", "-b", "main"]);
    std::fs::write(ws.join("README"), "hi\n").unwrap();
    git(&ws, &["add", "."]);
    git(&ws, &["commit", "-q", "-m", "first"]);
    dir
}

#[test]
fn worktree_new_list_and_switch_move_the_chat_and_unchanged_ones_are_tidied() {
    let model = scripted(reporter);
    let dir = repo("chat-worktree");
    let ws = dir.join("ws").canonicalize().unwrap();
    let (stdout, stderr) = line_chat(
        &dir,
        &model,
        &["--line", "chat"],
        "/worktree new demo\nwhere\n/worktree list\n/worktree switch main\nback\n/worktree switch nosuch\n",
    );
    assert!(
        stdout.contains("now works in the worktree"),
        "{stdout}\n{stderr}"
    );
    let inside = stdout
        .lines()
        .find(|l| l.contains("said=where"))
        .unwrap_or_else(|| panic!("{stdout}\n{stderr}"));
    assert!(inside.contains(".oscar/worktrees/demo-"), "{inside}");
    assert!(
        stdout.contains("* oscar/demo-"),
        "the list marks it: {stdout}"
    );
    let back = stdout.lines().find(|l| l.contains("said=back")).unwrap();
    assert!(
        back.contains(&format!("workspace={}", ws.display())),
        "{back}"
    );
    assert!(
        stdout.contains("Not switched: no worktree `nosuch`"),
        "{stdout}"
    );
    // Nothing changed in it: removed when the chat ended, with its branch.
    assert!(stderr.contains("[worktree]"), "{stderr}");
    let left: Vec<_> = std::fs::read_dir(ws.join(".oscar/worktrees"))
        .map(|d| {
            d.flatten()
                .filter(|e| e.file_name().to_string_lossy().starts_with("demo-"))
                .collect()
        })
        .unwrap_or_default();
    assert!(left.is_empty(), "{left:?}\n{stderr}");
}

#[test]
fn chat_with_w_works_in_a_worktree_of_its_own() {
    let model = scripted(reporter);
    let dir = repo("chat-w");
    let (stdout, stderr) = line_chat(&dir, &model, &["--line", "chat", "-w"], "where\n");
    assert!(stderr.contains("[worktree] working in"), "{stderr}");
    let line = stdout.lines().find(|l| l.contains("said=where")).unwrap();
    assert!(line.contains(".oscar/worktrees/chat-"), "{line}");
    // Not a repository: refused before the chat starts.
    let plain = fresh_dir("chat-w-plain");
    let (_, stderr) = line_chat(&plain, &model, &["--line", "chat", "-w"], "where\n");
    assert!(stderr.contains("--worktree"), "{stderr}");
}

const TOKEN: &str = "424242:fake-telegram-token-personality";
const YURI: i64 = 5;
const WAIT: Duration = Duration::from_secs(30);

fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

fn ask(api: &FakeBotApi, gw: &Proc, text: &str) -> String {
    let before = replies(api, YURI).len();
    api.push_text(YURI, YURI, text);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = replies(api, YURI);
        if now.len() > before {
            return now[before].text.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {text:?}; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_chat_picks_its_personality_with_a_command() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("gw-personality");
    let gw = spawn(
        &dir,
        &scripted(reporter),
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("OSCAR_SESSION_TITLES", "off".to_string()),
        ],
        &["telegram", "serve"],
    );
    assert!(ask(&api, &gw, "hello").contains("personality=none"));
    let reply = ask(&api, &gw, "!personality concise");
    assert!(
        reply.contains("Personality for this session: concise"),
        "{reply}"
    );
    assert!(ask(&api, &gw, "hi again").contains("personality=concise"));
    let list = ask(&api, &gw, "!personality list");
    assert!(
        list.contains("concise") && list.contains("← current"),
        "{list}"
    );
    assert!(ask(&api, &gw, "!personality off").contains("off"));
    assert!(ask(&api, &gw, "and now").contains("personality=none"));
}

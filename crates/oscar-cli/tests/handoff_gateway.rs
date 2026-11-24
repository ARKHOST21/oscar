//! `/handoff` end to end: a terminal session moves to a Telegram chat (the
//! fake Bot API) with its history and approval mode, the gateway carries on
//! with it, `/handoff cli` hands it back, and resuming on the terminal takes
//! it. A group home channel gets a forum topic of its own.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{fresh_dir, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-handoff";
const YURI: i64 = 5;
const GROUP: i64 = -1001;
const WAIT: Duration = Duration::from_secs(30);

/// Says whether the conversation so far mentions the codeword.
fn memory(body: &Value) -> Value {
    let all = body["messages"].to_string();
    if all.contains("codeword zebra") {
        json!({"content": "I remember: zebra"})
    } else {
        json!({"content": "no codeword here"})
    }
}

fn env(api: &FakeBotApi, model: &str) -> Vec<(&'static str, String)> {
    vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_HOME_CHANNEL", GROUP.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ("OPENAI_BASE_URL", model.to_string()),
    ]
}

/// `oscar <args>` with `input` on stdin: (success, stdout, stderr).
fn oscar(dir: &Path, env: &[(&str, String)], args: &[&str], input: &str) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0");
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

fn ask(api: &FakeBotApi, gw: &chat_support::Proc, chat: i64, text: &str) -> String {
    let before = replies(api, chat).len();
    api.push_text(chat, YURI, text);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = replies(api, chat);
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
fn a_terminal_session_moves_to_a_chat_and_back() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("handoff");
    let model = scripted(memory);
    let env = env(&api, &model);

    let (ok, _, err) = oscar(
        &dir,
        &env,
        &[
            "run",
            "--new-session-id",
            "s-hand",
            "the codeword zebra matters",
        ],
        "",
    );
    assert!(ok, "{err}");

    // A chat the owner may not be reached in is refused.
    let (_, out, err) = oscar(
        &dir,
        &env,
        &["--line", "chat", "--session", "s-hand"],
        "/handoff telegram 999\n",
    );
    assert!(
        format!("{out}{err}").contains("not a chat Oscar may post to"),
        "{out}{err}"
    );
    assert!(replies(&api, 999).is_empty());

    // From a line chat, with approvals `never` chosen on the command line.
    let (ok, out, err) = oscar(
        &dir,
        &env,
        &[
            "--approve",
            "never",
            "--line",
            "chat",
            "--session",
            "s-hand",
        ],
        "/handoff telegram 5\n",
    );
    assert!(ok, "{out}{err}");
    assert!(
        out.contains("Handed off: session s-hand continues in telegram chat 5"),
        "{out}{err}"
    );
    let opening = replies(&api, YURI);
    assert_eq!(opening.len(), 1, "{opening:?}");
    assert!(
        opening[0].text.contains("codeword zebra"),
        "{}",
        opening[0].text
    );
    assert!(
        opening[0].text.contains("approvals: never"),
        "{}",
        opening[0].text
    );

    // The gateway carries on with the session and its approval mode.
    let mut gw_env = env.clone();
    gw_env.push(("OSCAR_APPROVE", "ask".to_string()));
    let mut gw = spawn(&dir, &model, &gw_env, &["telegram", "serve"]);
    let mode = ask(&api, &gw, YURI, "/approvals");
    assert!(mode.contains("approvals never"), "{mode}");
    let reply = ask(&api, &gw, YURI, "what was it?");
    assert!(reply.contains("I remember: zebra"), "{reply}");
    let status = ask(&api, &gw, YURI, "/handoff");
    assert!(
        status.contains("session s-hand") && status.contains("from the terminal"),
        "{status}"
    );

    // Back to the terminal: the chat starts afresh.
    let back = ask(&api, &gw, YURI, "/handoff cli");
    assert!(back.contains("oscar -r s-hand"), "{back}");
    let fresh = ask(&api, &gw, YURI, "and now?");
    assert!(fresh.contains("no codeword here"), "{fresh}");
    gw.stop();

    // Resuming on the terminal says where it came from.
    let (ok, out, err) = oscar(&dir, &env, &["--line", "chat", "--session", "s-hand"], "");
    assert!(ok, "{out}{err}");
    assert!(
        format!("{out}{err}").contains("came back from telegram:5"),
        "{out}{err}"
    );
}

#[test]
fn a_group_home_channel_gets_a_topic_of_its_own() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("handoff-topic");
    let model = scripted(memory);
    let env = env(&api, &model);
    let (ok, _, err) = oscar(
        &dir,
        &env,
        &[
            "run",
            "--new-session-id",
            "s-topic",
            "the codeword zebra again",
        ],
        "",
    );
    assert!(ok, "{err}");
    let (ok, out, err) = oscar(
        &dir,
        &env,
        &["--line", "chat", "--session", "s-topic"],
        "/handoff telegram\n",
    );
    assert!(ok, "{out}{err}");
    assert!(
        out.contains("a new thread in telegram (-1001/"),
        "{out}{err}"
    );
    let sent = api.sent_to(GROUP);
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].thread.is_some_and(|t| t > 900), "{sent:?}");
    assert!(
        api.calls("createForumTopic")[0]["name"]
            .as_str()
            .unwrap()
            .starts_with("Oscar")
    );
}

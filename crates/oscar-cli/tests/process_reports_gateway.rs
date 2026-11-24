//! Background-process reports in a chat gateway (Telegram, with the fake
//! Bot API): when a process started in a chat exits, a notice goes into
//! that chat and, the chat being idle, a short turn lets the model react.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted, spawn};
use fake_bot_api::FakeBotApi;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-xyz";
const YURI: i64 = 5;

/// "start it" starts a background build; a report gets its own answer.
fn model(body: &Value) -> Value {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last = messages.last().cloned().unwrap_or_default();
    if last["role"] == "tool" {
        return json!({"content": "started the build"});
    }
    let user = last_user(body);
    if user.starts_with("[Background process report") {
        let ok = user.contains("exited with status 0") && user.contains("build-ok");
        return json!({"content": format!("woke up: build finished, saw output: {ok}")});
    }
    if user.contains("start it") {
        return json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "bash",
            "arguments": json!({"command": "sleep 1; echo build-ok", "background": true}).to_string()}}]});
    }
    json!({"content": format!("echo: {user}")})
}

fn wait_for(
    api: &FakeBotApi,
    what: &str,
    pred: impl Fn(&str) -> bool,
    log: impl Fn() -> String,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(40);
    loop {
        if let Some(s) = api.sent_to(YURI).into_iter().find(|s| pred(&s.text)) {
            return s.text;
        }
        assert!(
            Instant::now() < deadline,
            "no {what}; sent: {:?}\nlog:\n{}",
            api.sent_to(YURI)
                .iter()
                .map(|s| s.text.clone())
                .collect::<Vec<_>>(),
            log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_finished_background_process_is_noticed_and_the_model_reacts() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("proc-reports");
    let gw = spawn(
        &dir,
        &scripted(model),
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("OSCAR_APPROVE", "auto".to_string()),
        ],
        &["telegram", "serve"],
    );
    api.push_text(YURI, YURI, "start it");
    wait_for(
        &api,
        "reply",
        |t| t.contains("started the build"),
        || gw.log(),
    );
    let notice = wait_for(
        &api,
        "notice",
        |t| t.contains("finished after"),
        || gw.log(),
    );
    assert!(notice.contains("sleep 1; echo build-ok"), "{notice}");
    let woke = wait_for(&api, "wake-up turn", |t| t.contains("woke up"), || gw.log());
    assert!(woke.contains("saw output: true"), "{woke}");
}

#[test]
fn with_wake_off_only_the_notice_is_sent() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("proc-reports-off");
    let gw = spawn(
        &dir,
        &scripted(model),
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("OSCAR_APPROVE", "auto".to_string()),
            ("OSCAR_PROCESS_NOTIFY_WAKE", "off".to_string()),
        ],
        &["telegram", "serve"],
    );
    api.push_text(YURI, YURI, "start it");
    wait_for(
        &api,
        "reply",
        |t| t.contains("started the build"),
        || gw.log(),
    );
    wait_for(
        &api,
        "notice",
        |t| t.contains("finished after"),
        || gw.log(),
    );
    std::thread::sleep(Duration::from_secs(7));
    assert!(
        !api.sent_to(YURI).iter().any(|s| s.text.contains("woke up")),
        "no turn without wake"
    );
    // The model still hears about it with the next message.
    api.push_text(YURI, YURI, "anything new?");
    let echo = wait_for(
        &api,
        "echo",
        |t| t.contains("echo: anything new?"),
        || gw.log(),
    );
    assert!(echo.contains("exited with status 0"), "{echo}");
}

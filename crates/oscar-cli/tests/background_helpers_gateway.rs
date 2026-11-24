//! Background helpers in a chat gateway (Telegram, with the fake Bot API):
//! the model starts a helper in the background and answers at once; the
//! chat sees notices, `/agents` lists the helper while it works, and when
//! it finishes a short turn hands its report to the model, which posts
//! what came back.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted, spawn};
use fake_bot_api::FakeBotApi;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const TOKEN: &str = "424243:fake-telegram-token-bg";
const YURI: i64 = 7;

fn is_helper(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .and_then(|m| m.first())
        .and_then(|m| m["content"].as_str())
        .is_some_and(|s| s.contains("You are a helper handling one delegated task"))
}

/// "count them in the background" starts a helper; the helper takes a few
/// seconds and finds 42; a helper report gets its own answer.
fn model(body: &Value) -> Value {
    if is_helper(body) {
        std::thread::sleep(Duration::from_secs(4));
        return json!({"content": "found 42 issues"});
    }
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let last = messages.last().cloned().unwrap_or_default();
    if last["role"] == "tool" {
        let started = last["content"]
            .as_str()
            .is_some_and(|s| s.contains("Started 1 background helper(s)"));
        return json!({"content": format!("the helper is on it: {started}")});
    }
    let user = last_user(body);
    if user.starts_with("[Background helper report") {
        let ok = user.contains("finished after") && user.contains("found 42 issues");
        return json!({"content": format!("woke up: the helper says 42: {ok}")});
    }
    if user.contains("count them in the background") {
        return json!({"tool_calls": [{"index": 0, "id": "t1", "function": {"name": "task",
            "arguments": json!({"task": "count the open issues", "background": true}).to_string()}}]});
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
fn a_background_helper_reports_back_into_the_chat() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("bg-helpers");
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
    api.push_text(YURI, YURI, "count them in the background");
    let reply = wait_for(
        &api,
        "reply",
        |t| t.contains("the helper is on it"),
        || gw.log(),
    );
    assert!(reply.contains("on it: true"), "{reply}");
    wait_for(
        &api,
        "start notice",
        |t| t.contains("◆ helper h1 started: count the open issues"),
        || gw.log(),
    );
    // While it works, /agents lists it.
    api.push_text(YURI, YURI, "/agents");
    let listing = wait_for(
        &api,
        "agents listing",
        |t| t.contains("running in this conversation"),
        || gw.log(),
    );
    assert!(listing.contains("h1 · running"), "{listing}");
    assert!(listing.contains("count the open issues"), "{listing}");
    // (`<id>` arrives HTML-escaped from the Bot API.)
    assert!(listing.contains("/agents stop "), "{listing}");
    // It finishes: a notice, then a turn for its report.
    wait_for(
        &api,
        "finish notice",
        |t| t.contains("◆ helper h1 finished after"),
        || gw.log(),
    );
    let woke = wait_for(&api, "wake-up turn", |t| t.contains("woke up"), || gw.log());
    assert!(woke.contains("says 42: true"), "{woke}");
    // Finished: still listed, with its report on request.
    api.push_text(YURI, YURI, "/agents h1");
    let shown = wait_for(
        &api,
        "one helper",
        |t| t.contains("Recent activity"),
        || gw.log(),
    );
    assert!(shown.contains("finished"), "{shown}");
    assert!(shown.contains("found 42 issues"), "{shown}");
    let _ = std::fs::remove_dir_all(&dir);
}

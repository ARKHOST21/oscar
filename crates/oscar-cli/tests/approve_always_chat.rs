//! "Allow always" in a chat gateway (Telegram fake): the prompt shows the
//! rule and a 📌 button; `/approve always` answers it while the turn waits
//! (it is a command, never a redirect), saves the rule, and the same
//! command runs without asking afterwards. A plain message sent while an
//! approval waits still refuses it.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted, spawn};
use fake_bot_api::FakeBotApi;
use serde_json::json;
use std::time::{Duration, Instant};

const TOKEN: &str = "434343:fake-telegram-token-pin";
const YURI: i64 = 5;
const WAIT: Duration = Duration::from_secs(30);

/// "make it": runs `mkdir pinned-dir`, then says what the tool said.
fn mkdir_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )}),
            _ if last_user(body).contains("make it") => json!({"tool_calls":[{"index":0,
                "id": format!("m{}", messages.len()),
                "function":{"name":"bash","arguments":"{\"command\":\"mkdir pinned-dir\"}"}}]}),
            _ if last_user(body).contains("make other") => json!({"tool_calls":[{"index":0,
                "id": format!("o{}", messages.len()),
                "function":{"name":"bash","arguments":"{\"command\":\"mkdir other-dir\"}"}}]}),
            _ => json!({"content": "ok"}),
        }
    })
}

fn wait_until(what: &str, log: &dyn Fn() -> String, ok: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !ok() {
        assert!(Instant::now() < deadline, "{what}; log:\n{}", log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn approve_always_answers_the_prompt_saves_the_rule_and_stops_the_asking() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-always");
    let gw = spawn(
        &dir,
        &mkdir_model(),
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            // Approvals are asked in the chat: `ask` (the default is `auto`).
            ("OSCAR_APPROVE", "ask".to_string()),
        ],
        &["telegram", "serve"],
    );

    api.push_text(YURI, YURI, "make it");
    let prompt = api.wait_sent("approval prompt", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("Approval needed for bash") && s.markup.is_some()
    });
    assert!(
        prompt
            .text
            .contains("saves the rule <code>mkdir pinned-dir</code>"),
        "{}",
        prompt.text
    );
    assert!(prompt.text.contains("/approve always"), "{}", prompt.text);
    let labels: Vec<String> = prompt.buttons().into_iter().map(|(l, _)| l).collect();
    assert!(labels.iter().any(|l| l == "📌 Always allow"), "{labels:?}");

    // Typed while the turn waits: a command, so it answers the approval.
    api.push_text(YURI, YURI, "/approve always");
    wait_until("the folder", &|| gw.log(), || {
        dir.join("ws/pinned-dir").is_dir()
    });
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(
        config.contains("allow = [\"mkdir pinned-dir\"]"),
        "{config}"
    );

    // The rule covers it now: no second prompt.
    std::fs::remove_dir(dir.join("ws/pinned-dir")).unwrap();
    let prompts_before = api
        .sent_to(YURI)
        .iter()
        .filter(|s| s.text.starts_with("Approval needed"))
        .count();
    api.push_text(YURI, YURI, "make it again");
    wait_until("the folder again", &|| gw.log(), || {
        dir.join("ws/pinned-dir").is_dir()
    });
    let prompts_after = api
        .sent_to(YURI)
        .iter()
        .filter(|s| s.text.starts_with("Approval needed"))
        .count();
    assert_eq!(prompts_before, prompts_after, "no new approval prompt");

    // Not covered: it asks; a plain message instead of an answer redirects
    // the turn and refuses the approval.
    api.push_text(YURI, YURI, "make other");
    api.wait_sent("second approval prompt", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("Approval needed for bash") && s.text.contains("mkdir other-dir")
    });
    api.push_text(YURI, YURI, "never mind that");
    std::thread::sleep(Duration::from_millis(2500));
    assert!(!dir.join("ws/other-dir").exists(), "{}", gw.log());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(!config.contains("other-dir"), "{config}");
}

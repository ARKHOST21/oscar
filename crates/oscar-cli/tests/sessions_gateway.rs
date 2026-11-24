//! Session commands in a chat, end to end: the real gateway against the
//! fake Telegram Bot API and a scripted model — a title written after the
//! first reply, `title`, `sessions`, `resume`, `branch`, `rewind`, `save`
//! (the file sent into the chat) and `insights`.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{Proc, fresh_dir, last_user, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::json;
use std::path::Path;
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-xyz";
const YURI: i64 = 5;
const WAIT: Duration = Duration::from_secs(30);

/// Titles a session after the first word of its first message ("Talk
/// about walrus"); echoes everything else.
fn model() -> String {
    scripted(|body| {
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        if system.contains("You name chat sessions") {
            let user = last_user(body);
            let word = user
                .lines()
                .nth(1)
                .and_then(|l| l.split_whitespace().last())
                .unwrap_or("nothing")
                .to_string();
            json!({"content": format!("{{\"title\": \"Talk about {word}\"}}")})
        } else {
            json!({"content": format!("echo: {}", last_user(body))})
        }
    })
}

fn start(api: &FakeBotApi, dir: &Path, model: &str) -> Proc {
    spawn(
        dir,
        model,
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ],
        &["telegram", "serve"],
    )
}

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
fn a_chat_titles_lists_resumes_branches_rewinds_and_saves_its_conversations() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("sessions-gw");
    let gw = start(&api, &dir, &model());

    assert_eq!(
        ask(&api, &gw, "plan a trip with my walrus"),
        "echo: plan a trip with my walrus"
    );
    // The title is written in the background after the first reply.
    let deadline = Instant::now() + WAIT;
    loop {
        let title = ask(&api, &gw, "/title");
        if title.contains("Talk about walrus") {
            break;
        }
        assert!(Instant::now() < deadline, "{title}; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(200));
    }
    assert_eq!(
        ask(&api, &gw, "/title Lisbon trip"),
        "Title set: Lisbon trip"
    );

    // A second conversation, then both listed, newest first.
    assert!(ask(&api, &gw, "/new").contains("new conversation"));
    assert_eq!(ask(&api, &gw, "second talk"), "echo: second talk");
    let list = ask(&api, &gw, "/sessions");
    assert!(list.contains("2. Lisbon trip"), "{list}");
    assert!(list.contains("← current"), "{list}");

    // Back to the first by number; the chat continues there.
    let back = ask(&api, &gw, "/resume 2");
    assert!(
        back.contains("Back in") && back.contains("Lisbon trip"),
        "{back}"
    );
    assert_eq!(ask(&api, &gw, "after resume"), "echo: after resume");

    // A branch carries the conversation so far.
    let branched = ask(&api, &gw, "/branch by train");
    assert!(branched.contains("our 4 messages so far"), "{branched}");
    assert_eq!(
        ask(&api, &gw, "/title"),
        "Title: by train",
        "the branch is the current conversation"
    );
    assert!(
        ask(&api, &gw, "/rewind").contains("Rewound 1 exchange: after resume"),
        "rewind"
    );
    assert_eq!(
        ask(&api, &gw, "/rewind 0"),
        "echo: /rewind 0",
        "not a command"
    );

    // `save` sends the conversation as a Markdown file.
    let saved = ask(&api, &gw, "/save");
    assert!(saved.contains("oscar-by-train-"), "{saved}");
    let file = api
        .files_sent()
        .into_iter()
        .find(|f| f.name.ends_with(".md"))
        .expect("a Markdown file was sent");
    assert_eq!(file.chat, YURI);
    let text = String::from_utf8(file.bytes).unwrap();
    assert!(text.starts_with("# by train"), "{text}");
    assert!(text.contains("plan a trip with my walrus"));
    assert!(!text.contains("after resume"), "rewound");

    // Only this chat's conversations can be resumed from here.
    let refused = ask(&api, &gw, "/resume s-20260101-000000");
    assert!(refused.contains("No session matches"), "{refused}");

    let insights = ask(&api, &gw, "/insights");
    assert!(insights.contains("Last 30 day(s)"), "{insights}");
    assert!(insights.contains("sessions"), "{insights}");

    let help = ask(&api, &gw, "/help");
    for command in [
        "/sessions",
        "/resume",
        "/branch",
        "/rewind",
        "/save",
        "/title",
    ] {
        assert!(help.contains(command), "{command} in {help}");
    }
}

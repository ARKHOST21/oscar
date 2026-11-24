//! The chat tools shared with the terminal chats, in a chat room end to
//! end (the real gateway, the fake Telegram Bot API, a scripted model):
//! `/context`, `/diff`, `/init`, `/plan` (read-only tools) and `/plan go`,
//! `/loop` and `/heartbeat`.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{Proc, fresh_dir, last_user, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-xyz";
const YURI: i64 = 5;
const WAIT: Duration = Duration::from_secs(30);

/// The tools offered with each plan request.
static PLAN_TOOLS: Mutex<Vec<Vec<String>>> = Mutex::new(Vec::new());

fn model() -> String {
    scripted(|body: &Value| {
        let last = last_user(body);
        if last.contains("Plan only") {
            let tools: Vec<String> = body["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
                .collect();
            PLAN_TOOLS.lock().unwrap().push(tools);
            return json!({"content": "1. read the notes\n2. sort them"});
        }
        let first = last.lines().next().unwrap_or("").to_string();
        json!({"content": format!("echo: {first}")})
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
fn chat_rooms_get_context_diff_init_plan_and_loops() {
    let dir = fresh_dir("chat-tools");
    let model = model();
    let api = FakeBotApi::start(TOKEN);
    let gw = start(&api, &dir, &model);

    assert!(ask(&api, &gw, "hello").contains("echo: hello"));
    let context = ask(&api, &gw, "/context");
    assert!(
        context.contains("What fills the context window"),
        "{context}"
    );
    assert!(context.contains("tool definitions"), "{context}");
    assert!(
        !context.contains("/tools disable"),
        "no terminal command offered: {context}"
    );

    let diff = ask(&api, &gw, "/diff");
    assert!(diff.contains("not in a git repository"), "{diff}");

    // `/init` is a turn asking for AGENTS.md (the write would ask first).
    let init = ask(&api, &gw, "/init");
    assert!(init.contains("echo: [/init"), "{init}");

    // A plan: read-only tools, nothing carried out until `/plan go`.
    let plan = ask(&api, &gw, "/plan sort my notes");
    assert!(plan.contains("2. sort them"), "{plan}");
    assert!(plan.contains("/plan go"), "{plan}");
    for tools in PLAN_TOOLS.lock().unwrap().iter() {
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
                "read-only tools only: {tools:?}"
            );
        }
    }
    let go = ask(&api, &gw, "/plan go");
    assert!(go.contains("echo: Carry out the plan"), "{go}");

    // A loop and a heartbeat are set, shown and stopped; a command is
    // never repeated.
    let set = ask(&api, &gw, "/loop 10m check the build");
    assert!(set.contains("Loop set: every 10m"), "{set}");
    assert!(ask(&api, &gw, "/loop").contains("check the build"));
    assert!(ask(&api, &gw, "/loop stop").contains("Loop stopped"));
    let refused = ask(&api, &gw, "/loop 10m /new");
    assert!(refused.contains("not a command"), "{refused}");
    assert!(ask(&api, &gw, "/heartbeat every 30m").contains("Heartbeat set"));
    assert!(ask(&api, &gw, "/heartbeat clear").contains("stopped"));
    let _ = std::fs::remove_dir_all(&dir);
}

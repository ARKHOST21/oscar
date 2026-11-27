//! A command too long for a chat approval prompt on Telegram, through the
//! real binary and a fake Bot API: all of it arrives as a document
//! (`approval-1.txt`) just before the prompt with its buttons, the prompt
//! says it is cut short, and approving runs all of it.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted, spawn};
use fake_bot_api::FakeBotApi;
use serde_json::json;
use std::time::{Duration, Instant};

const TOKEN: &str = "565656:fake-telegram-token-long";
const YURI: i64 = 5;
const WAIT: Duration = Duration::from_secs(40);

fn script() -> String {
    let mut s = String::from("mkdir -p approval-test\n");
    for i in 1..=120 {
        s.push_str(&format!(
            "echo 'line {i} of the approval test' >> approval-test/lines.txt\n"
        ));
    }
    s.push_str("tail -n 1 approval-test/lines.txt");
    s
}

fn long_script_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )}),
            _ if last_user(body).contains("run the approval test") => {
                json!({"tool_calls":[{"index":0, "id": "c1", "function":{"name":"bash",
                    "arguments": json!({"command": script()}).to_string()}}]})
            }
            _ => json!({"content": "ok"}),
        }
    })
}

#[test]
fn a_long_command_on_telegram_comes_whole_as_a_document_before_the_prompt() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("long-approval-telegram");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let mut gw = spawn(
        &dir,
        &long_script_model(),
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("OSCAR_APPROVE", "ask".to_string()),
        ],
        &["telegram", "serve"],
    );
    api.push_text(YURI, YURI, "run the approval test");
    let prompt = api.wait_sent("approval prompt", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("Approval needed for bash") && s.markup.is_some()
    });
    let files = api.files_sent();
    let file = files
        .iter()
        .find(|f| f.name == "approval-1.txt")
        .unwrap_or_else(|| panic!("no document; files: {files:?}\nlog:\n{}", gw.log()));
    assert_eq!(file.method, "sendDocument");
    assert_eq!(String::from_utf8(file.bytes.clone()).unwrap(), script());
    assert!(file.id < prompt.id, "the document comes first");
    let total = script().chars().count();
    assert!(
        prompt.text.contains(&format!(
            "✂️ Cut short: this is the first 1500 of {total} characters (122 lines). All of it is \
             in approval-1.txt, just above."
        )),
        "{}",
        prompt.text
    );
    assert!(!prompt.text.contains("line 120 of"), "{}", prompt.text);

    // Approved with the command: all of it runs.
    api.push_text(YURI, YURI, "/approve");
    let deadline = Instant::now() + WAIT;
    while !api
        .sent()
        .iter()
        .any(|s| s.text.contains("line 120 of the approval test"))
    {
        assert!(Instant::now() < deadline, "no answer; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(100));
    }
    let written = std::fs::read_to_string(dir.join("ws/approval-test/lines.txt")).unwrap();
    assert_eq!(written.lines().count(), 120);
    gw.stop();
    let _ = std::fs::remove_dir_all(&*dir);
}

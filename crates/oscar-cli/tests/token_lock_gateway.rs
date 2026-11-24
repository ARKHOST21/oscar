//! Two gateways (two profiles) with the same bot token: the second refuses
//! the platform and says which gateway has the token; the token itself is
//! never written anywhere.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{echo_model, fresh_dir, spawn};
use fake_bot_api::FakeBotApi;
use std::time::{Duration, Instant};

const TOKEN: &str = "515151:fake-token-shared-by-two-profiles";

#[test]
fn a_second_gateway_with_the_same_token_refuses_it() {
    let api = FakeBotApi::start(TOKEN);
    let model = echo_model();
    let locks = oscar_testkit::TempDir::new("token-locks");
    let first_dir = fresh_dir("token-first");
    let second_dir = fresh_dir("token-second");
    let env = vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", "5".to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        // Both profiles share the user's lock folder.
        ("OSCAR_LOCK_DIR", locks.path().display().to_string()),
    ];
    let first = spawn(first_dir.path(), &model, &env, &["telegram", "serve"]);
    // The first one polls.
    let deadline = Instant::now() + Duration::from_secs(30);
    while api.calls("getUpdates").is_empty() {
        assert!(Instant::now() < deadline, "no polling: {}", first.log());
        std::thread::sleep(Duration::from_millis(50));
    }

    let mut second = spawn(second_dir.path(), &model, &env, &["telegram", "serve"]);
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        if let Some(status) = second.child.try_wait().unwrap() {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "the second gateway kept running: {}",
            second.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(!status.success());
    let log = second.log();
    assert!(log.contains("already in use"), "{log}");
    assert!(
        log.contains(&first_dir.path().join("home").display().to_string()),
        "names the gateway that has it: {log}"
    );
    // The token is in no log and no lock file.
    assert!(!log.contains("fake-token-shared"), "{log}");
    assert!(!first.log().contains("fake-token-shared"));
    for entry in std::fs::read_dir(locks.path()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(name.starts_with("telegram-"), "{name}");
        assert!(!name.contains("515151"), "{name}");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("fake-token-shared"), "{text}");
    }
    // The first one is still up.
    let mut first = first;
    assert!(first.child.try_wait().unwrap().is_none(), "{}", first.log());
    first.stop();
}

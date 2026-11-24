//! Setting up a chat bot: who the owner is from the first message
//! (`oscar telegram owner`, `oscar discord owner`), and whether Discord's
//! Message Content intent is on (`oscar discord probe`).

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

#[path = "../../oscar-discord/tests/fake_discord/mod.rs"]
mod fake_discord;

mod chat_support;

use chat_support::{fresh_dir, run, spawn};
use std::time::{Duration, Instant};

#[test]
fn the_first_private_message_names_the_telegram_owner() {
    let token = "464646:fake-telegram-owner";
    let api = fake_bot_api::FakeBotApi::start(token);
    let dir = fresh_dir("setup-tg-owner");
    // Group chatter first: only a private chat counts.
    api.push_text(-100, 9, "hello group");
    api.push_text(77, 77, "hi, it's me");
    let env = [
        ("TELEGRAM_BOT_TOKEN", token.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
    ];
    let (ok, out, err) = run(&dir, &env, &["telegram", "owner", "--wait", "10", "--add"]);
    assert!(ok, "{out}\n{err}");
    assert!(
        out.contains("first message from user77 (@user77) (id 77)"),
        "{out}"
    );
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(
        config.contains("telegram_allowed_users = \"77\""),
        "{config}"
    );
    assert!(
        api.confirmed() > 0,
        "the message was taken, not left for the gateway"
    );
    assert!(!out.contains(token) && !err.contains(token));
}

#[test]
fn discord_probe_says_whether_message_content_is_on() {
    let token = "MTQ3.fake.discord-setup";
    let fake = fake_discord::FakeDiscord::start(token);
    let dir = fresh_dir("setup-dc-probe");
    let env = [
        ("DISCORD_BOT_TOKEN", token.to_string()),
        ("DISCORD_API_URL", fake.api.clone()),
    ];
    let (ok, out, err) = run(&dir, &env, &["discord", "probe"]);
    assert!(ok, "{out}\n{err}");
    assert!(out.contains("OFF in the developer portal"), "{out}");
    // Create Public Threads is part of the invite (a thread per mention).
    assert!(
        out.contains("permissions=") && out.contains("client_id=900"),
        "{out}"
    );
    fake.set_app_flags(1 << 19);
    let (ok, out, _) = run(&dir, &env, &["discord", "probe"]);
    assert!(ok);
    assert!(out.contains("on in the developer portal"), "{out}");
}

#[test]
fn the_first_direct_message_names_the_discord_owner() {
    let token = "MTQ4.fake.discord-owner";
    let fake = fake_discord::FakeDiscord::start(token);
    let dir = fresh_dir("setup-dc-owner");
    let mut owner = spawn(
        &dir,
        "http://127.0.0.1:9",
        &[
            ("DISCORD_BOT_TOKEN", token.to_string()),
            ("DISCORD_API_URL", fake.api.clone()),
            ("DISCORD_GATEWAY_URL", fake.gateway.clone()),
        ],
        &["discord", "owner", "--wait", "20", "--add"],
    );
    fake.wait_until(
        "the gateway session",
        Duration::from_secs(20),
        &|| owner.log(),
        |f| !f.identifies().is_empty(),
    );
    std::thread::sleep(Duration::from_millis(300));
    fake.message("7001", "chan-1", Some("30"), "55", "server chatter");
    fake.message("7002", "dm-88", None, "88", "hello bot");
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = owner.child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "still waiting:\n{}", owner.log());
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "{}", owner.log());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(
        config.contains("discord_allowed_users = \"88\""),
        "{config}"
    );
}

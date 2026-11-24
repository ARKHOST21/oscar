//! `oscar gateway serve` with hooks and a boot prompt, against the fake Bot
//! API and a scripted model: the boot prompt runs once as an unattended
//! turn and its result reaches the home channel; `gateway_start`,
//! `message_received` and `message_sent` hooks are told (in the background).

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{echo_model, fresh_dir, spawn};
use fake_bot_api::FakeBotApi;
use serde_json::Value;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(40);
const TG_TOKEN: &str = "424242:fake-telegram-token-boot";
const YURI: i64 = 5;

fn until<T>(what: &str, log: &dyn Fn() -> String, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn the_boot_prompt_reaches_the_home_channel_and_gateway_hooks_are_told() {
    let api = FakeBotApi::start(TG_TOKEN);
    let dir = fresh_dir("boot-hooks");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("BOOT.md"), "Say good morning to the team.\n").unwrap();
    let events = dir.join("events.jsonl");
    let record = format!("cat >> {0}; echo >> {0}", events.display());
    std::fs::write(
        home.join("config.toml"),
        format!(
            "boot_prompt = \"BOOT.md\"\ntelegram_home_channel = \"{YURI}\"\n\
             [[hooks]]\nevent = \"gateway_start\"\ncommand = \"{record}\"\n\
             [[hooks]]\nevent = \"message_received\"\ncommand = \"{record}\"\n\
             [[hooks]]\nevent = \"message_sent\"\ncommand = \"{record}\"\n"
        ),
    )
    .unwrap();
    let env = vec![
        ("TELEGRAM_BOT_TOKEN", TG_TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ];
    let gw = spawn(&dir, &echo_model(), &env, &["gateway", "serve"]);
    let log = || gw.log();

    // The boot prompt's result, in the home channel.
    let boot = until("boot message", &log, || {
        api.sent_to(YURI)
            .into_iter()
            .map(|s| s.text)
            .find(|t| t.contains("boot:"))
    });
    // (The scripted model answers a prompt mentioning "long" at length;
    // the boot prompt's own words say nobody reads along.)
    assert!(boot.starts_with("🔔 boot:"), "{boot}");
    until("the delivery logged", &log, || {
        log().contains("boot prompt: delivered").then_some(())
    });

    // A message in and the reply out.
    api.push_text(YURI, YURI, "hello hooks");
    until("reply", &log, || {
        api.sent_to(YURI)
            .into_iter()
            .map(|s| s.text)
            .find(|t| t == "echo: hello hooks")
    });
    let seen = until("hook events", &log, || {
        let text = std::fs::read_to_string(&events).unwrap_or_default();
        let parsed: Vec<Value> = text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect();
        let has = |e: &str| parsed.iter().any(|v| v["event"] == e);
        (has("gateway_start") && has("message_received") && has("message_sent")).then_some(parsed)
    });
    let start = seen.iter().find(|v| v["event"] == "gateway_start").unwrap();
    assert_eq!(start["platforms"][0], "telegram");
    let received = seen
        .iter()
        .find(|v| v["event"] == "message_received" && v["text"] == "hello hooks")
        .expect("the message was told");
    assert_eq!(received["platform"], "telegram");
    assert_eq!(received["user"], YURI.to_string());
    assert!(
        seen.iter()
            .any(|v| v["event"] == "message_sent" && v["text"] == "echo: hello hooks")
    );
    assert!(!std::fs::read_to_string(&events).unwrap().contains(TG_TOKEN));

    // A second start soon after does not run the boot prompt again.
    drop(gw);
    let before = api
        .sent_to(YURI)
        .iter()
        .filter(|s| s.text.contains("boot:"))
        .count();
    let gw = spawn(&dir, &echo_model(), &env, &["gateway", "serve"]);
    until("second start", &|| gw.log(), || {
        gw.log()
            .contains("ran less than 10 minutes ago")
            .then_some(())
    });
    std::thread::sleep(Duration::from_millis(500));
    let after = api
        .sent_to(YURI)
        .iter()
        .filter(|s| s.text.contains("boot:"))
        .count();
    assert_eq!(before, after);
}

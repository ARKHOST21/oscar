//! `oscar gateway serve`: every configured platform in one process, against
//! the fake homeserver, the fake Bot API, the fake Discord and a scripted
//! model. A platform that fails is restarted while the others keep
//! answering.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

#[path = "../../oscar-discord/tests/fake_discord/mod.rs"]
mod fake_discord;

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{Proc, echo_model, fresh_dir, spawn};
use fake_bot_api::FakeBotApi;
use fake_discord::FakeDiscord;
use fake_homeserver::FakeHomeserver;
use serde_json::json;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);
const TG_TOKEN: &str = "424242:fake-telegram-token-all";
const DC_TOKEN: &str = "MTk4NjIy.fake.discord-token-all";
const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI_MX: &str = "@yuri:test";
const YURI_TG: i64 = 5;
const YURI_DC: &str = "5";

fn until<T>(what: &str, gw: &Proc, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn telegram_env(api: &FakeBotApi) -> Vec<(&'static str, String)> {
    vec![
        ("TELEGRAM_BOT_TOKEN", TG_TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI_TG.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ]
}

fn discord_env(fake: &FakeDiscord) -> Vec<(&'static str, String)> {
    vec![
        ("DISCORD_BOT_TOKEN", DC_TOKEN.to_string()),
        ("DISCORD_API_URL", fake.api.clone()),
        ("DISCORD_ALLOWED_USERS", YURI_DC.to_string()),
    ]
}

fn ask_telegram(api: &FakeBotApi, gw: &Proc, text: &str) -> String {
    let replies = || -> Vec<String> {
        api.sent_to(YURI_TG)
            .into_iter()
            .filter(|s| !s.silent)
            .map(|s| s.text)
            .collect()
    };
    let before = replies().len();
    api.push_text(YURI_TG, YURI_TG, text);
    until("telegram reply", gw, || replies().get(before).cloned())
}

fn ask_discord(fake: &FakeDiscord, gw: &Proc, id: &str, text: &str) -> String {
    let replies = || -> Vec<String> {
        fake.posted_in("dm-5")
            .into_iter()
            .filter(|p| p.flags & (1 << 12) == 0)
            .map(|p| p.content)
            .collect()
    };
    let before = replies().len();
    fake.message(id, "dm-5", None, YURI_DC, text);
    until("discord reply", gw, || replies().get(before).cloned())
}

fn ask_matrix(hs: &FakeHomeserver, gw: &Proc, text: &str) -> String {
    let replies = || -> Vec<String> {
        hs.timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["content"]["msgtype"] == "m.text")
            .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
            .collect()
    };
    let before = replies().len();
    hs.inject(
        ROOM,
        YURI_MX,
        "m.room.message",
        json!({"msgtype": "m.text", "body": text}),
    );
    until("matrix reply", gw, || replies().get(before).cloned())
}

#[test]
fn one_process_serves_matrix_telegram_and_discord() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI_MX], false);
    let api = FakeBotApi::start(TG_TOKEN);
    let fake = FakeDiscord::start(DC_TOKEN);
    let dir = fresh_dir("all-three");
    let mut env = vec![
        ("MATRIX_HOMESERVER", hs.url.clone()),
        ("MATRIX_ACCESS_TOKEN", hs.login(OSCAR, "OSCARDEV")),
        ("MATRIX_ALLOWED_USERS", YURI_MX.to_string()),
    ];
    env.extend(telegram_env(&api));
    env.extend(discord_env(&fake));
    let gw = spawn(&dir, &echo_model(), &env, &["gateway", "serve"]);
    fake.wait_until("discord session", WAIT, &|| gw.log(), |f| {
        !f.identifies().is_empty()
    });

    assert_eq!(ask_matrix(&hs, &gw, "hello matrix"), "echo: hello matrix");
    assert_eq!(
        ask_telegram(&api, &gw, "hello telegram"),
        "echo: hello telegram"
    );
    assert_eq!(
        ask_discord(&fake, &gw, "9001", "hello discord"),
        "echo: hello discord"
    );
    // One store, a conversation per chat, named by platform.
    let status = ask_telegram(&api, &gw, "/status");
    assert!(status.contains("Conversation: telegram-"), "{status}");
    let status = ask_discord(&fake, &gw, "9002", "!status");
    assert!(status.contains("Conversation: discord-"), "{status}");
    let status = ask_matrix(&hs, &gw, "!status");
    assert!(status.contains("Conversation: matrix-"), "{status}");
    let log = gw.log();
    assert!(log.contains("serving matrix, telegram, discord"), "{log}");
    for secret in [TG_TOKEN, DC_TOKEN] {
        assert!(!log.contains(secret), "a token was logged");
    }
}

#[test]
fn a_failing_platform_is_restarted_and_the_others_keep_answering() {
    let api = FakeBotApi::start(TG_TOKEN);
    let fake = FakeDiscord::start(DC_TOKEN);
    // Discord refuses the Message Content intent: the session ends with a
    // fatal close code after it started.
    fake.refuse_message_content();
    let dir = fresh_dir("all-failing");
    let mut env = vec![
        // Nothing listens there: Matrix cannot start.
        ("MATRIX_HOMESERVER", "http://127.0.0.1:1".to_string()),
        ("MATRIX_ACCESS_TOKEN", "unused-token".to_string()),
        ("MATRIX_ALLOWED_USERS", YURI_MX.to_string()),
    ];
    env.extend(telegram_env(&api));
    env.extend(discord_env(&fake));
    let gw = spawn(&dir, &echo_model(), &env, &["gateway", "serve"]);

    assert_eq!(ask_telegram(&api, &gw, "still here?"), "echo: still here?");
    until("matrix restart", &gw, || {
        let log = gw.log();
        (log.contains("matrix: stopped:") && log.contains("matrix: starting again in"))
            .then_some(())
    });
    until("discord restart", &gw, || {
        let log = gw.log();
        (log.contains("discord: stopped:") && log.contains("discord: starting again in"))
            .then_some(())
    });
    // The process is still up and Telegram still answers.
    assert_eq!(ask_telegram(&api, &gw, "and now?"), "echo: and now?");
    assert!(!gw.log().contains("unused-token"));
}

/// No chat platform: the gateway says what to set and stays up for the
/// scheduled jobs (a job made from a terminal runs), until it is stopped.
#[test]
fn nothing_configured_says_what_to_set_and_runs_the_jobs() {
    let dir = fresh_dir("all-none");
    let env = [
        ("OSCAR_CRON_POLL", "1".to_string()),
        ("OSCAR_UNATTENDED_APPROVE", "auto".to_string()),
    ];
    let mut gw = spawn(&dir, &echo_model(), &env, &["gateway", "serve"]);
    until("the scheduler", &gw, || {
        let log = gw.log();
        (log.contains("running scheduled jobs only") && log.contains("cron: scheduler on"))
            .then_some(())
    });
    let log = gw.log();
    assert!(
        log.contains("no chat platform is configured")
            && log.contains("TELEGRAM_BOT_TOKEN")
            && log.contains("MATRIX_HOMESERVER"),
        "{log}"
    );
    assert!(gw.child.try_wait().unwrap().is_none(), "it stopped:\n{log}");

    // A script job made from a terminal: the gateway's scheduler runs it.
    let (ok, out, err) = chat_support::run(
        &dir,
        &env,
        &[
            "cron",
            "add",
            "2h",
            "--script",
            "echo ran-by-the-scheduler",
            "--name",
            "Probe",
        ],
    );
    assert!(ok, "{out}\n{err}");
    let (ok, out, err) = chat_support::run(&dir, &env, &["cron", "run", "Probe"]);
    assert!(ok && out.contains("due now"), "{out}\n{err}");
    until("the job's run", &gw, || {
        let (_, out, _) = chat_support::run(&dir, &env, &["cron", "runs"]);
        out.contains(" ok ").then_some(())
    });

    // Stopped like any gateway.
    let pid = gw.child.id().to_string();
    assert!(
        std::process::Command::new("kill")
            .args(["-TERM", &pid])
            .status()
            .unwrap()
            .success()
    );
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while gw.child.try_wait().unwrap().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "still running:\n{}",
            gw.log()
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(gw.log().contains("oscar gateway: stopped"), "{}", gw.log());
    gw.stop();
}

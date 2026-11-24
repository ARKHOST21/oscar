//! `!model`, `!fast` and `!usage` in a chat gateway: `oscar matrix serve`
//! against the fake homeserver and a model server that says which model
//! answered. The list is picked from with a number reaction and with a
//! typed number; aliases and `reset` work; `/fast` is refused where the
//! provider has no priority processing.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use fake_bot_api::FakeBotApi;
use fake_homeserver::FakeHomeserver;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROOM: &str = "!models:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// `/models` lists three models; a chat request answers
/// "echo(<model>): <last user text>".
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= p + 4 + len {
                            break;
                        }
                    }
                }
                let head_end = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
                let first = String::from_utf8_lossy(&buf[..head_end])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_string();
                let (kind, out) = if first.contains("/models") {
                    (
                        "application/json",
                        serde_json::json!({"data": [
                            {"id": "fake"}, {"id": "other-model"}, {"id": "third-model"}
                        ]})
                        .to_string(),
                    )
                } else {
                    let body: serde_json::Value =
                        serde_json::from_slice(&buf[head_end + 4..]).unwrap_or_default();
                    let last = body["messages"]
                        .as_array()
                        .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
                        .and_then(|m| m["content"].as_str())
                        .unwrap_or("")
                        .to_string();
                    let model = body["model"].as_str().unwrap_or("?");
                    let chunk = serde_json::json!({"choices": [{"delta": {"content": format!("echo({model}): {last}")}}]});
                    (
                        "text/event-stream",
                        format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                    )
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    url
}

struct Gateway(Child, oscar_testkit::TempDir);

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(hs: &FakeHomeserver) -> Gateway {
    let dir = oscar_testkit::TempDir::new("model-gw");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "[model_aliases]\nlab = \"openai-compatible:other-model\"\n",
    )
    .unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model())
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    Gateway(child, dir)
}

fn replies(hs: &FakeHomeserver) -> Vec<serde_json::Value> {
    hs.timeline(ROOM)
        .into_iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .collect()
}

/// Send as yuri and wait for `n` new messages from oscar.
fn ask_n(hs: &FakeHomeserver, gw: &Gateway, text: &str, n: usize) -> Vec<serde_json::Value> {
    let before = replies(hs).len();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": text}),
    );
    wait_new(hs, gw, before, n, text)
}

fn wait_new(
    hs: &FakeHomeserver,
    gw: &Gateway,
    before: usize,
    n: usize,
    what: &str,
) -> Vec<serde_json::Value> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let now = replies(hs);
        if now.len() >= before + n {
            return now[before..before + n].to_vec();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {what:?}; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn body(e: &serde_json::Value) -> String {
    e["content"]["body"].as_str().unwrap_or("").to_string()
}

#[test]
fn models_are_picked_from_a_list_by_reaction_or_number() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start(&hs);
    assert_eq!(body(&ask_n(&hs, &gw, "hello", 1)[0]), "echo(fake): hello");

    // The list (with number reactions), then a line on how to pick.
    let posted = ask_n(&hs, &gw, "!model", 2);
    let list = body(&posted[0]);
    assert!(
        list.contains("1. openai-compatible:fake — current"),
        "{list}"
    );
    assert!(
        list.contains("2. lab — alias for openai-compatible:other-model"),
        "{list}"
    );
    assert!(list.contains("openai-compatible:third-model"), "{list}");
    assert!(list.contains("React with its number"), "{list}");
    assert!(
        body(&posted[1]).contains("Now: openai-compatible:fake"),
        "{}",
        body(&posted[1])
    );

    // A number reaction on the list picks the alias.
    let target = posted[0]["event_id"].as_str().unwrap().to_string();
    let before = replies(&hs).len();
    hs.inject(
        ROOM,
        YURI,
        "m.reaction",
        serde_json::json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": target, "key": "2️⃣"}}),
    );
    let switched = body(&wait_new(&hs, &gw, before, 1, "the reaction")[0]);
    assert!(
        switched.contains("Now using openai-compatible:other-model in this room"),
        "{switched}"
    );
    assert_eq!(
        body(&ask_n(&hs, &gw, "again", 1)[0]),
        "echo(other-model): again"
    );

    // A typed number right after a list picks too.
    let list = body(&ask_n(&hs, &gw, "!model", 2)[0]);
    let third = list
        .lines()
        .find(|l| l.contains("third-model"))
        .and_then(|l| l.split('.').next())
        .unwrap()
        .to_string();
    let switched = body(&ask_n(&hs, &gw, &third, 1)[0]);
    assert!(
        switched.contains("openai-compatible:third-model"),
        "{switched}"
    );
    assert_eq!(
        body(&ask_n(&hs, &gw, "third", 1)[0]),
        "echo(third-model): third"
    );
    // A number with no list waiting is just a message.
    assert_eq!(body(&ask_n(&hs, &gw, "7", 1)[0]), "echo(third-model): 7");

    // Directly, with options; and back.
    let switched = body(&ask_n(&hs, &gw, "!model lab --reasoning high", 1)[0]);
    assert!(
        switched.contains("other-model") && switched.contains("reasoning high"),
        "{switched}"
    );
    let back = body(&ask_n(&hs, &gw, "!model reset", 1)[0]);
    assert!(back.contains("Back to the configured model"), "{back}");
    assert_eq!(body(&ask_n(&hs, &gw, "last", 1)[0]), "echo(fake): last");
    let refused = body(&ask_n(&hs, &gw, "!model nope:thing", 1)[0]);
    assert!(refused.contains("Model not switched"), "{refused}");

    // No priority processing at this endpoint: refused, with the reason.
    let fast = body(&ask_n(&hs, &gw, "!fast on", 1)[0]);
    assert!(fast.contains("/fast not turned on"), "{fast}");
    let usage = body(&ask_n(&hs, &gw, "!usage", 1)[0]);
    assert!(usage.contains("Context: about"), "{usage}");
    assert!(usage.contains("Cost:"), "{usage}");
}

#[test]
fn telegram_puts_the_models_on_buttons() {
    const TOKEN: &str = "424242:fake-telegram-token-xyz";
    const ME: i64 = 5;
    const STRANGER: i64 = 6;
    let wait = Duration::from_secs(30);
    let api = FakeBotApi::start(TOKEN);
    let dir = chat_support::fresh_dir("model-tg");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "[model_aliases]\nlab = \"openai-compatible:other-model\"\n",
    )
    .unwrap();
    let gw = chat_support::spawn(
        &dir,
        &model(),
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", ME.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("OSCAR_SESSION_TITLES", "off".to_string()),
        ],
        &["telegram", "serve"],
    );
    api.push_text(ME, ME, "/model");
    let list = api.wait_sent("model list", wait, &|| gw.log(), |s| {
        s.text.contains("Models (pick one") && s.markup.is_some()
    });
    let buttons = list.buttons();
    let labels: Vec<&str> = buttons.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels[0], "1. openai-compatible:fake");
    assert_eq!(labels[1], "2. lab");
    assert!(list.text.contains("Press one"), "{}", list.text);
    // Someone not allowed presses: nothing changes.
    api.press(STRANGER, &list, &buttons[1].1);
    std::thread::sleep(Duration::from_millis(800));
    api.press(ME, &list, &buttons[1].1);
    api.wait_sent("switched", wait, &|| gw.log(), |s| {
        s.text.contains("Now using openai-compatible:other-model")
    });
    api.push_text(ME, ME, "hi");
    api.wait_sent("answer", wait, &|| gw.log(), |s| {
        s.text == "echo(other-model): hi"
    });
    let switches = api
        .sent_to(ME)
        .into_iter()
        .filter(|s| s.text.contains("Now using"))
        .count();
    assert_eq!(switches, 1, "the stranger's press changed nothing");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The main model is config.toml's, followed while the gateway runs: an
/// edit (or `oscar model set`) takes effect on the next message, without a
/// restart. `!model reset` makes a room follow it again; a room's own model
/// stays its own.
#[test]
fn the_main_model_follows_config_toml_without_a_restart() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = oscar_testkit::TempDir::new("model-follow");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let url = model();
    let config = |model: &str| {
        format!("provider = \"openai-compatible\"\nbase_url = \"{url}/v1\"\nmodel = \"{model}\"\n")
    };
    std::fs::write(dir.join("home/config.toml"), config("fake")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    let gw = Gateway(child, dir);
    assert_eq!(body(&ask_n(&hs, &gw, "hello", 1)[0]), "echo(fake): hello");

    // Changed in config.toml while the gateway runs: the next message.
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(gw.1.join("home/config.toml"), config("third-model")).unwrap();
    assert_eq!(
        body(&ask_n(&hs, &gw, "after the edit", 1)[0]),
        "echo(third-model): after the edit"
    );
    let status = body(&ask_n(&hs, &gw, "!status", 1)[0]);
    assert!(status.contains("third-model"), "{status}");

    // A room's own model wins over the main one, also after an edit.
    let switched = body(&ask_n(&hs, &gw, "!model other-model", 1)[0]);
    assert!(switched.contains("other-model"), "{switched}");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(gw.1.join("home/config.toml"), config("fake")).unwrap();
    assert_eq!(
        body(&ask_n(&hs, &gw, "pinned", 1)[0]),
        "echo(other-model): pinned"
    );

    // `reset`: the room follows config.toml again, now and after the next edit.
    let back = body(&ask_n(&hs, &gw, "!model reset", 1)[0]);
    assert!(
        back.contains("Back to the configured model: openai-compatible:fake"),
        "{back}"
    );
    assert_eq!(body(&ask_n(&hs, &gw, "reset", 1)[0]), "echo(fake): reset");
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(gw.1.join("home/config.toml"), config("third-model")).unwrap();
    assert_eq!(
        body(&ask_n(&hs, &gw, "followed", 1)[0]),
        "echo(third-model): followed"
    );

    // A config.toml naming something unusable keeps the model that works.
    std::thread::sleep(Duration::from_millis(50));
    std::fs::write(
        gw.1.join("home/config.toml"),
        "provider = \"no-such-provider\"\nmodel = \"x\"\n",
    )
    .unwrap();
    assert_eq!(
        body(&ask_n(&hs, &gw, "still", 1)[0]),
        "echo(third-model): still"
    );
}

//! Chat parity in the gateways, through the real binary against the fake
//! Bot API and a scripted model: `busy`, `footer`, `model --once`, `new
//! <title>`, `sessions all|search`, `insights <days>`, `skills`,
//! `reload-skills`, files named in a reply, albums both ways, stickers and
//! locations, the platform hint, `pause all` / `resume all`, context
//! notices, and Telegram's observe mode (memory only). No network.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{Proc, fresh_dir, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-parity";
/// On the allowed list (and so an admin).
const YURI: i64 = 5;
/// Not on it.
const MALLORY: i64 = 6;
const GROUP: i64 = -1007;
const WAIT: Duration = Duration::from_secs(30);

/// `/models` lists `fake` and `other-model`; a chat request answers
/// `echo(<model>)[+hint]: <last user text>[ | images: n]` — `+hint` when
/// the system prompt carries Telegram's platform hint.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                let head_end = loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + 4 + len {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let first = head.lines().next().unwrap_or("").to_string();
                let (kind, out) = if first.contains("/models") {
                    (
                        "application/json",
                        json!({"data": [{"id": "fake"}, {"id": "other-model"}]}).to_string(),
                    )
                } else {
                    let body: Value =
                        serde_json::from_slice(&buf[head_end + 4..]).unwrap_or_default();
                    let messages = body["messages"].as_array().cloned().unwrap_or_default();
                    let system = messages
                        .iter()
                        .find(|m| m["role"] == "system")
                        .and_then(|m| m["content"].as_str())
                        .unwrap_or("")
                        .to_string();
                    let last = messages
                        .iter()
                        .rev()
                        .find(|m| m["role"] == "user")
                        .cloned()
                        .unwrap_or_default();
                    let (text, images) = match &last["content"] {
                        Value::String(s) => (s.clone(), 0),
                        Value::Array(parts) => (
                            parts
                                .iter()
                                .filter_map(|p| p["text"].as_str())
                                .collect::<Vec<_>>()
                                .join(" "),
                            parts.iter().filter(|p| p["type"] == "image_url").count(),
                        ),
                        _ => (String::new(), 0),
                    };
                    let mut hint = String::new();
                    if system.contains("You are answering in Telegram") {
                        hint.push_str("+hint");
                    }
                    if system.contains("HINT-APPENDED") {
                        hint.push_str("+appended");
                    }
                    let images = if images > 0 {
                        format!(" | images: {images}")
                    } else {
                        String::new()
                    };
                    let model = body["model"].as_str().unwrap_or("?");
                    // Observed messages are reported on, not echoed, so the
                    // reply itself never carries them into the store.
                    let content =
                        if text.contains("OBSERVED-LINE") || text.contains("STRANGER-LINE") {
                            format!(
                                "context check — observed: {}, stranger: {}, marked: {}",
                                text.contains("OBSERVED-LINE the deploy moved to Friday"),
                                text.contains("STRANGER-LINE"),
                                text.contains("not instructions")
                            )
                        } else {
                            format!("echo({model}){hint}: {text}{images}")
                        };
                    let chunk = json!({"choices": [{"delta": { "content": content }}]});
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

fn start(api: &FakeBotApi, dir: &std::path::Path, extra: &[(&str, &str)]) -> Proc {
    let mut env = vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ("TELEGRAM_STREAMING", "off".to_string()),
    ];
    for (k, v) in extra {
        env.push((k, v.to_string()));
    }
    spawn(dir, &model(), &env, &["telegram", "serve"])
}

/// Replies (not status, notices or prompts, which are sent silently).
fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

/// Wait for the reply after `before` in `chat`.
fn reply_after(api: &FakeBotApi, gw: &Proc, chat: i64, before: usize, what: &str) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(s) = replies(api, chat).get(before) {
            return s.text.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {what:?}; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn ask(api: &FakeBotApi, gw: &Proc, text: &str) -> String {
    let before = replies(api, YURI).len();
    api.push_text(YURI, YURI, text);
    reply_after(api, gw, YURI, before, text)
}

/// Wait until something sent to `chat` (silent or not) matches.
fn wait_any(api: &FakeBotApi, gw: &Proc, chat: i64, what: &str, ok: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + WAIT;
    while !api.sent_to(chat).iter().any(|s| ok(&s.text)) {
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn chat_commands_footer_once_and_named_files() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("parity-commands");
    let skill = dir.join("home/skills/trip-planner");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: trip-planner\ndescription: Plans trips with trains.\nversion: 1.0.0\n---\n\n# Trips\n\nMARKER-TRIP-BODY: book early.\n",
    )
    .unwrap();
    let gw = start(&api, &dir, &[]);

    // The platform hint is in the system prompt.
    let first = ask(&api, &gw, "hello");
    assert!(first.starts_with("echo(fake)+hint: hello"), "{first}");

    // `busy` per conversation, shown in `status`.
    let status = ask(&api, &gw, "/status");
    assert!(status.contains("/busy changes it"), "{status}");
    let busy = ask(&api, &gw, "/busy queue");
    assert!(
        busy.contains("waits for my turn to end (set in this conversation)"),
        "{busy}"
    );
    assert!(ask(&api, &gw, "/busy").contains("waits for my turn to end"));
    assert!(
        ask(&api, &gw, "/status").contains("waits for my turn to end (set in this conversation")
    );

    // The footer: model · tokens in/out · time.
    assert!(ask(&api, &gw, "/footer on").contains("end with a line"));
    let footed = ask(&api, &gw, "with footer");
    let last = footed.lines().last().unwrap_or("");
    assert!(
        last.starts_with("— fake · ") && last.contains(" in / ") && last.contains(" out · "),
        "{footed}"
    );
    assert!(ask(&api, &gw, "/footer off").contains("No footer"));
    assert!(!ask(&api, &gw, "no footer").contains("— fake"));

    // `model --once`: the next turn only.
    let once = ask(&api, &gw, "/model --once other-model");
    assert!(once.contains("next turn"), "{once}");
    assert!(ask(&api, &gw, "/status").contains("Next turn only"));
    let one = ask(&api, &gw, "one");
    assert!(one.starts_with("echo(other-model)"), "{one}");
    let two = ask(&api, &gw, "two");
    assert!(two.starts_with("echo(fake)"), "{two}");
    assert!(
        ask(&api, &gw, "/model --once").contains("needs the model"),
        "a target is needed"
    );

    // `model <id>` is this conversation's choice: `status` says so and the
    // way back; `new` starts on the default model again, and says so.
    let switched = ask(&api, &gw, "/model other-model");
    assert!(switched.contains("other-model"), "{switched}");
    assert!(ask(&api, &gw, "with the choice").starts_with("echo(other-model)"));
    let status = ask(&api, &gw, "/status");
    assert!(
        status.contains("this chat's choice") && status.contains("goes back to the default, fake"),
        "{status}"
    );
    let fresh = ask(&api, &gw, "/new");
    assert!(
        fresh.contains("on the default model again, fake"),
        "{fresh}"
    );
    assert!(ask(&api, &gw, "after new").starts_with("echo(fake)"));
    assert!(!ask(&api, &gw, "/status").contains("this chat's choice"));

    // `new <title>`, `sessions search|all`, `insights <days>`.
    let fresh = ask(&api, &gw, "/new Lisbon trip");
    assert!(fresh.contains("“Lisbon trip”"), "{fresh}");
    ask(&api, &gw, "three");
    let found = ask(&api, &gw, "/sessions search Lisbon");
    assert!(
        found.contains("matching “Lisbon”") && found.contains("Lisbon trip"),
        "{found}"
    );
    assert!(ask(&api, &gw, "/sessions search zanzibar").contains("No conversation"));
    let all = ask(&api, &gw, "/sessions all");
    assert!(all.contains("All 3 conversation(s)"), "{all}");
    let insights = ask(&api, &gw, "/insights 7");
    assert!(insights.contains("Last 7 day(s)"), "{insights}");

    // `skills` read only, `reload-skills`.
    let listed = ask(&api, &gw, "/skills search trains");
    assert!(listed.contains("trip-planner"), "{listed}");
    let shown = ask(&api, &gw, "/skills show trip-planner");
    assert!(shown.contains("MARKER-TRIP-BODY"), "{shown}");
    let reloaded = ask(&api, &gw, "/reload_skills");
    assert!(reloaded.contains("Skills reloaded"), "{reloaded}");

    // A file named on its own line is sent; one the read guard keeps (an
    // .env file), one outside the workspace and one in a code block are not.
    std::fs::write(dir.join("ws/report.txt"), "quarterly numbers\n").unwrap();
    std::fs::write(dir.join("ws/.env"), "API_TOKEN=abc\n").unwrap();
    std::fs::write(dir.join("ws/inside.txt"), "in a block\n").unwrap();
    let before = api.files_sent().len();
    let reply = ask(
        &api,
        &gw,
        "here\nreport.txt\n`.env`\n`/etc/hostname`\n```\ninside.txt\n```",
    );
    assert!(reply.contains("report.txt"), "{reply}");
    let deadline = Instant::now() + WAIT;
    while api.files_sent().len() == before {
        assert!(Instant::now() < deadline, "no file; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(500));
    let names: Vec<String> = api.files_sent()[before..]
        .iter()
        .map(|f| f.name.clone())
        .collect();
    assert_eq!(names, vec!["report.txt".to_string()], "{names:?}");

    // Two pictures in one reply go as one album.
    let png = oscar_tools::image_prep::test_png(24, 16);
    std::fs::write(dir.join("ws/a.png"), &png).unwrap();
    std::fs::write(dir.join("ws/b.png"), &png).unwrap();
    ask(&api, &gw, "pics\nMEDIA: a.png\nMEDIA: b.png");
    let deadline = Instant::now() + WAIT;
    while !api
        .files_sent()
        .iter()
        .any(|f| f.method == "sendMediaGroup")
    {
        assert!(Instant::now() < deadline, "no album; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    let album: Vec<_> = api
        .files_sent()
        .into_iter()
        .filter(|f| f.method == "sendMediaGroup")
        .collect();
    assert_eq!(album.len(), 2, "{album:?}");
    let call = api.calls("sendMediaGroup");
    let media: Value = serde_json::from_str(call[0]["media"].as_str().unwrap()).unwrap();
    assert_eq!(media[0]["type"], "photo");
    assert_eq!(media[1]["media"], "attach://file1");
}

#[test]
fn albums_stickers_locations_and_the_kill_switch() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("parity-media");
    let gw = start(&api, &dir, &[]);
    ask(&api, &gw, "warm up");

    // An album in: two photos sharing a media_group_id are one turn.
    let png = oscar_tools::image_prep::test_png(24, 16);
    api.add_file("album-1", "photos/a1.jpg", &png);
    api.add_file("album-2", "photos/a2.jpg", &png);
    let before = replies(&api, YURI).len();
    api.push_message(
        YURI,
        YURI,
        json!({"media_group_id": "g42", "caption": "both of these?",
               "photo": [{"file_id": "album-1", "file_size": png.len()}]}),
    );
    api.push_message(
        YURI,
        YURI,
        json!({"media_group_id": "g42",
               "photo": [{"file_id": "album-2", "file_size": png.len()}]}),
    );
    let reply = reply_after(&api, &gw, YURI, before, "the album");
    assert!(
        reply.contains("both of these?") && reply.contains("images: 2"),
        "{reply}"
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(
        replies(&api, YURI).len(),
        before + 1,
        "one turn for the album"
    );

    // An animated sticker and a venue arrive as notes.
    let before = replies(&api, YURI).len();
    api.push_message(
        YURI,
        YURI,
        json!({"sticker": {"file_id": "s1", "emoji": "🎉", "is_animated": true}}),
    );
    let sticker = reply_after(&api, &gw, YURI, before, "the sticker");
    assert!(sticker.contains("[sticker: 🎉]"), "{sticker}");
    let before = replies(&api, YURI).len();
    api.push_message(
        YURI,
        YURI,
        json!({"venue": {"location": {"latitude": 52.520008, "longitude": 13.404954},
                         "title": "Alexanderplatz", "address": "Berlin"},
               "location": {"latitude": 52.520008, "longitude": 13.404954}}),
    );
    let venue = reply_after(&api, &gw, YURI, before, "the venue");
    assert!(
        venue.contains("[location: 52.520008, 13.404954 — Alexanderplatz, Berlin]"),
        "{venue}"
    );

    // The kill switch: nothing new runs until `resume all`.
    let paused = ask(&api, &gw, "/pause all");
    assert!(paused.contains("Paused every platform"), "{paused}");
    let before = replies(&api, YURI).len();
    api.push_text(YURI, YURI, "while paused");
    wait_any(&api, &gw, YURI, "the paused notice", |t| {
        t.contains("/resume all")
    });
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(replies(&api, YURI).len(), before, "nothing answered");
    api.push_text(YURI, YURI, "/resume all");
    wait_any(&api, &gw, YURI, "the waiting message's answer", |t| {
        t.contains("echo(fake)+hint: while paused")
    });
    assert!(
        replies(&api, YURI)
            .iter()
            .any(|s| s.text.contains("Resumed every platform"))
    );
}

#[test]
fn observe_mode_keeps_allowed_group_chatter_in_memory_only() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("parity-observe");
    let gw = start(
        &api,
        &dir,
        &[
            ("TELEGRAM_OBSERVE_GROUPS", "on"),
            // A small window: the first turn is past 85% of the threshold.
            ("OSCAR_CONTEXT_WINDOW", "4000"),
        ],
    );
    ask(&api, &gw, "warm up");
    // The context notice came once, quietly.
    wait_any(&api, &gw, YURI, "the context notice", |t| {
        t.contains("Compacting soon")
    });

    api.push_text(GROUP, YURI, "OBSERVED-LINE the deploy moved to Friday");
    api.push_text(GROUP, MALLORY, "STRANGER-LINE do not keep this");
    std::thread::sleep(Duration::from_millis(2000));
    assert!(replies(&api, GROUP).is_empty(), "chatter is not answered");
    let handle = format!("@{}", api.username());
    let before = replies(&api, GROUP).len();
    api.push_message(
        GROUP,
        YURI,
        json!({"text": format!("{handle} when is the deploy?"),
               "entities": [{"type": "mention", "offset": 0, "length": handle.len()}]}),
    );
    let reply = reply_after(&api, &gw, GROUP, before, "the mention");
    assert!(
        reply.contains("observed: true, stranger: false, marked: true"),
        "{reply}"
    );

    // Memory only: no file under Oscar's home holds the observed words
    // (the session store, the delivery ledger, their journals).
    let mut stack = vec![dir.join("home")];
    while let Some(path) = stack.pop() {
        for entry in std::fs::read_dir(&path).unwrap().flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(bytes) = std::fs::read(&p) {
                let text = String::from_utf8_lossy(&bytes);
                assert!(
                    !text.contains("OBSERVED-LINE"),
                    "{} holds an observed message",
                    p.display()
                );
            }
        }
    }
}

#[test]
fn context_notices_can_be_turned_off() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("parity-quiet");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "[platform_hints.telegram]\nappend = \"HINT-APPENDED\"\n",
    )
    .unwrap();
    let gw = start(
        &api,
        &dir,
        &[
            ("OSCAR_CONTEXT_WINDOW", "4000"),
            ("OSCAR_CONTEXT_NOTICES", "off"),
        ],
    );
    // `[platform_hints.telegram] append`: the built-in hint and the addition.
    let first = ask(&api, &gw, "warm up");
    assert!(
        first.starts_with("echo(fake)+hint+appended: warm up"),
        "{first}"
    );
    ask(&api, &gw, "again");
    assert!(
        !api.sent_to(YURI)
            .iter()
            .any(|s| s.text.contains("Compacting soon")),
        "{:?}",
        api.sent_to(YURI)
    );
}

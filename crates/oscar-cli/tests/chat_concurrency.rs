//! The chat gateway as people meet it, against the fake Telegram Bot API:
//! chats answered side by side, a bare "yes" answering an approval, busy
//! acknowledgements, group rooms (who said it, staying silent), room
//! switches, files marked in a reply, small text files read inline, long
//! replies as a file, `oscar send`, and a stop that lets the running turn
//! finish (or, past the drain timeout, says so after the restart).

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{Proc, fresh_dir, run, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const TOKEN: &str = "454545:fake-telegram-token-conc";
const YURI: i64 = 5;
const ANNA: i64 = 6;
const GROUP: i64 = -100;
const WAIT: Duration = Duration::from_secs(40);

/// The last user message as sent to the model (with any context).
fn last_user(body: &Value) -> String {
    chat_support::last_user(body)
}

/// A model for these tests: "slow" answers after 5 s; "shh" stays silent;
/// "write two" writes a.txt then b.txt (each needs approval in ask mode)
/// and reports; "media" marks report.txt (and "secret media" a key file)
/// for sending; "long" writes about 12 000 characters; a text file in the
/// message is reported; anything else is echoed with the model's view.
fn model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let tools: Vec<Value> = messages
            .iter()
            .filter(|m| m["role"] == "tool")
            .cloned()
            .collect();
        let last = last_user(body);
        if last.contains("write two") {
            return match tools.len() {
                0 => json!({"tool_calls":[{"index":0,"id":"w1","function":{
                    "name":"write_file","arguments":"{\"path\":\"a.txt\",\"content\":\"a\"}"}}]}),
                1 => json!({"tool_calls":[{"index":0,"id":"w2","function":{
                    "name":"write_file","arguments":"{\"path\":\"b.txt\",\"content\":\"b\"}"}}]}),
                _ => json!({"content": "both asked"}),
            };
        }
        if last.contains("slow") && !last.contains("cut off") {
            std::thread::sleep(Duration::from_secs(5));
            return json!({"content": "slow done"});
        }
        if last.contains("shh") {
            return json!({"content": "[SILENT]"});
        }
        if last.contains("queue files") {
            let call = |id: &str, name: &str, args: Value| {
                json!({"tool_calls": [{"index": 0, "id": id, "function": {
                    "name": name, "arguments": args.to_string()}}]})
            };
            return match tools.len() {
                0 => call("q1", "send_file", json!({"path": "a.txt"})),
                1 => call("q2", "send_file", json!({"path": "a.txt"})),
                2 => call("q3", "send_file", json!({"path": "b.txt"})),
                3 => call("q4", "bash", json!({"command": "rm b.txt"})),
                _ => json!({"content": "queued and tidied"}),
            };
        }
        if last.contains("secret media") {
            return json!({"content": "Here.\nMEDIA: .env"});
        }
        if last.contains("media") {
            return json!({"content": "Here is the report.\nMEDIA: report.txt\nSee [the notes](notes/plan.md)."});
        }
        if last.contains("long") {
            let paragraph = format!("{}\n\n", "lorem ipsum dolor ".repeat(40).trim_end());
            return json!({"content": format!("start {}end", paragraph.repeat(16))});
        }
        if last.contains("<<<FILE notes.txt>>>") {
            let inline = last.contains("buy milk") && last.contains("<<<END FILE notes.txt>>>");
            return json!({"content": format!("read the file inline: {inline}")});
        }
        if last.contains("cut off") {
            return json!({"content": format!("picked up: {}", last.contains("the slow one"))});
        }
        let system = messages
            .first()
            .and_then(|m| m["content"].as_str())
            .unwrap_or("");
        let mut told = String::new();
        if system.contains("This conversation is a group room \"Team\"") {
            told.push_str(" | group note");
        }
        if system.contains("reply with exactly [SILENT]") {
            told.push_str(" | may stay silent");
        }
        json!({"content": format!("echo: {last}{told}")})
    })
}

fn start(api: &FakeBotApi, dir: &Path, url: &str, extra: &[(&str, &str)]) -> Proc {
    let mut env = vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{ANNA}")),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ("TELEGRAM_STREAMING", "off".to_string()),
        ("OSCAR_APPROVE", "ask".to_string()),
    ];
    for (k, v) in extra {
        env.push((k, v.to_string()));
    }
    spawn(dir, url, &env, &["telegram", "serve"])
}

/// Replies in `chat` (not the silent status lines and notices).
fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

fn everything(api: &FakeBotApi, chat: i64) -> Vec<String> {
    api.sent_to(chat).into_iter().map(|s| s.text).collect()
}

fn wait_reply(
    api: &FakeBotApi,
    gw: &Proc,
    chat: i64,
    what: &str,
    want: impl Fn(&str) -> bool,
) -> Sent {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = replies(api, chat).into_iter().find(|s| want(&s.text)) {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "no {what}; sent: {:#?}\nlog:\n{}",
            api.sent_to(chat),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_text(api: &FakeBotApi, gw: &Proc, chat: i64, needle: &str) {
    let deadline = Instant::now() + WAIT;
    while !everything(api, chat).iter().any(|t| t.contains(needle)) {
        assert!(
            Instant::now() < deadline,
            "nothing with {needle:?}; sent: {:#?}\nlog:\n{}",
            everything(api, chat),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn warm_up(api: &FakeBotApi, gw: &Proc) {
    api.push_text(YURI, YURI, "hello");
    wait_reply(api, gw, YURI, "warm-up", |t| t.starts_with("echo: hello"));
}

#[test]
fn two_chats_are_answered_side_by_side_while_one_turn_is_slow() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-side");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "a slow one please");
    std::thread::sleep(Duration::from_millis(700));
    let asked = Instant::now();
    api.push_text(ANNA, ANNA, "quick question");
    wait_reply(&api, &gw, ANNA, "Anna's reply", |t| {
        t.starts_with("echo: quick question")
    });
    assert!(
        asked.elapsed() < Duration::from_secs(4),
        "Anna waited for Yuri's slow turn: {:?}",
        asked.elapsed()
    );
    assert!(
        !replies(&api, YURI).iter().any(|s| s.text == "slow done"),
        "the slow turn was still running"
    );
    wait_reply(&api, &gw, YURI, "the slow reply", |t| t == "slow done");
    assert!(
        gw.log().contains("up to 8 conversation(s) at once"),
        "{}",
        gw.log()
    );
}

#[test]
fn one_turn_at_a_time_when_set_to_one() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-one");
    let gw = start(
        &api,
        &dir,
        &model(),
        &[("TELEGRAM_MAX_CONCURRENT_TURNS", "1")],
    );
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "a slow one please");
    std::thread::sleep(Duration::from_millis(700));
    api.push_text(ANNA, ANNA, "quick question");
    let slow = wait_reply(&api, &gw, YURI, "the slow reply", |t| t == "slow done");
    let quick = wait_reply(&api, &gw, ANNA, "Anna's reply", |t| {
        t.starts_with("echo: quick")
    });
    assert!(slow.id < quick.id, "one at a time: Anna after Yuri");
}

#[test]
fn a_bare_yes_or_no_answers_the_waiting_approval() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-yes");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "write two files");
    let prompt = |n: usize| {
        let deadline = Instant::now() + WAIT;
        loop {
            let prompts = api
                .sent_to(YURI)
                .into_iter()
                .filter(|s| s.text.starts_with("Approval needed"))
                .count();
            if prompts >= n {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "no prompt {n}; log:\n{}",
                gw.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    prompt(1);
    // Yuri, whose turn asked (an approver by default), answers.
    api.push_text(YURI, YURI, "Yes!");
    prompt(2);
    assert!(dir.join("ws/a.txt").is_file(), "allowed once: {}", gw.log());
    api.push_text(YURI, YURI, "nope");
    wait_reply(&api, &gw, YURI, "the end of the turn", |t| {
        t == "both asked"
    });
    assert!(!dir.join("ws/b.txt").exists(), "denied");
    // Neither word became a turn of its own.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !replies(&api, YURI)
            .iter()
            .any(|s| s.text.contains("echo: Yes") || s.text.contains("echo: nope")),
        "{:#?}",
        replies(&api, YURI)
    );
}

#[test]
fn in_a_group_only_the_person_asked_answers_with_a_bare_word() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-yes-group");
    let gw = start(
        &api,
        &dir,
        &model(),
        &[("TELEGRAM_FREE_RESPONSE_CHATS", &GROUP.to_string())],
    );
    warm_up(&api, &gw);
    api.push_message(GROUP, YURI, json!({"text": "write two files"}));
    let prompts = || {
        api.sent_to(GROUP)
            .into_iter()
            .filter(|s| s.text.starts_with("Approval needed"))
            .count()
    };
    let deadline = Instant::now() + WAIT;
    while prompts() < 1 {
        assert!(Instant::now() < deadline, "no prompt; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    // Anna has a conversation of her own here: her "yes" is a message of
    // hers, not an answer to Yuri's approval.
    api.push_message(GROUP, ANNA, json!({"text": "yes"}));
    wait_reply(&api, &gw, GROUP, "Anna's own turn", |t| {
        t.starts_with("echo: [user6|6] yes")
    });
    assert!(!dir.join("ws/a.txt").exists(), "Anna approved nothing");
    api.push_message(GROUP, YURI, json!({"text": "ok"}));
    let deadline = Instant::now() + WAIT;
    while prompts() < 2 {
        assert!(
            Instant::now() < deadline,
            "no second prompt; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(dir.join("ws/a.txt").is_file(), "Yuri's ok allowed it");
    api.push_message(GROUP, YURI, json!({"text": "no"}));
    wait_reply(&api, &gw, GROUP, "the end of Yuri's turn", |t| {
        t == "both asked"
    });
    assert!(!dir.join("ws/b.txt").exists());
}

#[test]
fn messages_during_a_turn_are_acknowledged() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-ack");
    let gw = start(&api, &dir, &model(), &[("OSCAR_BUSY_INPUT_MODE", "queue")]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "a slow one please");
    std::thread::sleep(Duration::from_millis(800));
    api.push_text(YURI, YURI, "and then this");
    wait_text(&api, &gw, YURI, "⏳ Queued");
    wait_reply(&api, &gw, YURI, "the slow reply", |t| t == "slow done");
    wait_reply(&api, &gw, YURI, "the queued one", |t| {
        t.starts_with("echo: and then this")
    });

    // Interrupt mode: a redirect.
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-ack2");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "a slow one please");
    std::thread::sleep(Duration::from_millis(800));
    api.push_text(YURI, YURI, "never mind");
    wait_text(&api, &gw, YURI, "⚡ Redirected");
}

#[test]
fn group_messages_say_who_spoke_and_silence_sends_nothing() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-group");
    let gw = start(
        &api,
        &dir,
        &model(),
        &[("TELEGRAM_FREE_RESPONSE_CHATS", &GROUP.to_string())],
    );
    warm_up(&api, &gw);
    api.push_message(
        GROUP,
        ANNA,
        json!({"text": "hello all", "chat": {"id": GROUP, "type": "supergroup", "title": "Team"}}),
    );
    let reply = wait_reply(&api, &gw, GROUP, "the group reply", |t| {
        t.starts_with("echo:")
    });
    assert_eq!(
        reply.text,
        "echo: [user6|6] hello all | group note | may stay silent"
    );
    // Private chats are unchanged.
    assert!(
        replies(&api, YURI)
            .iter()
            .all(|s| !s.text.contains("[user") && !s.text.contains("group note")),
        "{:#?}",
        replies(&api, YURI)
    );
    // Silence in a group: nothing sent.
    let before = api.sent_to(GROUP).len();
    api.push_message(
        GROUP,
        ANNA,
        json!({"text": "shh, just chatting", "chat": {"id": GROUP, "type": "supergroup"}}),
    );
    api.push_text(YURI, YURI, "after the silence");
    wait_reply(&api, &gw, YURI, "a later reply", |t| {
        t.starts_with("echo: after the silence")
    });
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        api.sent_to(GROUP).len(),
        before,
        "{:#?}",
        api.sent_to(GROUP)
    );
    // In a private chat the token gets a short note instead.
    api.push_text(YURI, YURI, "shh");
    wait_reply(&api, &gw, YURI, "the note", |t| {
        t.contains("Nothing to add")
    });
}

#[test]
fn room_switches_and_the_home_channel() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-switch");
    let gw = start(
        &api,
        &dir,
        &model(),
        &[("TELEGRAM_ADMINS", &YURI.to_string())],
    );
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "/verbose");
    wait_reply(&api, &gw, YURI, "the mode", |t| {
        t.starts_with("Tool activity here: all")
    });
    api.push_text(YURI, YURI, "/verbose");
    wait_reply(&api, &gw, YURI, "the next mode", |t| {
        t.starts_with("Tool activity here: verbose")
    });
    api.push_text(ANNA, ANNA, "/sethome");
    wait_reply(&api, &gw, ANNA, "the refusal", |t| t.contains("for admins"));
    api.push_text(YURI, YURI, "/sethome");
    wait_reply(&api, &gw, YURI, "the home", |t| {
        t.contains("now the home channel")
    });
    api.push_text(YURI, YURI, "/mention");
    wait_reply(&api, &gw, YURI, "the rule", |t| {
        t.contains("platform's setting")
    });

    // `oscar send` without the model: to the home channel, and refused for
    // a chat nobody allowed talked in.
    let env = [
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{ANNA}")),
    ];
    let (ok, out, err) = run(
        &dir,
        &env,
        &["send", "telegram", "home", "deploy", "finished"],
    );
    assert!(ok, "{out}\n{err}");
    assert!(out.contains("sent to telegram:5"), "{out}");
    wait_reply(&api, &gw, YURI, "the sent message", |t| {
        t == "deploy finished"
    });
    let (ok, _, err) = run(&dir, &env, &["send", "telegram", "4242", "hello"]);
    assert!(!ok);
    assert!(err.contains("not a chat Oscar may post to"), "{err}");
    std::fs::write(dir.join("ws/report.txt"), "the report").unwrap();
    let (ok, out, err) = run(
        &dir,
        &env,
        &["send", "telegram", "5", "the file", "--file", "report.txt"],
    );
    assert!(ok, "{out}\n{err}");
    assert!(
        api.files_sent().iter().any(|f| f.bytes == b"the report"),
        "{:?}",
        api.files_sent().iter().map(|f| &f.name).collect::<Vec<_>>()
    );
    std::fs::write(dir.join("ws/.env"), "KEY=x").unwrap();
    let (ok, _, err) = run(&dir, &env, &["send", "telegram", "5", "--file", ".env"]);
    assert!(!ok, "a key file is refused");
    assert!(!err.is_empty());
}

#[test]
fn files_marked_in_a_reply_are_sent_and_text_files_are_read_inline() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-files");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    std::fs::write(dir.join("ws/report.txt"), "quarterly numbers").unwrap();
    std::fs::create_dir_all(dir.join("ws/notes")).unwrap();
    std::fs::write(dir.join("ws/notes/plan.md"), "# plan").unwrap();
    api.push_text(YURI, YURI, "send the media");
    let reply = wait_reply(&api, &gw, YURI, "the reply", |t| {
        t.contains("Here is the report")
    });
    assert!(
        !reply.text.contains("MEDIA:"),
        "the marker line is taken out: {}",
        reply.text
    );
    let files = api.files_sent();
    assert!(
        files.iter().any(|f| f.bytes == b"quarterly numbers"),
        "{files:?}"
    );
    assert!(
        files.iter().any(|f| f.bytes == b"# plan"),
        "the linked file too"
    );

    // A key file is never sent; the reply says why.
    std::fs::write(dir.join("ws/.env"), "API_KEY=sk-not-for-chat").unwrap();
    let sent_before = api.files_sent().len();
    api.push_text(YURI, YURI, "secret media");
    wait_reply(&api, &gw, YURI, "the refusal", |t| {
        t.contains("could not send .env")
    });
    assert_eq!(api.files_sent().len(), sent_before);

    // A small text file reaches the model inside the message.
    api.add_file("doc1", "documents/notes.txt", b"buy milk\nbuy bread\n");
    api.push_message(
        YURI,
        YURI,
        json!({"document": {"file_id": "doc1", "file_name": "notes.txt", "mime_type": "text/plain", "file_size": 19}}),
    );
    wait_reply(&api, &gw, YURI, "the file reply", |t| {
        t.contains("read the file inline: true")
    });
}

#[test]
fn a_very_long_reply_comes_as_a_file_with_a_preview() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-long");
    let gw = start(&api, &dir, &model(), &[("OSCAR_LONG_REPLY_MESSAGES", "2")]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "a long answer please");
    let preview = wait_reply(&api, &gw, YURI, "the preview", |t| t.contains("reply-"));
    assert!(preview.text.starts_with("start lorem"), "{}", preview.text);
    let deadline = Instant::now() + WAIT;
    let file = loop {
        if let Some(f) = api
            .files_sent()
            .into_iter()
            .find(|f| f.name.starts_with("reply-"))
        {
            break f;
        }
        assert!(Instant::now() < deadline, "no file; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(file.name.ends_with(".md"), "{}", file.name);
    assert!(String::from_utf8_lossy(&file.bytes).ends_with("end"));
    assert_eq!(
        replies(&api, YURI)
            .iter()
            .filter(|s| s.text.contains("lorem"))
            .count(),
        1,
        "one preview, not a dozen messages"
    );
}

/// SIGTERM to our own test gateway (never another process).
fn terminate(gw: &Proc) {
    let status = std::process::Command::new("kill")
        .args(["-TERM", &gw.child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
}

fn wait_exit(gw: &mut Proc, within: Duration) -> std::process::ExitStatus {
    let deadline = Instant::now() + within;
    loop {
        if let Some(status) = gw.child.try_wait().unwrap() {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "still running; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_stop_lets_the_running_turn_finish() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-drain");
    let mut gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "a slow one please");
    std::thread::sleep(Duration::from_millis(1000));
    terminate(&gw);
    // Messages that arrive while draining wait for the next start.
    std::thread::sleep(Duration::from_millis(500));
    api.push_text(ANNA, ANNA, "after the stop");
    let status = wait_exit(&mut gw, Duration::from_secs(20));
    assert!(status.success(), "{status:?}\n{}", gw.log());
    assert!(
        replies(&api, YURI).iter().any(|s| s.text == "slow done"),
        "the running turn finished: {:#?}\n{}",
        replies(&api, YURI),
        gw.log()
    );
    assert!(
        replies(&api, ANNA).is_empty(),
        "no new turn while draining: {:#?}",
        replies(&api, ANNA)
    );
    assert!(gw.log().contains("draining"), "{}", gw.log());
    // The next start answers what came in meanwhile.
    let gw = start(&api, &dir, &model(), &[]);
    wait_reply(&api, &gw, ANNA, "the waiting message", |t| {
        t.starts_with("echo: after the stop")
    });
}

#[test]
fn a_turn_cut_off_by_the_drain_timeout_is_offered_after_the_restart() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-cut");
    let mut gw = start(&api, &dir, &model(), &[("OSCAR_DRAIN_TIMEOUT", "1")]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "the slow one please");
    std::thread::sleep(Duration::from_millis(1000));
    terminate(&gw);
    let status = wait_exit(&mut gw, Duration::from_secs(15));
    assert!(status.success(), "{status:?}\n{}", gw.log());
    assert!(gw.log().contains("cut off"), "{}", gw.log());
    let gw = start(&api, &dir, &model(), &[]);
    wait_text(&api, &gw, YURI, "Back online");
    let notice = everything(&api, YURI)
        .into_iter()
        .find(|t| t.contains("Back online"))
        .unwrap();
    assert!(notice.contains("the slow one please"), "{notice}");
    api.push_text(YURI, YURI, "continue");
    wait_reply(&api, &gw, YURI, "the picked-up turn", |t| {
        t == "picked up: true"
    });
}

#[test]
fn a_turn_cut_off_by_a_restart_can_be_discarded_instead() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-discard");
    let mut gw = start(&api, &dir, &model(), &[("OSCAR_DRAIN_TIMEOUT", "1")]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "the slow one please");
    std::thread::sleep(Duration::from_millis(1000));
    terminate(&gw);
    let status = wait_exit(&mut gw, Duration::from_secs(15));
    assert!(status.success(), "{status:?}\n{}", gw.log());
    let gw = start(&api, &dir, &model(), &[]);
    wait_text(&api, &gw, YURI, "Back online");
    let notice = everything(&api, YURI)
        .into_iter()
        .find(|t| t.contains("Back online"))
        .unwrap();
    assert!(notice.contains("/discard drops it"), "{notice}");
    api.push_text(YURI, YURI, "/discard");
    wait_reply(&api, &gw, YURI, "the discard", |t| {
        t.starts_with("Dropped: I won't pick up “the slow one please”")
    });
    // "continue" is now just a message.
    api.push_text(YURI, YURI, "continue");
    wait_reply(&api, &gw, YURI, "the plain reply", |t| {
        t.starts_with("echo: continue")
    });
    api.push_text(YURI, YURI, "/discard");
    wait_reply(&api, &gw, YURI, "nothing to discard", |t| {
        t.starts_with("Nothing a restart cut off")
    });
}

#[test]
fn a_file_queued_twice_goes_once_and_one_removed_meanwhile_is_named_once() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("conc-queue");
    let gw = start(&api, &dir, &model(), &[("OSCAR_APPROVE", "auto")]);
    warm_up(&api, &gw);
    std::fs::write(dir.join("ws/a.txt"), "first file").unwrap();
    std::fs::write(dir.join("ws/b.txt"), "second file").unwrap();
    let before = api.files_sent().len();
    api.push_text(YURI, YURI, "queue files please");
    let reply = wait_reply(&api, &gw, YURI, "the reply", |t| {
        t.contains("queued and tidied")
    });
    let sent: Vec<_> = api.files_sent().into_iter().skip(before).collect();
    assert_eq!(
        sent.iter().filter(|f| f.bytes == b"first file").count(),
        1,
        "{sent:?}"
    );
    assert!(!sent.iter().any(|f| f.bytes == b"second file"), "{sent:?}");
    assert!(
        reply
            .text
            .contains("1 file(s) queued during the turn were gone by its end"),
        "{}",
        reply.text
    );
    assert!(reply.text.contains("b.txt"), "{}", reply.text);
    assert!(!reply.text.contains("No such file"), "{}", reply.text);
}

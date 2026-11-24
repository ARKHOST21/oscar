//! Chat gateways shared by several people, end to end with the real binary
//! against the fake platforms and scripted models: a conversation per
//! person in group rooms, threads and topics as rooms, pairing, admins and
//! approvers, per-room settings, voice replies, gateway control from the
//! chat, Discord slash commands.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

#[path = "../../oscar-discord/tests/fake_discord/mod.rs"]
mod fake_discord;

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{Proc, fresh_dir, last_user, media_services, run, scripted, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-xyz";
const YURI: i64 = 5;
const ANNA: i64 = 7;
const MALLORY: i64 = 6;
const GROUP: i64 = -1001;
const WAIT: Duration = Duration::from_secs(30);

/// Says how many user messages its conversation holds, which model it is,
/// whether the room's instructions reached it, and the last message; asks
/// for two writes when told to "write".
fn counting_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let last = last_user(body);
        if last.contains("write") {
            let tools = messages.iter().filter(|m| m["role"] == "tool").count();
            return match tools {
                0 => json!({"tool_calls":[{"index":0,"id":"w1","function":{
                    "name":"write_file","arguments":"{\"path\":\"a.txt\",\"content\":\"a\"}"}}]}),
                1 => json!({"tool_calls":[{"index":0,"id":"w2","function":{
                    "name":"write_file","arguments":"{\"path\":\"b.txt\",\"content\":\"b\"}"}}]}),
                _ => json!({"content": "done"}),
            };
        }
        let users = messages.iter().filter(|m| m["role"] == "user").count();
        let system: String = messages
            .iter()
            .filter(|m| m["role"] == "system")
            .map(|m| m["content"].to_string())
            .collect();
        json!({"content": format!(
            "n={users} model={} pirate={} last={last}",
            body["model"].as_str().unwrap_or(""),
            system.contains("pirate speak")
        )})
    })
}

fn telegram(api: &FakeBotApi, dir: &Path, model: &str, extra: &[(&str, String)]) -> Proc {
    let mut env = vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        // Approvals are asked in the chat: `ask` (the default is `auto`).
        ("OSCAR_APPROVE", "ask".to_string()),
    ];
    env.extend(extra.iter().cloned());
    spawn(dir, model, &env, &["telegram", "serve"])
}

/// Replies (not status, notices or prompts, which are sent silently).
fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

/// The next reply in `chat` after `before` replies.
fn next_reply(api: &FakeBotApi, gw: &Proc, chat: i64, before: usize, what: &str) -> Sent {
    let deadline = Instant::now() + WAIT;
    loop {
        let now = replies(api, chat);
        if now.len() > before {
            return now[before].clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {what:?}; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Send `text` from `from` in `chat` and wait for the reply there.
fn ask(api: &FakeBotApi, gw: &Proc, chat: i64, from: i64, text: &str) -> String {
    let before = replies(api, chat).len();
    api.push_text(chat, from, text);
    next_reply(api, gw, chat, before, text).text
}

/// The `n=` count in a counting model's reply.
fn count(reply: &str) -> usize {
    reply
        .strip_prefix("n=")
        .and_then(|r| r.split_whitespace().next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("not a counting reply: {reply}"))
}

fn stays_quiet(api: &FakeBotApi, chat: i64, before: usize) {
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(replies(api, chat).len(), before, "{:?}", replies(api, chat));
}

#[test]
fn group_rooms_give_each_person_a_conversation_and_topics_their_own() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("shared-lanes");
    let gw = telegram(
        &api,
        &dir,
        &counting_model(),
        &[
            ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{ANNA}")),
            ("TELEGRAM_REQUIRE_MENTION", "false".into()),
        ],
    );
    let yuri1 = count(&ask(&api, &gw, GROUP, YURI, "one"));
    let anna1 = count(&ask(&api, &gw, GROUP, ANNA, "two"));
    assert_eq!(anna1, yuri1, "Anna starts her own conversation");
    assert_eq!(count(&ask(&api, &gw, GROUP, YURI, "three")), yuri1 + 1);
    // `new` starts over for Anna only.
    let new = ask(&api, &gw, GROUP, ANNA, "/new");
    assert!(new.contains("for you"), "{new}");
    let anna_old = new
        .split("kept (")
        .nth(1)
        .and_then(|r| r.split(')').next())
        .expect(&new)
        .to_string();
    assert_eq!(count(&ask(&api, &gw, GROUP, YURI, "four")), yuri1 + 2);
    assert_eq!(count(&ask(&api, &gw, GROUP, ANNA, "five")), anna1);
    // Each person lists and resumes only their own conversations.
    let anna_list = ask(&api, &gw, GROUP, ANNA, "/sessions");
    assert!(anna_list.contains(&anna_old), "{anna_list}");
    let yuri_list = ask(&api, &gw, GROUP, YURI, "/sessions");
    assert!(!yuri_list.contains(&anna_old), "{yuri_list}");
    let taken = ask(&api, &gw, GROUP, YURI, &format!("/resume {anna_old}"));
    assert!(!taken.starts_with("Back in"), "{taken}");
    assert_eq!(count(&ask(&api, &gw, GROUP, YURI, "still mine")), yuri1 + 3);
    let back = ask(&api, &gw, GROUP, ANNA, &format!("/resume {anna_old}"));
    assert!(back.starts_with("Back in"), "{back}");
    assert_eq!(count(&ask(&api, &gw, GROUP, ANNA, "six")), anna1 + 1);
    // Branching and rewinding stay within Anna's own conversation too.
    let branched = ask(&api, &gw, GROUP, ANNA, "/branch");
    assert!(branched.starts_with("Branched"), "{branched}");
    assert_eq!(count(&ask(&api, &gw, GROUP, YURI, "yuri again")), yuri1 + 4);
    let status = ask(&api, &gw, GROUP, YURI, "/status");
    assert!(status.contains("one per person"), "{status}");

    // A forum topic is a conversation of its own, answered in the topic.
    let before = replies(&api, GROUP).len();
    api.push_message(
        GROUP,
        YURI,
        json!({"text": "in the topic", "message_thread_id": 9, "is_topic_message": true,
               "chat": {"id": GROUP, "type": "supergroup", "is_forum": true}}),
    );
    let topic = next_reply(&api, &gw, GROUP, before, "in the topic");
    assert_eq!(topic.thread, Some(9), "{topic:?}");
    assert_eq!(count(&topic.text), yuri1);

    // A private chat is one conversation, as always.
    let dm1 = count(&ask(&api, &gw, YURI, YURI, "private"));
    assert_eq!(count(&ask(&api, &gw, YURI, YURI, "again")), dm1 + 1);
}

#[test]
fn a_shared_group_room_has_one_conversation() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("shared-room");
    let gw = telegram(
        &api,
        &dir,
        &counting_model(),
        &[
            ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{ANNA}")),
            ("TELEGRAM_REQUIRE_MENTION", "false".into()),
            ("TELEGRAM_GROUP_SESSIONS", "shared".into()),
        ],
    );
    let first = count(&ask(&api, &gw, GROUP, YURI, "one"));
    assert_eq!(count(&ask(&api, &gw, GROUP, ANNA, "two")), first + 1);
}

/// The pairing code in a reply (`ABCD-EFGH`).
fn code_in(reply: &str) -> String {
    let at = reply.find("pairing code: ").expect(reply) + "pairing code: ".len();
    reply[at..at + 9].to_string()
}

#[test]
fn strangers_pair_admins_approve_and_only_approvers_answer_prompts() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("shared-pairing");
    let env = [
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_REQUIRE_MENTION", "false".into()),
        ("TELEGRAM_PAIRING", "on".into()),
    ];
    let gw = telegram(&api, &dir, &counting_model(), &env);

    // A stranger writes privately: a code, once; asking again is quiet.
    let reply = ask(&api, &gw, MALLORY, MALLORY, "hi");
    assert!(reply.contains("pairing code"), "{reply}");
    let code = code_in(&reply);
    let before = replies(&api, MALLORY).len();
    api.push_text(MALLORY, MALLORY, "hello?");
    stays_quiet(&api, MALLORY, before);
    let (ok, out, err) = run(&dir, &env, &["pairing", "list"]);
    assert!(ok, "{err}");
    assert!(out.contains(&code) && out.contains("telegram 6"), "{out}");
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(dir.join("home/pairing.json"))
            .unwrap()
            .permissions()
            .mode()
    };
    assert_eq!(mode & 0o777, 0o600);
    // In a group the stranger is ignored, as before.
    let before = replies(&api, GROUP).len();
    api.push_text(GROUP, MALLORY, "let me in");
    stays_quiet(&api, GROUP, before);

    // The owner (an admin by default) approves from the chat.
    let approved = ask(&api, &gw, YURI, YURI, &format!("/pair {code}"));
    assert!(approved.contains("Approved 6"), "{approved}");
    api.wait_sent("the welcome", WAIT, &|| gw.log(), |s| {
        s.chat == MALLORY && s.text.contains("You're approved")
    });
    assert!(ask(&api, &gw, MALLORY, MALLORY, "hello").contains("last=hello"));
    let whoami = ask(&api, &gw, MALLORY, MALLORY, "/whoami");
    assert!(whoami.contains("approved by pairing"), "{whoami}");
    assert!(!whoami.contains("admin"), "{whoami}");
    // Admin commands are refused to a paired person.
    for command in ["/model other-model", "/pair", "/restart", "/approvals auto"] {
        let reply = ask(&api, &gw, MALLORY, MALLORY, command);
        assert!(reply.contains("is for admins"), "{command}: {reply}");
    }

    // Mallory's turn waits for an approval in the group; her press does
    // not count, the owner's does.
    let before = api.sent_to(GROUP).len();
    api.push_text(GROUP, MALLORY, "please write the files");
    let prompt = api.wait_sent("the approval prompt", WAIT, &|| gw.log(), |s| {
        s.chat == GROUP && s.text.contains("Approval needed") && s.markup.is_some()
    });
    assert!(api.sent_to(GROUP).len() > before);
    let once = prompt
        .buttons()
        .into_iter()
        .find(|(label, _)| label.contains("once"))
        .expect("an allow-once button")
        .1;
    api.press(MALLORY, &prompt, &once);
    let deadline = Instant::now() + WAIT;
    while !api
        .calls("answerCallbackQuery")
        .iter()
        .any(|c| c["text"].as_str().unwrap_or("").contains("Only approvers"))
    {
        assert!(Instant::now() < deadline, "no refusal; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !dir.join("ws/a.txt").exists(),
        "not approved by an approver"
    );
    // Nor can she save an "allow always" rule.
    let always = ask(&api, &gw, GROUP, MALLORY, "/approve always");
    assert!(always.contains("Only approvers"), "{always}");
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(!config.contains("allow ="), "{config}");
    assert!(!dir.join("ws/a.txt").exists());
    api.press(YURI, &prompt, &once);
    let deadline = Instant::now() + WAIT;
    while !dir.join("ws/a.txt").exists() {
        assert!(
            Instant::now() < deadline,
            "the write did not run; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let second = api.wait_sent("the second prompt", WAIT, &|| gw.log(), |s| {
        s.chat == GROUP && s.text.contains("b.txt") && s.markup.is_some()
    });
    let deny = second
        .buttons()
        .into_iter()
        .find(|(label, _)| label.contains("Deny"))
        .expect("a deny button")
        .1;
    api.press(YURI, &second, &deny);
    api.wait_sent("the turn's end", WAIT, &|| gw.log(), |s| {
        s.chat == GROUP && s.text == "done"
    });
    assert!(!dir.join("ws/b.txt").exists());

    // Revoked from the command line: a stranger again.
    let (ok, _, err) = run(&dir, &env, &["pairing", "revoke", "6"]);
    assert!(ok, "{err}");
    let again = ask(&api, &gw, MALLORY, MALLORY, "still there?");
    assert!(again.contains("pairing code"), "{again}");
}

#[test]
fn rooms_have_their_own_settings_and_voice_replies() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("shared-rooms");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        format!(
            "[rooms.\"telegram:{GROUP}\"]\nmodel = \"room-model\"\nsystem_prompt = \"Always \
             answer in pirate speak.\"\nbusy_input_mode = \"queue\"\n\n[rooms.\"telegram:-2002\"]\n\
             require_mention = true\n"
        ),
    )
    .unwrap();
    let (services, log) = media_services();
    let gw = telegram(
        &api,
        &dir,
        &counting_model(),
        &[
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_REQUIRE_MENTION", "false".into()),
            ("OSCAR_TTS_BASE_URL", services.clone()),
            ("OSCAR_TTS_FORMAT", "mp3".into()),
            ("OSCAR_STT_BASE_URL", services),
        ],
    );
    let reply = ask(&api, &gw, GROUP, YURI, "ahoy");
    assert!(
        reply.contains("model=room-model") && reply.contains("pirate=true"),
        "{reply}"
    );
    let elsewhere = ask(&api, &gw, YURI, YURI, "plain");
    assert!(
        elsewhere.contains("model=fake") && elsewhere.contains("pirate=false"),
        "{elsewhere}"
    );
    let status = ask(&api, &gw, GROUP, YURI, "/status");
    assert!(status.contains("Room model: room-model"), "{status}");
    assert!(
        status.contains("Room instructions: Always answer"),
        "{status}"
    );
    assert!(status.contains("waits for my turn to end"), "{status}");
    // A room that wants a mention ignores the rest.
    let before = replies(&api, -2002).len();
    api.push_text(-2002, YURI, "chatter");
    stays_quiet(&api, -2002, before);

    // Voice replies: set by an admin for the private chat.
    let set = ask(&api, &gw, YURI, YURI, "/voice voice");
    assert!(set.contains("voice note"), "{set}");
    api.add_file("voice-9", "voice/file_9.oga", b"OggS fake voice");
    let before = replies(&api, YURI).len();
    api.push_message(
        YURI,
        YURI,
        json!({"voice": {"file_id": "voice-9", "duration": 2, "file_size": 15}}),
    );
    let reply = next_reply(&api, &gw, YURI, before, "a voice note");
    assert!(reply.text.contains("turn on the lights"), "{reply:?}");
    let deadline = Instant::now() + WAIT;
    while !api.files_sent().iter().any(|f| f.method == "sendVoice") {
        assert!(
            Instant::now() < deadline,
            "no voice reply; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .any(|(path, _)| path.ends_with("/audio/speech")),
        "spoken with the configured backend"
    );
    // A typed message is not spoken with `voice`.
    let voices = api
        .files_sent()
        .iter()
        .filter(|f| f.method == "sendVoice")
        .count();
    ask(&api, &gw, YURI, YURI, "typed");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        api.files_sent()
            .iter()
            .filter(|f| f.method == "sendVoice")
            .count(),
        voices
    );
}

#[test]
fn admins_pause_platforms_restart_the_service_and_check_for_updates() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("shared-control");
    // A unit "installed" in a directory of the test's own, and a systemctl
    // that only writes down how it was called.
    let units = dir.join("units");
    std::fs::create_dir_all(&units).unwrap();
    std::fs::write(units.join("oscar-gateway.service"), "[Unit]\n").unwrap();
    let calls = dir.join("systemctl.log");
    let systemctl = dir.join("systemctl");
    oscar_testkit::write_executable(
        &systemctl,
        format!("#!/bin/sh\necho \"$@\" >> '{}'\nexit 0\n", calls.display()),
    );
    let gw = telegram(
        &api,
        &dir,
        &counting_model(),
        &[
            ("TELEGRAM_ALLOWED_USERS", format!("{YURI},{ANNA}")),
            ("TELEGRAM_ADMINS", YURI.to_string()),
            (
                "OSCAR_SYSTEMD_UNIT_DIR",
                units.to_string_lossy().to_string(),
            ),
            ("OSCAR_SYSTEMCTL", systemctl.to_string_lossy().to_string()),
            // Nowhere: the update check must fail without the network.
            ("OSCAR_UPDATE_URL", "http://127.0.0.1:9/api/v1".into()),
            ("OSCAR_UPDATE_REPO", "nobody/nothing".into()),
            (
                "OSCAR_UPDATE_MANIFEST",
                "http://127.0.0.1:9/latest.json".into(),
            ),
        ],
    );
    // Anna may chat, not control the gateway.
    assert!(ask(&api, &gw, ANNA, ANNA, "/restart").contains("is for admins"));
    assert!(ask(&api, &gw, ANNA, ANNA, "/platform pause telegram").contains("is for admins"));

    let list = ask(&api, &gw, YURI, YURI, "/platform");
    assert!(list.contains("telegram: running"), "{list}");
    let paused = ask(&api, &gw, YURI, YURI, "/platform pause telegram");
    assert!(paused.contains("Paused telegram"), "{paused}");
    let before = replies(&api, ANNA).len();
    api.push_text(ANNA, ANNA, "are you there");
    api.wait_sent("the pause notice", WAIT, &|| gw.log(), |s| {
        s.chat == ANNA && s.text.contains("paused")
    });
    stays_quiet(&api, ANNA, before);
    let resumed = ask(&api, &gw, YURI, YURI, "/platform resume telegram");
    assert!(resumed.contains("Resumed"), "{resumed}");
    let waited = next_reply(&api, &gw, ANNA, before, "are you there");
    assert!(waited.text.contains("last=are you there"), "{waited:?}");

    let restart = ask(&api, &gw, YURI, YURI, "/restart");
    assert!(restart.contains("Restarting"), "{restart}");
    let deadline = Instant::now() + WAIT;
    loop {
        let log = std::fs::read_to_string(&calls).unwrap_or_default();
        if log.contains("restart oscar-gateway.service") {
            break;
        }
        assert!(Instant::now() < deadline, "systemctl not called: {log}");
        std::thread::sleep(Duration::from_millis(50));
    }

    let update = ask(&api, &gw, YURI, YURI, "/update");
    assert!(
        !update.trim().is_empty() && !update.contains("is available"),
        "{update}"
    );
    let help = ask(&api, &gw, YURI, YURI, "/help");
    assert!(
        help.contains("/platform") && help.contains("/pair"),
        "{help}"
    );
    let full = ask(&api, &gw, YURI, YURI, "/help admin");
    assert!(full.contains("signed releases only"), "{full}");
    let plain = ask(&api, &gw, ANNA, ANNA, "/help");
    assert!(!plain.contains("/platform"), "{plain}");
    // The menu lists the admin commands too.
    let menu = api.calls("setMyCommands");
    assert!(
        menu[0]["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["command"] == "pair"),
        "{menu:?}"
    );
}

#[test]
fn matrix_threads_are_conversations_answered_in_the_thread() {
    use fake_homeserver::FakeHomeserver;
    const ROOM: &str = "!room:test";
    const OSCAR: &str = "@oscar:test";
    const ME: &str = "@yuri:test";
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, ME], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let dir = fresh_dir("shared-matrix");
    let gw = spawn(
        &dir,
        &counting_model(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", ME.to_string()),
            ("MATRIX_E2EE", "off".to_string()),
        ],
        &["matrix", "serve"],
    );
    let ours = |hs: &FakeHomeserver| -> Vec<Value> {
        hs.timeline(ROOM)
            .into_iter()
            .filter(|e| {
                e["sender"] == OSCAR
                    && e["type"] == "m.room.message"
                    && e["content"]["msgtype"] == "m.text"
                    && e["content"]["m.new_content"].is_null()
            })
            .collect()
    };
    let wait_reply = |before: usize, what: &str| -> Value {
        let deadline = Instant::now() + WAIT;
        loop {
            let now = ours(&hs);
            if now.len() > before {
                return now[before].clone();
            }
            assert!(
                Instant::now() < deadline,
                "no reply to {what}; log:\n{}",
                gw.log()
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    let before = ours(&hs).len();
    let root = hs.inject(
        ROOM,
        ME,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "main one"}),
    );
    let main = wait_reply(before, "main one");
    let main_n = count(main["content"]["body"].as_str().unwrap());
    // Wait for the reply to be final (streamed replies are edited).
    std::thread::sleep(Duration::from_millis(500));
    let before = ours(&hs).len();
    hs.inject(
        ROOM,
        ME,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "in the thread",
               "m.relates_to": {"rel_type": "m.thread", "event_id": root}}),
    );
    let threaded = wait_reply(before, "in the thread");
    assert_eq!(threaded["content"]["m.relates_to"]["rel_type"], "m.thread");
    assert_eq!(
        threaded["content"]["m.relates_to"]["event_id"],
        root.as_str()
    );
    assert_eq!(
        count(threaded["content"]["body"].as_str().unwrap()),
        main_n,
        "the thread is a conversation of its own"
    );
}

#[test]
fn discord_slash_commands_are_registered_and_answered_in_place() {
    use fake_discord::FakeDiscord;
    const DTOKEN: &str = "MTk4NjIy.fake.discord-bot-token";
    let fake = FakeDiscord::start(DTOKEN);
    let dir = fresh_dir("shared-slash");
    let gw = spawn(
        &dir,
        &counting_model(),
        &[
            ("DISCORD_BOT_TOKEN", DTOKEN.to_string()),
            ("DISCORD_API_URL", fake.api.clone()),
            ("DISCORD_ALLOWED_USERS", "5".to_string()),
        ],
        &["discord", "serve"],
    );
    fake.wait_until("a session", WAIT, &|| gw.log(), |f| {
        !f.identifies().is_empty()
    });
    std::thread::sleep(Duration::from_millis(300));
    fake.dispatch("GUILD_CREATE", json!({"id": "30", "name": "home"}));
    fake.wait_until("registration", WAIT, &|| gw.log(), |f| {
        !f.registered().is_empty()
    });
    let (guild, commands) = fake.registered()[0].clone();
    assert_eq!(guild.as_deref(), Some("30"));
    let names: Vec<&str> = commands
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|c| c["name"].as_str())
        .collect();
    for name in ["new", "status", "approve", "pair", "voice"] {
        assert!(names.contains(&name), "{name}: {names:?}");
    }

    // A command: "thinking…" at once, then the answer in its place.
    let token = fake.slash("5", "chan-1", Some("30"), "status", "");
    fake.wait_until("the deferred answer", WAIT, &|| gw.log(), |f| {
        f.callbacks()
            .iter()
            .any(|(t, body)| *t == token && body["type"] == 5)
    });
    fake.wait_until("the answer", WAIT, &|| gw.log(), |f| {
        f.webhook_edits().iter().any(|(t, body)| {
            *t == token && body["content"].as_str().unwrap_or("").contains("Model:")
        })
    });
    // With its text: a message for the model.
    let token = fake.slash("5", "dm-5", None, "btw", "what is the port?");
    fake.wait_until("the side answer", WAIT, &|| gw.log(), |f| {
        f.webhook_edits().iter().any(|(t, body)| {
            *t == token
                && body["content"]
                    .as_str()
                    .unwrap_or("")
                    .contains("what is the port?")
        })
    });
    // A stranger's command is refused like a message.
    let token = fake.slash("6", "dm-6", None, "status", "");
    fake.wait_until("the refusal", WAIT, &|| gw.log(), |f| {
        f.webhook_edits().iter().any(|(t, body)| {
            *t == token
                && body["content"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Not allowed")
        })
    });
    // A skill added while it runs: `reload-skills` registers the commands
    // again where they were, the new skill among them.
    let skill = dir.join("home/skills/lisbon-trip/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: lisbon-trip\ndescription: Plan a trip to Lisbon.\n---\nBook, pack, go.\n",
    )
    .unwrap();
    let token = fake.slash("5", "chan-1", Some("30"), "reload_skills", "");
    fake.wait_until("the reload", WAIT, &|| gw.log(), |f| {
        f.webhook_edits().iter().any(|(t, body)| {
            *t == token
                && body["content"]
                    .as_str()
                    .unwrap_or("")
                    .contains("Discord slash command list is being updated")
        })
    });
    fake.wait_until("registration again", WAIT, &|| gw.log(), |f| {
        f.registered().len() >= 2
    });
    let (guild, commands) = fake.registered()[1].clone();
    assert_eq!(guild.as_deref(), Some("30"));
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "lisbon-trip"),
        "{commands}"
    );
}

#[test]
fn discord_slash_commands_can_be_switched_off() {
    use fake_discord::FakeDiscord;
    const DTOKEN: &str = "MTk4NjIy.fake.discord-bot-token";
    let fake = FakeDiscord::start(DTOKEN);
    let dir = fresh_dir("shared-noslash");
    let gw = spawn(
        &dir,
        &counting_model(),
        &[
            ("DISCORD_BOT_TOKEN", DTOKEN.to_string()),
            ("DISCORD_API_URL", fake.api.clone()),
            ("DISCORD_ALLOWED_USERS", "5".to_string()),
            ("DISCORD_SLASH_COMMANDS", "off".to_string()),
        ],
        &["discord", "serve"],
    );
    fake.wait_until("a session", WAIT, &|| gw.log(), |f| {
        !f.identifies().is_empty()
    });
    fake.dispatch("GUILD_CREATE", json!({"id": "30"}));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(fake.registered().is_empty(), "{:?}", fake.registered());
}

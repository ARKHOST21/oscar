//! `oscar telegram serve` end to end: the real binary against the fake Bot
//! API and a scripted model.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{Proc, clarify_model, echo_model, fresh_dir, scripted, spawn, two_writes_model};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-xyz";
/// On the allowed list.
const YURI: i64 = 5;
/// Not on it.
const MALLORY: i64 = 6;
const GROUP: i64 = -1001;
const WAIT: Duration = Duration::from_secs(30);

fn start(api: &FakeBotApi, dir: &Path, model: &str) -> Proc {
    start_with(api, dir, model, &[])
}

/// [`start`] with `extra` settings besides the usual ones.
fn start_with(api: &FakeBotApi, dir: &Path, model: &str, extra: &[(&str, &str)]) -> Proc {
    let mut env = vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        // Written for every tool call shown (Telegram shows only new
        // tools by default) and with the working marks on.
        ("TELEGRAM_PROGRESS", "all".to_string()),
        ("TELEGRAM_REACTIONS", "on".to_string()),
        // Approvals are asked in the chat: `ask` (the default is `auto`).
        ("OSCAR_APPROVE", "ask".to_string()),
    ];
    env.extend(extra.iter().map(|(k, v)| (*k, v.to_string())));
    spawn(dir, model, &env, &["telegram", "serve"])
}

/// Replies (not status, notices or prompts, which are sent silently).
fn replies(api: &FakeBotApi, chat: i64) -> Vec<Sent> {
    api.sent_to(chat)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

/// Send `text` from `from` in `chat` and wait for the next reply there.
fn ask(api: &FakeBotApi, gw: &Proc, chat: i64, from: i64, text: &str) -> String {
    let before = replies(api, chat).len();
    api.push_text(chat, from, text);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = replies(api, chat);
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

/// Nothing new arrives in `chat` for a while.
fn stays_quiet(api: &FakeBotApi, chat: i64, before: usize) {
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(replies(api, chat).len(), before, "{:?}", replies(api, chat));
}

#[test]
fn messages_commands_and_group_rules() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-basic");
    let gw = start(&api, &dir, &echo_model());

    assert_eq!(ask(&api, &gw, YURI, YURI, "hello"), "echo: hello");
    let help = ask(&api, &gw, YURI, YURI, "/help");
    assert!(help.contains("/new") && help.contains("/approve"), "{help}");
    // The short help fits one message; `/help <command>` gives the details.
    assert!(
        help.chars().count() < 4000 && help.contains("/personality"),
        "{help}"
    );
    let model = ask(&api, &gw, YURI, YURI, "/help model");
    assert!(
        model.contains("/model [") && model.contains("--once"),
        "{model}"
    );
    let unknown = ask(&api, &gw, YURI, YURI, "/help nothing-like-it");
    assert!(
        unknown.starts_with("There is no command or topic"),
        "{unknown}"
    );
    let status = ask(&api, &gw, YURI, YURI, "/status");
    assert!(
        status.contains("fake") && status.contains("messages"),
        "{status}"
    );
    assert_eq!(
        ask(&api, &gw, YURI, YURI, "/undo"),
        "Removed your last message and my reply."
    );
    assert_eq!(
        ask(&api, &gw, YURI, YURI, "/stop"),
        "Nothing is running right now."
    );
    assert!(
        ask(&api, &gw, YURI, YURI, "/start").contains("/new"),
        "/start shows the help"
    );

    // The command menu was published.
    let menu = api.calls("setMyCommands");
    assert!(
        menu[0]["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["command"] == "approve"),
        "{menu:?}"
    );
    assert!(
        menu[0]["commands"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["command"] == "personality"),
        "{menu:?}"
    );
    // Typing is sent alongside the turn; under load it can land after the
    // reply, so wait for it instead of checking at once.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while api.calls("sendChatAction").is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!api.calls("sendChatAction").is_empty(), "typing shown");

    // A group: chatter is ignored, a mention, a reply or /cmd@bot is answered.
    api.push_text(GROUP, YURI, "just chatting among ourselves");
    let handle = format!("@{}", api.username());
    let text = format!("{handle} hi there");
    api.push_message(
        GROUP,
        YURI,
        json!({"text": text, "entities": [{"type": "mention", "offset": 0, "length": handle.len()}]}),
    );
    let deadline = Instant::now() + WAIT;
    while replies(&api, GROUP).is_empty() {
        assert!(
            Instant::now() < deadline,
            "no group reply; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(800));
    let group = replies(&api, GROUP);
    assert_eq!(group.len(), 1, "only the mention is answered: {group:?}");
    // Who said it rides in front, in group rooms.
    assert_eq!(group[0].text, "echo: [user5|5] hi there");
    let command = format!("/new{handle}");
    assert!(
        ask(&api, &gw, GROUP, YURI, &command).starts_with("Started a new conversation"),
        "/cmd@bot works in groups"
    );

    // Strangers: told no in private, ignored in groups.
    assert_eq!(
        ask(&api, &gw, MALLORY, MALLORY, "hello"),
        "Not allowed: sender not allowed."
    );
    let before = replies(&api, GROUP).len();
    api.push_message(
        GROUP,
        MALLORY,
        json!({"text": text, "entities": [{"type": "mention", "offset": 0, "length": handle.len()}]}),
    );
    stays_quiet(&api, GROUP, before);

    // A voice note without speech-to-text says so.
    let before = replies(&api, YURI).len();
    api.push_message(
        YURI,
        YURI,
        json!({"voice": {"file_id": "v1", "duration": 2, "file_size": 1000}}),
    );
    let deadline = Instant::now() + WAIT;
    loop {
        let now = replies(&api, YURI);
        if now.len() > before {
            assert!(
                now[before].text.contains("speech-to-text"),
                "{}",
                now[before].text
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no voice answer; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!gw.log().contains(TOKEN), "the token is never logged");
}

/// The `/` menus published so far: the command names of each.
fn menus(api: &FakeBotApi) -> Vec<Vec<String>> {
    api.calls("setMyCommands")
        .iter()
        .map(|call| {
            call["commands"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|c| c["command"].as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn reloading_skills_republishes_the_menu_only_when_it_changed() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-menu-reload");
    let gw = start(&api, &dir, &echo_model());
    assert_eq!(ask(&api, &gw, YURI, YURI, "warm up"), "echo: warm up");
    assert_eq!(menus(&api).len(), 1, "published at start");
    assert!(!menus(&api)[0].contains(&"lisbon_trip".to_string()));
    // A skill is added while the gateway runs.
    let skill = dir.join("home/skills/lisbon-trip/SKILL.md");
    std::fs::create_dir_all(skill.parent().unwrap()).unwrap();
    std::fs::write(
        &skill,
        "---\nname: lisbon-trip\ndescription: Plan a trip to Lisbon.\n---\nBook, pack, go.\n",
    )
    .unwrap();
    let reply = ask(&api, &gw, YURI, YURI, "/reload_skills");
    assert!(reply.contains("Skills reloaded"), "{reply}");
    assert!(
        reply.contains("The Telegram / menu is being updated."),
        "{reply}"
    );
    let deadline = Instant::now() + WAIT;
    while menus(&api).len() < 2 {
        assert!(
            Instant::now() < deadline,
            "the menu was not published again"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        menus(&api)[1].contains(&"lisbon_trip".to_string()),
        "{:?}",
        menus(&api)[1]
    );
    // Nothing changed since: nothing is published.
    let reply = ask(&api, &gw, YURI, YURI, "/reload_skills");
    assert!(!reply.contains("menu"), "{reply}");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(menus(&api).len(), 2);
}

/// A model endpoint that refuses every request with HTTP 400 and its words.
fn refusing_model() -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 65536];
            let _ = stream.read(&mut buf);
            let body = r#"{"error":{"message":"Invalid request: this conversation is malformed"}}"#;
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
        }
    });
    url
}

#[test]
fn a_refused_request_is_explained_instead_of_asking_for_a_resend() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-refused");
    let gw = start(&api, &dir, &refusing_model());
    let reply = ask(&api, &gw, YURI, YURI, "hello");
    assert!(reply.contains("rejected this request"), "{reply}");
    assert!(
        reply.contains("this conversation is malformed"),
        "the provider's words: {reply}"
    );
    assert!(reply.contains("/new"), "the way out: {reply}");
    let all: Vec<String> = api.sent_to(YURI).into_iter().map(|s| s.text).collect();
    assert!(
        !all.iter().any(|t| t.contains("please resend")),
        "no generic notice: {all:?}"
    );
    // The full error is in the log.
    let log = std::fs::read_to_string(dir.join("serve.log")).unwrap_or_default();
    assert!(log.contains("turn failed"), "{log}");
}

#[test]
fn stop_cuts_a_running_turn_short() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-stop");
    let gw = start(&api, &dir, &echo_model());
    assert_eq!(ask(&api, &gw, YURI, YURI, "warm up"), "echo: warm up");
    api.push_text(YURI, YURI, "a slow question");
    std::thread::sleep(Duration::from_millis(1500));
    let started = Instant::now();
    assert_eq!(ask(&api, &gw, YURI, YURI, "/stop"), "Stopped.");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stopped before the answer"
    );
    assert_eq!(
        ask(&api, &gw, YURI, YURI, "still there?"),
        "echo: still there?"
    );
}

#[test]
fn probe_and_doctor_never_print_the_token() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-probe");
    let env = [
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", "5, @Alice".to_string()),
        ("DISCORD_BOT_TOKEN", "discord-secret-token".to_string()),
        ("DISCORD_ALLOWED_USERS", "284102345871466496".to_string()),
    ];
    let (ok, out, err) = chat_support::run(&dir, &env, &["telegram", "probe"]);
    assert!(ok, "{out}\n{err}");
    assert!(
        out.contains("@oscar_test_bot") && out.contains("id 99"),
        "{out}"
    );
    assert!(out.contains("5, @alice"), "{out}");
    let (ok, out, err) = chat_support::run(&dir, &env, &["doctor"]);
    assert!(ok, "{out}\n{err}");
    let line = |name: &str| {
        out.lines()
            .find(|l| l.starts_with(name))
            .unwrap_or_else(|| panic!("no {name} line: {out}"))
            .to_string()
    };
    assert!(line("telegram").contains("token set"), "{out}");
    assert!(line("telegram").contains("@alice"), "{out}");
    assert!(line("discord").contains("284102345871466496"), "{out}");
    for secret in [TOKEN, "discord-secret-token"] {
        assert!(
            !out.contains(secret) && !err.contains(secret),
            "{out}\n{err}"
        );
    }
    // Not configured: says how to turn it on.
    let (_, out, _) = chat_support::run(&dir, &[], &["doctor"]);
    assert!(out.contains("TELEGRAM_BOT_TOKEN not set"), "{out}");
    // A refused token is an error that does not echo it.
    let wrong = [
        ("TELEGRAM_BOT_TOKEN", "1:refused-token-value".to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
    ];
    let (ok, out, err) = chat_support::run(&dir, &wrong, &["telegram", "probe"]);
    assert!(!ok);
    assert!(err.contains("401"), "{err}");
    assert!(!out.contains("refused-token-value") && !err.contains("refused-token-value"));
}

#[test]
fn approval_buttons_count_only_for_allowed_users() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-approve");
    let gw = start(&api, &dir, &two_writes_model());

    api.push_text(YURI, YURI, "write two files");
    let prompt = api.wait_sent("approval prompt", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("Approval needed for write_file") && s.markup.is_some()
    });
    let buttons = prompt.buttons();
    let labels: Vec<&str> = buttons.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(
        labels,
        vec!["✅ Allow once", "🔁 Allow for this session", "❌ Deny"]
    );
    assert!(prompt.text.contains("/approve"), "{}", prompt.text);
    let data = |label: &str| {
        buttons
            .iter()
            .find(|(l, _)| l.contains(label))
            .map(|(_, d)| d.clone())
            .unwrap()
    };

    // Someone not on the list presses "allow": refused, still waiting.
    api.press(MALLORY, &prompt, &data("once"));
    let deadline = Instant::now() + WAIT;
    while api.calls("answerCallbackQuery").is_empty() {
        assert!(
            Instant::now() < deadline,
            "press not answered; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let answer = &api.calls("answerCallbackQuery")[0];
    assert!(
        answer["text"]
            .as_str()
            .unwrap()
            .contains("not on this bot's list"),
        "{answer}"
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !dir.join("ws/a.txt").exists(),
        "a stranger approved nothing"
    );
    let still = api.sent().into_iter().find(|s| s.id == prompt.id).unwrap();
    assert!(
        still.markup.is_some(),
        "the buttons stay for the right person"
    );

    // The allowed user allows it for the session: no second prompt.
    api.press(YURI, &still, &data("session"));
    api.wait_sent("final reply", WAIT, &|| gw.log(), |s| s.text == "done");
    let prompts = api
        .sent()
        .iter()
        .filter(|s| s.text.starts_with("Approval needed"))
        .count();
    assert_eq!(
        prompts, 1,
        "the second write was covered by the session grant"
    );
    let decided = api.sent().into_iter().find(|s| s.id == prompt.id).unwrap();
    assert!(decided.markup.is_none(), "buttons removed once decided");
    assert!(
        decided.text.ends_with("🔁 Allowed for this session."),
        "{}",
        decided.text
    );
    assert_eq!(std::fs::read_to_string(dir.join("ws/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(dir.join("ws/b.txt")).unwrap(), "b");

    // Live progress: one silent status message, edited as the turn ran;
    // each call shows its path, never the file's content.
    let activity: Vec<Sent> = api
        .sent()
        .into_iter()
        .filter(|s| {
            s.silent && !s.text.starts_with("Approval needed") && s.text.contains("write_file")
        })
        .collect();
    assert_eq!(activity.len(), 1, "{activity:?}");
    assert!(!activity[0].edits.is_empty(), "edited while running");
    assert_eq!(
        activity[0].text.matches("write_file: \"").count(),
        2,
        "{}",
        activity[0].text
    );
    assert!(
        activity[0].text.contains("write_file: \"a.txt\" ✓")
            && activity[0].text.contains("write_file: \"b.txt\" ✓"),
        "each call with its path: {}",
        activity[0].text
    );
    assert!(!activity[0].text.contains("content"));
}

/// With approvals at `auto` only a dangerous command asks. Its prompt has
/// the three buttons and says what "for this session" covers and for how
/// long; pressed, calls of that kind run without asking and the chat is
/// told why, and another kind asks with the three buttons again.
#[test]
fn a_dangerous_command_is_allowed_for_the_session_with_its_button() {
    use chat_support::{GRANT_NOTE, THREE_BUTTONS, dangerous_model, until, work_folder};
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-danger-session");
    let gw = start_with(&api, &dir, &dangerous_model(), &[("OSCAR_APPROVE", "auto")]);
    let asked = || -> Vec<Sent> {
        api.sent()
            .into_iter()
            .filter(|s| s.text.starts_with("Approval needed for bash"))
            .collect()
    };
    let ran = || {
        api.sent()
            .iter()
            .filter(|s| s.text.starts_with("tool said:"))
            .count()
    };
    let labels = |prompt: &Sent| -> Vec<String> {
        prompt
            .buttons()
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    };
    let button = |prompt: &Sent, label: &str| -> String {
        let buttons = prompt.buttons();
        let (_, data) = buttons.iter().find(|(l, _)| l.contains(label)).unwrap();
        data.clone()
    };

    let build = work_folder(&dir, "build");
    api.push_text(YURI, YURI, "clean the build");
    until("the prompt", &gw, || {
        asked().first().is_some_and(|s| s.markup.is_some())
    });
    let prompt = asked().remove(0);
    assert_eq!(labels(&prompt), THREE_BUTTONS);
    assert!(
        prompt.text.contains("⚠️ dangerous: recursive delete"),
        "{}",
        prompt.text
    );
    assert!(
        prompt
            .text
            .contains("🔁 allows recursive delete for the rest of the session"),
        "{}",
        prompt.text
    );
    assert!(!prompt.text.contains("every time"), "{}", prompt.text);
    assert!(build.exists(), "nothing ran before the answer");
    api.press(YURI, &prompt, &button(&prompt, "session"));
    until("the first run", &gw, || ran() == 1);
    assert!(!build.exists());

    // The same kind again: no question, and the chat is told why.
    let dist = work_folder(&dir, "dist");
    api.push_text(YURI, YURI, "clean the dist");
    until("the second run", &gw, || ran() == 2);
    assert!(!dist.exists());
    assert_eq!(asked().len(), 1, "covered by the grant");
    until("the note", &gw, || {
        api.sent().iter().any(|s| s.text == GRANT_NOTE)
    });

    // Another kind asks, with the three buttons.
    api.push_text(YURI, YURI, "open the permissions");
    until("the second prompt", &gw, || {
        asked().get(1).is_some_and(|s| s.markup.is_some())
    });
    let second = asked().remove(1);
    assert_eq!(labels(&second), THREE_BUTTONS);
    assert!(
        second.text.contains(
            "🔁 allows recursive permission or ownership change for the rest of the session"
        ),
        "{}",
        second.text
    );
    api.press(YURI, &second, &button(&second, "Deny"));
    until("the refusal", &gw, || ran() == 3);
}

/// A prompt nobody answers: when its time is up the buttons are gone and
/// the prompt says it expired and was denied; a late press on what a
/// client still shows approves nothing.
#[test]
fn an_approval_nobody_answered_loses_its_buttons_and_says_it_expired() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-expired");
    let gw = start_with(
        &api,
        &dir,
        &two_writes_model(),
        &[("OSCAR_APPROVAL_TIMEOUT", "5")],
    );
    let note = "⌛ No answer within 5 s, so it was not run. You can still answer: see below.";

    api.push_text(YURI, YURI, "write two files");
    let prompt = api.wait_sent("approval prompt", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("Approval needed for write_file") && s.markup.is_some()
    });
    assert!(prompt.text.contains("⏳ 5 s to answer"), "{}", prompt.text);
    let allow = prompt.buttons()[0].1.clone();

    // Nobody answers: the prompt itself changes.
    let expired = api.wait_sent("the prompt marked as expired", WAIT, &|| gw.log(), |s| {
        s.id == prompt.id && s.markup.is_none()
    });
    assert!(
        expired.text.starts_with("Approval needed for write_file") && expired.text.ends_with(note),
        "{}",
        expired.text
    );

    // A client that still shows the old buttons: the press is answered,
    // and nothing is approved by it.
    let before = api.calls("answerCallbackQuery").len();
    api.press(YURI, &prompt, &allow);
    let deadline = Instant::now() + WAIT;
    while api.calls("answerCallbackQuery").len() == before {
        assert!(
            Instant::now() < deadline,
            "press not answered; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    let answer = api.calls("answerCallbackQuery").pop().unwrap();
    assert!(
        answer["text"]
            .as_str()
            .unwrap()
            .contains("no longer waiting"),
        "{answer}"
    );

    // The turn goes on (the model asks for the second file, which runs
    // out the same way) and ends; nothing was written.
    api.wait_sent("final reply", WAIT, &|| gw.log(), |s| s.text == "done");
    assert!(!dir.join("ws/a.txt").exists() && !dir.join("ws/b.txt").exists());
    let deadline = Instant::now() + WAIT;
    loop {
        let prompts: Vec<Sent> = api
            .sent()
            .into_iter()
            .filter(|s| s.text.starts_with("Approval needed"))
            .collect();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        if prompts
            .iter()
            .all(|p| p.markup.is_none() && p.text.ends_with(note))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "a prompt kept its buttons: {prompts:?}\nlog:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    // The chat is still told in a message of its own, as before.
    assert_eq!(
        api.sent()
            .iter()
            .filter(|s| s
                .text
                .starts_with("⌛ No answer within 5 s: write_file was not run.\n"))
            .count(),
        2
    );
}

/// The question stays open with buttons of its own: ✅ hours later runs
/// the call, once, and the buttons go. Somebody who may not answer
/// approvals runs nothing.
#[test]
fn a_late_press_on_an_open_question_runs_the_call() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-late");
    let old = dir.join("ws/old-builds");
    std::fs::create_dir_all(&old).unwrap();
    let model = scripted(|body: &Value| {
        if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
            return json!({"content": "Cleaning"});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        if messages.last().is_some_and(|m| m["role"] == "tool") {
            return json!({"content": "done"});
        }
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
            "function": {"name": "bash",
                "arguments": json!({"command": "rm -rf old-builds"}).to_string()}}]})
    });
    let gw = start_with(
        &api,
        &dir,
        &model,
        &[("OSCAR_APPROVAL_TIMEOUT", "5"), ("OSCAR_APPROVE", "auto")],
    );
    api.push_text(YURI, YURI, "clean up old builds");
    let question = api.wait_sent("the open question", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("⌛ No answer within 5 s: bash") && s.markup.is_some()
    });
    api.wait_sent("the turn goes on", WAIT, &|| gw.log(), |s| s.text == "done");
    assert!(old.exists());
    let labels: Vec<String> = question.buttons().iter().map(|b| b.0.clone()).collect();
    assert_eq!(
        labels,
        ["✅ Run it", "🔁 Allow for this session", "❌ Leave it"]
    );
    let yes = question.buttons()[0].clone();

    api.press(MALLORY, &question, &yes.1);
    std::thread::sleep(Duration::from_secs(2));
    assert!(old.exists(), "a stranger's press runs nothing");

    api.press(YURI, &question, &yes.1);
    let closed = api.wait_sent("the question closed", WAIT, &|| gw.log(), |s| {
        s.id == question.id && s.markup.is_none()
    });
    assert!(closed.text.ends_with("✅ Allowed once."), "{}", closed.text);
    let deadline = Instant::now() + WAIT;
    while old.exists() {
        assert!(Instant::now() < deadline, "it did not run:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(100));
    }
    let prompts = api
        .sent()
        .into_iter()
        .filter(|s| s.text.starts_with("Approval needed"))
        .count();
    assert_eq!(prompts, 1);
}

#[test]
fn a_clarify_choice_is_a_button() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-clarify");
    let gw = start(&api, &dir, &clarify_model());

    api.push_text(YURI, YURI, "deploy it");
    let question = api.wait_sent("question", WAIT, &|| gw.log(), |s| {
        s.text.contains("Deploy where?") && s.markup.is_some()
    });
    let buttons = question.buttons();
    let labels: Vec<&str> = buttons.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, vec!["1. staging", "2. production", "Skip"]);
    // A stranger's press does not answer.
    api.press(MALLORY, &question, &buttons[0].1);
    std::thread::sleep(Duration::from_millis(800));
    api.press(YURI, &question, &buttons[1].1);
    api.wait_sent("answer", WAIT, &|| gw.log(), |s| {
        s.text == "answer: production (submitted)"
    });
    let asked = api
        .sent()
        .into_iter()
        .find(|s| s.id == question.id)
        .unwrap();
    assert!(asked.markup.is_none());
    assert!(asked.text.ends_with("Answer: production"), "{}", asked.text);
}

#[test]
fn a_restart_answers_nothing_twice_and_long_replies_are_split() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-restart");
    let model = echo_model();
    let mut gw = start(&api, &dir, &model);

    assert_eq!(ask(&api, &gw, YURI, YURI, "hello"), "echo: hello");
    let before = replies(&api, YURI).len();
    api.push_text(YURI, YURI, "a long answer please");
    let deadline = Instant::now() + WAIT;
    let long = loop {
        let now = replies(&api, YURI);
        if now.last().is_some_and(|s| s.text.ends_with("end")) {
            break now[before..].to_vec();
        }
        assert!(
            Instant::now() < deadline,
            "no long reply; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(long.len() >= 3, "split into {} messages", long.len());
    assert!(long[0].text.starts_with("start"));
    for piece in &long {
        assert!(piece.text.chars().count() <= 4096, "{}", piece.text.len());
    }

    // Down for a while; a message arrives meanwhile.
    gw.stop();
    api.push_text(YURI, YURI, "while you were away");
    let gw = start(&api, &dir, &model);
    let deadline = Instant::now() + WAIT;
    while !replies(&api, YURI)
        .iter()
        .any(|s| s.text == "echo: while you were away")
    {
        assert!(
            Instant::now() < deadline,
            "missed message lost; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(2500));
    let all = replies(&api, YURI);
    let count = |text: &str| all.iter().filter(|s| s.text == text).count();
    assert_eq!(count("echo: hello"), 1, "{all:?}");
    assert_eq!(count("echo: while you were away"), 1, "{all:?}");
    assert_eq!(
        all.iter().filter(|s| s.text.starts_with("start")).count(),
        1,
        "the long reply was not sent again"
    );
}

/// A skill turned off on Telegram only (`skills_disabled_telegram`): not in
/// the `/` menu, not in the prompt's skill index, and its command is
/// refused, naming the setting; the skill left on is offered as before.
#[test]
fn a_skill_turned_off_on_telegram_is_out_of_its_menu_prompt_and_commands() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("tg-skills-off");
    for (name, about) in [("lisbon-trip", "Lisbon"), ("porto-trip", "Porto")] {
        let file = dir.join(format!("home/skills/{name}/SKILL.md"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(
            &file,
            format!(
                "---\nname: {name}\ndescription: Plan a trip to {about}.\n---\nBook, pack, go.\n"
            ),
        )
        .unwrap();
    }
    // The model says which skills its prompt's index offers.
    let model = chat_support::scripted(|body| {
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        let offered: Vec<&str> = ["lisbon-trip", "porto-trip"]
            .into_iter()
            .filter(|n| system.contains(&format!("- {n}:")))
            .collect();
        json!({"content": format!("index: {}", offered.join(" "))})
    });
    let gw = start_with(
        &api,
        &dir,
        &model,
        &[("OSCAR_SKILLS_DISABLED_TELEGRAM", "lisbon-trip")],
    );
    assert_eq!(
        ask(&api, &gw, YURI, YURI, "which skills?"),
        "index: porto-trip"
    );
    let menu = menus(&api);
    assert!(
        menu[0].contains(&"porto_trip".to_string())
            && !menu[0].contains(&"lisbon_trip".to_string()),
        "{menu:?}"
    );
    let refused = ask(&api, &gw, YURI, YURI, "/lisbon_trip plan it");
    assert!(
        refused.contains("Skill not loaded") && refused.contains("skills_disabled_telegram"),
        "{refused}"
    );
}

//! Typing while Oscar works, in a chat gateway: `oscar telegram serve`
//! against the fake Bot API and a model that streams slowly, so redirects,
//! the queue, side questions, goals and streamed replies can be watched.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{Proc, fresh_dir, run, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const TOKEN: &str = "424242:fake-telegram-token-xyz";
const YURI: i64 = 5;
const WAIT: Duration = Duration::from_secs(40);

/// The slow reply, streamed a word every 600 ms.
const SLOW: [&str; 9] = [
    "Working ",
    "on ",
    "the ",
    "slow ",
    "question ",
    "now, ",
    "step ",
    "by ",
    "step.",
];

fn slow_text() -> String {
    SLOW.concat()
}

/// A model server. A last user message with "slow" streams [`SLOW`]; a
/// side question answers "aside: the port is 8080"; the goal judge says
/// "blocked" for a goal that needs a password, otherwise "not done" the
/// first time and "done" after; anything else is echoed.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let judged = Arc::new(AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { break };
            let judged = judged.clone();
            std::thread::spawn(move || serve(stream, &judged));
        }
    });
    url
}

fn serve(mut stream: std::net::TcpStream, judged: &AtomicUsize) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 65536];
    let start = loop {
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
                break p + 4;
            }
        }
    };
    let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_default();
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let system = messages
        .first()
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string();
    let last = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string();
    let chunks: Vec<(String, u64)> = if system.contains("standing goal has been reached") {
        let verdict = if last.contains("needs the password") {
            json!({"done": false, "blocked": true, "reason": "it needs your password"})
        } else if judged.fetch_add(1, Ordering::SeqCst) == 0 {
            json!({"done": false, "reason": "only one step done", "next": "do step two"})
        } else {
            json!({"done": true, "reason": "both steps done"})
        };
        vec![(verdict.to_string(), 0)]
    } else if last == "is the skill loaded?" {
        vec![(
            format!("skill loaded: {}", system.contains("MARKER-SKILL-BODY")),
            0,
        )]
    } else if system.contains("side question") {
        vec![("aside: the port is 8080".into(), 0)]
    } else if last.contains("slow") && !last.contains("interrupted") {
        SLOW.iter().map(|w| (w.to_string(), 600)).collect()
    } else {
        vec![(format!("echo: {last}"), 0)]
    };
    let _ = stream.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n",
    );
    for (text, delay) in chunks {
        std::thread::sleep(Duration::from_millis(delay));
        let chunk = json!({"choices": [{"delta": {"content": text}}]});
        if stream
            .write_all(format!("data: {chunk}\n\n").as_bytes())
            .is_err()
        {
            return;
        }
        let _ = stream.flush();
    }
    let _ = stream.write_all(b"data: [DONE]\n\n");
}

fn start(api: &FakeBotApi, dir: &Path, url: &str, extra: &[(&str, &str)]) -> Proc {
    let mut env = vec![
        ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ];
    for (k, v) in extra {
        env.push((k, v.to_string()));
    }
    spawn(dir, url, &env, &["telegram", "serve"])
}

/// Replies (not status, notices or prompts, which are sent silently).
fn replies(api: &FakeBotApi) -> Vec<Sent> {
    api.sent_to(YURI)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

/// Everything sent to the chat, notices included.
fn everything(api: &FakeBotApi) -> Vec<String> {
    api.sent_to(YURI).into_iter().map(|s| s.text).collect()
}

/// Wait until a reply after the first `before` satisfies `want`.
fn wait_for(
    api: &FakeBotApi,
    gw: &Proc,
    before: usize,
    what: &str,
    want: impl Fn(&Sent) -> bool,
) -> Sent {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = replies(api).into_iter().skip(before).find(|s| want(s)) {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "no {what}; sent: {:#?}\nlog:\n{}",
            api.sent_to(YURI),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Wait until anything sent (notices too) contains `needle`.
fn wait_for_text(api: &FakeBotApi, gw: &Proc, needle: &str) {
    let deadline = Instant::now() + WAIT;
    while !everything(api).iter().any(|t| t.contains(needle)) {
        assert!(
            Instant::now() < deadline,
            "nothing with {needle:?}; sent: {:#?}\nlog:\n{}",
            everything(api),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The reply to a message, once the gateway is up.
fn warm_up(api: &FakeBotApi, gw: &Proc) {
    api.push_text(YURI, YURI, "hello");
    wait_for(api, gw, 0, "warm-up reply", |s| s.text == "echo: hello");
}

#[test]
fn a_slow_reply_is_posted_early_and_edited_into_place() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-stream");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "a slow one please");
    let reply = wait_for(&api, &gw, before, "the streamed reply", |s| {
        s.text == slow_text()
    });
    assert!(
        !reply.edits.is_empty(),
        "posted before it was finished, then edited: {reply:?}"
    );
    // The first post was a part of it, marked as still being written.
    let posted: Vec<String> = api
        .calls("sendMessage")
        .iter()
        .filter_map(|c| c["text"].as_str().map(str::to_string))
        .filter(|t| t.starts_with("Working"))
        .collect();
    assert_eq!(posted.len(), 1, "{posted:?}");
    assert!(posted[0].ends_with(" …"), "{posted:?}");
    assert!(slow_text().starts_with(posted[0].trim_end_matches(" …")));
    // One message for the reply, not a second copy at the end.
    std::thread::sleep(Duration::from_millis(1500));
    let after: Vec<String> = replies(&api)
        .into_iter()
        .skip(before)
        .map(|s| s.text)
        .collect();
    assert_eq!(after, vec![slow_text()], "{after:?}");
}

#[test]
fn streaming_can_be_switched_off_per_platform() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-nostream");
    let gw = start(&api, &dir, &model(), &[("TELEGRAM_STREAMING", "off")]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "a slow one please");
    let reply = wait_for(&api, &gw, before, "the reply", |s| s.text == slow_text());
    assert!(reply.edits.is_empty(), "sent whole: {reply:?}");
}

#[test]
fn a_message_sent_while_busy_redirects_the_turn() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-redirect");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "a slow question");
    std::thread::sleep(Duration::from_millis(1500));
    let sent_at = Instant::now();
    api.push_text(YURI, YURI, "never mind, just say hi");
    let reply = wait_for(&api, &gw, before, "the redirected reply", |s| {
        s.text.contains("never mind, just say hi")
    });
    assert!(
        reply.text.contains("The user interrupted you"),
        "the model was told it was interrupted: {}",
        reply.text
    );
    assert!(
        sent_at.elapsed() < Duration::from_secs(5),
        "the slow reply was not waited for"
    );
    // The slow reply never came whole, and the redirect got no turn of its
    // own: one turn, not two.
    std::thread::sleep(Duration::from_secs(4));
    let after = replies(&api);
    assert!(!after.iter().any(|s| s.text == slow_text()), "{:#?}", after);
    assert_eq!(
        after
            .iter()
            .filter(|s| s.text.contains("never mind, just say hi"))
            .count(),
        1,
        "{after:#?}"
    );
}

#[test]
fn queue_mode_folds_a_burst_lists_and_clears_the_queue() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-queue");
    let gw = start(
        &api,
        &dir,
        &model(),
        &[
            ("OSCAR_BUSY_INPUT_MODE", "queue"),
            ("TELEGRAM_STREAMING", "off"),
        ],
    );
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "a slow question");
    std::thread::sleep(Duration::from_millis(1200));
    api.push_text(YURI, YURI, "first");
    api.push_text(YURI, YURI, "second");
    std::thread::sleep(Duration::from_millis(1500));
    api.push_text(YURI, YURI, "/queue");
    let listing = wait_for(&api, &gw, before, "the queue", |s| {
        s.text.contains("waiting")
    });
    assert!(
        listing.text.contains("1. first") && listing.text.contains("2. second"),
        "{}",
        listing.text
    );
    // After the slow turn, the burst runs as one turn.
    let folded = wait_for(&api, &gw, before, "the folded turn", |s| {
        s.text.starts_with("echo: first")
    });
    assert!(folded.text.contains("second"), "{}", folded.text);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !replies(&api).iter().any(|s| s.text == "echo: second"),
        "never a turn of its own"
    );

    // `/queue clear` drops what waits.
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "another slow question");
    std::thread::sleep(Duration::from_millis(1200));
    api.push_text(YURI, YURI, "/queue never run this");
    std::thread::sleep(Duration::from_millis(1500));
    api.push_text(YURI, YURI, "/queue clear");
    wait_for(&api, &gw, before, "the clear", |s| {
        s.text == "Dropped 1 queued message(s)."
    });
    wait_for(&api, &gw, before, "the slow reply", |s| {
        s.text == slow_text()
    });
    std::thread::sleep(Duration::from_millis(2000));
    assert!(
        !replies(&api)
            .iter()
            .any(|s| s.text.contains("never run this")),
        "{:#?}",
        replies(&api)
    );
}

#[test]
fn the_queue_survives_a_restart() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-restart");
    let url = model();
    let env = [
        ("OSCAR_BUSY_INPUT_MODE", "queue"),
        ("TELEGRAM_STREAMING", "off"),
    ];
    let mut gw = start(&api, &dir, &url, &env);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "a slow question");
    std::thread::sleep(Duration::from_millis(1200));
    api.push_text(YURI, YURI, "after the restart");
    // The queued message is in the ledger once the gateway has seen it.
    std::thread::sleep(Duration::from_millis(1500));
    gw.stop();
    let before = replies(&api).len();
    let gw = start(&api, &dir, &url, &env);
    wait_for_text(&api, &gw, "I was interrupted");
    wait_for(&api, &gw, before, "the queued message's turn", |s| {
        s.text == "echo: after the restart"
    });
}

#[test]
fn btw_answers_aside_while_the_turn_runs() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-btw");
    let gw = start(&api, &dir, &model(), &[("TELEGRAM_STREAMING", "off")]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "a slow question");
    std::thread::sleep(Duration::from_millis(1200));
    api.push_text(YURI, YURI, "/btw which port did we pick?");
    let aside = wait_for(&api, &gw, before, "the side answer", |s| {
        s.text.contains("aside: the port is 8080")
    });
    let slow = wait_for(&api, &gw, before, "the slow reply", |s| {
        s.text == slow_text()
    });
    assert!(aside.id < slow.id, "the answer came while the turn ran");
}

#[test]
fn steer_before_any_tool_is_taken_and_follows_a_turn_that_ran_none() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-steer");
    let gw = start(&api, &dir, &model(), &[("TELEGRAM_STREAMING", "off")]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "a slow question");
    std::thread::sleep(Duration::from_millis(1200));
    // Taken by the running turn (no "queued" reply); the turn runs no
    // tool, so it hands the steer back and it runs right after.
    api.push_text(YURI, YURI, "/steer use tabs");
    wait_for(&api, &gw, before, "the slow reply", |s| {
        s.text == slow_text()
    });
    wait_for(&api, &gw, before, "the steer's turn", |s| {
        s.text == "echo: use tabs"
    });
}

#[test]
fn a_goal_carries_on_until_the_judge_says_it_is_done() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-goal");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "/goal finish both steps");
    wait_for_text(&api, &gw, "Goal set: finish both steps");
    wait_for_text(
        &api,
        &gw,
        "Goal not reached yet: only one step done; carrying on (1/20)",
    );
    wait_for_text(&api, &gw, "Goal reached: both steps done");
    // The judge runs inside the turn; its reply goes out right after.
    let goal_turns = || -> Vec<String> {
        replies(&api)
            .into_iter()
            .map(|s| s.text)
            .filter(|t| t.contains("Standing goal"))
            .collect()
    };
    let deadline = Instant::now() + WAIT;
    while goal_turns().len() < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(1500));
    let turns = goal_turns();
    assert_eq!(turns.len(), 2, "the first turn and one more: {turns:#?}");
    api.push_text(YURI, YURI, "/goal");
    wait_for_text(&api, &gw, "No goal is set");
}

#[test]
fn a_goal_that_cannot_go_on_without_you_pauses_at_once() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-goal-blocked");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    api.push_text(YURI, YURI, "/goal log in, it needs the password");
    wait_for_text(
        &api,
        &gw,
        "Goal paused, it cannot go on without you: it needs your password.",
    );
    std::thread::sleep(Duration::from_millis(1500));
    let goal_turns: Vec<String> = replies(&api)
        .into_iter()
        .map(|s| s.text)
        .filter(|t| t.contains("Standing goal"))
        .collect();
    assert_eq!(
        goal_turns.len(),
        1,
        "the first turn only, none after the judge said blocked: {goal_turns:#?}"
    );
    assert!(
        !replies(&api).iter().any(|s| s.text.contains("carrying on")),
        "a blocked goal does not carry on"
    );
}

#[test]
fn the_approval_mode_changes_for_the_conversation_without_a_restart() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-approvals");
    // Started in `ask` (the default is `auto`, see below).
    let gw = start(&api, &dir, &model(), &[("OSCAR_APPROVE", "ask")]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "/approvals");
    wait_for(&api, &gw, before, "the mode", |s| {
        s.text.starts_with("approvals ask for this session")
    });
    api.push_text(YURI, YURI, "/approvals never");
    wait_for(&api, &gw, before, "the change", |s| {
        s.text.starts_with("approvals never for this session")
    });
    api.push_text(YURI, YURI, "/status");
    wait_for(&api, &gw, before, "the status", |s| {
        s.text
            .contains("never — anything that needs approval is refused")
    });
    api.push_text(YURI, YURI, "/approvals sometimes");
    wait_for(&api, &gw, before, "the refusal", |s| {
        s.text.contains("is not ask, auto, never or yolo")
    });
    // Not saved: the configuration is untouched.
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(!config.contains("never"), "{config}");
}

#[test]
fn approvals_are_auto_by_default_and_yolo_is_a_mode_of_its_own() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-yolo");
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "/approvals");
    wait_for(&api, &gw, before, "the default mode", |s| {
        s.text.starts_with("approvals auto for this session")
    });
    api.push_text(YURI, YURI, "/approvals ask");
    wait_for(&api, &gw, before, "ask", |s| {
        s.text.starts_with("approvals ask for this session")
    });
    api.push_text(YURI, YURI, "/yolo");
    let reply = wait_for(&api, &gw, before, "yolo", |s| {
        s.text.starts_with("approvals yolo for this session")
    });
    // It says what runs now, what still asks, and the way back.
    assert!(
        reply.text.contains("dangerous ones too")
            && reply.text.contains("Still asked")
            && reply.text.contains("approvals auto"),
        "{}",
        reply.text
    );
    api.push_text(YURI, YURI, "/status");
    wait_for(&api, &gw, before, "the status", |s| {
        s.text.contains("yolo — commands run without asking")
    });
    // `/yolo off` goes back to auto; `/approvals yolo` is `/yolo`.
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "/yolo off");
    wait_for(&api, &gw, before, "yolo off", |s| {
        s.text.starts_with("approvals auto for this session")
    });
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "/approvals yolo");
    wait_for(&api, &gw, before, "approvals yolo", |s| {
        s.text.starts_with("approvals yolo for this session")
    });
    // Not saved: the configuration is untouched.
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(!config.contains("yolo"), "{config}");
}

#[test]
fn a_skill_runs_as_a_command() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-skill");
    let skill = dir.join("home/skills/deploy-notes");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: deploy-notes\ndescription: How we deploy.\nversion: 1.0.0\n---\n\n# Deploy\n\nMARKER-SKILL-BODY: tag, build, ship.\n",
    )
    .unwrap();
    let gw = start(&api, &dir, &model(), &[]);
    warm_up(&api, &gw);
    let before = replies(&api).len();
    api.push_text(YURI, YURI, "/deploy-notes ship v2");
    let reply = wait_for(&api, &gw, before, "the skill turn", |s| {
        s.text.contains("ship v2")
    });
    assert!(
        reply.text.contains("MARKER-SKILL-BODY"),
        "the skill went with the prompt: {}",
        reply.text
    );
    // Built-in commands win over a skill of the same name.
    api.push_text(YURI, YURI, "/help");
    wait_for(&api, &gw, before, "the help", |s| {
        s.text.contains("/deploy") || s.text.contains("/new")
    });
}

#[test]
fn matrix_streams_a_reply_as_m_text_with_m_replace_edits() {
    use fake_homeserver::FakeHomeserver;
    const ROOM: &str = "!room:test";
    const OSCAR: &str = "@oscar:test";
    const ALICE: &str = "@alice:test";
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, ALICE], false);
    let dir = fresh_dir("busy-matrix");
    let token = hs.login(OSCAR, "OSCARDEV");
    let gw = spawn(
        &dir,
        &model(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", ALICE.to_string()),
        ],
        &["matrix", "serve"],
    );
    hs.inject(
        ROOM,
        ALICE,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "a slow one please"}),
    );
    let deadline = Instant::now() + WAIT;
    let edit = loop {
        let found = hs.timeline(ROOM).into_iter().find(|e| {
            e["sender"] == OSCAR
                && e["content"]["m.relates_to"]["rel_type"] == "m.replace"
                && e["content"]["m.new_content"]["body"] == slow_text().as_str()
        });
        if let Some(found) = found {
            break found;
        }
        assert!(
            Instant::now() < deadline,
            "no final edit; timeline: {:#?}\nlog:\n{}",
            hs.timeline(ROOM),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(edit["content"]["m.new_content"]["msgtype"], "m.text");
    // It edits the reply posted early, an m.text message (not a notice).
    let target = edit["content"]["m.relates_to"]["event_id"]
        .as_str()
        .unwrap();
    let original = hs
        .timeline(ROOM)
        .into_iter()
        .find(|e| e["event_id"] == target)
        .unwrap();
    assert_eq!(original["content"]["msgtype"], "m.text");
    assert!(
        original["content"]["body"]
            .as_str()
            .unwrap()
            .starts_with("Working")
    );
}

#[test]
fn run_and_chat_load_skills_at_launch() {
    let dir = fresh_dir("busy-launch-skill");
    let skill = dir.join("home/skills/deploy-notes");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: deploy-notes\ndescription: How we deploy.\nversion: 1.0.0\n---\n\nMARKER-SKILL-BODY\n",
    )
    .unwrap();
    let url = model();
    let env = [
        ("OPENAI_BASE_URL", url.clone()),
        ("OSCAR_REVIEW", "0".to_string()),
    ];
    let (ok, out, err) = run(
        &dir,
        &env,
        &["run", "--skill", "deploy-notes", "is the skill loaded?"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("skill loaded: true"), "{out}\n{err}");
    let (ok, out, _) = run(&dir, &env, &["run", "is the skill loaded?"]);
    assert!(ok);
    assert!(out.contains("skill loaded: false"), "{out}");
    let (ok, _, err) = run(&dir, &env, &["run", "-s", "no-such-skill", "hi"]);
    assert!(!ok, "an unknown skill is an error");
    assert!(err.contains("no-such-skill"), "{err}");
}

/// Asked to draw with "image follows", it runs `sleep 6` first; a request
/// carrying the "just arrived" note gets "saw the note", one after the tool
/// without it "no note"; the picture's own turn says "picture turn".
fn picture_model() -> String {
    chat_support::scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let text_of = |m: &Value| match &m["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(" "),
            _ => String::new(),
        };
        let last = messages
            .iter()
            .rev()
            .find(|m| m["role"] == "user")
            .map(text_of)
            .unwrap_or_default();
        let ran = messages.iter().any(|m| m["role"] == "tool");
        if last.contains("The user sent a picture") {
            json!({"content": "picture turn"})
        } else if last.contains("just arrived") {
            json!({"content": "saw the note"})
        } else if last.contains("image follows") && !ran {
            json!({"tool_calls": [{"index": 0, "id": "s1", "function": {
                "name": "bash", "arguments": "{\"command\":\"sleep 6\"}"}}]})
        } else if ran {
            let result = messages
                .iter()
                .rev()
                .find(|m| m["role"] == "tool")
                .map(text_of)
                .unwrap_or_default();
            json!({"content": format!("no note ({})", result.chars().take(200).collect::<String>())})
        } else {
            json!({"content": format!("echo: {last}")})
        }
    })
}

#[test]
fn a_picture_that_arrives_mid_turn_is_announced_to_it_and_comes_next() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("busy-picture");
    let gw = start(
        &api,
        &dir,
        &picture_model(),
        &[("TELEGRAM_STREAMING", "off"), ("OSCAR_APPROVE", "auto")],
    );
    warm_up(&api, &gw);
    let before = replies(&api).len();
    // A text and its picture: two messages, the picture while the turn works.
    api.push_text(YURI, YURI, "draw a banner, image follows");
    std::thread::sleep(Duration::from_millis(1500));
    let png = oscar_tools::image_prep::test_png(24, 16);
    api.add_file("pic-1", "photos/p1.png", &png);
    api.push_message(
        YURI,
        YURI,
        json!({"photo": [{"file_id": "pic-1", "file_size": png.len()}]}),
    );
    let told = wait_for(&api, &gw, before, "the turn's reply", |s| {
        s.text == "saw the note" || s.text.starts_with("no note")
    });
    assert_eq!(told.text, "saw the note", "the running turn was told");
    wait_for(&api, &gw, before, "the picture's own turn", |s| {
        s.text == "picture turn"
    });
}

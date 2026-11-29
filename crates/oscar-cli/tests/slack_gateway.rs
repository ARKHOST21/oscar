//! `oscar slack serve` end to end: the real binary against the fake Slack
//! (Socket Mode and the Web API) and a scripted model.

#[path = "../../oscar-slack/tests/fake_slack/mod.rs"]
mod fake_slack;

mod chat_support;

use chat_support::{Proc, echo_model, fresh_dir, spawn, two_writes_model};
use fake_slack::{BOT_USER, FakeSlack, Posted};
use std::path::Path;
use std::time::{Duration, Instant};

const BOT: &str = "xoxb-1111-2222-fakebottokenfakebot";
const APP: &str = "xapp-1-A111-3333-fakeapptokenfakeapp";
/// On the allowed list.
const YURI: &str = "U5";
/// Not on it.
const MALLORY: &str = "U6";
const DM: &str = "D5";
const CHANNEL: &str = "C1";
const FREE: &str = "CFREE";
const WAIT: Duration = Duration::from_secs(30);

fn env(fake: &FakeSlack) -> Vec<(&'static str, String)> {
    vec![
        ("SLACK_BOT_TOKEN", BOT.to_string()),
        ("SLACK_APP_TOKEN", APP.to_string()),
        ("SLACK_API_URL", fake.api.clone()),
    ]
}

fn start(fake: &FakeSlack, dir: &Path, model: &str, extra: &[(&'static str, &str)]) -> Proc {
    let mut vars = env(fake);
    vars.push(("SLACK_ALLOWED_USERS", YURI.to_lowercase()));
    vars.push(("SLACK_FREE_RESPONSE_CHANNELS", FREE.to_string()));
    // These tests answer approvals in the chat: `ask` (the default is
    // `auto`).
    vars.push(("OSCAR_APPROVE", "ask".to_string()));
    for (k, v) in extra {
        vars.push((k, v.to_string()));
    }
    let gw = spawn(dir, model, &vars, &["slack", "serve"]);
    fake.wait_until("Socket Mode connection", WAIT, &|| gw.log(), |f| {
        f.connections() >= 1
    });
    fake.wait_until("the session taken in", WAIT, &|| gw.log(), |_| {
        gw.log().contains("slack: connected as oscar")
    });
    gw
}

fn wait_posted(fake: &FakeSlack, gw: &Proc, what: &str, pred: impl Fn(&Posted) -> bool) -> Posted {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(p) = fake.posted().into_iter().find(|p| pred(p)) {
            return p;
        }
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Send `text` and return the next message posted where the answer goes.
fn ask(
    fake: &FakeSlack,
    gw: &Proc,
    channel: &str,
    thread: Option<&str>,
    user: &str,
    text: &str,
) -> String {
    let before = fake.posted_in(channel, thread).len();
    fake.message(channel, user, text, thread);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = fake.posted_in(channel, thread);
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

#[test]
fn messages_commands_and_channel_rules() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-basic");
    let gw = start(&fake, &dir, &echo_model(), &[("SLACK_AUTO_THREAD", "off")]);

    assert_eq!(ask(&fake, &gw, DM, None, YURI, "hello"), "echo: hello");
    let help = ask(&fake, &gw, DM, None, YURI, "!help");
    assert!(help.contains("!new") && help.contains("!approve"), "{help}");
    let status = ask(&fake, &gw, DM, None, YURI, "!status");
    assert!(status.contains("fake"), "{status}");
    assert!(ask(&fake, &gw, DM, None, YURI, "!new").starts_with("Started a new conversation"));

    // Channels: a mention is answered (once, though Slack sends it twice),
    // chatter is not; a free-response channel needs no mention.
    fake.message(CHANNEL, YURI, "just chatting", None);
    let mention = format!("<@{BOT_USER}> hi there");
    assert_eq!(
        ask(&fake, &gw, CHANNEL, None, YURI, &mention),
        "echo: [name-U5|U5] hi there"
    );
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(
        fake.posted_in(CHANNEL, None).len(),
        1,
        "chatter ignored, one answer"
    );
    assert_eq!(
        ask(&fake, &gw, FREE, None, YURI, "no mention needed"),
        "echo: [name-U5|U5] no mention needed"
    );

    // Strangers: told no in a DM, ignored in channels.
    assert_eq!(
        ask(&fake, &gw, "D6", None, MALLORY, "hello"),
        "Not allowed: sender not allowed."
    );
    fake.message(CHANNEL, MALLORY, &mention, None);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(fake.posted_in(CHANNEL, None).len(), 1);
    // Strangers cost no name lookup; allowed people one.
    assert!(
        !fake.lookups().iter().any(|u| u == MALLORY),
        "{:?}",
        fake.lookups()
    );
    assert!(fake.lookups().iter().any(|u| u == YURI));

    // The working marks are reactions.
    let names: Vec<String> = fake.reactions().into_iter().map(|r| r.2).collect();
    assert!(names.iter().any(|n| n == "eyes"), "{names:?}");
    assert!(names.iter().any(|n| n == "white_check_mark"), "{names:?}");
    for p in fake.posted() {
        assert_eq!(p.body["unfurl_links"], false, "never unfurls: {p:?}");
    }
    fake.wait_until("every envelope acknowledged", WAIT, &|| gw.log(), |f| {
        f.unacked().is_empty()
    });
    assert!(
        !gw.log().contains(BOT) && !gw.log().contains(APP),
        "the tokens are never logged"
    );
}

#[test]
fn a_mention_gets_a_thread_of_its_own() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-thread");
    let gw = start(&fake, &dir, &echo_model(), &[]);
    let ts = fake.message(CHANNEL, YURI, &format!("<@{BOT_USER}> deploy notes"), None);
    let reply = wait_posted(&fake, &gw, "the reply in the thread", |p| {
        p.thread_ts.as_deref() == Some(ts.as_str()) && p.text.starts_with("echo:")
    });
    assert_eq!(reply.channel, CHANNEL);
    assert_eq!(reply.text, "echo: [name-U5|U5] deploy notes");
    assert!(
        fake.posted_in(CHANNEL, None).is_empty(),
        "nothing at the top of the channel"
    );
    // In the thread, no mention is needed.
    let follow = ask(&fake, &gw, CHANNEL, Some(&ts), YURI, "and the rollback?");
    assert!(follow.contains("and the rollback?"), "{follow}");
}

#[test]
fn approval_buttons_count_only_for_allowed_users() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-approve");
    let gw = start(&fake, &dir, &two_writes_model(), &[]);

    fake.message(DM, YURI, "write two files", None);
    let prompt = wait_posted(&fake, &gw, "approval prompt", |p| {
        p.text.contains("Approval needed for write_file") && !p.buttons().is_empty()
    });
    let buttons = prompt.buttons();
    let labels: Vec<&str> = buttons.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(
        labels,
        vec!["✅ Allow once", "🔁 Allow for this session", "❌ Deny"]
    );
    let data = |label: &str| {
        buttons
            .iter()
            .find(|(l, _)| l.contains(label))
            .unwrap()
            .1
            .clone()
    };

    // Someone not on the list presses "allow": only they hear no.
    fake.press(MALLORY, &prompt, &data("once"));
    fake.wait_until("refusal", WAIT, &|| gw.log(), |f| !f.ephemeral().is_empty());
    let refusal = fake.ephemeral().remove(0);
    assert_eq!(refusal["user"], MALLORY);
    assert!(
        refusal["text"]
            .as_str()
            .unwrap()
            .contains("not on this bot's list"),
        "{refusal}"
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !dir.join("ws/a.txt").exists(),
        "a stranger approved nothing"
    );

    // The allowed user allows it for the session: no second prompt.
    fake.press(YURI, &prompt, &data("session"));
    wait_posted(&fake, &gw, "final reply", |p| p.text == "done");
    let prompts = fake
        .posted()
        .iter()
        .filter(|p| p.text.contains("Approval needed"))
        .count();
    assert_eq!(prompts, 1);
    let decided = fake
        .posted()
        .into_iter()
        .find(|p| p.ts == prompt.ts)
        .unwrap();
    assert!(decided.buttons().is_empty(), "buttons removed once decided");
    assert!(
        decided.text.ends_with("🔁 Allowed for this session."),
        "{}",
        decided.text
    );
    assert_eq!(std::fs::read_to_string(dir.join("ws/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(dir.join("ws/b.txt")).unwrap(), "b");
}

#[test]
fn a_reconnect_keeps_answering() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-reconnect");
    let gw = start(&fake, &dir, &echo_model(), &[]);
    assert_eq!(ask(&fake, &gw, DM, None, YURI, "one"), "echo: one");
    fake.disconnect("refresh_requested");
    fake.wait_until("a new connection", WAIT, &|| gw.log(), |f| {
        f.connections() >= 2
    });
    fake.wait_until("the new session taken in", WAIT, &|| gw.log(), |_| {
        gw.log().matches("slack: connected as oscar").count() >= 2
    });
    assert_eq!(ask(&fake, &gw, DM, None, YURI, "two"), "echo: two");
}

#[test]
fn probe_checks_both_tokens_and_serve_needs_the_app_token() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-probe");
    let (ok, out, err) = chat_support::run(&dir, &env(&fake), &["slack", "probe"]);
    assert!(ok, "{out}\n{err}");
    assert!(
        out.contains("oscar (id UBOT, workspace Test Team)"),
        "{out}"
    );
    assert!(out.contains("socket     ok"), "{out}");
    assert!(!out.contains(BOT) && !err.contains(BOT) && !out.contains(APP));

    let (ok, _, err) = chat_support::run(&dir, &env(&fake), &["slack", "serve"]);
    assert!(!ok && err.contains("no allowed users"), "{err}");

    let bot_only = [
        ("SLACK_BOT_TOKEN", BOT.to_string()),
        ("SLACK_API_URL", fake.api.clone()),
        ("SLACK_ALLOWED_USERS", YURI.to_string()),
    ];
    let (ok, out, err) = chat_support::run(&dir, &bot_only, &["slack", "probe"]);
    assert!(
        ok && out.contains("socket     FAILED: SLACK_APP_TOKEN"),
        "{out}\n{err}"
    );
    let (ok, _, err) = chat_support::run(&dir, &bot_only, &["slack", "serve"]);
    assert!(!ok && err.contains("SLACK_APP_TOKEN is not set"), "{err}");

    let swapped = [
        ("SLACK_BOT_TOKEN", APP.to_string()),
        ("SLACK_API_URL", fake.api.clone()),
    ];
    let (ok, _, err) = chat_support::run(&dir, &swapped, &["slack", "probe"]);
    assert!(!ok && err.contains("the bot token is the xoxb-"), "{err}");
    assert!(!err.contains(APP), "{err}");
}

#[test]
fn a_thread_under_oscars_own_post_needs_no_mention() {
    // As after a restart, a handoff from the terminal or a job's result:
    // the gateway never noted this thread, but Oscar posted its start.
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-own-post");
    let gw = start(&fake, &dir, &echo_model(), &[]);
    let root = "1699999999.000100";
    let before = fake.posted_in(CHANNEL, Some(root)).len();
    fake.message_with(
        CHANNEL,
        YURI,
        "carry on please",
        Some(root),
        serde_json::json!({"parent_user_id": BOT_USER}),
    );
    let reply = wait_posted(&fake, &gw, "the reply in the thread", |p| {
        p.thread_ts.as_deref() == Some(root) && p.text.contains("carry on please")
    });
    assert_eq!(reply.channel, CHANNEL);
    assert_eq!(fake.posted_in(CHANNEL, Some(root)).len(), before + 1);
    // Under someone else's message, a mention is still needed.
    fake.message_with(
        CHANNEL,
        YURI,
        "just chatting here",
        Some("1699999998.000100"),
        serde_json::json!({"parent_user_id": "U7"}),
    );
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        !fake
            .posted()
            .iter()
            .any(|p| p.text.contains("just chatting here")),
        "not answered"
    );
}

#[test]
fn the_owner_listener_refuses_while_a_gateway_holds_the_app_token() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-owner-lock");
    let gw = start(&fake, &dir, &echo_model(), &[]);
    let (ok, out, err) = chat_support::run(&dir, &env(&fake), &["slack", "owner", "--wait", "1"]);
    assert!(!ok, "{out}\n{err}");
    assert!(
        err.contains("already in use") && err.contains("oscar gateway stop"),
        "{err}"
    );
    assert_eq!(fake.connections(), 1, "no second connection was opened");
    // The gateway still answers everything.
    assert_eq!(
        ask(&fake, &gw, DM, None, YURI, "still mine?"),
        "echo: still mine?"
    );
}

/// Schedules a job on "schedule it" (and runs it), answers a job's turn
/// with "job says hi", and echoes the whole user message otherwise.
fn jobs_model() -> String {
    chat_support::scripted(|body| {
        let user = chat_support::last_user(body);
        let tools: Vec<String> = body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter(|x| x["role"] == "tool")
                    .map(|x| x["content"].as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default();
        let call = |id: &str, args: serde_json::Value| {
            serde_json::json!({"tool_calls": [{"index": 0, "id": id, "function": {
                "name": "cronjob", "arguments": args.to_string()}}]})
        };
        if user.starts_with("[Scheduled job") {
            return serde_json::json!({"content": "job says hi"});
        }
        if user.contains("schedule it") {
            return match tools.len() {
                0 => call(
                    "c1",
                    serde_json::json!({"action": "create", "name": "Greeter",
                                       "schedule": "every 2h", "prompt": "Say hi."}),
                ),
                1 => {
                    let created: serde_json::Value =
                        serde_json::from_str(&tools[0]).unwrap_or_default();
                    let id = created["created"]["id"].as_str().unwrap_or("none");
                    call("c2", serde_json::json!({"action": "run", "job_id": id}))
                }
                _ => serde_json::json!({"content": "scheduled"}),
            };
        }
        serde_json::json!({"content": format!("echo: {user}")})
    })
}

#[test]
fn a_reply_under_a_result_quotes_it_once() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-job-reply");
    let mut vars = env(&fake);
    vars.push(("SLACK_ALLOWED_USERS", YURI.to_string()));
    vars.push(("OSCAR_APPROVE", "auto".to_string()));
    let gw = spawn(&dir, &jobs_model(), &vars, &["gateway", "serve"]);
    fake.wait_until("the session taken in", WAIT, &|| gw.log(), |_| {
        gw.log().contains("slack: connected as oscar") && gw.log().contains("cron: scheduler on")
    });
    fake.message(DM, YURI, "schedule it", None);
    let result = wait_posted(&fake, &gw, "the job's result", |p| {
        p.channel == DM && p.thread_ts.is_none() && p.text.contains("job says hi")
    });
    // The first reply in the thread under it carries the result ...
    let first = ask(&fake, &gw, DM, Some(&result.ts), YURI, "why so?");
    assert!(
        first.contains("replying to the result of the scheduled job")
            && first.contains("job says hi")
            && first.contains("why so?"),
        "{first}"
    );
    // ... the next one in the same thread does not again.
    let second = ask(&fake, &gw, DM, Some(&result.ts), YURI, "and then?");
    assert!(second.contains("and then?"), "{second}");
    assert!(
        !second.contains("replying to the result"),
        "quoted only once: {second}"
    );
}

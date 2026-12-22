//! `oscar slack serve` end to end: the real binary against the fake Slack
//! (Socket Mode and the Web API) and a scripted model.

#[path = "../../oscar-slack/tests/fake_slack/mod.rs"]
mod fake_slack;

mod chat_support;

use chat_support::{Proc, clarify_model, echo_model, fresh_dir, scripted, spawn, two_writes_model};
use fake_slack::{BOT_USER, FakeSlack, Posted};
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

// Fake tokens, split so code scanners don't take the fake for a real token.
const BOT: &str = concat!("xox", "b-1111-2222-fakebottokenfakebot");
const APP: &str = concat!("xap", "p-1-A111-3333-fakeapptokenfakeapp");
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

/// `oscar gateway serve` (it runs the scheduler) on the fake Slack, with
/// the jobs model; `allowed` may talk.
fn start_jobs(fake: &FakeSlack, dir: &Path, allowed: &str, extra: &[(&'static str, &str)]) -> Proc {
    let mut vars = env(fake);
    vars.push(("SLACK_ALLOWED_USERS", allowed.to_string()));
    vars.push(("SLACK_FREE_RESPONSE_CHANNELS", FREE.to_string()));
    vars.push(("OSCAR_APPROVE", "auto".to_string()));
    for (k, v) in extra {
        vars.push((k, v.to_string()));
    }
    let gw = spawn(dir, &jobs_model(), &vars, &["gateway", "serve"]);
    fake.wait_until("the gateway taken in", WAIT, &|| gw.log(), |_| {
        gw.log().contains("cron: scheduler on")
    });
    gw
}

/// Until `n` Slack sessions are taken in, over every start in this folder.
fn sessions(fake: &FakeSlack, gw: &Proc, n: usize) {
    fake.wait_until("the Slack session", WAIT, &|| gw.log(), |_| {
        gw.log().matches("slack: connected as oscar").count() >= n
    });
}

const QUOTE: &str = "replying to the result of the scheduled job";

/// A job's result posted at the top of `channel`, scheduled from there by
/// `user`.
fn a_result(fake: &FakeSlack, gw: &Proc, channel: &str, user: &str) -> Posted {
    fake.message(channel, user, "schedule it", None);
    wait_posted(fake, gw, "the job's result", |p| {
        p.channel == channel && p.thread_ts.is_none() && p.text.contains("job says hi")
    })
}

/// Every echo posted in the thread under `root` so far.
fn echoes(fake: &FakeSlack, channel: &str, root: &str) -> Vec<String> {
    fake.posted_in(channel, Some(root))
        .into_iter()
        .map(|p| p.text)
        .filter(|t| t.starts_with("echo:"))
        .collect()
}

#[test]
fn a_result_is_quoted_once_per_conversation_even_after_a_restart() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-job-reply");
    let queue = [("OSCAR_BUSY_INPUT_MODE", "queue")];
    let mut gw = start_jobs(&fake, &dir, YURI, &queue);
    sessions(&fake, &gw, 1);
    let result = a_result(&fake, &gw, DM, YURI);
    let root = result.ts.as_str();

    // The first message in the thread under it carries the result.
    let first = ask(&fake, &gw, DM, Some(root), YURI, "why so?");
    assert!(
        first.contains(QUOTE) && first.contains("job says hi") && first.contains("why so?"),
        "{first}"
    );
    // Two quick ones after it: neither carries it again.
    fake.message(DM, YURI, "one more", Some(root));
    fake.message(DM, YURI, "and another", Some(root));
    fake.wait_until("both answered", WAIT, &|| gw.log(), |f| {
        let all = echoes(f, DM, root).join("\n");
        all.contains("one more") && all.contains("and another")
    });
    let all = echoes(&fake, DM, root);
    assert_eq!(
        all.iter().filter(|t| t.contains(QUOTE)).count(),
        1,
        "quoted once: {all:#?}"
    );

    // After a restart the conversation has history: not quoted again.
    gw.stop();
    let gw = start_jobs(&fake, &dir, YURI, &queue);
    sessions(&fake, &gw, 2);
    let later = ask(&fake, &gw, DM, Some(root), YURI, "still about that");
    assert!(later.contains("still about that"), "{later}");
    assert!(!later.contains(QUOTE), "not again after a restart: {later}");
}

#[test]
fn each_person_gets_the_result_once_and_a_command_does_not_use_it_up() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-job-people");
    let gw = start_jobs(&fake, &dir, "U5,U8", &[]);
    sessions(&fake, &gw, 1);
    let result = a_result(&fake, &gw, FREE, YURI);
    let root = result.ts.as_str();
    let under = |user: &str, text: &str| {
        fake.message_with(
            FREE,
            user,
            text,
            Some(root),
            serde_json::json!({"parent_user_id": BOT_USER}),
        );
    };
    // A command first: answered, and the result still comes with the
    // first real message.
    let before = fake.posted_in(FREE, Some(root)).len();
    under(YURI, "!status");
    fake.wait_until("the status", WAIT, &|| gw.log(), |f| {
        f.posted_in(FREE, Some(root)).len() > before
    });
    under(YURI, "why so?");
    fake.wait_until("Yuri's answer", WAIT, &|| gw.log(), |f| {
        echoes(f, FREE, root).iter().any(|t| t.contains("why so?"))
    });
    let yuri = echoes(&fake, FREE, root).join("\n");
    assert!(yuri.contains(QUOTE), "{yuri}");
    // Someone else in the same thread has a conversation of their own:
    // their first message carries it too.
    under("U8", "me too?");
    fake.wait_until("U8's answer", WAIT, &|| gw.log(), |f| {
        echoes(f, FREE, root).iter().any(|t| t.contains("me too?"))
    });
    let theirs = echoes(&fake, FREE, root)
        .into_iter()
        .find(|t| t.contains("me too?"))
        .unwrap();
    assert!(theirs.contains(QUOTE), "{theirs}");
    // Yuri's next one does not.
    under(YURI, "and then?");
    fake.wait_until("Yuri's next answer", WAIT, &|| gw.log(), |f| {
        echoes(f, FREE, root)
            .iter()
            .any(|t| t.contains("and then?"))
    });
    let next = echoes(&fake, FREE, root)
        .into_iter()
        .find(|t| t.contains("and then?"))
        .unwrap();
    assert!(!next.contains(QUOTE), "{next}");
}

/// The pairing code in a reply (`ABCD-EFGH`).
fn code_in(reply: &str) -> String {
    let at = reply.find("pairing code: ").expect(reply) + "pairing code: ".len();
    reply[at..at + 9].to_string()
}

#[test]
fn someone_approved_by_pairing_while_running_is_named_at_once() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-pairing-names");
    let gw = start(&fake, &dir, &echo_model(), &[("SLACK_PAIRING", "on")]);
    let reply = ask(&fake, &gw, "D8", None, "U8", "hi");
    let code = code_in(&reply);
    assert!(
        !fake.lookups().iter().any(|u| u == "U8"),
        "a stranger: no lookup"
    );
    let approved = ask(&fake, &gw, DM, None, YURI, &format!("!pair {code}"));
    assert!(approved.contains("Approved U8"), "{approved}");
    // In a channel the name goes with the message.
    assert_eq!(
        ask(&fake, &gw, FREE, None, "U8", "hello all"),
        "echo: [name-U8|U8] hello all"
    );
    let (ok, _, err) = chat_support::run(&dir, &env(&fake), &["pairing", "revoke", "U8"]);
    assert!(ok, "{err}");
    let again = ask(&fake, &gw, "D8", None, "U8", "still there?");
    assert!(again.contains("pairing code"), "{again}");
}

/// A prompt nobody answers: when its time is up the buttons are gone and
/// the prompt says it was not run; a late press on what a client still
/// shows approves nothing (the question posted below it does).
#[test]
fn an_approval_nobody_answered_loses_its_buttons_and_says_it_expired() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-expired");
    let gw = start(
        &fake,
        &dir,
        &two_writes_model(),
        &[("OSCAR_APPROVAL_TIMEOUT", "5")],
    );
    let note = "⌛ No answer within 5 s, so it was not run. You can still answer: see below.";
    fake.message(DM, YURI, "write two files", None);
    let prompt = wait_posted(&fake, &gw, "approval prompt", |p| {
        p.text.contains("Approval needed for write_file") && !p.buttons().is_empty()
    });
    let allow = prompt.buttons()[0].1.clone();

    // Nobody answers: the prompt itself changes.
    let expired = wait_posted(&fake, &gw, "the prompt marked as expired", |p| {
        p.ts == prompt.ts && p.buttons().is_empty()
    });
    assert_eq!(expired.text, format!("{}\n\n{note}", prompt.text));

    // A client that still shows the old buttons: only the presser hears
    // that it is over, and nothing is approved by it.
    fake.press(YURI, &prompt, &allow);
    fake.wait_until("late press answered", WAIT, &|| gw.log(), |f| {
        !f.ephemeral().is_empty()
    });
    let late = fake.ephemeral().remove(0);
    assert_eq!(late["user"], YURI);
    assert!(
        late["text"].as_str().unwrap().contains("no longer waiting"),
        "{late}"
    );

    // The turn goes on (the second prompt runs out the same way) and ends;
    // nothing was written.
    wait_posted(&fake, &gw, "final reply", |p| p.text == "done");
    assert!(!dir.join("ws/a.txt").exists() && !dir.join("ws/b.txt").exists());
    let prompts: Vec<Posted> = fake
        .posted()
        .into_iter()
        .filter(|p| p.text.contains("Approval needed"))
        .collect();
    assert_eq!(prompts.len(), 2, "{prompts:?}");
    for p in &prompts {
        assert!(p.buttons().is_empty() && p.text.ends_with(note), "{p:?}");
    }
}

/// The question stays open in the thread it was asked in: "Run it" later
/// runs the call there, once, and the answer comes in that thread.
/// Somebody not on the list runs nothing.
#[test]
fn a_late_press_in_a_thread_runs_the_call_there() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-late");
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
    let gw = start(&fake, &dir, &model, &[("OSCAR_APPROVAL_TIMEOUT", "5")]);
    let mention = format!("<@{BOT_USER}> clean up old builds");
    let root = fake.message(CHANNEL, YURI, &mention, None);
    let here = |p: &Posted| p.channel == CHANNEL && p.thread_ts.as_deref() == Some(root.as_str());
    let done = |f: &FakeSlack| {
        f.posted()
            .iter()
            .filter(|p| here(p) && p.text == "done")
            .count()
    };
    let question = wait_posted(&fake, &gw, "the open question", |p| {
        here(p) && p.text.starts_with("⌛ No answer within 5 s: bash") && !p.buttons().is_empty()
    });
    fake.wait_until("the turn goes on", WAIT, &|| gw.log(), |f| done(f) == 1);
    assert!(old.exists());
    let run = question.buttons()[0].1.clone();

    fake.press(MALLORY, &question, &run);
    std::thread::sleep(Duration::from_secs(2));
    assert!(old.exists(), "a stranger's press runs nothing");

    fake.press(YURI, &question, &run);
    fake.wait_until("the late run", WAIT, &|| gw.log(), |f| done(f) == 2);
    assert!(!old.exists(), "it ran");
    let closed = wait_posted(&fake, &gw, "the question closed", |p| {
        p.ts == question.ts && p.buttons().is_empty()
    });
    assert!(closed.text.ends_with("✅ Allowed once."), "{}", closed.text);

    // Used up: a second press on what a client still shows runs nothing.
    std::fs::create_dir_all(&old).unwrap();
    fake.press(YURI, &question, &run);
    std::thread::sleep(Duration::from_secs(2));
    assert!(old.exists() && done(&fake) == 2);
    let prompts = fake.posted();
    let prompts = prompts
        .iter()
        .filter(|p| p.text.contains("Approval needed"));
    assert_eq!(prompts.count(), 1, "without another prompt");
}

/// A question nobody answers: when its time is up its buttons go and it
/// says Oscar goes on with its own choice; the turn goes on, told nobody
/// answered.
#[test]
fn a_question_nobody_answered_loses_its_buttons_and_says_so() {
    let fake = FakeSlack::start(BOT, APP);
    let dir = fresh_dir("sl-question-expired");
    let gw = start(
        &fake,
        &dir,
        &clarify_model(),
        &[("OSCAR_CLARIFY_TIMEOUT", "3")],
    );
    let note = "⌛ Expired: no answer within 3 s, so Oscar goes on with its own choice and says \
                what it assumed.";
    fake.message(DM, YURI, "deploy it", None);
    let question = wait_posted(&fake, &gw, "the question", |p| {
        p.text.contains("Deploy where?") && !p.buttons().is_empty()
    });
    let expired = wait_posted(&fake, &gw, "the question marked as expired", |p| {
        p.ts == question.ts && p.buttons().is_empty()
    });
    assert_eq!(expired.text, format!("{}\n\n{note}", question.text));
    assert!(!expired.text.contains("denied"));
    wait_posted(&fake, &gw, "the turn's answer", |p| {
        p.text == "answer: - (timed_out)"
    });
}

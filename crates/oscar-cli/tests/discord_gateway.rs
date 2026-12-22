//! `oscar discord serve` end to end: the real binary against the fake
//! Discord (Gateway and REST) and a scripted model.

#[path = "../../oscar-discord/tests/fake_discord/mod.rs"]
mod fake_discord;

mod chat_support;

use chat_support::{Proc, clarify_model, echo_model, fresh_dir, spawn, two_writes_model};
use fake_discord::{BOT_ID, FakeDiscord, Posted};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const TOKEN: &str = "MTk4NjIy.fake.discord-bot-token";
/// On the allowed list.
const YURI: &str = "5";
/// Not on it.
const MALLORY: &str = "6";
const DM: &str = "dm-5";
const CHANNEL: &str = "chan-1";
const FREE: &str = "free-1";
const WAIT: Duration = Duration::from_secs(30);

static IDS: AtomicU64 = AtomicU64::new(10_000);

fn next_id() -> String {
    IDS.fetch_add(1, Ordering::Relaxed).to_string()
}

fn start(fake: &FakeDiscord, dir: &Path, model: &str) -> Proc {
    start_with(fake, dir, model, &[])
}

/// [`start`] with `extra` settings besides the usual ones.
fn start_with(fake: &FakeDiscord, dir: &Path, model: &str, extra: &[(&str, &str)]) -> Proc {
    let mut env = vec![
        ("DISCORD_BOT_TOKEN", TOKEN.to_string()),
        ("DISCORD_API_URL", fake.api.clone()),
        ("DISCORD_ALLOWED_USERS", YURI.to_string()),
        ("DISCORD_FREE_RESPONSE_CHANNELS", FREE.to_string()),
        // Written for answers in the channel itself (a mention starts a
        // thread by default; see `a_mention_gets_a_thread_of_its_own`).
        ("DISCORD_AUTO_THREAD", "off".to_string()),
        // These tests answer approvals in the channel: `ask` (the
        // default is `auto`).
        ("OSCAR_APPROVE", "ask".to_string()),
    ];
    env.extend(extra.iter().map(|(k, v)| (*k, v.to_string())));
    spawn(dir, model, &env, &["discord", "serve"])
}

/// Until the gateway has (re)connected `n` times in all and has taken the
/// session in (its log says "connected as" once per READY or RESUMED): a
/// condition, not a pause that a loaded machine can outlast.
fn live(fake: &FakeDiscord, gw: &Proc, n: usize) {
    fake.wait_until("gateway session", WAIT, &|| gw.log(), |f| {
        f.identifies().len() + f.resumes().len() >= n
    });
    fake.wait_until("the session taken in", WAIT, &|| gw.log(), |_| {
        gw.log().matches("discord: connected as").count() >= n
    });
}

/// Replies: messages without the silent flag (status, notices and prompts
/// are sent silently).
fn replies(fake: &FakeDiscord, channel: &str) -> Vec<Posted> {
    fake.posted_in(channel)
        .into_iter()
        .filter(|p| p.flags & (1 << 12) == 0)
        .collect()
}

fn say(fake: &FakeDiscord, channel: &str, guild: bool, author: &str, text: &str) {
    fake.message(&next_id(), channel, guild.then_some("30"), author, text);
}

fn ask(
    fake: &FakeDiscord,
    gw: &Proc,
    channel: &str,
    guild: bool,
    author: &str,
    text: &str,
) -> String {
    let before = replies(fake, channel).len();
    say(fake, channel, guild, author, text);
    let deadline = Instant::now() + WAIT;
    loop {
        let now = replies(fake, channel);
        if now.len() > before {
            return now[before].content.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {text:?}; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn wait_posted(
    fake: &FakeDiscord,
    gw: &Proc,
    what: &str,
    pred: impl Fn(&Posted) -> bool,
) -> Posted {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(p) = fake.posted().into_iter().find(|p| pred(p)) {
            return p;
        }
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn messages_commands_and_channel_rules() {
    let fake = FakeDiscord::start(TOKEN);
    let dir = fresh_dir("dc-basic");
    let gw = start(&fake, &dir, &echo_model());
    live(&fake, &gw, 1);

    assert_eq!(ask(&fake, &gw, DM, false, YURI, "hello"), "echo: hello");
    let help = ask(&fake, &gw, DM, false, YURI, "!help");
    assert!(help.contains("!new") && help.contains("!approve"), "{help}");
    // The short help is one Discord message, its last line included, so no
    // part of it is left to be taken for the next command's reply.
    assert!(
        help.contains("!help <command>") && help.chars().count() <= 2000,
        "{help}"
    );
    wait_posted(&fake, &gw, "the end of the help", |p| {
        p.content.contains("!help <command>")
    });
    let status = ask(&fake, &gw, DM, false, YURI, "!status");
    assert!(
        status.contains("fake") && status.contains("press a button"),
        "{status}"
    );
    assert!(ask(&fake, &gw, DM, false, YURI, "!new").starts_with("Started a new conversation"));
    assert_eq!(
        ask(&fake, &gw, DM, false, YURI, "!approve"),
        "Nothing is waiting for approval."
    );
    // Typing runs alongside the turn; wait for it rather than racing it.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while fake.typing().is_empty() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!fake.typing().is_empty(), "typing shown");

    // Server channels: a mention is answered, chatter is not; a
    // free-response channel needs no mention.
    say(&fake, CHANNEL, true, YURI, "just chatting");
    let mention = format!("<@{BOT_ID}> hi there");
    // Who said it rides in front, in server channels.
    assert_eq!(
        ask(&fake, &gw, CHANNEL, true, YURI, &mention),
        "echo: [user5|5] hi there"
    );
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(replies(&fake, CHANNEL).len(), 1, "chatter ignored");
    assert_eq!(
        ask(&fake, &gw, FREE, true, YURI, "no mention needed"),
        "echo: [user5|5] no mention needed"
    );

    // Strangers: told no in a DM, ignored in channels.
    assert_eq!(
        ask(&fake, &gw, "dm-6", false, MALLORY, "hello"),
        "Not allowed: sender not allowed."
    );
    say(&fake, CHANNEL, true, MALLORY, &mention);
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(replies(&fake, CHANNEL).len(), 1);
    for p in fake.posted() {
        assert_eq!(
            p.allowed_mentions["parse"],
            serde_json::json!([]),
            "never pings"
        );
    }
    assert!(!gw.log().contains(TOKEN), "the token is never logged");
}

#[test]
fn probe_names_the_bot_and_its_invite_link() {
    let fake = FakeDiscord::start(TOKEN);
    let dir = fresh_dir("dc-probe");
    let env = [
        ("DISCORD_BOT_TOKEN", TOKEN.to_string()),
        ("DISCORD_API_URL", fake.api.clone()),
    ];
    let (ok, out, err) = chat_support::run(&dir, &env, &["discord", "probe"]);
    assert!(ok, "{out}\n{err}");
    assert!(out.contains("oscar (id 900)"), "{out}");
    assert!(
        out.contains(&format!("gateway    {}", fake.gateway)),
        "{out}"
    );
    assert!(out.contains("client_id=900&scope=bot"), "{out}");
    assert!(!out.contains(TOKEN) && !err.contains(TOKEN));
    let (ok, _, err) = chat_support::run(&dir, &env, &["discord", "serve"]);
    assert!(!ok && err.contains("no allowed users"), "{err}");
}

#[test]
fn approval_buttons_count_only_for_allowed_users() {
    let fake = FakeDiscord::start(TOKEN);
    let dir = fresh_dir("dc-approve");
    let gw = start(&fake, &dir, &two_writes_model());
    live(&fake, &gw, 1);

    say(&fake, DM, false, YURI, "write two files");
    let prompt = wait_posted(&fake, &gw, "approval prompt", |p| {
        p.content.starts_with("Approval needed for write_file") && !p.buttons().is_empty()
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
    let token = fake.press(MALLORY, &prompt, &data("once"), false);
    fake.wait_until("refusal", WAIT, &|| gw.log(), |f| {
        f.followups().iter().any(|(t, _)| *t == token)
    });
    let (_, refusal) = fake
        .followups()
        .into_iter()
        .find(|(t, _)| *t == token)
        .unwrap();
    assert_eq!(refusal["flags"], 64, "ephemeral");
    assert!(
        refusal["content"]
            .as_str()
            .unwrap()
            .contains("not on this bot's list")
    );
    assert!(
        fake.callbacks()
            .iter()
            .any(|(t, b)| *t == token && b["type"] == 6),
        "deferred"
    );
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        !dir.join("ws/a.txt").exists(),
        "a stranger approved nothing"
    );

    // The allowed user allows it for the session: no second prompt.
    fake.press(YURI, &prompt, &data("session"), false);
    wait_posted(&fake, &gw, "final reply", |p| p.content == "done");
    let prompts = fake
        .posted()
        .iter()
        .filter(|p| p.content.starts_with("Approval needed"))
        .count();
    assert_eq!(prompts, 1);
    let decided = fake
        .posted()
        .into_iter()
        .find(|p| p.id == prompt.id)
        .unwrap();
    assert!(decided.buttons().is_empty(), "buttons removed once decided");
    assert!(
        decided.content.ends_with("🔁 Allowed for this session."),
        "{}",
        decided.content
    );
    assert_eq!(std::fs::read_to_string(dir.join("ws/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(dir.join("ws/b.txt")).unwrap(), "b");

    // Live progress: one silent status message, edited as the turn ran.
    let activity: Vec<Posted> = fake
        .posted()
        .into_iter()
        .filter(|p| {
            p.flags & (1 << 12) != 0
                && !p.content.starts_with("Approval needed")
                && p.content.contains("write_file")
        })
        .collect();
    assert_eq!(activity.len(), 1, "{activity:?}");
    assert!(!activity[0].edits.is_empty());
    assert_eq!(
        activity[0].content.matches("write_file: \"").count(),
        2,
        "{}",
        activity[0].content
    );
    assert!(
        activity[0].content.contains("write_file: \"a.txt\" ✓")
            && activity[0].content.contains("write_file: \"b.txt\" ✓"),
        "each call with its path: {}",
        activity[0].content
    );
    assert!(!activity[0].content.contains("content"));
}

/// A prompt nobody answers: when its time is up the buttons are gone and
/// the prompt says it expired and was denied; a late press on what a
/// client still shows approves nothing.
#[test]
fn an_approval_nobody_answered_loses_its_buttons_and_says_it_expired() {
    let fake = FakeDiscord::start(TOKEN);
    let dir = fresh_dir("dc-expired");
    let gw = start_with(
        &fake,
        &dir,
        &two_writes_model(),
        &[("OSCAR_APPROVAL_TIMEOUT", "5")],
    );
    live(&fake, &gw, 1);
    let note = "⌛ No answer within 5 s, so it was not run. You can still answer: see below.";

    say(&fake, DM, false, YURI, "write two files");
    let prompt = wait_posted(&fake, &gw, "approval prompt", |p| {
        p.content.starts_with("Approval needed for write_file") && !p.buttons().is_empty()
    });
    assert!(
        prompt.content.contains("⏳ 5 s to answer"),
        "{}",
        prompt.content
    );
    let allow = prompt.buttons()[0].1.clone();

    // Nobody answers: the prompt itself changes.
    let expired = wait_posted(&fake, &gw, "the prompt marked as expired", |p| {
        p.id == prompt.id && p.buttons().is_empty()
    });
    assert_eq!(expired.content, format!("{}\n\n{note}", prompt.content));
    assert_eq!(expired.components, serde_json::json!([]));

    // A client that still shows the old buttons: only the presser hears
    // that it is over, and nothing is approved by it.
    let token = fake.press(YURI, &prompt, &allow, false);
    fake.wait_until("late press answered", WAIT, &|| gw.log(), |f| {
        f.followups().iter().any(|(t, _)| *t == token)
    });
    let (_, late) = fake
        .followups()
        .into_iter()
        .find(|(t, _)| *t == token)
        .unwrap();
    assert_eq!(late["flags"], 64, "ephemeral");
    assert!(
        late["content"]
            .as_str()
            .unwrap()
            .contains("no longer waiting"),
        "{late}"
    );

    // The turn goes on (the second file's prompt runs out the same way)
    // and ends; nothing was written.
    wait_posted(&fake, &gw, "final reply", |p| p.content == "done");
    assert!(!dir.join("ws/a.txt").exists() && !dir.join("ws/b.txt").exists());
    let deadline = Instant::now() + WAIT;
    loop {
        let prompts: Vec<Posted> = fake
            .posted()
            .into_iter()
            .filter(|p| p.content.starts_with("Approval needed"))
            .collect();
        assert_eq!(prompts.len(), 2, "{prompts:?}");
        if prompts
            .iter()
            .all(|p| p.buttons().is_empty() && p.content.ends_with(note))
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
    // The channel is still told in a message of its own, as before.
    assert_eq!(
        fake.posted()
            .iter()
            .filter(|p| p
                .content
                .starts_with("⌛ No answer within 5 s: write_file was not run.\n"))
            .count(),
        2
    );
}

#[test]
fn a_clarify_choice_is_a_button() {
    let fake = FakeDiscord::start(TOKEN);
    let dir = fresh_dir("dc-clarify");
    let gw = start(&fake, &dir, &clarify_model());
    live(&fake, &gw, 1);

    say(&fake, DM, false, YURI, "deploy it");
    let question = wait_posted(&fake, &gw, "question", |p| {
        p.content.contains("Deploy where?") && !p.buttons().is_empty()
    });
    let buttons = question.buttons();
    let labels: Vec<&str> = buttons.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, vec!["1. staging", "2. production", "Skip"]);
    fake.press(YURI, &question, &buttons[1].1, false);
    wait_posted(&fake, &gw, "answer", |p| {
        p.content == "answer: production (submitted)"
    });
    let asked = fake
        .posted()
        .into_iter()
        .find(|p| p.id == question.id)
        .unwrap();
    assert!(asked.buttons().is_empty());
    assert!(
        asked.content.ends_with("Answer: production"),
        "{}",
        asked.content
    );
}

#[test]
fn a_restart_resumes_answers_nothing_twice_and_splits_long_replies() {
    let fake = FakeDiscord::start(TOKEN);
    let dir = fresh_dir("dc-restart");
    let model = echo_model();
    let mut gw = start(&fake, &dir, &model);
    live(&fake, &gw, 1);

    assert_eq!(ask(&fake, &gw, DM, false, YURI, "hello"), "echo: hello");
    let before = replies(&fake, DM).len();
    say(&fake, DM, false, YURI, "a long answer please");
    let deadline = Instant::now() + WAIT;
    let long = loop {
        let now = replies(&fake, DM);
        if now.last().is_some_and(|p| p.content.ends_with("end")) {
            break now[before..].to_vec();
        }
        assert!(
            Instant::now() < deadline,
            "no long reply; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(long.len() >= 5, "split into {} messages", long.len());
    for piece in &long {
        assert!(piece.content.chars().count() <= 2000);
    }

    // Down for a while; a message arrives meanwhile.
    gw.stop();
    std::thread::sleep(Duration::from_millis(300));
    say(&fake, DM, false, YURI, "while you were away");
    let gw = start(&fake, &dir, &model);
    fake.wait_until("resume", WAIT, &|| gw.log(), |f| !f.resumes().is_empty());
    assert_eq!(
        fake.resumes()[0]["session_id"],
        "session-1",
        "the stored session"
    );
    assert_eq!(fake.identifies().len(), 1);
    let deadline = Instant::now() + WAIT;
    while !replies(&fake, DM)
        .iter()
        .any(|p| p.content == "echo: while you were away")
    {
        assert!(
            Instant::now() < deadline,
            "missed message lost; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    std::thread::sleep(Duration::from_millis(2500));
    let all = replies(&fake, DM);
    let count = |text: &str| all.iter().filter(|p| p.content == text).count();
    assert_eq!(count("echo: hello"), 1);
    assert_eq!(count("echo: while you were away"), 1);
    assert_eq!(
        all.iter()
            .filter(|p| p.content.starts_with("start"))
            .count(),
        1
    );
}

#[test]
fn a_mention_gets_a_thread_of_its_own() {
    let fake = FakeDiscord::start(TOKEN);
    let dir = fresh_dir("dc-thread");
    let gw = spawn(
        &dir,
        &echo_model(),
        &[
            ("DISCORD_BOT_TOKEN", TOKEN.to_string()),
            ("DISCORD_API_URL", fake.api.clone()),
            ("DISCORD_ALLOWED_ROLES", "r-crew".to_string()),
        ],
        &["discord", "serve"],
    );
    live(&fake, &gw, 1);
    // Allowed by role, not by name; mentioned in a channel: a thread.
    let id = next_id();
    fake.message_with(
        &id,
        CHANNEL,
        Some("30"),
        "77",
        &format!("<@{BOT_ID}> deploy notes"),
        serde_json::json!({"member": {"roles": ["r-crew"], "nick": "Crew"}}),
    );
    let reply = wait_posted(&fake, &gw, "the reply in the thread", |p| {
        p.channel == id && p.content.starts_with("echo:")
    });
    assert_eq!(reply.content, "echo: [Crew|77] deploy notes");
    assert_eq!(fake.threads().len(), 1);
    assert!(replies(&fake, CHANNEL).is_empty(), "nothing in the channel");
    // In the thread, no mention is needed.
    fake.message_with(
        &next_id(),
        &id,
        Some("30"),
        "77",
        "and the rollback?",
        serde_json::json!({"member": {"roles": ["r-crew"]}}),
    );
    wait_posted(&fake, &gw, "the follow-up", |p| {
        p.channel == id && p.content.contains("and the rollback?")
    });
}

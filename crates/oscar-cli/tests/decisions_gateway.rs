//! Deciding in the chat what the learning loop left waiting: a skill
//! proposal and memory changes come with their choices (pills on Matrix,
//! buttons on Telegram and Discord), and a press decides as the presser's
//! own `accept` / `reject` / `memory approve|reject` would. Through the real
//! binary, the fake platforms and a model that chats, reviews and learns.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

#[path = "../../oscar-discord/tests/fake_discord/mod.rs"]
mod fake_discord;

mod chat_support;

use chat_support::{Proc, fresh_dir, scripted, spawn};
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(40);

/// The skill review's answer: a new skill whose description is longer than
/// the index takes (it is fitted when proposed).
const SKILL_REVIEW: &str = r###"{"scores":{"reusability":5,"generality":5,"verifiability":5,"novelty":5},"skill":{"name":"friday-freeze","description":"Check the deploy calendar before any Friday deploy and refuse to ship during a freeze","body":"## When to Use\n- before a deploy\n\n## Procedure\n1. Read the deploy calendar.\n","extends":null,"file":null},"rationale":"it comes back every week"}"###;

/// What the fitted description is.
const FITTED: &str = "Check the deploy calendar before any Friday deploy.";

/// Chats (one `read_file`, then "done"), reviews skills (the proposal
/// above) and memory (one fact with the memory tool), titles in words.
fn learner_model() -> String {
    scripted(|body: &Value| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let system = messages
            .first()
            .and_then(|m| m["content"].as_str())
            .unwrap_or("")
            .to_string();
        let after_tool = messages.last().is_some_and(|m| m["role"] == "tool");
        if system.contains("Score each dimension 0-5") {
            return json!({ "content": SKILL_REVIEW });
        }
        if system.contains("belongs in Oscar's long-term memory") {
            return if after_tool {
                json!({"content": "Saved."})
            } else {
                json!({"tool_calls": [{"index": 0, "id": "m1", "type": "function",
                    "function": {"name": "memory", "arguments":
                        "{\"action\":\"add\",\"scope\":\"memory\",\"text\":\"Deploys wait for the calendar.\"}"}}]})
            };
        }
        if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
            return json!({"content": "Friday deploys"});
        }
        if after_tool {
            json!({"content": "done"})
        } else {
            json!({"tool_calls": [{"index": 0, "id": "r1", "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"notes.txt\"}"}}]})
        }
    })
}

/// A home where every review is due after each turn, skill changes are
/// proposed and memory changes wait for a yes.
fn learning_home(dir: &Path) {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "skill_review_apply = \"propose\"\ncreation_nudge_interval = \"1\"\n\
         review_memory_every = \"1\"\nmemory_write_approval = \"ask\"\n",
    )
    .unwrap();
    std::fs::write(dir.join("ws/notes.txt"), "deploy on tuesdays\n").unwrap();
}

/// The one proposal waiting, by id.
fn waiting_proposal(dir: &Path) -> Option<String> {
    std::fs::read_dir(dir.join("home/skills/.proposals"))
        .ok()?
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.strip_suffix(".json").map(str::to_string)
        })
        .find(|id| id.starts_with("p-"))
}

/// The memory changes waiting, by id.
fn waiting_memory(dir: &Path) -> Vec<String> {
    std::fs::read_dir(dir.join("home/memory-pending"))
        .map(|entries| {
            entries
                .flatten()
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    name.strip_suffix(".json").map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn skill_file(dir: &Path) -> std::path::PathBuf {
    dir.join("home/skills/friday-freeze/SKILL.md")
}

// ---- Matrix: pills ----------------------------------------------------------

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

fn matrix(hs: &FakeHomeserver, dir: &Path, model: &str, token: &str, admins: Option<&str>) -> Proc {
    let mut env = vec![
        ("MATRIX_HOMESERVER", hs.url.clone()),
        ("MATRIX_ACCESS_TOKEN", token.to_string()),
        ("MATRIX_ALLOWED_USERS", YURI.to_string()),
        ("OSCAR_REVIEW", "1".to_string()),
    ];
    if let Some(admins) = admins {
        env.push(("MATRIX_ADMINS", admins.to_string()));
    }
    spawn(dir, model, &env, &["matrix", "serve"])
}

fn ours(hs: &FakeHomeserver) -> Vec<Value> {
    hs.timeline(ROOM)
        .into_iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .filter(|e| !e["content"]["m.new_content"].is_object())
        .collect()
}

fn body(e: &Value) -> String {
    e["content"]["body"].as_str().unwrap_or("").to_string()
}

fn wait_ours(hs: &FakeHomeserver, gw: &Proc, what: &str, pred: impl Fn(&str) -> bool) -> Value {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(e) = ours(hs).into_iter().find(|e| pred(&body(e))) {
            return e;
        }
        assert!(
            Instant::now() < deadline,
            "no {what}; timeline: {:?}\nlog:\n{}",
            ours(hs).iter().map(body).collect::<Vec<_>>(),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn react(hs: &FakeHomeserver, sender: &str, target: &str, key: &str) {
    hs.inject(
        ROOM,
        sender,
        "m.reaction",
        json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": target, "key": key}}),
    );
}

/// Until the gateway has started `n` times (its log says so once a start).
fn up(gw: &Proc, n: usize) {
    let deadline = Instant::now() + WAIT;
    while gw.log().matches("oscar matrix gateway as").count() < n {
        assert!(Instant::now() < deadline, "not up; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn matrix_pills_decide_a_skill_proposal_and_memory_changes_even_after_a_restart() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("decide-matrix");
    learning_home(&dir);
    let model = learner_model();
    let token = hs.login(OSCAR, "OSCARDEV");
    // Admins are someone else at first: Yuri may look, not decide.
    let mut gw = matrix(&hs, &dir, &model, &token, Some("@boss:test"));
    up(&gw, 1);
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "ship the release"}),
    );
    let skill = wait_ours(&hs, &gw, "skill proposal notice", |b| {
        b.starts_with("📚 new skill proposed: friday-freeze (p-")
    });
    let memory = wait_ours(&hs, &gw, "memory notice", |b| {
        b.starts_with("🧠 a memory change from this conversation waits for your approval.")
    });
    let id = waiting_proposal(&dir).expect("a proposal waits");
    let text = body(&skill);
    assert!(
        text.contains(&format!("({id}): {FITTED}")),
        "fitted when proposed: {text}"
    );
    assert!(
        text.ends_with(&format!(
            "✅ accepts it · ❌ rejects it · 📄 shows it first (or type !accept {id} / !reject {id})"
        )),
        "{text}"
    );
    assert!(!text.contains("terminal"), "{text}");
    let mem = waiting_memory(&dir);
    assert_eq!(mem.len(), 1, "{mem:?}");
    assert!(
        body(&memory).contains(&format!("!memory approve {} ", mem[0])),
        "{}",
        body(&memory)
    );
    // The choices are pills under each notice.
    let skill_id = skill["event_id"].as_str().unwrap().to_string();
    let memory_id = memory["event_id"].as_str().unwrap().to_string();
    let pills = |target: &str| -> Vec<String> {
        hs.timeline(ROOM)
            .into_iter()
            .filter(|e| {
                e["type"] == "m.reaction"
                    && e["sender"] == OSCAR
                    && e["content"]["m.relates_to"]["event_id"] == target
            })
            .map(|e| {
                e["content"]["m.relates_to"]["key"]
                    .as_str()
                    .unwrap_or("")
                    .to_string()
            })
            .collect()
    };
    let deadline = Instant::now() + WAIT;
    while pills(&skill_id).len() < 3 {
        assert!(Instant::now() < deadline, "pills: {:?}", pills(&skill_id));
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(pills(&skill_id), ["✅", "❌", "📄"]);

    // 📄 shows the skill: anyone allowed may look.
    react(&hs, YURI, &skill_id, "📄");
    wait_ours(&hs, &gw, "the proposal shown", |b| {
        b.contains("Read the deploy calendar.") && b.contains("friday-freeze")
    });
    // Someone not allowed: nothing.
    react(&hs, "@mallory:test", &skill_id, "✅");
    // Yuri is not an admin here: a ✅ decides nothing.
    react(&hs, YURI, &skill_id, "✅️");
    std::thread::sleep(Duration::from_millis(2500));
    assert_eq!(waiting_proposal(&dir).as_deref(), Some(id.as_str()));
    assert!(!skill_file(&dir).exists());
    assert!(gw.log().contains("is not an admin"), "{}", gw.log());

    // After a restart, with Yuri the only allowed user (so the admin), the
    // same notice still decides.
    gw.stop();
    let gw = matrix(&hs, &dir, &model, &token, None);
    up(&gw, 2);
    react(&hs, YURI, &skill_id, "✅️");
    let accepted = wait_ours(&hs, &gw, "accepted", |b| {
        b.starts_with(&format!("Accepted `{id}`"))
    });
    assert!(
        body(&accepted).contains("friday-freeze is in your skills now"),
        "{}",
        body(&accepted)
    );
    let written = std::fs::read_to_string(skill_file(&dir)).unwrap();
    assert!(
        written.contains(&format!("description: {FITTED}")),
        "{written}"
    );
    assert_eq!(waiting_proposal(&dir), None);
    // Pressing again decides nothing more.
    react(&hs, YURI, &skill_id, "✅");
    std::thread::sleep(Duration::from_millis(2000));
    let accepted_twice = ours(&hs)
        .iter()
        .filter(|e| body(e).starts_with("Accepted `"))
        .count();
    assert_eq!(accepted_twice, 1);

    // ❌ drops the memory change.
    react(&hs, YURI, &memory_id, "❌");
    let dropped = wait_ours(&hs, &gw, "memory rejected", |b| b.contains(": rejected"));
    assert!(body(&dropped).contains(&mem[0]), "{}", body(&dropped));
    assert!(waiting_memory(&dir).is_empty());
}

// ---- Telegram: buttons ------------------------------------------------------

const TG_TOKEN: &str = "424242:fake-telegram-token-xyz";
const TG_YURI: i64 = 5;
const TG_MALLORY: i64 = 6;

#[test]
fn telegram_buttons_show_then_add_a_proposed_skill() {
    use fake_bot_api::FakeBotApi;
    let api = FakeBotApi::start(TG_TOKEN);
    let dir = fresh_dir("decide-telegram");
    learning_home(&dir);
    let gw = spawn(
        &dir,
        &learner_model(),
        &[
            ("TELEGRAM_BOT_TOKEN", TG_TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", TG_YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("OSCAR_REVIEW", "1".to_string()),
        ],
        &["telegram", "serve"],
    );
    api.push_text(TG_YURI, TG_YURI, "ship the release");
    let notice = api.wait_sent("skill proposal", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("📚 new skill proposed: friday-freeze") && s.markup.is_some()
    });
    let id = waiting_proposal(&dir).expect("a proposal waits");
    assert!(
        notice.text.ends_with(&format!(
            "Press a button, or type /accept {id} / /reject {id}."
        )),
        "{}",
        notice.text
    );
    let buttons = notice.buttons();
    let labels: Vec<&str> = buttons.iter().map(|(l, _)| l.as_str()).collect();
    assert_eq!(labels, ["✅ Accept", "❌ Reject", "📄 Show it first"]);
    let data = |label: &str| {
        buttons
            .iter()
            .find(|(l, _)| l.contains(label))
            .map(|(_, d)| d.clone())
            .unwrap()
    };
    // Someone not on the list: told no, nothing decided.
    api.press(TG_MALLORY, &notice, &data("Accept"));
    let deadline = Instant::now() + WAIT;
    while api.calls("answerCallbackQuery").is_empty() {
        assert!(Instant::now() < deadline, "no answer; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        api.calls("answerCallbackQuery")[0]["text"]
            .as_str()
            .unwrap()
            .contains("not on this bot's list")
    );
    // Show: the skill is posted, the buttons stay.
    api.press(TG_YURI, &notice, &data("Show"));
    api.wait_sent("shown", WAIT, &|| gw.log(), |s| {
        s.text.contains("Read the deploy calendar.")
    });
    let still = api.sent().into_iter().find(|s| s.id == notice.id).unwrap();
    assert!(still.markup.is_some(), "showing keeps the choices");
    assert!(waiting_proposal(&dir).is_some());
    // Add: accepted as a typed /accept would be; the buttons go.
    api.press(TG_YURI, &still, &data("Accept"));
    // (The id's backticks are formatting on Telegram.)
    api.wait_sent("accepted", WAIT, &|| gw.log(), |s| {
        s.text.starts_with("Accepted ")
            && s.text.contains(&id)
            && s.text.contains("friday-freeze is in your skills now")
    });
    let decided = api.sent().into_iter().find(|s| s.id == notice.id).unwrap();
    assert!(decided.markup.is_none(), "buttons removed once decided");
    assert!(
        decided.text.ends_with("✅ Accepting it…"),
        "{}",
        decided.text
    );
    assert!(skill_file(&dir).is_file());
}

// ---- Discord: buttons -------------------------------------------------------

const DC_TOKEN: &str = "MTk4NjIy.fake.discord-bot-token";
const DC_YURI: &str = "5";
const DC_DM: &str = "dm-5";

#[test]
fn discord_buttons_drop_a_proposed_skill() {
    use fake_discord::FakeDiscord;
    let fake = FakeDiscord::start(DC_TOKEN);
    let dir = fresh_dir("decide-discord");
    learning_home(&dir);
    let gw = spawn(
        &dir,
        &learner_model(),
        &[
            ("DISCORD_BOT_TOKEN", DC_TOKEN.to_string()),
            ("DISCORD_API_URL", fake.api.clone()),
            ("DISCORD_ALLOWED_USERS", DC_YURI.to_string()),
            ("DISCORD_AUTO_THREAD", "off".to_string()),
            ("OSCAR_REVIEW", "1".to_string()),
        ],
        &["discord", "serve"],
    );
    fake.wait_until("gateway session", WAIT, &|| gw.log(), |f| {
        !f.identifies().is_empty()
    });
    fake.wait_until("the session taken in", WAIT, &|| gw.log(), |_| {
        gw.log().contains("discord: connected as")
    });
    fake.message("20001", DC_DM, None, DC_YURI, "ship the release");
    let deadline = Instant::now() + WAIT;
    let notice = loop {
        if let Some(p) = fake.posted().into_iter().find(|p| {
            p.content
                .starts_with("📚 new skill proposed: friday-freeze")
                && !p.buttons().is_empty()
        }) {
            break p;
        }
        assert!(Instant::now() < deadline, "no notice; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(100));
    };
    let id = waiting_proposal(&dir).expect("a proposal waits");
    let drop = notice
        .buttons()
        .into_iter()
        .find(|(l, _)| l.contains("Reject"))
        .unwrap()
        .1;
    fake.press(DC_YURI, &notice, &drop, false);
    let deadline = Instant::now() + WAIT;
    while !fake
        .posted()
        .iter()
        .any(|p| p.content == format!("Rejected `{id}`."))
    {
        assert!(
            Instant::now() < deadline,
            "not rejected; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(waiting_proposal(&dir), None);
    assert!(!skill_file(&dir).exists());
}

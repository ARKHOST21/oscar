//! Skills that would duplicate one that exists, through the real binary:
//! in a Matrix room, the background review's new skill close to a built-in
//! (read-only) one is never written at once, even with
//! `skill_review_apply = direct` (the default): it waits for a yes, and the
//! notice says why. The agent's own `skill_manage` refuses a new skill on
//! the subject of an existing one and says where its text goes.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{fresh_dir, last_user, run, scripted, spawn};
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

fn skill_md(name: &str, description: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: {description}\nversion: 1.0.0\nauthor: Oscar\n---\n\n# \
         {name}\n\n## When to Use\n\n- before shipping\n"
    )
}

/// The chat: a tool step, then an answer. The review (its own system
/// prompt): a new skill on the subject of the built-in one.
fn reviewing_model() -> String {
    scripted(|body| {
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        if system.contains("You review finished agent tasks") {
            let review = json!({
                "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
                "skill": {
                    "name": "friday-freeze",
                    "description": "Check the deploy calendar before shipping.",
                    "body": "# Friday freeze\n\n## When to Use\n\n- before any deploy\n",
                },
                "rationale": "a rule that will come up again"
            });
            return json!({"content": review.to_string()});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => {
                json!({"content": "It is Thursday, so I shipped it."})
            }
            _ if last_user(body).contains("never on a Friday") => {
                json!({"tool_calls":[{"index":0, "id": "d1", "function":{"name":"bash",
                    "arguments": "{\"command\":\"date +%A\"}"}}]})
            }
            _ => json!({"content": "ok"}),
        }
    })
}

#[test]
fn a_reviewed_skill_close_to_a_built_in_one_waits_for_a_yes_in_the_chat() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("dupes-review");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home/skills")).unwrap();
    let built_in = dir.join("bundled/deploy-calendar-check");
    std::fs::create_dir_all(&built_in).unwrap();
    std::fs::write(
        built_in.join("SKILL.md"),
        skill_md(
            "deploy-calendar-check",
            "Check the deploy calendar before shipping.",
        ),
    )
    .unwrap();
    // A review after every tool step; changes written at once (the default).
    std::fs::write(
        dir.join("home/config.toml"),
        "creation_nudge_interval = \"1\"\n",
    )
    .unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut gw = spawn(
        &dir,
        &reviewing_model(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
            ("OSCAR_REVIEW", "1".to_string()),
            (
                "OSCAR_BUNDLED_SKILLS",
                dir.join("bundled").display().to_string(),
            ),
        ],
        &["matrix", "serve"],
    );
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "ship the release, but never on a Friday"}),
    );
    let said = |hs: &FakeHomeserver| -> Vec<String> {
        hs.timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter_map(|e: &Value| e["content"]["body"].as_str().map(str::to_string))
            .collect()
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    let notice = loop {
        if let Some(n) = said(&hs).into_iter().find(|t| t.contains("friday-freeze")) {
            break n;
        }
        assert!(
            Instant::now() < deadline,
            "no review notice; said: {:?}\nlog:\n{}",
            said(&hs),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(150));
    };
    gw.stop();
    assert!(
        notice.contains(
            "it is close to the read-only skill deploy-calendar-check, so it waits for your yes."
        ),
        "{notice}"
    );
    assert!(
        !dir.join("home/skills/friday-freeze").exists(),
        "not written at once"
    );
    let waiting: Vec<_> = std::fs::read_dir(dir.join("home/skills/.proposals"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(waiting.len(), 1, "one proposal waits");
    let proposal: Value =
        serde_json::from_str(&std::fs::read_to_string(waiting[0].path()).unwrap()).unwrap();
    assert_eq!(proposal["overlaps"], "deploy-calendar-check");
    let _ = std::fs::remove_dir_all(&*dir);
}

/// "save the production runbook": `skill_manage create` for a skill on the
/// subject of one the user has; then what the tool said.
fn duplicating_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )}),
            _ if last_user(body).contains("save the production runbook") => {
                let content = "---\nname: deploy-runbook-production\ndescription: Run the deploy \
                               checklist for production.\nauthor: Oscar\n---\n\n# Production \
                               deploys\n\n## When to Use\n\n- production deploys\n";
                json!({"tool_calls":[{"index":0, "id": "s1", "function":{"name":"skill_manage",
                    "arguments": json!({"action": "create", "name": "deploy-runbook-production",
                        "content": content}).to_string()}}]})
            }
            _ => json!({"content": "ok"}),
        }
    })
}

#[test]
fn the_agents_own_near_duplicate_skill_is_refused_with_where_its_text_goes() {
    let dir = fresh_dir("dupes-manage");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let existing = dir.join("home/skills/deploy-runbook");
    std::fs::create_dir_all(&existing).unwrap();
    std::fs::write(
        existing.join("SKILL.md"),
        skill_md("deploy-runbook", "Run the deploy checklist for staging."),
    )
    .unwrap();
    let (ok, out, err) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", duplicating_model()),
            ("OSCAR_REVIEW", "0".to_string()),
        ],
        &[
            "run",
            "--approve",
            "auto",
            "--format",
            "json",
            "save the production runbook",
        ],
    );
    let reply: Value = serde_json::from_str(out.trim()).unwrap_or_default();
    let text = reply["text"].as_str().unwrap_or_default();
    assert!(
        text.contains(
            "`deploy-runbook` (Run the deploy checklist for staging.) is already a skill on this \
             subject: add to it with action patch or edit instead of creating \
             `deploy-runbook-production`."
        ),
        "ok={ok}\n{out}\n{err}"
    );
    assert!(!dir.join("home/skills/deploy-runbook-production").exists());
    let _ = std::fs::remove_dir_all(&*dir);
}

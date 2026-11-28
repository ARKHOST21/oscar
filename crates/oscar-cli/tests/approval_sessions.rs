//! Approvals in a chat, through the real binary and the fake homeserver:
//!
//! - A dangerous command can be allowed "for this session": that exact
//!   command then runs again without asking, nothing like it does, and the
//!   grant ends with the conversation. Dangers of other kinds still ask
//!   every time.
//! - Every prompt says how long there is to answer, and when nobody does
//!   the room is told that the command was not run.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{Proc, fresh_dir, last_user, scripted, spawn};
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";
const WAIT: Duration = Duration::from_secs(40);

/// Runs one command for what it is asked ("build": `rm -rf build`, "dist":
/// `rm -rf dist`, "image": `dd`), then says what the tool said.
fn cleaner() -> String {
    scripted(|body: &Value| {
        if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
            return json!({"content": "Cleaning"});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        if let Some(last) = messages.last().filter(|m| m["role"] == "tool") {
            return json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )});
        }
        let command = match last_user(body) {
            asked if asked.contains("build") => "rm -rf build",
            asked if asked.contains("dist") => "rm -rf dist",
            asked if asked.contains("image") => "dd if=a.img of=b.img",
            // On other machines (nothing here is ever reached: they are
            // refused in the chat).
            asked if asked.contains("server") => "ssh root@server.invalid 'sudo rm -rf /srv/data'",
            asked if asked.contains("fleet") => {
                "ansible all -m shell -a \"rm -rf /var/lib/app\" 2>&1 | tail -3"
            }
            asked if asked.contains("container") => "docker exec app rm -rf /data",
            asked => return json!({"content": format!("echo: {asked}")}),
        };
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
            "function": {"name": "bash",
                "arguments": json!({"command": command}).to_string()}}]})
    })
}

fn gateway(hs: &FakeHomeserver, dir: &Path, more: &[(&'static str, String)]) -> Proc {
    let mut env = vec![
        ("MATRIX_HOMESERVER", hs.url.clone()),
        ("MATRIX_ACCESS_TOKEN", hs.login(OSCAR, "OSCARDEV")),
        ("MATRIX_ALLOWED_USERS", YURI.to_string()),
    ];
    env.extend(more.iter().cloned());
    spawn(dir, &cleaner(), &env, &["matrix", "serve"])
}

fn says(hs: &FakeHomeserver, body: &str) {
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": body}),
    );
}

/// What Oscar posted (not his edits of it), oldest first.
fn said(hs: &FakeHomeserver) -> Vec<String> {
    hs.timeline(ROOM)
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .filter(|e| !e["content"]["m.new_content"].is_object())
        .map(|e| e["content"]["body"].as_str().unwrap_or("").to_string())
        .collect()
}

fn prompts(hs: &FakeHomeserver) -> Vec<String> {
    said(hs)
        .into_iter()
        .filter(|text| text.starts_with("Approval needed for bash"))
        .collect()
}

/// How many answers ("tool said: …") there are so far.
fn answers(hs: &FakeHomeserver) -> usize {
    said(hs)
        .iter()
        .filter(|text| text.starts_with("tool said:"))
        .count()
}

fn wait_for(what: &str, gw: &Proc, hs: &FakeHomeserver, mut found: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !found() {
        assert!(
            Instant::now() < deadline,
            "{what}\nsaid: {:#?}\ngateway log:\n{}",
            said(hs),
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn folder(dir: &Path, name: &str) -> std::path::PathBuf {
    let path = dir.join("ws").join(name);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(path.join("out.o"), "x").unwrap();
    path
}

#[test]
fn a_dangerous_command_is_allowed_for_the_session_as_that_command_only() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-session");
    let gw = gateway(&hs, &dir, &[]);

    // Asked once, with what "for this session" lets through said plainly.
    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    let prompt = prompts(&hs).remove(0);
    assert!(
        prompt.contains("⚠️ dangerous: recursive delete"),
        "{prompt}"
    );
    // What the grant covers: this command, in this folder.
    assert!(
        prompt.contains(&format!(
            "🔁 allow this exact dangerous command in {} for the rest of the session: it then \
             runs again without asking",
            dir.join("ws").display()
        )),
        "{prompt}"
    );
    assert!(prompt.contains("!approve session"), "{prompt}");
    assert!(!prompt.contains("every time"), "{prompt}");
    assert!(
        !prompt.contains("📌"),
        "never always for a dangerous one: {prompt}"
    );
    assert!(build.exists(), "nothing ran before the answer");
    says(&hs, "!approve session");
    wait_for("the first run", &gw, &hs, || answers(&hs) == 1);
    assert!(!build.exists());

    // The same command again: it runs without asking, and is on record.
    let build = folder(&dir, "build");
    says(&hs, "clean the build again");
    wait_for("the second run", &gw, &hs, || answers(&hs) == 2);
    assert!(!build.exists());
    assert_eq!(prompts(&hs).len(), 1, "not asked again: {:#?}", said(&hs));
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(
        audit
            .lines()
            .any(|line| line.contains("\"session_approved\"")
                && line.contains("rm -rf build")
                && line.contains("\"dangerous\":true")),
        "{audit}"
    );

    // Another command of the same kind is not covered.
    let dist = folder(&dir, "dist");
    says(&hs, "clean the dist");
    wait_for("the prompt for another command", &gw, &hs, || {
        prompts(&hs).len() == 2
    });
    assert!(dist.exists());
    says(&hs, "!deny");
    wait_for("the refusal", &gw, &hs, || answers(&hs) == 3);
    assert!(dist.exists(), "denied: it did not run");

    // A danger of another kind asks every time: no grant is offered, and
    // "session" typed anyway allows it this once.
    std::fs::write(dir.join("ws/a.img"), "image").unwrap();
    says(&hs, "copy the image");
    wait_for("the prompt for dd", &gw, &hs, || prompts(&hs).len() == 3);
    let prompt = prompts(&hs).remove(2);
    assert!(
        prompt.contains("a human must approve, every time"),
        "{prompt}"
    );
    assert!(
        prompt.contains("⚠️ I ask for this one every time."),
        "{prompt}"
    );
    assert!(!prompt.contains("🔁"), "{prompt}");
    says(&hs, "!approve session");
    wait_for("the copy", &gw, &hs, || answers(&hs) == 4);
    assert!(dir.join("ws/b.img").exists());
    says(&hs, "copy the image again");
    wait_for("asked again for dd", &gw, &hs, || prompts(&hs).len() == 4);
    says(&hs, "!deny");
    wait_for("the second refusal", &gw, &hs, || answers(&hs) == 5);

    // A new conversation starts without the grant.
    says(&hs, "!new");
    wait_for("the new conversation", &gw, &hs, || {
        said(&hs)
            .iter()
            .any(|text| text.starts_with("Started a new conversation"))
    });
    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("asked again in the new conversation", &gw, &hs, || {
        prompts(&hs).len() == 5
    });
    assert!(build.exists());
    says(&hs, "!deny");
    wait_for("the last refusal", &gw, &hs, || answers(&hs) == 6);
    assert!(build.exists());
}

#[test]
fn a_prompt_says_its_time_limit_and_the_room_hears_when_it_ran_out() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-timeout");
    // Five seconds to answer (the shortest there is; five minutes unless
    // set).
    let gw = gateway(&hs, &dir, &[("OSCAR_APPROVAL_TIMEOUT", "5".to_string())]);
    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    let prompt = prompts(&hs).remove(0);
    assert!(
        prompt.contains("\n⏳ 5 s to answer, then it counts as denied.\n"),
        "{prompt}"
    );
    // Nobody answers.
    wait_for("the room is told", &gw, &hs, || {
        said(&hs)
            .iter()
            .any(|text| text == "⌛ No answer within 5 s: bash was not run.")
    });
    wait_for("the turn answers", &gw, &hs, || answers(&hs) == 1);
    assert!(
        said(&hs)
            .iter()
            .any(|text| text.starts_with("tool said:") && text.contains("approval timed out")),
        "{:#?}",
        said(&hs)
    );
    assert!(build.exists(), "it was not run");
    // Too late now: nothing waits.
    says(&hs, "!approve");
    wait_for("nothing waits", &gw, &hs, || {
        said(&hs)
            .iter()
            .any(|text| text.contains("Nothing is waiting for approval"))
    });
    assert!(build.exists());
}

#[test]
fn the_default_time_limit_is_five_minutes_and_is_in_the_prompt() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-default-limit");
    let gw = gateway(&hs, &dir, &[]);
    folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    let prompt = prompts(&hs).remove(0);
    assert!(
        prompt.contains("\n⏳ 5 min to answer, then it counts as denied.\n"),
        "{prompt}"
    );
    says(&hs, "!deny");
    wait_for("the refusal", &gw, &hs, || answers(&hs) == 1);
}

/// With approvals at `auto` (the default), a dangerous command sent to
/// another machine or into a container is asked about like one run here,
/// every time: over ssh, through Ansible's shell module, with docker exec.
/// It ran without a question before.
#[test]
fn a_dangerous_command_on_another_machine_asks_a_person_in_auto_mode() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-remote");
    let gw = gateway(&hs, &dir, &[]);
    for (n, (ask, command)) in [
        ("clean the server", "sudo rm -rf /srv/data"),
        ("clean the fleet", "rm -rf /var/lib/app"),
        ("clean the container", "rm -rf /data"),
    ]
    .into_iter()
    .enumerate()
    {
        says(&hs, ask);
        wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == n + 1);
        let prompt = prompts(&hs).remove(n);
        assert!(prompt.contains(command), "{prompt}");
        assert!(prompt.contains("⚠️ dangerous:"), "{prompt}");
        assert!(
            prompt.contains("a human must approve, every time"),
            "{prompt}"
        );
        assert!(
            prompt.contains("⚠️ I ask for this one every time."),
            "{prompt}"
        );
        assert!(!prompt.contains("🔁") && !prompt.contains("📌"), "{prompt}");
        says(&hs, "!deny");
        wait_for("the refusal", &gw, &hs, || answers(&hs) == n + 1);
    }
    // Nothing of it ran: no command of these is in the command log.
    let ran = std::fs::read_to_string(dir.join("home/audit/commands.jsonl")).unwrap_or_default();
    assert!(
        !ran.contains("rm -rf"),
        "a refused remote command ran: {ran}"
    );
}

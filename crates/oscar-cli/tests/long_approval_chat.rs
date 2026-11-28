//! A command too long for a chat approval prompt, through the real binary
//! and a fake Matrix homeserver: the prompt shows its start and says it is
//! cut short, all of it arrives as `approval-1.txt` just before the prompt
//! (so what is approved can be read in full first), and approving runs all
//! of it.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted, spawn};
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";
const WAIT: Duration = Duration::from_secs(40);

/// 122 lines, about 7,000 characters: a folder, 120 lines written into a
/// file in it, the last one read back.
fn script() -> String {
    let mut s = String::from("mkdir -p approval-test\n");
    for i in 1..=120 {
        s.push_str(&format!(
            "echo 'line {i} of the approval test' >> approval-test/lines.txt\n"
        ));
    }
    s.push_str("tail -n 1 approval-test/lines.txt");
    s
}

/// "run the approval test": the script as one bash call, then what it said.
fn long_script_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )}),
            _ if last_user(body).contains("run the approval test") => {
                json!({"tool_calls":[{"index":0, "id": "c1", "function":{"name":"bash",
                    "arguments": json!({"command": script()}).to_string()}}]})
            }
            _ => json!({"content": "ok"}),
        }
    })
}

fn wait_for(what: &str, log: &dyn Fn() -> String, mut found: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !found() {
        assert!(Instant::now() < deadline, "{what}; log:\n{}", log());
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn from_oscar(hs: &FakeHomeserver) -> Vec<Value> {
    hs.timeline(ROOM)
        .into_iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .collect()
}

#[test]
fn a_long_command_is_cut_in_the_prompt_sent_whole_as_a_file_and_runs_when_approved() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("long-approval-matrix");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut gw = spawn(
        &dir,
        &long_script_model(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
            // Approvals are asked in the chat (the default is `auto`).
            ("OSCAR_APPROVE", "ask".to_string()),
        ],
        &["matrix", "serve"],
    );
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "run the approval test"}),
    );
    let is_prompt = |e: &Value| {
        e["content"]["body"]
            .as_str()
            .is_some_and(|b| b.starts_with("Approval needed for bash"))
    };
    wait_for("the approval prompt", &|| gw.log(), || {
        from_oscar(&hs).iter().any(is_prompt)
    });

    let events = from_oscar(&hs);
    let prompt_at = events.iter().position(is_prompt).unwrap();
    let file_at = events
        .iter()
        .position(|e| {
            e["content"]["msgtype"] == "m.file" && e["content"]["body"] == "approval-1.txt"
        })
        .expect("the whole command as a file");
    assert!(file_at < prompt_at, "the file comes first: {events:#?}");

    // The file holds the command exactly.
    let mxc = events[file_at]["content"]["url"].as_str().unwrap();
    let (bytes, mime) = hs.media(mxc).expect("uploaded");
    assert_eq!(String::from_utf8(bytes).unwrap(), script());
    assert!(mime.starts_with("text/plain"), "{mime}");

    // The prompt: the start of the command, and that it is cut short.
    let body = events[prompt_at]["content"]["body"].as_str().unwrap();
    let total = script().chars().count();
    assert!(
        body.contains("echo 'line 1 of the approval test'"),
        "{body}"
    );
    assert!(!body.contains("line 120 of"), "{body}");
    assert!(
        body.contains(&format!(
            "✂️ Cut short: this is the first 1500 of {total} characters (122 lines). All of it is \
             in approval-1.txt, just above."
        )),
        "{body}"
    );

    // Approved: all of it runs.
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "!approve"}),
    );
    wait_for("the answer after the script ran", &|| gw.log(), || {
        from_oscar(&hs).iter().any(|e| {
            e["content"]["body"]
                .as_str()
                .is_some_and(|b| b.contains("line 120 of the approval test"))
        })
    });
    let written = std::fs::read_to_string(dir.join("ws/approval-test/lines.txt")).unwrap();
    assert_eq!(written.lines().count(), 120);
    gw.stop();
    let _ = std::fs::remove_dir_all(&*dir);
}

/// "find the token": a search through a folder of credential files, which
/// always asks a person.
fn credential_search_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": "done"}),
            _ if last_user(body).contains("find the token") => {
                json!({"tool_calls":[{"index":0, "id": "g1", "function":{"name":"bash",
                    "arguments": json!({"command": "grep -rl token ~/.config"}).to_string()}}]})
            }
            _ => json!({"content": "ok"}),
        }
    })
}

/// Why a dangerous command asks stands above it as written: the paths of
/// the warning are not struck through by Markdown (`~` … `~`).
#[test]
fn a_dangerous_commands_warning_shows_its_paths_as_written() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-reason-matrix");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join(".config/gh")).unwrap();
    std::fs::write(dir.join(".config/gh/hosts.yml"), "github.com:\n  user: x\n").unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut gw = spawn(
        &dir,
        &credential_search_model(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
        ],
        &["matrix", "serve"],
    );
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "find the token"}),
    );
    let is_prompt = |e: &Value| {
        e["content"]["body"]
            .as_str()
            .is_some_and(|b| b.starts_with("Approval needed for bash"))
    };
    wait_for("the approval prompt", &|| gw.log(), || {
        from_oscar(&hs).iter().any(is_prompt)
    });
    let prompt = from_oscar(&hs).into_iter().find(is_prompt).unwrap();
    gw.stop();
    let body = prompt["content"]["body"].as_str().unwrap();
    let html = prompt["content"]["formatted_body"]
        .as_str()
        .unwrap_or_default();
    assert!(body.contains("⚠️ dangerous:"), "{body}");
    assert!(body.contains("\\~/.config"), "escaped in the text: {body}");
    // What Element shows: the paths as written, nothing struck through.
    assert!(html.contains("~/.config"), "{html}");
    assert!(!html.contains("<del>") && !html.contains("<s>"), "{html}");
    let _ = std::fs::remove_dir_all(&*dir);
}

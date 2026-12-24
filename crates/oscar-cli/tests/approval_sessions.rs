//! Approvals in a chat, through the real binary and the fake homeserver:
//!
//! - A dangerous command can be allowed "for this session", with 🔁 or
//!   `!approve session`: the prompt says what that covers and for how
//!   long, calls of that kind then run without asking (the room is told
//!   each time), another kind still asks, and the grant ends when its
//!   time is up or with the conversation.
//! - Every prompt says how long there is to answer. When nobody does, the
//!   command is not run and its question stays open: a late yes runs
//!   exactly it, once, after a restart too, and 🔁 also gives the session
//!   approval the prompt offered.
//! - A session approval goes on over a restart of the gateway, and ends
//!   with the conversation.
//! - In the yolo mode (`!yolo`) a dangerous command runs without a prompt:
//!   the room is told, and it is on record. A change to Oscar's own
//!   settings still asks, and `!yolo off` brings the prompts back.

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
/// `rm -rf dist`, "permissions": `chmod -R`, "image": `dd`), then says what
/// the tool said.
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
            asked if asked.contains("permissions") || asked.contains("chmod") => "chmod -R 755 .",
            asked if asked.contains("image") => "dd if=a.img of=b.img",
            // Oscar's own approval mode (refused in the chat, or by the
            // oscar binary itself in a tool's shell).
            asked if asked.contains("settings") => "oscar config set approve never",
            // On other machines (nothing here is ever reached: they are
            // refused in the chat).
            asked if asked.contains("server") => "ssh root@server.invalid 'sudo rm -rf /srv/data'",
            asked if asked.contains("fleet") => {
                "ansible all -m shell -a \"rm -rf /var/lib/app\" 2>&1 | tail -3"
            }
            asked if asked.contains("container") => "docker exec app rm -rf /data",
            // A system file written on servers in a loop, then the next
            // step on others (the `.invalid` names never resolve).
            asked if asked.contains("timers") => {
                "for h in a.invalid b.invalid; do timeout 5 ssh -o BatchMode=yes \
                 -o ConnectTimeout=2 $h 'set -e\nmkdir -p /etc/x.timer.d\n\
                 cat > /etc/x.timer.d/hourly.conf <<EOF\n[Timer]\nOnCalendar=hourly\nEOF\n\
                 systemctl daemon-reload' 2>&1 | tail -1; done"
            }
            asked if asked.contains("apt lists") => {
                "for h in c.invalid d.invalid; do timeout 5 ssh -o BatchMode=yes \
                 -o ConnectTimeout=2 $h 'printf \"%s\\n\" a > /etc/apt/apt.conf.d/99-x.conf; \
                 systemctl start apt-daily.service; echo \"$(hostname)\"' 2>&1 | tail -1; done"
            }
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

/// The event of the `n`th prompt (from 0).
fn prompt_event(hs: &FakeHomeserver, n: usize) -> String {
    hs.timeline(ROOM)
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .filter(|e| !e["content"]["m.new_content"].is_object())
        .filter(|e| {
            e["content"]["body"]
                .as_str()
                .is_some_and(|text| text.starts_with("Approval needed for bash"))
        })
        .nth(n)
        .and_then(|e| e["event_id"].as_str().map(str::to_string))
        .expect("the prompt's event")
}

/// The reactions Oscar put under the event `target`, in order.
fn pills(hs: &FakeHomeserver, target: &str) -> Vec<String> {
    hs.timeline(ROOM)
        .iter()
        .filter(|e| {
            e["type"] == "m.reaction"
                && e["sender"] == OSCAR
                && e["content"]["m.relates_to"]["event_id"] == target
        })
        .filter_map(|e| {
            e["content"]["m.relates_to"]["key"]
                .as_str()
                .map(str::to_string)
        })
        .collect()
}

fn reacts(hs: &FakeHomeserver, target: &str, key: &str) {
    hs.inject(
        ROOM,
        YURI,
        "m.reaction",
        json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": target, "key": key}}),
    );
}

/// The lines that say a call ran under a session grant.
fn grant_notes(hs: &FakeHomeserver) -> Vec<String> {
    said(hs)
        .into_iter()
        .filter(|text| text.contains("allowed by your session approval"))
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

/// With approvals at `auto` (the default) the only prompts a room sees are
/// the dangerous ones: each offers ✅, 🔁 and ❌.
#[test]
fn a_dangerous_command_is_allowed_for_the_session_as_its_kind() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-session");
    let gw = gateway(&hs, &dir, &[]);

    // Asked once, with what "for this session" lets through, and for how
    // long, said plainly.
    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    let prompt = prompts(&hs).remove(0);
    assert!(
        prompt.contains("⚠️ dangerous: recursive delete — a human must approve\n"),
        "{prompt}"
    );
    assert!(
        prompt.contains(
            "\n✅ allow once\n🔁 allow recursive delete for the rest of the session\n❌ \
             deny\nOr type !approve, !approve session or !deny."
        ),
        "{prompt}"
    );
    assert!(!prompt.contains("every time"), "{prompt}");
    assert!(
        !prompt.contains("📌"),
        "never always for a dangerous one: {prompt}"
    );
    // The three choices are under the prompt as reactions.
    let target = prompt_event(&hs, 0);
    wait_for("the pills", &gw, &hs, || pills(&hs, &target).len() == 3);
    assert_eq!(pills(&hs, &target), ["✅", "🔁", "❌"]);
    assert!(build.exists(), "nothing ran before the answer");
    reacts(&hs, &target, "🔁");
    wait_for("the first run", &gw, &hs, || answers(&hs) == 1);
    assert!(!build.exists());
    assert!(grant_notes(&hs).is_empty(), "a person answered that one");

    // The same command again: it runs without asking, the room is told
    // why, and it is on record.
    let build = folder(&dir, "build");
    says(&hs, "clean the build again");
    wait_for("the second run", &gw, &hs, || answers(&hs) == 2);
    assert!(!build.exists());
    assert_eq!(prompts(&hs).len(), 1, "not asked again: {:#?}", said(&hs));
    wait_for("the note", &gw, &hs, || grant_notes(&hs).len() == 1);
    assert_eq!(
        grant_notes(&hs),
        ["🔁 bash: allowed by your session approval"]
    );
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(
        audit
            .lines()
            .any(|line| line.contains("\"session_approved\"")
                && line.contains("rm -rf build")
                && line.contains("\"dangerous\":true")),
        "{audit}"
    );

    // Another command of the same kind, in the same folder: covered too.
    let dist = folder(&dir, "dist");
    says(&hs, "clean the dist");
    wait_for("the third run", &gw, &hs, || answers(&hs) == 3);
    assert!(!dist.exists());
    assert_eq!(prompts(&hs).len(), 1, "the same kind: {:#?}", said(&hs));
    wait_for("the second note", &gw, &hs, || grant_notes(&hs).len() == 2);

    // Another kind of danger asks, with all three choices.
    says(&hs, "open the permissions");
    wait_for("the prompt for another kind", &gw, &hs, || {
        prompts(&hs).len() == 2
    });
    let prompt = prompts(&hs).remove(1);
    assert!(
        prompt.contains(
            "🔁 allow recursive permission or ownership change for the rest of the session\n"
        ),
        "{prompt}"
    );
    let target = prompt_event(&hs, 1);
    wait_for("its pills", &gw, &hs, || pills(&hs, &target).len() == 3);
    assert_eq!(pills(&hs, &target), ["✅", "🔁", "❌"]);
    reacts(&hs, &target, "❌");
    wait_for("the refusal", &gw, &hs, || answers(&hs) == 4);

    // Another kind again, allowed with the typed answer this time.
    std::fs::write(dir.join("ws/a.img"), "image").unwrap();
    says(&hs, "copy the image");
    wait_for("the prompt for dd", &gw, &hs, || prompts(&hs).len() == 3);
    let prompt = prompts(&hs).remove(2);
    assert!(
        prompt.contains("⚠️ dangerous: dd overwrites data in place — a human must approve\n"),
        "{prompt}"
    );
    assert!(
        prompt.contains("🔁 allow dd overwrites data in place for the rest of the session\n"),
        "{prompt}"
    );
    says(&hs, "!approve session");
    wait_for("the copy", &gw, &hs, || answers(&hs) == 5);
    assert!(dir.join("ws/b.img").exists());
    std::fs::remove_file(dir.join("ws/b.img")).unwrap();
    says(&hs, "copy the image again");
    wait_for("the second copy", &gw, &hs, || answers(&hs) == 6);
    assert!(dir.join("ws/b.img").exists());
    assert_eq!(prompts(&hs).len(), 3, "covered: {:#?}", said(&hs));
    wait_for("the third note", &gw, &hs, || grant_notes(&hs).len() == 3);

    // A new conversation starts without the grants.
    says(&hs, "!new");
    wait_for("the new conversation", &gw, &hs, || {
        said(&hs)
            .iter()
            .any(|text| text.starts_with("Started a new conversation"))
    });
    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("asked again in the new conversation", &gw, &hs, || {
        prompts(&hs).len() == 4
    });
    assert!(build.exists());
    says(&hs, "!deny");
    wait_for("the last refusal", &gw, &hs, || answers(&hs) == 7);
    assert!(build.exists());
}

/// A file written under `/etc` on other servers (over `ssh`, with a
/// here-document) is one danger there: the prompt names it without the
/// ordinary steps around it, and "for this session" covers the next step
/// on other servers too.
#[test]
fn a_system_file_written_over_ssh_is_allowed_for_the_session_as_its_danger() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-remote-etc");
    let gw = gateway(&hs, &dir, &[]);

    says(&hs, "set up the timers");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    let prompt = prompts(&hs).remove(0);
    let danger = "a redirect writes system configuration in /etc";
    assert!(
        prompt.contains(
            "⚠️ dangerous: timeout wraps a dangerous command: ssh runs a dangerous command \
             on the other side: a redirect writes system configuration in /etc — a human \
             must approve\n"
        ),
        "{prompt}"
    );
    assert!(
        prompt.contains(&format!("🔁 allow {danger} for the rest of the session\n")),
        "{prompt}"
    );
    for noise in ["mkdir can modify state", "unrecognised program", "not read"] {
        assert!(!prompt.contains(noise), "{noise}: {prompt}");
    }
    let target = prompt_event(&hs, 0);
    wait_for("the pills", &gw, &hs, || pills(&hs, &target).len() == 3);
    reacts(&hs, &target, "🔁");
    wait_for("the first run", &gw, &hs, || answers(&hs) == 1);

    // The next step, on other servers and with other work around the same
    // danger: it runs without asking, and the room is told why.
    says(&hs, "refresh the apt lists");
    wait_for("the second run", &gw, &hs, || answers(&hs) == 2);
    assert_eq!(prompts(&hs).len(), 1, "not asked again: {:#?}", said(&hs));
    wait_for("the note", &gw, &hs, || grant_notes(&hs).len() == 1);
}

/// A grant for a dangerous call ends when its time is up
/// (`dangerous_session_minutes`, a quarter of a minute here): the same
/// command asks again.
#[test]
fn a_session_grant_for_a_dangerous_command_runs_out() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-session-expiry");
    let limit = Duration::from_secs(15);
    let gw = gateway(
        &hs,
        &dir,
        &[("OSCAR_DANGEROUS_SESSION_MINUTES", "0.25".to_string())],
    );
    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    let prompt = prompts(&hs).remove(0);
    assert!(
        prompt.contains("🔁 allow for this session (1 min): recursive delete\n"),
        "{prompt}"
    );
    let granted = Instant::now();
    says(&hs, "!approve session");
    wait_for("the first run", &gw, &hs, || answers(&hs) == 1);
    assert!(!build.exists());

    // In time: it runs on the grant.
    let build = folder(&dir, "build");
    says(&hs, "clean the build again");
    wait_for("the second run", &gw, &hs, || answers(&hs) == 2);
    if granted.elapsed() < limit {
        assert!(!build.exists());
        assert_eq!(prompts(&hs).len(), 1, "{:#?}", said(&hs));
        wait_for("the note", &gw, &hs, || grant_notes(&hs).len() == 1);
        assert_eq!(
            grant_notes(&hs),
            ["🔁 bash: allowed by your session approval, 1 min left"]
        );
    }

    // After its time: asked again, like the first time.
    std::thread::sleep((limit + Duration::from_secs(1)).saturating_sub(granted.elapsed()));
    let asked = prompts(&hs).len();
    let build = folder(&dir, "build");
    says(&hs, "clean the build once more");
    wait_for("asked again when the grant ran out", &gw, &hs, || {
        prompts(&hs).len() == asked + 1
    });
    assert!(build.exists(), "nothing ran before the answer");
    let again = prompts(&hs).pop().unwrap();
    assert!(
        again.contains("🔁 allow for this session (1 min): recursive delete\n"),
        "{again}"
    );
    says(&hs, "!deny");
    wait_for("the refusal", &gw, &hs, || answers(&hs) == 3);
    assert!(build.exists());
}

/// The question a prompt nobody answered leaves open.
fn open_questions(hs: &FakeHomeserver) -> Vec<(String, String)> {
    hs.timeline(ROOM)
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .filter(|e| !e["content"]["m.new_content"].is_object())
        .filter_map(|e| {
            let text = e["content"]["body"].as_str()?;
            text.starts_with("⌛ No answer within").then(|| {
                (
                    e["event_id"].as_str().unwrap().to_string(),
                    text.to_string(),
                )
            })
        })
        .collect()
}

/// Ask for `what`, let the prompt run out, and wait for the turn's end:
/// the open question's event.
fn runs_out(hs: &FakeHomeserver, gw: &Proc, what: &str) -> String {
    let (before, done) = (open_questions(hs).len(), answers(hs));
    says(hs, what);
    wait_for("the open question", gw, hs, || {
        open_questions(hs).len() == before + 1
    });
    wait_for("the turn goes on", gw, hs, || answers(hs) == done + 1);
    open_questions(hs).pop().unwrap().0
}

const FIVE: (&str, &str) = ("OSCAR_APPROVAL_TIMEOUT", "5");

#[test]
fn a_question_nobody_answered_stays_open_and_a_late_yes_runs_exactly_it() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-late");
    // Five seconds to answer (the shortest there is; five minutes unless
    // set).
    let five = [(FIVE.0, FIVE.1.to_string())];
    let gw = gateway(&hs, &dir, &five);
    let build = folder(&dir, "build");
    let question = runs_out(&hs, &gw, "clean the build");
    let prompt = prompts(&hs).remove(0);
    assert!(
        prompt.contains(
            "\n⏳ 5 s to answer, then I go on without it, and you can still answer later.\n"
        ),
        "{prompt}"
    );
    let (_, text) = open_questions(&hs).remove(0);
    assert!(
        text.starts_with("⌛ No answer within 5 s: bash was not run.\n⚠️ dangerous: recursive"),
        "{text}"
    );
    assert!(text.contains("rm -rf build"), "{text}");
    assert!(
        text.contains(
            "You can still answer for 24 h. A yes runs exactly this, once. 🔁 also allows \
             recursive delete for the rest of the session."
        ),
        "{text}"
    );
    assert!(
        said(&hs).iter().any(|text| text.starts_with("tool said:")
            && text.contains("approval timed out")
            && text.contains("The question stays open")),
        "{:#?}",
        said(&hs)
    );
    assert!(build.exists(), "it was not run");
    assert_eq!(pills(&hs, &question), ["✅", "🔁", "❌"]);

    // The gateway restarts in between; the answer still counts.
    drop(gw);
    let gw = gateway(&hs, &dir, &five);
    reacts(&hs, &question, "✅");
    wait_for("the late run", &gw, &hs, || answers(&hs) == 2);
    assert!(!build.exists(), "it ran");
    assert_eq!(prompts(&hs).len(), 1, "without another prompt");

    // Once: the same command asks again.
    let build = folder(&dir, "build");
    reacts(&hs, &question, "👍");
    says(&hs, "clean the build again");
    wait_for("another prompt", &gw, &hs, || prompts(&hs).len() == 2);
    assert!(build.exists());
    says(&hs, "!deny");
    wait_for("the denial", &gw, &hs, || answers(&hs) == 3);
    assert!(build.exists());
}

#[test]
fn a_late_question_is_answered_by_typing_and_ends_with_the_conversation() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-late-typed");
    let gw = gateway(&hs, &dir, &[(FIVE.0, FIVE.1.to_string())]);
    let heard = |what: &str, text: &str| {
        wait_for(what, &gw, &hs, || {
            said(&hs).iter().any(|t| t.contains(text))
        })
    };

    // Two are open: a typed answer does not guess.
    let (build, dist) = (folder(&dir, "build"), folder(&dir, "dist"));
    runs_out(&hs, &gw, "clean the build");
    let second = runs_out(&hs, &gw, "clean the dist");
    says(&hs, "!approve");
    heard("which one", "2 questions are open");
    // ❌ on one of them, then `!approve` means the other.
    reacts(&hs, &second, "❌");
    std::thread::sleep(Duration::from_millis(1500));
    says(&hs, "!approve");
    wait_for("the late run", &gw, &hs, || answers(&hs) == 3);
    assert!(!build.exists() && dist.exists());
    says(&hs, "!approve");
    heard("nothing is left", "Nothing is waiting for approval");

    // A new conversation: the old question runs nothing.
    let question = runs_out(&hs, &gw, "clean the dist");
    says(&hs, "!new");
    std::thread::sleep(Duration::from_millis(1500));
    reacts(&hs, &question, "✅");
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(answers(&hs), 4);
    assert!(dist.exists());
}

/// 🔁 on a question whose time ran out allows what the prompt offered, as in
/// time; a restart of the gateway keeps it, `!new` ends it.
#[test]
fn a_late_yes_for_the_session_holds_over_a_restart_until_the_conversation_ends() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-late-session");
    let five = [(FIVE.0, FIVE.1.to_string())];
    let gw = gateway(&hs, &dir, &five);
    let (build, dist) = (folder(&dir, "build"), folder(&dir, "dist"));
    runs_out(&hs, &gw, "clean the build");
    // On the prompt itself, whose pills stay on Matrix.
    reacts(&hs, &prompt_event(&hs, 0), "🔁");
    wait_for("the late run", &gw, &hs, || answers(&hs) == 2);
    assert!(!build.exists(), "it ran");
    says(&hs, "clean the dist");
    wait_for("the same danger", &gw, &hs, || answers(&hs) == 3);
    assert!(!dist.exists(), "without a question");

    // After a restart the conversation goes on, and so does the yes.
    drop(gw);
    let gw = gateway(&hs, &dir, &five);
    let build = folder(&dir, "build");
    says(&hs, "clean the build once more");
    wait_for("the run after the restart", &gw, &hs, || answers(&hs) == 4);
    assert!(!build.exists());
    assert_eq!(prompts(&hs).len(), 1, "{:#?}", said(&hs));
    assert_eq!(grant_notes(&hs).len(), 3, "each is told: {:#?}", said(&hs));
    // Another danger still asks; typed for the session, late as well.
    runs_out(&hs, &gw, "fix the permissions");
    says(&hs, "!approve session");
    wait_for("the typed late yes", &gw, &hs, || answers(&hs) == 6);
    says(&hs, "fix the permissions again");
    wait_for("the second run", &gw, &hs, || answers(&hs) == 7);
    assert_eq!(prompts(&hs).len(), 2, "{:#?}", said(&hs));

    // A new conversation starts without it, after a restart too.
    says(&hs, "!new");
    std::thread::sleep(Duration::from_millis(1500));
    drop(gw);
    let gw = gateway(&hs, &dir, &five);
    let build = folder(&dir, "build");
    says(&hs, "clean the build in the new one");
    wait_for("the question", &gw, &hs, || prompts(&hs).len() == 3);
    assert!(build.exists());
    says(&hs, "!deny");
    wait_for("the refusal", &gw, &hs, || answers(&hs) == 8);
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
        prompt.contains(
            "\n⏳ 5 min to answer, then I go on without it, and you can still answer later.\n"
        ),
        "{prompt}"
    );
    says(&hs, "!deny");
    wait_for("the refusal", &gw, &hs, || answers(&hs) == 1);
}

/// With approvals at `auto` (the default), a dangerous command sent to
/// another machine or into a container is asked about like one run here:
/// over ssh, through Ansible's shell module, with docker exec. What may be
/// allowed for the session is its danger, wherever it works.
#[test]
fn a_dangerous_command_on_another_machine_asks_a_person_in_auto_mode() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-remote");
    let gw = gateway(&hs, &dir, &[]);
    for (n, (ask, command, covers)) in [
        // The danger, wherever it works: on a server, through ansible, in
        // a container.
        (
            "clean the server",
            "sudo rm -rf /srv/data",
            "recursive delete",
        ),
        ("clean the fleet", "rm -rf /var/lib/app", "recursive delete"),
        ("clean the container", "rm -rf /data", "recursive delete"),
    ]
    .into_iter()
    .enumerate()
    {
        says(&hs, ask);
        wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == n + 1);
        let prompt = prompts(&hs).remove(n);
        assert!(prompt.contains(command), "{prompt}");
        assert!(prompt.contains("⚠️ dangerous:"), "{prompt}");
        assert!(!prompt.contains("every time"), "{prompt}");
        assert!(
            prompt.contains(&format!("🔁 allow {covers} for the rest of the session\n")),
            "{prompt}"
        );
        assert!(!prompt.contains("📌"), "{prompt}");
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

/// `!yolo` switches the conversation to the yolo mode: a dangerous command
/// runs without a prompt, the room is told that nobody was asked, and the
/// audit log has it as the mode's doing. What stays a person's in every
/// mode still asks, and `!yolo off` brings the prompts back.
#[test]
fn in_yolo_a_dangerous_command_runs_unasked_and_the_room_is_told() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-yolo");
    let gw = gateway(&hs, &dir, &[]);
    let replied = |start: &str| said(&hs).iter().any(|text| text.starts_with(start));

    says(&hs, "!yolo");
    wait_for("the switch", &gw, &hs, || {
        replied("approvals yolo for this session")
    });
    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("the run", &gw, &hs, || answers(&hs) == 1);
    assert!(!build.exists(), "{:#?}", said(&hs));
    assert!(prompts(&hs).is_empty(), "asked: {:#?}", said(&hs));
    wait_for("the note", &gw, &hs, || {
        replied("⚡ bash: recursive delete, not asked (approvals yolo)")
    });
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert!(
        audit.lines().any(|line| line.contains("\"yolo_approved\"")
            && line.contains("rm -rf build")
            && line.contains("\"dangerous\":true")),
        "{audit}"
    );
    assert!(!audit.contains("\"event\":\"approved\""), "{audit}");

    // Oscar's own settings are a person's in yolo too, and the binary
    // refuses to change them from a tool's shell: refused at once, and
    // nobody is asked a question that could only end in a refusal.
    says(&hs, "change the settings");
    wait_for("the refusal", &gw, &hs, || answers(&hs) == 2);
    assert!(prompts(&hs).is_empty(), "asked: {:#?}", said(&hs));

    // Off again: auto, and the same dangerous command asks.
    says(&hs, "!yolo off");
    wait_for("the switch back", &gw, &hs, || {
        replied("approvals auto for this session")
    });
    let build = folder(&dir, "build");
    says(&hs, "clean the build again");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    assert!(build.exists(), "nothing ran before the answer");
    says(&hs, "!deny");
    wait_for("the second refusal", &gw, &hs, || answers(&hs) == 3);
    assert!(build.exists());
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap();
    assert_eq!(audit.matches("\"yolo_approved\"").count(), 1, "{audit}");
}

/// A gateway that one of Oscar's tools started (`OSCAR_TOOL_SHELL` is set)
/// is never in yolo: `!yolo` and `!approvals yolo save` are refused there
/// and nothing is saved, and the dangerous command still asks in the room.
#[test]
fn a_gateway_a_tool_started_is_not_switched_to_yolo() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("approval-yolo-nested");
    let gw = gateway(&hs, &dir, &[("OSCAR_TOOL_SHELL", "1".to_string())]);
    let refusals = || {
        said(&hs)
            .iter()
            .filter(|text| text.starts_with("refused: yolo is chosen by a person"))
            .count()
    };
    says(&hs, "!yolo");
    wait_for("the refusal", &gw, &hs, || refusals() == 1);
    says(&hs, "!approvals --SAVE yolo");
    wait_for("the second refusal", &gw, &hs, || refusals() == 2);
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(!config.contains("yolo"), "{config}");

    let build = folder(&dir, "build");
    says(&hs, "clean the build");
    wait_for("the prompt", &gw, &hs, || prompts(&hs).len() == 1);
    assert!(build.exists(), "nothing ran before the answer");
    says(&hs, "!deny");
    wait_for("the answer", &gw, &hs, || answers(&hs) == 1);
    assert!(build.exists());
    let audit = std::fs::read_to_string(dir.join("home/audit/approvals.jsonl")).unwrap_or_default();
    assert!(!audit.contains("yolo_approved"), "{audit}");
}

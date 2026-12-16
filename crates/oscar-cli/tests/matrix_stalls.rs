//! The freeze of the Matrix gateway, through the real binary: `oscar matrix
//! serve` against the fake homeserver, a scripted model and a real crypto
//! client for the person writing.
//!
//! A long turn in an encrypted room is sending (the text before its first
//! call) when its "still working" note comes due. The homeserver is slow to
//! take that one message; nothing else is wrong. Before the fix the note
//! was written in the turn's place: it waited for the encryption layer's
//! lock, which the turn held and, no longer run, never released. The turn
//! hung for good, and so did receiving (it needed the same lock): every
//! room went silent until the gateway was restarted.
//!
//! Now: other rooms are answered while the send waits, a `!steer` into the
//! waiting turn is acknowledged, and once the homeserver takes the message
//! the turn goes on and answers.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted, spawn};
use fake_homeserver::{FakeHomeserver, Fault};
use oscar_matrix::MatrixClient;
use oscar_matrix::crypto::{Crypto, Decryption, Trust};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ROOM: &str = "!dm:test";
const PLAIN: &str = "!plain:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// In the encrypted room: says what it is about to do and reads a file,
/// then "All updated.". Elsewhere it echoes. Titles in a word.
fn updates_model() -> String {
    scripted(|body: &Value| {
        if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
            return json!({"content": "Updates"});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let said = |role: &str, what: &str| {
            messages.iter().any(|m| {
                m["role"] == role && m["content"].as_str().is_some_and(|c| c.contains(what))
            })
        };
        if !said("user", "apply the updates") {
            return json!({"content": format!("echo: {}", last_user(body))});
        }
        if messages.iter().any(|m| m["role"] == "tool") {
            return json!({"content": "All updated."});
        }
        json!({
            "content": "Checks done. Applying what's recommended now.",
            "tool_calls": [{"index": 0, "id": "r1", "type": "function",
                "function": {"name": "read_file", "arguments": "{\"path\":\"notes.txt\"}"}}],
        })
    })
}

/// The person writing: a crypto client of her own, cross-signed.
struct Yuri {
    crypto: Crypto,
    client: MatrixClient,
    sent: std::sync::atomic::AtomicU64,
    /// What she has read of Oscar so far (a sync hands each event over
    /// once).
    read: std::sync::Mutex<Vec<String>>,
}

impl Yuri {
    async fn open(hs: &FakeHomeserver, dir: &std::path::Path) -> Self {
        let token = hs.login(YURI, "YURIDEV");
        let crypto = Crypto::open(
            &hs.url,
            &token,
            YURI,
            "YURIDEV",
            &dir.join("yuri-store"),
            Trust::CrossSigned,
        )
        .await
        .unwrap();
        crypto.ensure_cross_signing().await.unwrap();
        Self {
            crypto,
            client: MatrixClient::new(&hs.url, &token),
            sent: Default::default(),
            read: Default::default(),
        }
    }

    /// Write `body` into the encrypted room; the event's id.
    async fn writes(&self, body: &str) -> String {
        let encrypted = self
            .crypto
            .encrypt(
                ROOM,
                &[OSCAR.into(), YURI.into()],
                "m.room.message",
                &json!({"msgtype": "m.text", "body": body}),
            )
            .await
            .unwrap();
        let n = self.sent.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.client
            .send_event(ROOM, "m.room.encrypted", &encrypted, &format!("yuri-{n}"))
            .await
            .unwrap()
    }

    /// What she can read of Oscar's messages in the encrypted room.
    async fn reads(&self) -> Vec<String> {
        let sync = self.client.sync_raw(None).await.unwrap();
        self.crypto.receive_sync(&sync).await.unwrap();
        let events = sync
            .pointer("/rooms/join/!dm:test/timeline/events")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut new = Vec::new();
        for event in events.iter().filter(|e| e["sender"] == OSCAR) {
            if let Decryption::Plain(plain) = self.crypto.decrypt(ROOM, event).await
                && plain["type"] == "m.room.message"
            {
                new.push(plain["content"]["body"].as_str().unwrap_or("").to_string());
            }
        }
        let mut read = self.read.lock().unwrap();
        read.extend(new);
        read.clone()
    }
}

/// Wait up to `limit` for `seen` to hold.
async fn eventually(limit: Duration, mut seen: impl AsyncFnMut() -> bool) -> bool {
    let deadline = Instant::now() + limit;
    loop {
        if seen().await {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Oscar's plain messages in the plain room.
fn said_in_plain(hs: &FakeHomeserver) -> Vec<String> {
    hs.timeline(PLAIN)
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .map(|e| e["content"]["body"].as_str().unwrap_or("").to_string())
        .collect()
}

/// "clean up" runs `touch ran.txt` with bash and "take your time" runs
/// `sleep 8`, then it says what the tool said; anything else is echoed.
fn cleanup_model() -> String {
    scripted(|body: &Value| {
        if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
            return json!({"content": "Cleaning up"});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        if let Some(tool) = messages.iter().rev().find(|m| m["role"] == "tool") {
            return json!({"content": format!(
                "tool said: {}",
                tool["content"].as_str().unwrap_or("")
            )});
        }
        let command = match last_user(body) {
            asked if asked.contains("clean up") => "touch ran.txt",
            asked if asked.contains("take your time") => "sleep 8",
            asked => return json!({"content": format!("echo: {asked}")}),
        };
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
            "function": {"name": "bash",
                "arguments": json!({"command": command}).to_string()}}]})
    })
}

/// The gateway in the plain room, approvals asked in the chat.
fn asking_gateway(
    hs: &FakeHomeserver,
    dir: &std::path::Path,
    more: &[(&'static str, String)],
) -> chat_support::Proc {
    let mut env = vec![
        ("MATRIX_HOMESERVER", hs.url.clone()),
        ("MATRIX_ACCESS_TOKEN", hs.login(OSCAR, "OSCARDEV")),
        ("MATRIX_ALLOWED_USERS", YURI.to_string()),
        // Approvals are asked in the chat (the default is `auto`).
        ("OSCAR_APPROVE", "ask".to_string()),
    ];
    env.extend(more.iter().cloned());
    spawn(dir, &cleanup_model(), &env, &["matrix", "serve"])
}

fn says(hs: &FakeHomeserver, body: &str) {
    hs.inject(
        PLAIN,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": body}),
    );
}

/// An approval prompt the homeserver takes and never answers: it is sent
/// again until the time to answer it is up, then the command is refused
/// (it never runs), the room is told, the turn answers, and nothing is
/// left waiting for an answer nobody could give.
#[tokio::test]
async fn an_approval_prompt_the_homeserver_never_takes_is_a_refusal_said_in_the_room() {
    let hs = FakeHomeserver::start();
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let dir = fresh_dir("matrix-stalls-prompt");
    // The homeserver gets two seconds per request here, and a prompt six
    // seconds to be answered.
    let gateway = asking_gateway(
        &hs,
        &dir,
        &[
            ("MATRIX_REQUEST_TIMEOUT", "2".to_string()),
            ("OSCAR_APPROVAL_TIMEOUT", "6".to_string()),
        ],
    );
    hs.fail_saying("/send/m.room.message", "Approval needed", Fault::Stall);
    says(&hs, "clean up");

    let told = eventually(Duration::from_secs(40), async || {
        said_in_plain(&hs)
            .iter()
            .any(|said| said.contains("could not post the approval prompt for bash"))
    })
    .await;
    let answered = eventually(Duration::from_secs(40), async || {
        said_in_plain(&hs).iter().any(|said| {
            said.starts_with("tool said:") && said.contains("could not ask for approval")
        })
    })
    .await;
    let said = said_in_plain(&hs);
    assert!(
        told && answered,
        "the room was told: {told}; the turn answered: {answered}\n{said:#?}\ngateway log:\n{}",
        gateway.log()
    );
    assert!(
        !dir.join("ws/ran.txt").exists(),
        "a command nobody could approve ran"
    );
    assert!(
        !said.iter().any(|said| said.contains("Approval needed")),
        "the prompt never arrived: {said:#?}"
    );
    // Nothing waits: there is nothing to approve afterwards either.
    hs.heal();
    says(&hs, "!approve");
    assert!(
        eventually(Duration::from_secs(30), async || {
            said_in_plain(&hs)
                .iter()
                .any(|said| said.contains("Nothing is waiting for approval"))
        })
        .await,
        "{:#?}",
        said_in_plain(&hs)
    );
    assert!(!dir.join("ws/ran.txt").exists());
}

/// An approval prompt the homeserver cannot take for a moment (it closes
/// the connection, as in a restart) is sent again: once the homeserver is
/// back the prompt is in the room once, and approving it runs the command.
#[tokio::test]
async fn an_approval_prompt_the_homeserver_drops_for_a_moment_is_posted_when_it_is_back() {
    let hs = FakeHomeserver::start();
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let dir = fresh_dir("matrix-stalls-repost");
    let gateway = asking_gateway(&hs, &dir, &[]);
    hs.fail_saying("/send/m.room.message", "Approval needed", Fault::Drop);
    says(&hs, "clean up");
    assert!(
        eventually(Duration::from_secs(40), async || {
            gateway.log().contains("the prompt could not be posted")
        })
        .await,
        "the prompt was not tried:\n{}",
        gateway.log()
    );
    hs.heal();
    let prompts = || {
        said_in_plain(&hs)
            .iter()
            .filter(|said| said.starts_with("Approval needed for bash"))
            .count()
    };
    assert!(
        eventually(Duration::from_secs(40), async || prompts() > 0).await,
        "the prompt never came:\n{}",
        gateway.log()
    );
    assert!(!dir.join("ws/ran.txt").exists(), "not approved yet");
    says(&hs, "!approve");
    assert!(
        eventually(Duration::from_secs(40), async || {
            said_in_plain(&hs)
                .iter()
                .any(|said| said.starts_with("tool said:"))
        })
        .await,
        "no answer after the approval: {:#?}\ngateway log:\n{}",
        said_in_plain(&hs),
        gateway.log()
    );
    assert!(dir.join("ws/ran.txt").exists(), "approved: it ran");
    assert_eq!(prompts(), 1, "{:#?}", said_in_plain(&hs));
}

/// A `!steer` into a turn that waits for an approval is not left with a ⏩
/// and silence: it is told what the turn waits for and how to answer. The
/// command still runs only once it is approved.
#[tokio::test]
async fn a_steer_into_a_turn_that_waits_for_an_approval_is_told_what_it_waits_for() {
    let hs = FakeHomeserver::start();
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let dir = fresh_dir("matrix-stalls-waiting");
    let gateway = asking_gateway(&hs, &dir, &[]);
    says(&hs, "clean up");
    assert!(
        eventually(Duration::from_secs(40), async || {
            said_in_plain(&hs)
                .iter()
                .any(|said| said.starts_with("Approval needed for bash"))
        })
        .await,
        "no approval prompt:\n{}",
        gateway.log()
    );
    says(&hs, "!steer what is happening?");
    assert!(
        eventually(Duration::from_secs(30), async || {
            said_in_plain(&hs).iter().any(|said| {
                said.contains("joins the turn once the approval above is answered")
                    && said.contains("!approve or !deny")
            })
        })
        .await,
        "the steer got no answer: {:#?}\ngateway log:\n{}",
        said_in_plain(&hs),
        gateway.log()
    );
    assert!(!dir.join("ws/ran.txt").exists(), "not approved yet");
    says(&hs, "!approve");
    assert!(
        eventually(Duration::from_secs(40), async || {
            said_in_plain(&hs)
                .iter()
                .any(|said| said.starts_with("tool said:"))
        })
        .await,
        "no answer after the approval: {:#?}\ngateway log:\n{}",
        said_in_plain(&hs),
        gateway.log()
    );
    assert!(dir.join("ws/ran.txt").exists(), "approved: it ran");
}

/// A `!steer` while the turn waits for a slow command is taken at once and
/// says so (⏩ on the message), long before the command ends.
#[tokio::test]
async fn a_steer_into_a_turn_that_waits_for_a_slow_command_is_acknowledged_at_once() {
    let hs = FakeHomeserver::start();
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let dir = fresh_dir("matrix-stalls-slow-tool");
    let gateway = asking_gateway(&hs, &dir, &[("OSCAR_APPROVE", "auto".to_string())]);
    says(&hs, "take your time");
    // The command is running: its line is in the room.
    assert!(
        eventually(Duration::from_secs(40), async || {
            said_in_plain(&hs)
                .iter()
                .any(|said| said.contains("sleep 8"))
        })
        .await,
        "the command never started:\n{}",
        gateway.log()
    );
    let steer = hs.inject(
        PLAIN,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "!steer what is happening?"}),
    );
    let asked = Instant::now();
    assert!(
        eventually(Duration::from_secs(5), async || {
            hs.timeline(PLAIN).iter().any(|e| {
                e["sender"] == OSCAR
                    && e["type"] == "m.reaction"
                    && e["content"]["m.relates_to"]["event_id"] == steer.as_str()
                    && e["content"]["m.relates_to"]["key"] == "⏩"
            })
        })
        .await,
        "the steer got no answer while the command ran: {:#?}\ngateway log:\n{}",
        hs.timeline(PLAIN),
        gateway.log()
    );
    assert!(
        asked.elapsed() < Duration::from_secs(6),
        "acknowledged while the command was still running"
    );
    assert!(
        eventually(Duration::from_secs(40), async || {
            said_in_plain(&hs)
                .iter()
                .any(|said| said.starts_with("tool said:"))
        })
        .await,
        "the turn never answered: {:#?}\ngateway log:\n{}",
        said_in_plain(&hs),
        gateway.log()
    );
}

#[tokio::test]
async fn a_still_working_note_due_while_an_encrypted_send_waits_freezes_nothing() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let dir = fresh_dir("matrix-stalls");
    std::fs::write(dir.join("ws/notes.txt"), "apply on tuesdays\n").unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let gateway = spawn(
        &dir,
        &updates_model(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
            ("MATRIX_E2EE", "on".to_string()),
            // The note comes due after a minute (the shortest there is).
            ("MATRIX_STILL_WORKING_MINUTES", "1".to_string()),
            // The homeserver gets longer than that to answer, so the send
            // is still waiting when the note comes due.
            ("MATRIX_REQUEST_TIMEOUT", "120".to_string()),
        ],
        &["matrix", "serve"],
    );
    assert!(
        eventually(Duration::from_secs(30), async || {
            hs.published_ed25519(OSCAR, "OSCARDEV").is_some()
                && fake_homeserver::has_master_key(&hs, OSCAR)
        })
        .await,
        "the gateway never published its keys:\n{}",
        gateway.log()
    );
    let yuri = Yuri::open(&hs, &dir).await;

    // The homeserver takes Oscar's room key (the first thing his first
    // message into the encrypted room needs) and does not answer.
    hs.fail_for(OSCAR, "/sendToDevice/", Fault::Stall);
    yuri.writes("check and apply the updates").await;
    assert!(
        eventually(Duration::from_secs(90), async || {
            hs.arrived_from(OSCAR, "/sendToDevice/") > 0
        })
        .await,
        "the turn never got to its first message:\n{}\n{:#?}",
        gateway.log(),
        hs.log()
    );
    // The turn began before its first message got here, however long the
    // machine took over it: its note is due within a minute of this.
    let waiting_since = Instant::now();

    // While that send waits: another room is answered …
    hs.inject(
        PLAIN,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "hello there"}),
    );
    let other_room = eventually(Duration::from_secs(30), async || {
        said_in_plain(&hs)
            .iter()
            .any(|said| said == "echo: hello there")
    })
    .await;
    // … and what she writes into the waiting room is received (it is
    // answered when the homeserver takes messages for that room again).
    yuri.writes("what is happening?").await;

    // The note comes due a minute into the turn; the send still waits.
    tokio::time::sleep(Duration::from_secs(64).saturating_sub(waiting_since.elapsed())).await;
    assert!(
        !yuri
            .reads()
            .await
            .iter()
            .any(|said| said.contains("Checks done")),
        "the send was to wait for the homeserver until now"
    );
    // The homeserver answers again: the turn goes on by itself.
    hs.heal();
    let answered = eventually(Duration::from_secs(40), async || {
        yuri.reads().await.iter().any(|said| said == "All updated.")
    })
    .await;
    // And receiving still works afterwards.
    hs.inject(
        PLAIN,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "still there?"}),
    );
    let after = eventually(Duration::from_secs(30), async || {
        said_in_plain(&hs)
            .iter()
            .any(|said| said == "echo: still there?")
    })
    .await;

    assert!(
        other_room && answered && after,
        "the freeze: another room was answered while the send waited: {other_room}; the turn \
         answered once the homeserver took the message: {answered}; receiving went on after: \
         {after}\nwhat she read: {:#?}\ngateway log:\n{}",
        yuri.reads().await,
        gateway.log()
    );
    let read = yuri.reads().await;
    assert!(
        read.iter().any(|said| said.contains("Checks done.")),
        "the message that waited arrived: {read:#?}"
    );
    assert!(
        read.iter().any(|said| said.contains("still working")),
        "the note came due while the send waited: {read:#?}"
    );
    // What she wrote meanwhile was not lost: it got its own answer.
    assert!(
        eventually(Duration::from_secs(40), async || {
            yuri.reads()
                .await
                .iter()
                .filter(|said| *said == "All updated.")
                .count()
                > 1
        })
        .await,
        "her second message was never answered: {:#?}\ngateway log:\n{}",
        yuri.reads().await,
        gateway.log()
    );
    // Nothing of it in the clear.
    assert!(
        !hs.timeline(ROOM)
            .iter()
            .any(|e| e.to_string().contains("All updated")),
        "only ciphertext in the encrypted room"
    );
}

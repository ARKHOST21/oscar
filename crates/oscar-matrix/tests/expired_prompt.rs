//! An approval prompt nobody answered, on Matrix, through the real
//! transport and the fake homeserver: the prompt is edited to say it
//! expired (reaction pills cannot be taken back, so the text says what
//! became of it), and the room hears it in a message of its own.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_gateway::{Approval, Approvals};
use oscar_matrix::{MatrixClient, MatrixTransport};
use std::sync::Arc;
use std::time::Duration;

const ROOM: &str = "!ops:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

#[tokio::test]
async fn a_prompt_nobody_answered_is_edited_to_say_it_expired() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport = Arc::new(MatrixTransport::new(MatrixClient::new(&hs.url, &token)));
    let approvals = Approvals::new(transport, Duration::from_secs(2));
    let asked = tokio::time::timeout(
        Duration::from_secs(30),
        approvals.request(ROOM, "bash", "apt-get upgrade -y"),
    )
    .await
    .expect("the wait ended");
    assert!(matches!(&asked, Approval::Deny(why) if why == "approval timed out"));

    let note = "⌛ Expired: no answer within 2 s, so it was denied.";
    let is_edit = |e: &serde_json::Value| e["content"]["m.relates_to"]["rel_type"] == "m.replace";
    let mut timeline = Vec::new();
    for _ in 0..200 {
        timeline = hs.timeline(ROOM);
        if timeline.iter().any(is_edit) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let messages: Vec<&serde_json::Value> = timeline
        .iter()
        .filter(|e| e["type"] == "m.room.message")
        .collect();
    let prompt = messages
        .iter()
        .find(|e| {
            e["content"]["body"]
                .as_str()
                .is_some_and(|b| b.starts_with("Approval needed for bash:"))
        })
        .unwrap_or_else(|| panic!("no prompt: {timeline:#?}"));
    let edit = messages
        .iter()
        .find(|e| is_edit(e))
        .unwrap_or_else(|| panic!("the prompt was not edited: {timeline:#?}"));
    // The edit replaces the prompt itself, keeps its text and adds the note.
    assert_eq!(
        edit["content"]["m.relates_to"]["event_id"],
        prompt["event_id"]
    );
    let new_body = edit["content"]["m.new_content"]["body"].as_str().unwrap();
    assert!(
        new_body.starts_with("Approval needed for bash:"),
        "{new_body}"
    );
    assert!(new_body.contains("apt-get upgrade -y"), "{new_body}");
    assert!(new_body.ends_with(note), "{new_body}");
    assert_eq!(edit["content"]["m.new_content"]["msgtype"], "m.text");
    // And the room is told, as before.
    assert!(
        messages
            .iter()
            .any(|e| e["content"]["body"] == "⌛ No answer within 2 s: bash was not run."),
        "{timeline:#?}"
    );
}

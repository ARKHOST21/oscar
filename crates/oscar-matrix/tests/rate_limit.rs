//! A homeserver that says "too many requests" is waited out: the send goes
//! through once the limit passes, and is posted exactly once.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_gateway::Transport;
use oscar_matrix::{MatrixClient, MatrixTransport};

const ROOM: &str = "!busy:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

#[tokio::test]
async fn a_rate_limited_send_waits_and_posts_once() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let client = MatrixClient::new(&hs.url, &token);

    hs.rate_limit_sends(2);
    let started = std::time::Instant::now();
    let id = client
        .send_event(
            ROOM,
            "m.room.message",
            &serde_json::json!({"msgtype": "m.text", "body": "Approval needed"}),
            "txn-1",
        )
        .await
        .expect("sent after the limit passed");
    assert!(id.starts_with('$'), "{id}");
    assert!(
        started.elapsed() >= std::time::Duration::from_millis(400),
        "waited retry_after_ms twice"
    );
    let posted: Vec<_> = hs
        .timeline(ROOM)
        .into_iter()
        .filter(|e| e["content"]["body"] == "Approval needed")
        .collect();
    assert_eq!(posted.len(), 1);
    let sends = hs.log().iter().filter(|l| l.contains("/send/")).count();
    assert_eq!(sends, 3, "two refused, one accepted");
}

#[tokio::test]
async fn reactions_and_replies_through_the_transport_wait_too() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport = MatrixTransport::new(MatrixClient::new(&hs.url, &token));
    hs.rate_limit_sends(1);
    transport
        .send(ROOM, "still here")
        .await
        .expect("sent after waiting");
    assert!(
        hs.timeline(ROOM)
            .iter()
            .any(|e| e["content"]["body"] == "still here")
    );
}

#[tokio::test]
async fn a_rate_limited_progress_edit_fails_at_once() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport = MatrixTransport::new(MatrixClient::new(&hs.url, &token));
    let id = transport.status(ROOM, "📖 read_file").await.unwrap();
    // The homeserver asks for 20 s: an edit that waited would take that
    // long, one that gives up comes back far sooner however busy the
    // machine is (a 150 ms bound failed under load).
    hs.rate_limit_sends_for(1, 20_000);
    let sends = || hs.log().iter().filter(|l| l.contains("/send/")).count();
    let before = sends();
    let started = std::time::Instant::now();
    assert!(transport.edit(ROOM, &id, "📖 read_file ✓").await.is_err());
    assert!(
        started.elapsed() < std::time::Duration::from_secs(10),
        "the next edit replaces it, so this one does not wait"
    );
    assert_eq!(sends() - before, 1, "refused once and not sent again");
    transport.edit(ROOM, &id, "📖 read_file ✓").await.unwrap();
}

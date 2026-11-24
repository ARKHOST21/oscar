//! `matrix_auto_thread`: off by default; when on, a mention at the top of a
//! group room becomes a thread on that message (its own conversation, the
//! replies in it), while private chats, threads, replies, commands and
//! free-response rooms stay where they are.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_gateway::chat::Platform;
use oscar_gateway::{Access, Transport};
use oscar_matrix::platform::MatrixSettings;
use oscar_matrix::{MatrixClient, MatrixPlatform, MatrixTransport};
use serde_json::json;
use std::sync::Arc;

const GROUP: &str = "!group:test";
const FREE: &str = "!free:test";
const DM: &str = "!dm:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";
const ANNA: &str = "@anna:test";

fn platform(hs: &FakeHomeserver, settings: MatrixSettings) -> MatrixPlatform {
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut access = Access {
        own_user: Some(OSCAR.into()),
        ..Default::default()
    };
    access.allowed_users.insert(YURI.into());
    let notices: Arc<dyn Transport> =
        Arc::new(MatrixTransport::new(MatrixClient::new(&hs.url, &token)));
    MatrixPlatform::new(
        MatrixClient::new(&hs.url, &token),
        OSCAR,
        access,
        None,
        false,
        notices,
    )
    .with_settings(settings)
}

fn text(body: &str) -> serde_json::Value {
    json!({"msgtype": "m.text", "body": body})
}

fn rooms(hs: &FakeHomeserver) {
    hs.create_room(GROUP, &[OSCAR, YURI, ANNA], false);
    hs.create_room(FREE, &[OSCAR, YURI, ANNA], false);
    hs.create_room(DM, &[OSCAR, YURI], false);
}

#[tokio::test]
async fn off_by_default_a_mention_is_answered_in_the_room() {
    assert!(!MatrixSettings::default().auto_thread);
    let hs = FakeHomeserver::start();
    rooms(&hs);
    let platform = platform(&hs, MatrixSettings::default());
    hs.inject(
        GROUP,
        YURI,
        "m.room.message",
        text("@oscar:test the build?"),
    );
    let incoming = platform.next(None).await.unwrap();
    assert_eq!(incoming.messages.len(), 1);
    assert_eq!(incoming.messages[0].inbound.room, GROUP);
}

#[tokio::test]
async fn on_a_top_level_mention_becomes_a_thread_on_itself() {
    let hs = FakeHomeserver::start();
    rooms(&hs);
    let mut settings = MatrixSettings {
        auto_thread: true,
        ..Default::default()
    };
    settings.free_response_rooms.insert(FREE.into());
    let platform = platform(&hs, settings);
    let asked = hs.inject(
        GROUP,
        YURI,
        "m.room.message",
        text("@oscar:test the build?"),
    );
    hs.inject(GROUP, YURI, "m.room.message", text("@oscar:test !status"));
    let mut reply = text("@oscar:test and the tests?");
    reply["m.relates_to"] = json!({"m.in_reply_to": {"event_id": asked}});
    hs.inject(GROUP, YURI, "m.room.message", reply);
    let mut threaded = text("@oscar:test in the thread");
    threaded["m.relates_to"] = json!({"rel_type": "m.thread", "event_id": "$root"});
    hs.inject(GROUP, YURI, "m.room.message", threaded);
    hs.inject(FREE, YURI, "m.room.message", text("free room message"));
    hs.inject(DM, YURI, "m.room.message", text("private"));

    let incoming = platform.next(None).await.unwrap();
    let rooms: Vec<(String, String)> = incoming
        .messages
        .iter()
        .map(|m| (m.inbound.text.clone(), m.inbound.room.clone()))
        .collect();
    let room_of = |needle: &str| {
        rooms
            .iter()
            .find(|(t, _)| t.contains(needle))
            .map(|(_, r)| r.clone())
            .unwrap_or_else(|| panic!("{needle} not answered: {rooms:#?}"))
    };
    // The question opens a thread on itself.
    assert_eq!(room_of("the build?"), format!("{GROUP}/{asked}"));
    // A command, a reply, a free-response room and a private chat do not.
    assert_eq!(room_of("!status"), GROUP);
    assert_eq!(room_of("the tests?"), GROUP);
    assert_eq!(room_of("free room message"), FREE);
    assert_eq!(room_of("private"), DM);
    // A thread continues in itself.
    assert_eq!(room_of("in the thread"), format!("{GROUP}/$root"));
}

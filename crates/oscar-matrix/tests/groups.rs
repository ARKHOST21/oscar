//! Matrix group rooms through the platform and the fake homeserver: a
//! mention is needed in rooms of more than two (private chats unchanged),
//! free-response and allowed rooms, per-room switches, ignored senders
//! (bridge ghosts), display and room names, and edits never answered.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_gateway::chat::Platform;
use oscar_gateway::{Access, RoomRules, Transport};
use oscar_matrix::platform::MatrixSettings;
use oscar_matrix::{MatrixClient, MatrixPlatform, MatrixTransport};
use serde_json::json;
use std::sync::Arc;

const GROUP: &str = "!group:test";
const OTHER: &str = "!other:test";
const DM: &str = "!dm:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";
const ANNA: &str = "@anna:test";
const GHOST: &str = "@telegram_42:test";

fn platform(hs: &FakeHomeserver, settings: MatrixSettings) -> MatrixPlatform {
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut access = Access {
        own_user: Some(OSCAR.into()),
        ..Default::default()
    };
    access.allowed_users.insert(YURI.into());
    access.allowed_users.insert(ANNA.into());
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

fn rooms(hs: &FakeHomeserver) {
    hs.create_room(GROUP, &[OSCAR, YURI, ANNA, GHOST], false);
    hs.create_room(OTHER, &[OSCAR, YURI, ANNA], false);
    hs.create_room(DM, &[OSCAR, YURI], false);
    hs.set_display_name(GROUP, YURI, "Yuri K");
    hs.set_display_name(GROUP, OSCAR, "Oscar");
    hs.set_room_name(GROUP, "Team");
}

fn text(body: &str) -> serde_json::Value {
    json!({"msgtype": "m.text", "body": body})
}

/// The homeserver holds a sync nothing arrives for, so a quiet gateway asks
/// rarely, and a message still comes in at once.
#[tokio::test]
async fn a_quiet_gateway_waits_for_the_homeserver_and_hears_at_once() {
    let hs = FakeHomeserver::start();
    rooms(&hs);
    let platform = platform(&hs, MatrixSettings::default());
    // The first sync brings what there is and never waits.
    let first = platform.next(None).await.unwrap();
    assert!(hs.targets().iter().any(|t| t.ends_with("/sync?timeout=0")));
    let since = first.cursor.unwrap();
    let writer = hs.clone();
    let wrote = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
        writer.inject(DM, YURI, "m.room.message", text("are you there?"));
        std::time::Instant::now()
    });
    let batch = platform.next(Some(&since)).await.unwrap();
    let heard = std::time::Instant::now();
    assert_eq!(batch.messages[0].inbound.text, "are you there?");
    let took = heard.duration_since(wrote.await.unwrap());
    assert!(took < std::time::Duration::from_millis(700), "{took:?}");
    // One request for all of that quiet, not one every 300 ms.
    let waited = hs
        .targets()
        .iter()
        .filter(|t| t.contains("/sync?timeout=30000&since="))
        .count();
    assert_eq!(waited, 1, "{:?}", hs.targets());
    // Dropped while it waits (the gateway stops), nothing holds it up.
    let since = batch.cursor.unwrap();
    let stopped = tokio::time::timeout(
        std::time::Duration::from_millis(600),
        platform.next(Some(&since)),
    )
    .await;
    assert!(stopped.is_err());
}

#[tokio::test]
async fn group_rooms_need_a_mention_and_private_chats_do_not() {
    let hs = FakeHomeserver::start();
    rooms(&hs);
    let mut settings = MatrixSettings::default();
    settings.ignore_users.push("@telegram_*:test".into());
    let platform = platform(&hs, settings);
    hs.inject(GROUP, YURI, "m.room.message", text("just chatting"));
    hs.inject(
        GROUP,
        YURI,
        "m.room.message",
        text("@oscar:test: what is up?"),
    );
    hs.inject(
        GROUP,
        ANNA,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "Oscar, the build?",
               "m.mentions": {"user_ids": [OSCAR]}}),
    );
    hs.inject(GROUP, YURI, "m.room.message", text("oscar: by name"));
    hs.inject(GROUP, GHOST, "m.room.message", text("@oscar:test bridged"));
    hs.inject(GROUP, YURI, "m.room.message", text("!status"));
    hs.inject(
        GROUP,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "* @oscar:test: what is up now?",
               "m.new_content": {"msgtype": "m.text", "body": "@oscar:test: what is up now?"},
               "m.relates_to": {"rel_type": "m.replace", "event_id": "$x"}}),
    );
    hs.inject(DM, YURI, "m.room.message", text("no mention here"));
    let incoming = platform.next(None).await.unwrap();
    let got: Vec<(String, String)> = incoming
        .messages
        .iter()
        .map(|m| (m.inbound.room.clone(), m.inbound.text.clone()))
        .collect();
    // A sync lists rooms by id: the private chat comes first.
    assert_eq!(
        got,
        vec![
            (DM.to_string(), "no mention here".to_string()),
            (GROUP.to_string(), "what is up?".to_string()),
            (GROUP.to_string(), "Oscar, the build?".to_string()),
            (GROUP.to_string(), "oscar: by name".to_string()),
            (GROUP.to_string(), "!status".to_string()),
        ],
        "{:#?}",
        incoming.messages
    );
    let first = &incoming.messages[1];
    assert!(!first.direct);
    assert!(first.inbound.meta.group);
    assert_eq!(first.inbound.meta.sender_name.as_deref(), Some("Yuri K"));
    assert_eq!(first.inbound.meta.room_name.as_deref(), Some("Team"));
    let dm = &incoming.messages[0];
    assert!(dm.direct && !dm.inbound.meta.group);
}

/// A sync after a restart may carry no member counts. A group room is still
/// a group then: Oscar asks the homeserver for its members, so a message
/// without a mention is not answered there (and a stranger's would not be
/// taken for a private chat). A real private chat stays one.
#[tokio::test]
async fn a_room_without_a_member_count_is_asked_not_guessed() {
    let hs = FakeHomeserver::start();
    hs.without_summaries();
    rooms(&hs);
    let platform = platform(&hs, MatrixSettings::default());
    hs.inject(GROUP, YURI, "m.room.message", text("just chatting"));
    hs.inject(GROUP, YURI, "m.room.message", text("@oscar:test: hello"));
    hs.inject(DM, YURI, "m.room.message", text("no mention here"));
    let incoming = platform.next(None).await.unwrap();
    let got: Vec<(String, String, bool)> = incoming
        .messages
        .iter()
        .map(|m| (m.inbound.room.clone(), m.inbound.text.clone(), m.direct))
        .collect();
    assert_eq!(
        got,
        vec![
            (DM.to_string(), "no mention here".to_string(), true),
            (GROUP.to_string(), "hello".to_string(), false),
        ],
        "{:#?}",
        incoming.messages
    );
}

#[tokio::test]
async fn free_allowed_and_switched_rooms() {
    let hs = FakeHomeserver::start();
    rooms(&hs);
    let rules = RoomRules::default();
    let mut settings = MatrixSettings {
        rules: rules.clone(),
        ..Default::default()
    };
    settings.free_response_rooms.insert(GROUP.into());
    settings.allowed_rooms.insert(GROUP.into());
    let platform = platform(&hs, settings);
    hs.inject(GROUP, YURI, "m.room.message", text("free here"));
    hs.inject(
        OTHER,
        YURI,
        "m.room.message",
        text("@oscar:test not allowed here"),
    );
    hs.inject(DM, YURI, "m.room.message", text("private is always fine"));
    let texts: Vec<String> = platform
        .next(None)
        .await
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.inbound.text)
        .collect();
    // A sync lists rooms by id: the private chat comes first.
    assert_eq!(texts, vec!["private is always fine", "free here"]);
    // `!mention on` in the room: a mention is needed again there.
    rules.set_require_mention(GROUP, Some(true));
    hs.inject(GROUP, YURI, "m.room.message", text("now ignored"));
    hs.inject(
        GROUP,
        YURI,
        "m.room.message",
        text("@oscar:test now answered"),
    );
    let texts: Vec<String> = platform
        .next(Some("s0"))
        .await
        .unwrap()
        .messages
        .into_iter()
        .map(|m| m.inbound.text)
        .collect();
    assert_eq!(texts, vec!["now answered"]);
}

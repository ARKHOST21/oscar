//! E2EE tests: two real crypto clients, Oscar and
//! a test user, exchange encrypted events through an in-process fake
//! homeserver that only stores and relays.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_matrix::crypto::{Crypto, Decryption, Trust, merge_decrypted};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const ROOM: &str = "!dm:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

static NEXT: AtomicU64 = AtomicU64::new(0);

/// A crypto store root not made yet (Oscar makes it, private), in a folder
/// of its own that goes when the last client using it is dropped.
fn store_root() -> Arc<oscar_testkit::TempPath> {
    Arc::new(oscar_testkit::TempPath::new("e2ee", "store"))
}

struct Client {
    crypto: Crypto,
    _root: Arc<oscar_testkit::TempPath>,
    token: String,
    url: String,
    http: reqwest::Client,
}

impl Client {
    async fn open(
        hs: &FakeHomeserver,
        user: &str,
        device: &str,
        root: &Arc<oscar_testkit::TempPath>,
        trust: Trust,
    ) -> Self {
        let token = hs.login(user, device);
        let crypto = Crypto::open(&hs.url, &token, user, device, root, trust)
            .await
            .unwrap_or_else(|e| panic!("open {user}: {e}"));
        Self {
            crypto,
            _root: root.clone(),
            token,
            url: hs.url.clone(),
            http: reqwest::Client::new(),
        }
    }

    async fn sync(&self) -> Value {
        self.http
            .get(format!("{}/_matrix/client/v3/sync", self.url))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap()
    }

    /// Sync, process E2EE changes, and return the room's new timeline events.
    async fn sync_room(&self) -> Vec<Value> {
        let sync = self.sync().await;
        self.crypto.receive_sync(&sync).await.unwrap();
        sync.pointer(&format!(
            "/rooms/join/{}/timeline/events",
            ROOM.replace('/', "~1")
        ))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default()
    }

    async fn send_encrypted(&self, members: &[&str], kind: &str, content: Value) -> String {
        let members: Vec<String> = members.iter().map(|m| m.to_string()).collect();
        let encrypted = self
            .crypto
            .encrypt(ROOM, &members, kind, &content)
            .await
            .unwrap();
        let txn = NEXT.fetch_add(1, Ordering::Relaxed);
        let v: Value = self
            .http
            .put(format!(
                "{}/_matrix/client/v3/rooms/%21dm%3Atest/send/m.room.encrypted/t{txn}",
                self.url
            ))
            .bearer_auth(&self.token)
            .json(&encrypted)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        v["event_id"].as_str().unwrap().to_string()
    }
}

fn text(body: &str) -> Value {
    json!({"msgtype": "m.text", "body": body})
}

fn plain(d: Decryption) -> Value {
    match d {
        Decryption::Plain(v) => v,
        other => panic!("expected plaintext, got {other:?}"),
    }
}

#[tokio::test]
async fn device_keys_are_published_once_and_survive_a_restart() {
    let hs = FakeHomeserver::start();
    let root = store_root();
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &root, Trust::Any).await;
    let key = oscar.crypto.ed25519();
    assert_eq!(
        hs.published_ed25519(OSCAR, "OSCARDEV").as_deref(),
        Some(key.as_str())
    );
    oscar.crypto.check_published_key().await.unwrap();
    assert!(
        !oscar.crypto.forwards_room_keys(),
        "room-key forwarding stays off"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Every level Oscar creates, so not even user/device names leak.
        let store = oscar.crypto.store_path();
        for dir in [store, store.parent().unwrap(), root.path()] {
            let mode = std::fs::metadata(dir).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{} is private", dir.display());
        }
    }
    drop(oscar);

    // Same store, same identity: the server accepts it (a different key
    // would be rejected, as a real homeserver does).
    let again = Client::open(&hs, OSCAR, "OSCARDEV", &root, Trust::Any).await;
    assert_eq!(again.crypto.ed25519(), key);
    again.crypto.check_published_key().await.unwrap();
}

#[tokio::test]
async fn a_store_that_disagrees_with_the_server_is_detected() {
    let hs = FakeHomeserver::start();
    let first = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::Any).await;
    drop(first);
    // A fresh store for the same device id: new keys the server refuses.
    let token = hs.login(OSCAR, "OSCARDEV");
    let result = Crypto::open(
        &hs.url,
        &token,
        OSCAR,
        "OSCARDEV",
        &store_root(),
        Trust::Any,
    )
    .await;
    match result {
        Err(e) => assert!(
            e.to_string().contains("differ") || e.to_string().contains("400"),
            "{e}"
        ),
        Ok(crypto) => {
            let err = crypto.check_published_key().await.unwrap_err().to_string();
            assert!(err.contains("different keys"), "{err}");
        }
    }
}

#[tokio::test]
async fn messages_round_trip_encrypted_both_ways() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::Any).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::Any).await;

    let id = yuri
        .send_encrypted(
            &[OSCAR, YURI],
            "m.room.message",
            text("who owns the billing schema?"),
        )
        .await;

    // The server never sees the plaintext.
    let stored = hs.timeline(ROOM);
    assert_eq!(stored[0]["type"], "m.room.encrypted");
    assert!(
        !stored[0].to_string().contains("billing"),
        "ciphertext only on the server"
    );

    let events = oscar.sync_room().await;
    assert_eq!(events.len(), 1);
    let event = plain(oscar.crypto.decrypt(ROOM, &events[0]).await);
    assert_eq!(event["type"], "m.room.message");
    assert_eq!(event["content"]["body"], "who owns the billing schema?");
    assert_eq!(event["sender"], YURI, "envelope sender kept");
    assert_eq!(event["event_id"], id.as_str(), "envelope event id kept");

    oscar
        .send_encrypted(&[OSCAR, YURI], "m.room.message", text("Alice owns it."))
        .await;
    let events = yuri.sync_room().await;
    let reply = events
        .iter()
        .find(|e| e["sender"] == OSCAR)
        .expect("oscar's reply");
    let reply = plain(yuri.crypto.decrypt(ROOM, reply).await);
    assert_eq!(reply["content"]["body"], "Alice owns it.");
    assert!(
        !hs.timeline(ROOM)
            .iter()
            .any(|e| e.to_string().contains("Alice"))
    );
}

#[tokio::test]
async fn an_event_before_its_key_is_missing_key_then_decrypts() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::Any).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::Any).await;
    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("hello"))
        .await;

    // Timeline without processing the to-device room key first.
    let sync = oscar.sync().await;
    let event = sync
        .pointer("/rooms/join/!dm:test/timeline/events/0")
        .unwrap()
        .clone();
    match oscar.crypto.decrypt(ROOM, &event).await {
        Decryption::MissingKey(_) => {}
        other => panic!("expected MissingKey, got {other:?}"),
    }
    oscar.crypto.receive_sync(&sync).await.unwrap();
    assert_eq!(
        plain(oscar.crypto.decrypt(ROOM, &event).await)["content"]["body"],
        "hello"
    );
}

#[tokio::test]
async fn sessions_survive_a_restart_of_oscar() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let root = store_root();
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &root, Trust::Any).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::Any).await;
    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("one"))
        .await;
    let first = oscar.sync_room().await;
    assert_eq!(
        plain(oscar.crypto.decrypt(ROOM, &first[0]).await)["content"]["body"],
        "one"
    );
    drop(oscar);

    // Restarted: same store; the next message reuses the Megolm session.
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &root, Trust::Any).await;
    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("two"))
        .await;
    let events = oscar.sync_room().await;
    assert_eq!(
        plain(oscar.crypto.decrypt(ROOM, &events[0]).await)["content"]["body"],
        "two"
    );
    // And the old event still decrypts from the stored inbound session.
    assert_eq!(
        plain(oscar.crypto.decrypt(ROOM, &first[0]).await)["content"]["body"],
        "one"
    );
}

#[tokio::test]
async fn under_the_default_policy_a_device_its_owner_never_signed_is_refused() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::CrossSigned).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::Any).await;
    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("trust me"))
        .await;
    let events = oscar.sync_room().await;
    match oscar.crypto.decrypt(ROOM, &events[0]).await {
        Decryption::Untrusted(_) => {}
        other => {
            panic!("an unsigned device must not be decrypted under the default policy: {other:?}")
        }
    }
}

#[test]
fn decrypted_content_keeps_the_envelope_and_the_cleartext_relation() {
    let envelope = json!({
        "type": "m.room.encrypted", "event_id": "$e", "sender": "@yuri:test",
        "origin_server_ts": 5,
        "content": {"algorithm": "m.megolm.v1.aes-sha2", "ciphertext": "xx",
                    "m.relates_to": {"rel_type": "m.annotation", "event_id": "$t", "key": "✅"}},
    });
    // A payload claiming another sender cannot override the envelope.
    let payload = json!({"type": "m.reaction", "sender": "@mallory:test", "content": {}});
    let merged = merge_decrypted(&envelope, &payload);
    assert_eq!(merged["type"], "m.reaction");
    assert_eq!(merged["sender"], "@yuri:test");
    assert_eq!(merged["event_id"], "$e");
    assert_eq!(merged["content"]["m.relates_to"]["key"], "✅");
    assert!(merged["content"].get("ciphertext").is_none());
}

#[tokio::test]
async fn a_whole_sync_is_decrypted_in_place_and_late_keys_are_retried() {
    use oscar_matrix::crypto::{PendingDecryptions, timeline_sync};
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::Any).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::Any).await;
    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("first"))
        .await;

    // Decrypt before the to-device key is processed: the event stays
    // encrypted, is reported missing, and parse_sync sees no message.
    let mut sync = oscar.sync().await;
    let report = oscar.crypto.decrypt_sync(&mut sync).await;
    assert!(report.decrypted.is_empty());
    assert_eq!(report.missing.len(), 1);
    assert!(
        oscar_matrix::parse_sync(&sync).messages.is_empty(),
        "never read as plaintext"
    );

    let mut pending = PendingDecryptions::new(std::time::Duration::from_secs(60));
    for m in report.missing {
        pending.add(m);
    }
    oscar.crypto.receive_sync(&sync).await.unwrap();
    let (late, gave_up) = pending.retry(&oscar.crypto).await;
    assert!(gave_up.is_empty() && pending.is_empty());
    let batch = oscar_matrix::parse_sync(&timeline_sync(&late));
    assert_eq!(batch.messages.len(), 1);
    assert_eq!(batch.messages[0].text, "first");
    assert_eq!(batch.messages[0].sender, YURI);

    // With the key in hand, the next sync decrypts in place.
    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("second"))
        .await;
    let mut sync = oscar.sync().await;
    oscar.crypto.receive_sync(&sync).await.unwrap();
    let report = oscar.crypto.decrypt_sync(&mut sync).await;
    assert_eq!(report.decrypted.len(), 1);
    let batch = oscar_matrix::parse_sync(&sync);
    assert_eq!(batch.messages[0].text, "second");
}

#[tokio::test]
async fn a_missing_key_gives_up_after_the_ttl_with_a_notice() {
    use oscar_matrix::crypto::{PendingDecryptions, undecryptable_notice};
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::Any).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::Any).await;
    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("lost"))
        .await;
    let mut sync = oscar.sync().await;
    let report = oscar.crypto.decrypt_sync(&mut sync).await;
    let mut pending = PendingDecryptions::new(std::time::Duration::ZERO);
    for m in report.missing {
        pending.add(m);
    }
    let (late, gave_up) = pending.retry(&oscar.crypto).await;
    assert!(late.is_empty());
    assert_eq!(gave_up.len(), 1);
    let notice = undecryptable_notice(&gave_up[0].outcome).unwrap();
    assert!(notice.contains("never received its key"), "{notice}");
    assert!(!notice.contains("lost"));
}

/// The transport encrypts in encrypted rooms, sends plaintext elsewhere, and
/// without a crypto layer refuses an encrypted room without sending anything.
#[tokio::test]
async fn the_transport_never_sends_plaintext_into_an_encrypted_room() {
    use oscar_gateway::{GatewayError, Transport};
    use oscar_matrix::{MatrixClient, MatrixTransport};
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    hs.create_room("!plain:test", &[OSCAR, YURI], false);
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::Any).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::Any).await;

    // No crypto layer: refused, and no send request reached the server.
    let bare = MatrixTransport::new(MatrixClient::new(&hs.url, &oscar.token));
    match bare.send(ROOM, "secret plan").await {
        Err(GatewayError::Refused(reason)) => assert!(reason.contains("encrypted room")),
        other => panic!("must refuse: {other:?}"),
    }
    assert!(bare.react(ROOM, "$x", "✅").await.is_err());
    assert!(
        !hs.log()
            .iter()
            .any(|l| l.starts_with("PUT /_matrix/client/v3/rooms/%21dm")
                || l.starts_with("PUT /_matrix/client/v3/rooms/!dm")),
        "nothing sent into the encrypted room: {:?}",
        hs.log()
    );
    assert!(hs.timeline(ROOM).is_empty());

    // With crypto: messages are ciphertext on the server, plaintext for the
    // member. Reactions go in the clear, as the usual Matrix clients and
    // libraries send them (a reaction taken back then stays a reaction
    // instead of a "Message deleted" line).
    let crypto = std::sync::Arc::new(oscar.crypto);
    let transport =
        MatrixTransport::new(MatrixClient::new(&hs.url, &oscar.token)).with_crypto(crypto);
    let id = transport.send(ROOM, "the answer is A").await.unwrap();
    transport.react(ROOM, &id, "✅").await.unwrap();
    let stored = hs.timeline(ROOM);
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0]["type"], "m.room.encrypted");
    assert!(!stored.iter().any(|e| e.to_string().contains("answer")));
    assert_eq!(stored[1]["type"], "m.reaction");
    assert_eq!(
        stored[1]["content"]["m.relates_to"]["event_id"],
        id.as_str()
    );
    assert_eq!(stored[1]["content"]["m.relates_to"]["key"], "✅");

    let events = yuri.sync_room().await;
    let message = plain(yuri.crypto.decrypt(ROOM, &events[0]).await);
    assert_eq!(message["content"]["body"], "the answer is A");
    assert_eq!(events[1]["type"], "m.reaction");

    // A plaintext room stays plaintext.
    transport.send("!plain:test", "hello").await.unwrap();
    let plain_room = hs.timeline("!plain:test");
    assert_eq!(plain_room[0]["type"], "m.room.message");
    assert_eq!(plain_room[0]["content"]["body"], "hello");
}

#[tokio::test]
async fn cross_signing_is_bootstrapped_once_and_never_reset() {
    use oscar_matrix::crypto::CrossSigning;
    let hs = FakeHomeserver::start();
    let root = store_root();
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &root, Trust::CrossSigned).await;
    assert_eq!(
        oscar.crypto.ensure_cross_signing().await.unwrap(),
        CrossSigning::Bootstrapped
    );
    assert!(fake_homeserver::has_master_key(&hs, OSCAR));
    assert_eq!(
        oscar.crypto.ensure_cross_signing().await.unwrap(),
        CrossSigning::AlreadySet
    );
    drop(oscar);
    let again = Client::open(&hs, OSCAR, "OSCARDEV", &root, Trust::CrossSigned).await;
    assert_eq!(
        again.crypto.ensure_cross_signing().await.unwrap(),
        CrossSigning::AlreadySet
    );

    // Another device of the same account, with its own store, finds an
    // identity it does not hold and leaves it alone.
    let other = Client::open(&hs, OSCAR, "OTHERDEV", &store_root(), Trust::CrossSigned).await;
    assert_eq!(
        other.crypto.ensure_cross_signing().await.unwrap(),
        CrossSigning::ForeignIdentity
    );
}

/// With both sides cross-signed, the strict default policy works both ways.
#[tokio::test]
async fn cross_signed_devices_talk_under_the_default_policy() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let oscar = Client::open(&hs, OSCAR, "OSCARDEV", &store_root(), Trust::CrossSigned).await;
    let yuri = Client::open(&hs, YURI, "YURIDEV", &store_root(), Trust::CrossSigned).await;
    oscar.crypto.ensure_cross_signing().await.unwrap();
    yuri.crypto.ensure_cross_signing().await.unwrap();
    // Each side learns the other's identity through device-list changes.
    oscar.sync_room().await;
    yuri.sync_room().await;

    yuri.send_encrypted(&[OSCAR, YURI], "m.room.message", text("signed hello"))
        .await;
    let events = oscar.sync_room().await;
    let event = events.iter().find(|e| e["sender"] == YURI).unwrap();
    assert_eq!(
        plain(oscar.crypto.decrypt(ROOM, event).await)["content"]["body"],
        "signed hello"
    );

    oscar
        .send_encrypted(&[OSCAR, YURI], "m.room.message", text("signed reply"))
        .await;
    let events = yuri.sync_room().await;
    let event = events.iter().find(|e| e["sender"] == OSCAR).unwrap();
    assert_eq!(
        plain(yuri.crypto.decrypt(ROOM, event).await)["content"]["body"],
        "signed reply"
    );
}

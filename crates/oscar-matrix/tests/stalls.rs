//! A homeserver that stalls, drops or half-answers a request, through the
//! real client, transport, encryption layer and platform against the fake
//! homeserver.
//!
//! - Every request has a time limit: one the homeserver takes and never
//!   answers ends as an error, whatever it was (a send, a reaction, typing,
//!   an upload or download, a join, `/sync`, a key query, claim or share).
//! - Receiving never waits for a send: while a message into an encrypted
//!   room waits for the homeserver (the encryption layer holds its lock for
//!   as long as it shares keys), other rooms and that room are still
//!   received, and the send goes through by itself once the homeserver
//!   answers again.
//! - The freeze this came from: a turn's "still working" note due while the
//!   turn is sending into an encrypted room. The turn finishes and
//!   receiving goes on.

mod fake_homeserver;

use async_trait::async_trait;
use fake_homeserver::{FakeHomeserver, Fault};
use oscar_gateway::chat::Platform;
use oscar_gateway::{
    Access, Gateway, GatewayError, Handler, Inbound, Ledger, MediaKind, OutboundMedia, Progress,
    Transport,
};
use oscar_matrix::crypto::{Crypto, Decryption, Trust};
use oscar_matrix::{MatrixClient, MatrixError, MatrixPlatform, MatrixTransport};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

const ROOM: &str = "!dm:test";
const PLAIN: &str = "!plain:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// The time limit the tests give a request (30 s in the gateway).
const QUICK: Duration = Duration::from_millis(300);

fn store_root() -> Arc<oscar_testkit::TempPath> {
    Arc::new(oscar_testkit::TempPath::new("matrix-stalls", "store"))
}

fn text(body: &str) -> Value {
    json!({"msgtype": "m.text", "body": body})
}

/// `work` ends within `limit` (the test fails otherwise, saying `what`
/// froze) and its result comes back with how long it took.
async fn within<T>(limit: Duration, what: &str, work: impl Future<Output = T>) -> (T, Duration) {
    let started = Instant::now();
    match tokio::time::timeout(limit, work).await {
        Ok(done) => (done, started.elapsed()),
        Err(_) => panic!("{what}: no end after {limit:?}"),
    }
}

/// An error that says the homeserver did not answer in time.
fn gave_up(error: &str) -> bool {
    error.contains("did not answer within")
}

/// Every kind of request the client makes gives up on a homeserver that
/// takes it and never answers, each within its own limit.
#[tokio::test]
async fn every_request_gives_up_on_a_homeserver_that_never_answers() {
    let hs = FakeHomeserver::start();
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let client = MatrixClient::new(&hs.url, &token).with_request_timeout(QUICK);
    assert_eq!(client.request_timeout(), QUICK);
    let mxc = hs.put_media(b"a file", "text/plain");
    // Everything stalls from here on.
    hs.fail("/_matrix/", Fault::Stall);

    async fn check<T: std::fmt::Debug>(
        what: &str,
        limit: Duration,
        call: impl Future<Output = Result<T, MatrixError>>,
    ) {
        let (result, took) = within(limit, what, call).await;
        match result {
            Err(MatrixError::Http(why)) if gave_up(&why) => {}
            other => panic!("{what}: expected a timeout after {took:?}, got {other:?}"),
        }
    }
    // A plain request: its limit, with room for a slow machine.
    let plain = QUICK * 10;
    check("whoami", plain, client.whoami()).await;
    check("joined members", plain, client.room_members(PLAIN)).await;
    check("encryption state", plain, client.room_is_encrypted(PLAIN)).await;
    check(
        "send",
        plain,
        client.send_event(PLAIN, "m.room.message", &text("hi"), "t1"),
    )
    .await;
    check("reaction", plain, client.react(PLAIN, "$e", "✅")).await;
    check("typing", plain, client.set_typing(PLAIN, OSCAR, true)).await;
    check("read receipt", plain, client.read_receipt(PLAIN, "$e")).await;
    check("redaction", plain, client.redact(PLAIN, "$e", "x")).await;
    check("join", plain, client.join(PLAIN)).await;
    check("create room", plain, client.create_room("x", YURI)).await;
    // Files and `/sync` get a multiple of it, and still end.
    let long = QUICK * 30;
    check(
        "upload",
        long,
        client.upload(b"bytes".to_vec(), "text/plain", Some("a.txt")),
    )
    .await;
    check("download", long, client.download(&mxc)).await;
    check("sync", long, client.sync_raw(Some("s1"))).await;
    check("first sync", long * 2, client.sync_raw(None)).await;

    // Over: the same client works again, by itself.
    hs.heal();
    assert_eq!(client.whoami().await.unwrap(), OSCAR);
    client
        .send_event(PLAIN, "m.room.message", &text("back"), "t2")
        .await
        .unwrap();
    assert_eq!(client.download(&mxc).await.unwrap(), b"a file");
}

/// A connection closed without an answer (the homeserver restarted
/// mid-request) is an error at once; an answer that starts and never
/// finishes is one when the time is up. A send that failed this way is
/// worth trying again (it carries its transaction id).
#[tokio::test]
async fn a_dropped_connection_and_a_half_answer_are_errors_not_waits() {
    let hs = FakeHomeserver::start();
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport =
        MatrixTransport::new(MatrixClient::new(&hs.url, &token).with_request_timeout(QUICK));
    let limit = QUICK * 10;

    hs.fail("/send/m.room.message", Fault::Drop);
    let (dropped, _) = within(limit, "a dropped send", transport.send(PLAIN, "one")).await;
    let error = dropped.expect_err("the connection was closed without an answer");
    assert!(error.is_temporary(), "worth a retry: {error:?}");
    hs.heal();

    hs.fail("/send/m.room.message", Fault::HalfAnswer);
    let (half, _) = within(limit, "a half-answered send", transport.send(PLAIN, "two")).await;
    let error = half.expect_err("the answer never finished");
    assert!(error.is_temporary(), "worth a retry: {error:?}");
    assert!(gave_up(&error.to_string()), "{error}");
    hs.heal();

    hs.fail("/sync", Fault::HalfAnswer);
    let client = MatrixClient::new(&hs.url, &token).with_request_timeout(QUICK);
    let (sync, _) = within(limit, "a half-answered sync", client.sync_raw(Some("s"))).await;
    assert!(
        matches!(&sync, Err(MatrixError::Http(why)) if gave_up(why)),
        "{sync:?}"
    );
    hs.heal();

    // Nothing of it reached the room; the next send does.
    assert!(hs.timeline(PLAIN).is_empty(), "{:?}", hs.timeline(PLAIN));
    transport.send(PLAIN, "three").await.unwrap();
    assert_eq!(hs.timeline(PLAIN).len(), 1);
}

/// Oscar and Yuri in an encrypted room and a plain one, Oscar's requests
/// each answered within `timeout`.
struct Rooms {
    hs: FakeHomeserver,
    oscar: Arc<Crypto>,
    yuri: Crypto,
    yuri_token: String,
    transport: Arc<MatrixTransport>,
    platform: MatrixPlatform,
    _stores: [Arc<oscar_testkit::TempPath>; 2],
}

impl Rooms {
    async fn open(timeout: Duration) -> Self {
        let hs = FakeHomeserver::start();
        hs.create_room(ROOM, &[OSCAR, YURI], true);
        hs.create_room(PLAIN, &[OSCAR, YURI], false);
        let stores = [store_root(), store_root()];
        let token = hs.login(OSCAR, "OSCARDEV");
        let client = || MatrixClient::new(&hs.url, &token).with_request_timeout(timeout);
        let oscar = Arc::new(client().open_crypto(&stores[0], Trust::Any).await.unwrap());
        let yuri_token = hs.login(YURI, "YURIDEV");
        let yuri = Crypto::open(
            &hs.url,
            &yuri_token,
            YURI,
            "YURIDEV",
            &stores[1],
            Trust::Any,
        )
        .await
        .unwrap();
        let transport = Arc::new(MatrixTransport::new(client()).with_crypto(oscar.clone()));
        let mut access = Access {
            own_user: Some(OSCAR.into()),
            ..Default::default()
        };
        access.allowed_users.insert(YURI.into());
        let platform = MatrixPlatform::new(
            client(),
            OSCAR,
            access,
            Some(oscar.clone()),
            true,
            transport.clone(),
        );
        Self {
            hs,
            oscar,
            yuri,
            yuri_token,
            transport,
            platform,
            _stores: stores,
        }
    }

    /// Yuri writes `body` into the encrypted room (sharing the room key
    /// with Oscar's device first, as a client does).
    async fn yuri_writes_encrypted(&self, body: &str) {
        let members = vec![OSCAR.to_string(), YURI.to_string()];
        let encrypted = self
            .yuri
            .encrypt(ROOM, &members, "m.room.message", &text(body))
            .await
            .unwrap();
        MatrixClient::new(&self.hs.url, &self.yuri_token)
            .send_event(ROOM, "m.room.encrypted", &encrypted, &format!("y-{body}"))
            .await
            .unwrap();
    }

    /// What Yuri can read of the encrypted room's new events.
    async fn yuri_reads(&self) -> Vec<String> {
        let sync = MatrixClient::new(&self.hs.url, &self.yuri_token)
            .sync_raw(None)
            .await
            .unwrap();
        self.yuri.receive_sync(&sync).await.unwrap();
        let events = sync
            .pointer("/rooms/join/!dm:test/timeline/events")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut read = Vec::new();
        for event in events.iter().filter(|e| e["type"] == "m.room.encrypted") {
            if let Decryption::Plain(plain) = self.yuri.decrypt(ROOM, event).await {
                read.push(plain["content"]["body"].as_str().unwrap_or("").to_string());
            }
        }
        read
    }

    /// Receive (each batch within `each`) until a message with `body`
    /// comes in; the room it came from.
    async fn receive_until(&self, body: &str, each: Duration) -> String {
        for _ in 0..20 {
            let (batch, _) = within(each, "receiving", self.platform.next(None)).await;
            let batch = batch.expect("a batch");
            if let Some(found) = batch.messages.iter().find(|m| m.inbound.text == body) {
                return found.inbound.room.clone();
            }
        }
        panic!("{body:?} was never received");
    }
}

/// While a message waits for its key, a sync is answered at once: what it
/// waits for is looked at again right away, not after a quiet half minute.
#[tokio::test]
async fn a_message_without_its_key_does_not_wait_for_a_quiet_homeserver() {
    let rooms = Rooms::open(QUICK).await;
    let first = rooms.platform.next(None).await.unwrap();
    // The key goes to another sync of Oscar's device (lost, for the
    // platform); then the message comes.
    let members = vec![OSCAR.to_string(), YURI.to_string()];
    let encrypted = rooms
        .yuri
        .encrypt(ROOM, &members, "m.room.message", &text("lost"))
        .await
        .unwrap();
    let token = rooms.hs.login(OSCAR, "OSCARDEV");
    MatrixClient::new(&rooms.hs.url, &token)
        .sync_raw(None)
        .await
        .unwrap();
    rooms.hs.inject(ROOM, YURI, "m.room.encrypted", encrypted);
    let batch = rooms.platform.next(first.cursor.as_deref()).await.unwrap();
    let (_, took) = within(
        Duration::from_secs(5),
        "a sync while a message waits",
        rooms.platform.next(batch.cursor.as_deref()),
    )
    .await;
    assert!(took < Duration::from_secs(2), "{took:?}");
    let last = rooms
        .hs
        .targets()
        .into_iter()
        .rfind(|t| t.contains("/sync?"))
        .unwrap();
    assert!(last.contains("/sync?timeout=0&since="), "{last}");
}

/// A send into an encrypted room whose key sharing stalls (the key query,
/// the claim of one-time keys, or the to-device message with the room key)
/// fails when the time is up, nothing is sent in the clear, and the next
/// send goes through once the homeserver answers again.
#[tokio::test]
async fn an_encrypted_send_gives_up_when_key_sharing_stalls_and_works_again_after() {
    for stalled in ["/keys/query", "/keys/claim", "/sendToDevice/"] {
        let rooms = Rooms::open(QUICK).await;
        rooms.hs.fail(stalled, Fault::Stall);
        let (sent, _) = within(
            QUICK * 20,
            &format!("a send while {stalled} stalls"),
            rooms.transport.send(ROOM, "the plan"),
        )
        .await;
        let error = sent.expect_err("the key sharing never finished");
        assert!(error.is_temporary(), "{stalled}: worth a retry: {error:?}");
        assert!(gave_up(&error.to_string()), "{stalled}: {error}");
        assert!(
            rooms.hs.timeline(ROOM).is_empty(),
            "{stalled}: nothing reached the room: {:?}",
            rooms.hs.timeline(ROOM)
        );

        rooms.hs.heal();
        let (sent, _) = within(
            QUICK * 20,
            &format!("a send after {stalled} stalled"),
            rooms.transport.send(ROOM, "the plan"),
        )
        .await;
        sent.unwrap_or_else(|e| panic!("{stalled}: it works again by itself: {e}"));
        let stored = rooms.hs.timeline(ROOM);
        assert_eq!(stored.len(), 1, "{stalled}: {stored:?}");
        assert_eq!(stored[0]["type"], "m.room.encrypted");
        assert!(!stored[0].to_string().contains("the plan"));
        assert_eq!(rooms.yuri_reads().await, ["the plan"], "{stalled}");
    }
}

/// An attachment for an encrypted room whose upload stalls: an error when
/// the time is up, and no event without its file.
#[tokio::test]
async fn a_stalled_upload_fails_the_file_and_nothing_else() {
    let rooms = Rooms::open(QUICK).await;
    rooms.hs.fail("/media/v3/upload", Fault::Stall);
    let file = OutboundMedia {
        kind: MediaKind::File,
        bytes: b"the whole command".to_vec(),
        mime: "text/plain".into(),
        name: "approval-1.txt".into(),
        voice: false,
    };
    let (sent, _) = within(
        QUICK * 40,
        "a stalled upload",
        rooms.transport.send_media(ROOM, &file),
    )
    .await;
    assert!(sent.is_err(), "{sent:?}");
    assert!(rooms.hs.timeline(ROOM).is_empty());
    // Text still goes out meanwhile.
    rooms.transport.send(ROOM, "still here").await.unwrap();
    assert_eq!(rooms.yuri_reads().await, ["still here"]);
}

/// A file on a slow link that works is not cut off by the time limits: a
/// download has none on the whole (only on standing still), an upload gets
/// more time the larger it is. A file that stops moving is given up.
#[tokio::test]
async fn files_on_a_slow_link_that_works_still_arrive() {
    let hs = FakeHomeserver::start();
    let token = hs.login(OSCAR, "OSCARDEV");
    let client = MatrixClient::new(&hs.url, &token).with_request_timeout(QUICK);
    // What a file gets whatever its size.
    let flat = QUICK * 6;
    let file: Vec<u8> = (0..200_000u32).map(|i| i as u8).collect();
    let mxc = hs.put_media(&file, "application/octet-stream");

    // Ten pieces, 400 ms apart: over twice that in all, never standing
    // still that long.
    hs.fail("/download/", Fault::Slowly(Duration::from_millis(400)));
    let (got, took) = within(
        Duration::from_secs(30),
        "a slow download",
        client.download(&mxc),
    )
    .await;
    assert_eq!(got.expect("it moved all the way"), file);
    assert!(
        took > flat,
        "slower than the old limit on the whole: {took:?}"
    );
    hs.heal();

    // One that starts and then stands still is given up.
    hs.fail("/download/", Fault::HalfAnswer);
    let (stuck, _) = within(
        QUICK * 30,
        "a download that stands still",
        client.download(&mxc),
    )
    .await;
    assert!(
        matches!(&stuck, Err(MatrixError::Http(why)) if gave_up(why)),
        "{stuck:?}"
    );
    hs.heal();

    // The homeserver says after three seconds that it has the file: a
    // large upload has that time (a second more for every 8 KiB), a small
    // one does not.
    hs.fail("/upload", Fault::Delay(Duration::from_secs(3)));
    let large = vec![7u8; 64 * 1024];
    assert_eq!(
        client.upload_timeout(large.len()),
        flat + Duration::from_secs(8)
    );
    assert_eq!(client.upload_timeout(100), flat);
    let (sent, _) = within(
        Duration::from_secs(30),
        "a large upload",
        client.upload(large, "application/octet-stream", None),
    )
    .await;
    assert!(sent.expect("it had the time").starts_with("mxc://"));
    let (small, _) = within(
        QUICK * 30,
        "a small upload",
        client.upload(b"bytes".to_vec(), "text/plain", Some("a.txt")),
    )
    .await;
    assert!(
        matches!(&small, Err(MatrixError::Http(why)) if gave_up(why)),
        "{small:?}"
    );
}

/// While a send into an encrypted room waits for the homeserver (the
/// encryption layer holds its lock for as long as the room key is on its
/// way), receiving goes on: a plain room's message comes in at once, the
/// encrypted room's too (with the key Yuri just shared), and the stuck send
/// goes through by itself when the homeserver answers again.
#[tokio::test]
async fn receiving_goes_on_while_a_send_waits_for_the_homeserver() {
    // The gateway's own time limit: the send waits, as it would.
    let rooms = Rooms::open(oscar_matrix::REQUEST_TIMEOUT).await;
    // Yuri writes first (her own key sharing must not stall).
    rooms.yuri_writes_encrypted("are you there?").await;
    rooms
        .hs
        .inject(PLAIN, YURI, "m.room.message", text("and here?"));

    // Oscar's room key for the encrypted room is never taken.
    rooms.hs.fail("/sendToDevice/", Fault::Stall);
    let sending = {
        let transport = rooms.transport.clone();
        tokio::spawn(async move { transport.send(ROOM, "Checks done.").await })
    };
    for _ in 0..200 {
        if rooms.hs.arrived("/sendToDevice/") > 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        rooms.hs.arrived("/sendToDevice/") > 1,
        "Oscar's key sharing reached the homeserver: {:?}",
        rooms.hs.log()
    );
    assert!(!sending.is_finished(), "the send waits for the homeserver");

    // Receiving does not wait for it. The first batch may wait a few
    // seconds for the devices of who sent keys, never for the send.
    let wait = oscar_matrix::crypto::SENDER_DEVICES_WAIT + Duration::from_secs(5);
    let started = Instant::now();
    let mut seen = Vec::new();
    while seen.len() < 2 {
        let (batch, _) = within(wait, "receiving", rooms.platform.next(None)).await;
        for message in batch.expect("a batch").messages {
            seen.push((message.inbound.room.clone(), message.inbound.text.clone()));
        }
        assert!(
            started.elapsed() < wait * 2,
            "both messages come in while the send waits: {seen:?}"
        );
    }
    seen.sort();
    assert_eq!(
        seen,
        [
            (ROOM.to_string(), "are you there?".to_string()),
            (PLAIN.to_string(), "and here?".to_string()),
        ]
    );
    // And goes on, at its usual pace.
    rooms
        .hs
        .inject(PLAIN, YURI, "m.room.message", text("still receiving?"));
    assert_eq!(
        rooms
            .receive_until("still receiving?", Duration::from_secs(3))
            .await,
        PLAIN
    );
    assert!(!sending.is_finished(), "the send still waits");

    // The homeserver answers again: the send finishes by itself.
    rooms.hs.heal();
    let (sent, _) = within(Duration::from_secs(20), "the send", sending).await;
    sent.unwrap().expect("sent once the homeserver answered");
    let read = rooms.yuri_reads().await;
    assert_eq!(
        read.last().map(String::as_str),
        Some("Checks done."),
        "{read:?}"
    );
    assert!(Arc::strong_count(&rooms.oscar) >= 2);
}

/// `body` from the session `crypto` into the encrypted room.
async fn write(hs: &FakeHomeserver, crypto: &Crypto, token: &str, body: &str) {
    let members = vec![OSCAR.to_string(), YURI.to_string()];
    let encrypted = crypto
        .encrypt(ROOM, &members, "m.room.message", &text(body))
        .await
        .unwrap();
    MatrixClient::new(&hs.url, token)
        .send_event(ROOM, "m.room.encrypted", &encrypted, &format!("y-{body}"))
        .await
        .unwrap();
}

/// Whether `body` comes in within `limit`, no batch taking longer than a
/// wait for devices and a bit (receiving never stands still).
async fn received(platform: &MatrixPlatform, body: &str, limit: Duration) -> bool {
    let started = Instant::now();
    let each = oscar_matrix::crypto::SENDER_DEVICES_WAIT * 2 + Duration::from_secs(4);
    while started.elapsed() < limit {
        let (batch, _) = within(each, "receiving", platform.next(None)).await;
        let batch = batch.expect("a batch");
        if batch.messages.iter().any(|m| m.inbound.text == body) {
            return true;
        }
    }
    false
}

/// Oscar under the default trust (only cross-signed sessions are read) and
/// Yuri, whom he knows from her phone, with a new session of hers (a
/// laptop, signed by her identity) that has not written yet.
struct NewSession {
    hs: FakeHomeserver,
    platform: MatrixPlatform,
    transport: Arc<MatrixTransport>,
    laptop: Crypto,
    laptop_token: String,
    _stores: [Arc<oscar_testkit::TempPath>; 3],
}

impl NewSession {
    /// The laptop's first message: its device, its room key and the
    /// message reach Oscar in one batch.
    async fn writes(&self, body: &str) {
        write(&self.hs, &self.laptop, &self.laptop_token, body).await;
    }

    /// What Oscar posted into the room (he has no reason to post any).
    fn said_by_oscar(&self) -> Vec<Value> {
        self.hs
            .timeline(ROOM)
            .into_iter()
            .filter(|e| e["sender"] == OSCAR)
            .collect()
    }

    /// `body` is read within `limit` and nobody is told it could not be.
    async fn is_read(&self, body: &str, limit: Duration) {
        let read = received(&self.platform, body, limit).await;
        tokio::time::sleep(Duration::from_millis(700)).await;
        let said = self.said_by_oscar();
        assert!(
            read && said.is_empty(),
            "the first message of her new session: read: {read}; Oscar said: {said:#?}"
        );
    }
}

async fn new_session() -> NewSession {
    use matrix_sdk_crypto::secret_storage::SecretStorageKey;
    use oscar_matrix::crypto::CrossSigning;
    use ruma::events::secret::request::SecretName;

    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let stores = [store_root(), store_root(), store_root()];
    let token = hs.login(OSCAR, "OSCARDEV");
    let client = || MatrixClient::new(&hs.url, &token);
    let oscar = Arc::new(
        client()
            .open_crypto(&stores[0], Trust::CrossSigned)
            .await
            .unwrap(),
    );
    oscar.ensure_cross_signing().await.unwrap();
    let transport = Arc::new(MatrixTransport::new(client()).with_crypto(oscar.clone()));
    let mut access = Access {
        own_user: Some(OSCAR.into()),
        ..Default::default()
    };
    access.allowed_users.insert(YURI.into());
    let platform = MatrixPlatform::new(
        client(),
        OSCAR,
        access,
        Some(oscar),
        true,
        transport.clone(),
    );

    // Her phone makes her identity and writes: Oscar knows her from here on.
    let phone_token = hs.login(YURI, "PHONE");
    let phone = Crypto::open(&hs.url, &phone_token, YURI, "PHONE", &stores[1], Trust::Any)
        .await
        .unwrap();
    assert_eq!(
        phone.ensure_cross_signing().await.unwrap(),
        CrossSigning::Bootstrapped
    );
    write(&hs, &phone, &phone_token, "one").await;
    assert!(
        received(&platform, "one", Duration::from_secs(20)).await,
        "her first message"
    );

    // The identity's private keys go to secret storage, as clients keep
    // them, so a second session of hers can sign itself.
    let phone_store = phone.store_path().to_path_buf();
    drop(phone);
    let machine = matrix_sdk_crypto::OlmMachineBuilder::new(
        &ruma::UserId::parse(YURI).unwrap(),
        &ruma::OwnedDeviceId::from("PHONE"),
    )
    .with_crypto_store(
        matrix_sdk_sqlite::SqliteCryptoStore::open(&phone_store, None)
            .await
            .unwrap(),
    )
    .build()
    .await
    .unwrap();
    let export = machine.export_cross_signing_keys().await.unwrap().unwrap();
    let key = SecretStorageKey::new();
    let id = key.key_id().to_string();
    fake_homeserver::put_account_data(
        &hs,
        YURI,
        "m.secret_storage.default_key",
        json!({"key": id}),
    );
    fake_homeserver::put_account_data(
        &hs,
        YURI,
        &format!("m.secret_storage.key.{id}"),
        serde_json::to_value(key.event_content()).unwrap(),
    );
    for (name, seed) in [
        ("m.cross_signing.master", export.master_key.clone()),
        (
            "m.cross_signing.self_signing",
            export.self_signing_key.clone(),
        ),
        (
            "m.cross_signing.user_signing",
            export.user_signing_key.clone(),
        ),
    ] {
        let encrypted = key.encrypt(seed.unwrap().into_bytes(), &SecretName::from(name));
        fake_homeserver::put_account_data(
            &hs,
            YURI,
            name,
            json!({"encrypted": {id.clone(): encrypted}}),
        );
    }

    // A new session of hers (a laptop), signed by her identity.
    let laptop_token = hs.login(YURI, "LAPTOP");
    let laptop = Crypto::open(
        &hs.url,
        &laptop_token,
        YURI,
        "LAPTOP",
        &stores[2],
        Trust::Any,
    )
    .await
    .unwrap();
    assert_eq!(
        laptop
            .import_cross_signing(&oscar_core::Secret::new(key.to_base58()))
            .await
            .unwrap(),
        CrossSigning::Imported
    );
    NewSession {
        hs,
        platform,
        transport,
        laptop,
        laptop_token,
        _stores: stores,
    }
}

/// Receiving does not wait for sends, but it still waits (a little) for
/// the devices behind new keys, as it always did: someone's new session,
/// whose first message arrives in the same batch as the news of the
/// session and its room key, is judged knowing its device. Read at once,
/// before the device was fetched, the message would be refused as coming
/// from an unverified session (and its sender told so) under the default
/// trust, where only cross-signed sessions are read.
#[tokio::test]
async fn a_new_sessions_first_message_is_judged_knowing_its_device() {
    let yuri = new_session().await;
    yuri.writes("two").await;
    yuri.is_read("two", Duration::from_secs(20)).await;
}

/// The same when the homeserver takes longer over the devices than
/// receiving waits for them (7 s; it waits 5): receiving goes on, and the
/// message is neither lost nor refused as coming from an unverified
/// session. It is kept until the devices are here, then read.
#[tokio::test]
async fn a_new_sessions_first_message_waits_for_a_slow_device_query() {
    let yuri = new_session().await;
    yuri.hs
        .fail_for(OSCAR, "/keys/query", Fault::Delay(Duration::from_secs(7)));
    yuri.writes("two").await;
    yuri.is_read("two", Duration::from_secs(40)).await;
}

/// The same when the devices cannot be asked for because one of Oscar's
/// own sends holds the encryption layer's lock meanwhile (its room key
/// takes the homeserver 12 s): the message is read once that send is
/// through, and receiving never stood still for it.
#[tokio::test]
async fn a_new_sessions_first_message_waits_while_a_send_holds_the_lock() {
    let yuri = new_session().await;
    yuri.hs.fail_for(
        OSCAR,
        "/sendToDevice/",
        Fault::Delay(Duration::from_secs(12)),
    );
    let sending = {
        let transport = yuri.transport.clone();
        tokio::spawn(async move { transport.send(ROOM, "Checks done.").await })
    };
    for _ in 0..400 {
        if yuri.hs.arrived_from(OSCAR, "/sendToDevice/") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(
        yuri.hs.arrived_from(OSCAR, "/sendToDevice/") > 0,
        "{:?}",
        yuri.hs.log()
    );
    yuri.writes("two").await;
    assert!(!sending.is_finished(), "the send still holds the lock");
    let read = received(&yuri.platform, "two", Duration::from_secs(60)).await;
    let (sent, _) = within(Duration::from_secs(60), "the send", sending).await;
    sent.unwrap().expect("the send went through");
    tokio::time::sleep(Duration::from_millis(700)).await;
    // Oscar's own message, and no word about a message he could not read.
    let said = yuri.said_by_oscar();
    assert!(
        read && said.len() == 1,
        "the first message of her new session: read: {read}; Oscar said: {said:#?}"
    );
}

/// And when the homeserver fails the device query outright for a while:
/// the message waits, the query is tried again, and it is read then.
#[tokio::test]
async fn a_new_sessions_first_message_waits_out_a_failing_device_query() {
    let yuri = new_session().await;
    yuri.hs.fail_for(OSCAR, "/keys/query", Fault::Drop);
    yuri.writes("two").await;
    // Not read, not refused, while the query fails.
    assert!(!received(&yuri.platform, "two", Duration::from_secs(3)).await);
    assert!(
        yuri.said_by_oscar().is_empty(),
        "{:#?}",
        yuri.said_by_oscar()
    );
    yuri.hs.heal();
    yuri.is_read("two", Duration::from_secs(60)).await;
}

/// A session that really is not signed by its owner's identity is still
/// refused, and its owner told, once its device is known: waiting for the
/// devices does not let anything through.
#[tokio::test]
async fn an_unsigned_session_is_still_refused_after_a_slow_device_query() {
    let yuri = new_session().await;
    // A third session of hers that nobody signed.
    let stranger_store = store_root();
    let token = yuri.hs.login(YURI, "TABLET");
    let tablet = Crypto::open(
        &yuri.hs.url,
        &token,
        YURI,
        "TABLET",
        &stranger_store,
        Trust::Any,
    )
    .await
    .unwrap();
    yuri.hs
        .fail_for(OSCAR, "/keys/query", Fault::Delay(Duration::from_secs(7)));
    write(&yuri.hs, &tablet, &token, "three").await;
    assert!(
        !received(&yuri.platform, "three", Duration::from_secs(12)).await,
        "a message from an unsigned session was read"
    );
    yuri.hs.heal();
    // Told once, in the room (encrypted, so only that it is there).
    for _ in 0..160 {
        if !yuri.said_by_oscar().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(yuri.said_by_oscar().len(), 1, "{:#?}", yuri.said_by_oscar());
}

/// A turn as the chat gateway runs one: the model's text before a call,
/// then the call.
struct Updates;

#[async_trait]
impl Handler for Updates {
    async fn respond(&self, _: &Inbound, progress: &Progress) -> Result<String, GatewayError> {
        progress
            .stream_delta("Checks done. Applying what's recommended now.")
            .await;
        progress.deliver_preamble().await;
        progress.stream_reset(false).await;
        progress
            .step_started_with("bash", "bash", &json!({"command": "apt-get install -y x"}))
            .await;
        progress.step_finished("bash", true).await;
        Ok("All updated.".into())
    }
}

/// The freeze in production: a long turn in an encrypted room whose "still
/// working" note comes due while the turn is sending (here its first
/// message, whose room key takes the homeserver a moment). The note was
/// written in the turn's place and waited for the encryption layer's lock,
/// which the turn held and, no longer run, never released: the turn hung,
/// and receiving (which needed the same lock) with it, for every room.
#[tokio::test]
async fn a_still_working_note_due_during_an_encrypted_send_freezes_nothing() {
    let rooms = Rooms::open(oscar_matrix::REQUEST_TIMEOUT).await;
    // The room key takes a while: the turn holds the encryption layer's
    // lock meanwhile, and the note comes due.
    rooms.hs.fail_next(
        "/sendToDevice/",
        Fault::Delay(Duration::from_millis(1500)),
        1,
    );
    let dir = oscar_testkit::TempDir::new("matrix-stalls-still");
    let gw = Gateway::new(
        rooms.transport.clone(),
        Ledger::open(dir.join("g.db")).unwrap(),
        4000,
    )
    .with_reactions(false)
    .with_typing(false)
    .with_still_working(Duration::from_millis(300));
    let mut access = Access::default();
    access.allowed_users.insert(YURI.into());
    let inbound = Inbound {
        platform: "matrix".into(),
        room: ROOM.into(),
        sender: YURI.into(),
        text: "check and apply the updates".into(),
        thread: None,
        mentioned: true,
        event_id: Some("$ask".into()),
        media: None,
        meta: Default::default(),
    };
    let turn = tokio::spawn(async move { gw.handle(&access, &inbound, &Updates).await });
    // The turn is sending: its room key is with the homeserver.
    for _ in 0..200 {
        if rooms.hs.arrived("/sendToDevice/") > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    // The note has come due meanwhile. Someone writes in another room.
    tokio::time::sleep(Duration::from_millis(500)).await;
    rooms.hs.inject(PLAIN, YURI, "m.room.message", text("???"));
    let received = tokio::time::timeout(
        Duration::from_secs(10),
        rooms.receive_until("???", Duration::from_secs(60)),
    )
    .await
    .is_ok();
    let finished = tokio::time::timeout(Duration::from_secs(20), turn).await;
    assert!(
        received && finished.is_ok(),
        "the freeze: receiving went on: {received}; the turn finished: {}",
        finished.is_ok()
    );
    finished.unwrap().unwrap().unwrap();
    let read = rooms.yuri_reads().await;
    // The text before the call is there (the note, which waited for the
    // same lock, may have reached the room a moment before or after it),
    // and the answer comes last.
    assert!(
        read.iter()
            .any(|line| line == "Checks done. Applying what's recommended now."),
        "{read:#?}"
    );
    assert_eq!(
        read.last().map(String::as_str),
        Some("All updated."),
        "{read:#?}"
    );
    assert!(
        read.iter().any(|line| line.contains("💻 bash")),
        "{read:#?}"
    );

    // Receiving was never locked out.
    rooms
        .hs
        .inject(PLAIN, YURI, "m.room.message", text("what is happening?"));
    assert_eq!(
        rooms
            .receive_until("what is happening?", Duration::from_secs(10))
            .await,
        PLAIN
    );
}

/// A room whose sends stall costs the turn the time limit of each, not the
/// turn: the tool line is given up, the work goes on, and the reply is
/// delivered once the homeserver takes messages again.
#[tokio::test]
async fn a_turn_goes_on_when_its_tool_line_cannot_be_posted() {
    let hs = FakeHomeserver::start();
    hs.create_room(PLAIN, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport =
        MatrixTransport::new(MatrixClient::new(&hs.url, &token).with_request_timeout(QUICK));
    // The preamble and the first tool line are taken and never answered.
    hs.fail_next("/send/m.room.message", Fault::Stall, 2);
    let dir = oscar_testkit::TempDir::new("matrix-stalls-tool-line");
    let gw = Gateway::new(transport, Ledger::open(dir.join("g.db")).unwrap(), 4000)
        .with_reactions(false)
        .with_typing(false);
    let mut access = Access::default();
    access.allowed_users.insert(YURI.into());
    let inbound = Inbound {
        platform: "matrix".into(),
        room: PLAIN.into(),
        sender: YURI.into(),
        text: "apply the updates".into(),
        thread: None,
        mentioned: true,
        event_id: Some("$ask".into()),
        media: None,
        meta: Default::default(),
    };
    let (turn, _) = within(
        Duration::from_secs(20),
        "a turn whose tool line stalls",
        gw.handle(&access, &inbound, &Updates),
    )
    .await;
    turn.unwrap();
    let bodies: Vec<String> = hs
        .timeline(PLAIN)
        .iter()
        .filter(|e| e["content"]["m.relates_to"]["rel_type"] != "m.replace")
        .map(|e| e["content"]["body"].as_str().unwrap_or("").to_string())
        .collect();
    assert_eq!(
        bodies.last().map(String::as_str),
        Some("All updated."),
        "{bodies:#?}"
    );
}

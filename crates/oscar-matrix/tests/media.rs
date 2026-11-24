//! Media through the fake homeserver: `m.image` / `m.audio` events become
//! inbound media, downloads (plain, legacy endpoint, encrypted) give back
//! the original bytes, and outbound audio is uploaded and posted, encrypted
//! in encrypted rooms.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_gateway::{GatewayError, MediaKind, OutboundMedia, Transport};
use oscar_matrix::crypto::{Crypto, Decryption, Trust};
use oscar_matrix::media::{decrypt_attachment, encrypt_attachment};
use oscar_matrix::{MatrixClient, MatrixTransport, parse_sync};
use serde_json::{Value, json};
use std::sync::Arc;

const ROOM: &str = "!media:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// A crypto store root not made yet (Oscar makes it), in a folder of its own.
fn store_root() -> oscar_testkit::TempPath {
    oscar_testkit::TempPath::new("media-e2ee", "store")
}

fn oscar(hs: &FakeHomeserver) -> (MatrixClient, MatrixTransport) {
    let token = hs.login(OSCAR, "OSCARDEV");
    (
        MatrixClient::new(&hs.url, &token),
        MatrixTransport::new(MatrixClient::new(&hs.url, &token)),
    )
}

#[tokio::test]
async fn image_and_voice_events_become_inbound_media() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let png = hs.put_media(b"\x89PNG fake", "image/png");
    let ogg = hs.put_media(b"OggS fake", "audio/ogg");
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.image", "body": "what is this?", "filename": "cat.png",
               "url": png, "info": {"mimetype": "image/png", "size": 10}}),
    );
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.audio", "body": "Voice message.ogg", "url": ogg,
               "info": {"mimetype": "audio/ogg", "duration": 2300, "size": 9},
               "org.matrix.msc3245.voice": {}, "org.matrix.msc1767.audio": {"duration": 2300}}),
    );
    // No usable reference: ignored.
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.image", "body": "x.png", "url": "https://example.org/x.png"}),
    );
    // Files and videos are media too (they used to be dropped); one with no
    // usable reference is still ignored, without a crash.
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.file", "body": "a.pdf", "url": "mxc://test/x",
               "info": {"mimetype": "application/pdf", "size": 2048}}),
    );
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.file", "body": "b.pdf", "url": "https://example.org/b.pdf"}),
    );
    let mp4 = hs.put_media(b"\0\0\0\x20ftypisom fake video", "video/mp4");
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.video", "body": "the demo", "filename": "demo.mp4", "url": mp4,
               "info": {"mimetype": "video/mp4", "size": 24}}),
    );
    // An edit changes a message already answered: marked, so the platform
    // never takes it as a new message (see groups.rs).
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "* what is this really?",
               "m.new_content": {"msgtype": "m.text", "body": "what is this really?"},
               "m.relates_to": {"rel_type": "m.replace", "event_id": "$earlier"}}),
    );

    let (client, transport) = oscar(&hs);
    let batch = client.sync(None).await.unwrap();
    assert_eq!(batch.messages.len(), 5, "{:#?}", batch.messages);
    assert!(batch.mentions[4].edit, "the edit is marked");
    assert!(!batch.mentions[0].edit);
    let file = &batch.messages[2];
    let media = file.media.as_ref().unwrap();
    assert_eq!(media.kind, MediaKind::File);
    assert_eq!(media.url, "mxc://test/x");
    assert_eq!(media.name.as_deref(), Some("a.pdf"));
    assert_eq!(media.size, Some(2048));
    let video = &batch.messages[3];
    assert_eq!(video.media.as_ref().unwrap().kind, MediaKind::Video);
    assert_eq!(video.text, "the demo", "a caption");
    assert_eq!(
        transport
            .fetch_media(video.media.as_ref().unwrap())
            .await
            .unwrap(),
        b"\0\0\0\x20ftypisom fake video"
    );
    // The size cap holds: a client with a small cap refuses the download.
    let small = MatrixTransport::new(
        MatrixClient::new(&hs.url, hs.login(OSCAR, "OSCARDEV2")).with_max_media(8),
    );
    assert!(
        small
            .fetch_media(video.media.as_ref().unwrap())
            .await
            .is_err()
    );
    assert_eq!(small.download_limit(), Some(8));
    assert_eq!(
        transport.download_limit(),
        Some(oscar_matrix::media::MAX_MEDIA_BYTES as u64)
    );
    assert_eq!(oscar_matrix::media::MAX_MEDIA_BYTES, 100 * 1024 * 1024);

    let image = &batch.messages[0];
    assert_eq!(image.text, "what is this?", "the body is a caption here");
    let media = image.media.as_ref().unwrap();
    assert_eq!(media.kind, MediaKind::Image);
    assert_eq!(media.url, png);
    assert_eq!(media.mime.as_deref(), Some("image/png"));
    assert_eq!(media.name.as_deref(), Some("cat.png"));
    assert!(media.encryption.is_none());
    assert_eq!(transport.fetch_media(media).await.unwrap(), b"\x89PNG fake");

    let voice = &batch.messages[1];
    assert_eq!(voice.text, "", "a bare file name is not a caption");
    let media = voice.media.as_ref().unwrap();
    assert_eq!(media.kind, MediaKind::Audio);
    assert!(media.voice);
    assert_eq!(media.duration_ms, Some(2300));
    assert_eq!(transport.fetch_media(media).await.unwrap(), b"OggS fake");
    assert!(
        hs.log()
            .iter()
            .any(|l| l.starts_with("GET /_matrix/client/v1/media/download/test/")),
        "authenticated media is used"
    );

    // An older server: the legacy endpoint answers.
    hs.legacy_media_only();
    assert_eq!(transport.fetch_media(media).await.unwrap(), b"OggS fake");
    assert!(
        hs.log()
            .iter()
            .any(|l| l.starts_with("GET /_matrix/media/v3/download/test/"))
    );
}

#[tokio::test]
async fn audio_is_uploaded_and_posted_as_a_voice_message() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let (_, transport) = oscar(&hs);
    let id = transport
        .send_media(
            ROOM,
            &OutboundMedia {
                kind: MediaKind::Audio,
                bytes: b"OggS spoken".to_vec(),
                mime: "audio/ogg".into(),
                name: "reply.ogg".into(),
                voice: true,
            },
        )
        .await
        .unwrap();
    let event = hs
        .timeline(ROOM)
        .into_iter()
        .find(|e| e["event_id"] == id.as_str())
        .unwrap();
    let content = &event["content"];
    assert_eq!(content["msgtype"], "m.audio");
    assert_eq!(content["body"], "reply.ogg");
    assert_eq!(content["info"]["mimetype"], "audio/ogg");
    assert_eq!(content["info"]["size"], 11);
    assert!(content.get("org.matrix.msc3245.voice").is_some());
    let (bytes, kind) = hs.media(content["url"].as_str().unwrap()).unwrap();
    assert_eq!(bytes, b"OggS spoken");
    assert_eq!(kind, "audio/ogg");
}

#[tokio::test]
async fn encrypted_rooms_refuse_media_without_e2ee() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let (_, transport) = oscar(&hs);
    let out = OutboundMedia {
        kind: MediaKind::Audio,
        bytes: b"x".to_vec(),
        mime: "audio/mpeg".into(),
        name: "a.mp3".into(),
        voice: false,
    };
    assert!(matches!(
        transport.send_media(ROOM, &out).await,
        Err(GatewayError::Refused(_))
    ));
    assert!(
        !hs.log().iter().any(|l| l.contains("/media/v3/upload")),
        "nothing was uploaded"
    );
}

/// Both directions in an encrypted room, with two real crypto clients: the
/// server only ever holds ciphertext, and each side gets the bytes back.
#[tokio::test]
async fn encrypted_attachments_both_ways() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let oscar_store = store_root();
    let oscar_token = hs.login(OSCAR, "OSCARDEV");
    let yuri_token = hs.login(YURI, "YURIDEV");
    let oscar_crypto = Arc::new(
        Crypto::open(
            &hs.url,
            &oscar_token,
            OSCAR,
            "OSCARDEV",
            &oscar_store,
            Trust::Any,
        )
        .await
        .unwrap(),
    );
    let yuri_store = store_root();
    let yuri = Crypto::open(
        &hs.url,
        &yuri_token,
        YURI,
        "YURIDEV",
        &yuri_store,
        Trust::Any,
    )
    .await
    .unwrap();
    let oscar_client = MatrixClient::new(&hs.url, &oscar_token);
    let yuri_client = MatrixClient::new(&hs.url, &yuri_token);
    let transport = MatrixTransport::new(MatrixClient::new(&hs.url, &oscar_token))
        .with_crypto(oscar_crypto.clone());

    // Yuri sends an encrypted picture: ciphertext uploaded, key in `file`.
    let picture = b"\x89PNG the real picture".to_vec();
    let (ciphertext, mut file) = encrypt_attachment(&picture).unwrap();
    file["url"] = Value::from(hs.put_media(&ciphertext, "application/octet-stream"));
    let members = vec![OSCAR.to_string(), YURI.to_string()];
    let encrypted = yuri
        .encrypt(
            ROOM,
            &members,
            "m.room.message",
            &json!({"msgtype": "m.image", "body": "look", "filename": "p.png",
                    "file": file, "info": {"mimetype": "image/png"}}),
        )
        .await
        .unwrap();
    yuri_client
        .send_event(ROOM, "m.room.encrypted", &encrypted, "t1")
        .await
        .unwrap();

    // Oscar: sync, decrypt the event, parse, download and decrypt the file.
    let mut raw = oscar_client.sync_raw(None).await.unwrap();
    oscar_crypto.receive_sync(&raw).await.unwrap();
    oscar_crypto.decrypt_sync(&mut raw).await;
    let batch = parse_sync(&raw);
    let inbound = batch
        .messages
        .iter()
        .find(|m| m.sender == YURI)
        .expect("the decrypted image event");
    let media = inbound.media.as_ref().unwrap();
    assert!(media.encryption.is_some());
    assert_eq!(transport.fetch_media(media).await.unwrap(), picture);

    // Oscar answers with audio: encrypted upload, encrypted event.
    let audio = b"OggS spoken answer".to_vec();
    let id = transport
        .send_media(
            ROOM,
            &OutboundMedia {
                kind: MediaKind::Audio,
                bytes: audio.clone(),
                mime: "audio/ogg".into(),
                name: "answer.ogg".into(),
                voice: true,
            },
        )
        .await
        .unwrap();
    let stored = hs
        .timeline(ROOM)
        .into_iter()
        .find(|e| e["event_id"] == id.as_str())
        .unwrap();
    assert_eq!(
        stored["type"], "m.room.encrypted",
        "the event is encrypted too"
    );

    // Yuri reads it: the server's copy is ciphertext; the key opens it.
    let sync = yuri_client.sync_raw(None).await.unwrap();
    yuri.receive_sync(&sync).await.unwrap();
    let event = match yuri.decrypt(ROOM, &stored).await {
        Decryption::Plain(event) => event,
        other => panic!("yuri could not decrypt: {other:?}"),
    };
    let content = &event["content"];
    assert_eq!(content["msgtype"], "m.audio");
    assert!(
        content.get("url").is_none(),
        "no plaintext url in an encrypted room"
    );
    let file = &content["file"];
    let (uploaded, kind) = hs.media(file["url"].as_str().unwrap()).unwrap();
    assert_eq!(kind, "application/octet-stream");
    assert_ne!(uploaded, audio, "the server holds ciphertext");
    assert_eq!(decrypt_attachment(&uploaded, file).unwrap(), audio);
    // The file's name is in the encrypted event only, never in the upload.
    assert_eq!(content["body"], "answer.ogg");
    let uploads: Vec<String> = hs
        .targets()
        .into_iter()
        .filter(|t| t.starts_with("/_matrix/media/v3/upload"))
        .collect();
    assert!(!uploads.is_empty());
    assert!(
        uploads
            .iter()
            .all(|t| !t.contains("answer") && !t.contains("filename")),
        "{uploads:?}"
    );
}

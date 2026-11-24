//! Pictures, voice notes and files in Telegram, Discord and Matrix chats,
//! both ways, through the real binary: the fake platforms, a scripted model
//! and fake speech endpoints. No network.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

#[path = "../../oscar-discord/tests/fake_discord/mod.rs"]
mod fake_discord;

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{Proc, fresh_dir, media_services, spawn};
use fake_bot_api::{FakeBotApi, Sent};
use fake_discord::{FakeDiscord, Posted};
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::path::Path;
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(30);

fn speech(services: &str) -> Vec<(&'static str, String)> {
    vec![
        ("OSCAR_TTS_BASE_URL", services.to_string()),
        ("OSCAR_TTS_FORMAT", "mp3".to_string()),
        ("OSCAR_STT_BASE_URL", services.to_string()),
    ]
}

fn inbox(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files: Vec<_> = std::fs::read_dir(dir.join("ws/inbox"))
        .map(|d| d.map(|e| e.unwrap().path()).collect())
        .unwrap_or_default();
    files.sort();
    files
}

fn until<T>(what: &str, gw: &Proc, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ---- Telegram ------------------------------------------------------------------

const TG_TOKEN: &str = "424242:fake-telegram-token-media";
const YURI: i64 = 5;

/// Replies (not status, notices or prompts, which are sent silently).
fn tg_replies(api: &FakeBotApi) -> Vec<Sent> {
    api.sent_to(YURI)
        .into_iter()
        .filter(|s| !s.silent)
        .collect()
}

fn tg_next_reply(api: &FakeBotApi, gw: &Proc, before: usize) -> String {
    until("reply", gw, || {
        tg_replies(api).get(before).map(|s| s.text.clone())
    })
}

#[test]
fn telegram_pictures_voice_and_files_both_ways() {
    let api = FakeBotApi::start(TG_TOKEN);
    let dir = fresh_dir("tg-media");
    let (services, log) = media_services();
    let mut env = vec![
        ("TELEGRAM_BOT_TOKEN", TG_TOKEN.to_string()),
        ("TELEGRAM_API_URL", api.url.clone()),
        ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
        ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
    ];
    env.extend(speech(&services));
    let gw = spawn(&dir, &services, &env, &["telegram", "serve"]);

    // A photo with a caption: the largest size, as an image for the model.
    let png = oscar_tools::image_prep::test_png(24, 16);
    api.add_file("photo-1", "photos/file_1.jpg", &png);
    let before = tg_replies(&api).len();
    api.push_message(
        YURI,
        YURI,
        json!({"caption": "what is this?",
               "photo": [{"file_id": "thumb", "file_size": 10},
                         {"file_id": "photo-1", "file_size": png.len()}]}),
    );
    let reply = tg_next_reply(&api, &gw, before);
    assert!(
        reply.contains("what is this?") && reply.contains("images: 1"),
        "{reply}"
    );
    assert_eq!(api.calls("getFile")[0]["file_id"], "photo-1");
    let saved = inbox(&dir);
    assert_eq!(saved.len(), 1);
    assert_eq!(std::fs::read(&saved[0]).unwrap(), png);

    // A voice note: transcribed, the transcript echoed quietly, answered.
    api.add_file("voice-1", "voice/file_2.oga", b"OggS fake voice");
    let before = tg_replies(&api).len();
    api.push_message(
        YURI,
        YURI,
        json!({"voice": {"file_id": "voice-1", "duration": 2, "file_size": 15}}),
    );
    let reply = tg_next_reply(&api, &gw, before);
    assert!(reply.contains("turn on the lights"), "{reply}");
    assert!(
        api.sent_to(YURI)
            .iter()
            .any(|s| s.silent && s.text.contains("turn on the lights")),
        "the transcript is echoed"
    );
    let upload = log
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| p.ends_with("/audio/transcriptions"))
        .cloned()
        .unwrap();
    assert!(String::from_utf8_lossy(&upload.1).contains("OggS fake voice"));

    // A document: saved for the tools, typed by its bytes.
    api.add_file("doc-1", "documents/file_3.pdf", b"%PDF-1.7 fake report");
    let before = tg_replies(&api).len();
    api.push_message(
        YURI,
        YURI,
        json!({"caption": "summarise this",
               "document": {"file_id": "doc-1", "file_name": "report.pdf",
                            "mime_type": "application/pdf", "file_size": 20}}),
    );
    let reply = tg_next_reply(&api, &gw, before);
    assert!(
        reply.contains("application/pdf")
            && reply.contains("inbox/")
            && reply.contains("summarise this"),
        "{reply}"
    );
    let saved = inbox(&dir);
    let report = saved
        .iter()
        .find(|p| p.to_string_lossy().ends_with("report.pdf"))
        .expect("the report is in the inbox");
    assert_eq!(std::fs::read(report).unwrap(), b"%PDF-1.7 fake report");

    // Too large: refused before anything is downloaded.
    let before = tg_replies(&api).len();
    api.push_message(
        YURI,
        YURI,
        json!({"document": {"file_id": "huge", "file_name": "big.zip",
                            "mime_type": "application/zip", "file_size": 60u64 * 1024 * 1024}}),
    );
    let reply = tg_next_reply(&api, &gw, before);
    assert!(reply.contains("too large"), "{reply}");
    assert!(!api.calls("getFile").iter().any(|c| c["file_id"] == "huge"));

    // A spoken reply goes out as audio.
    let before = tg_replies(&api).len();
    api.push_text(YURI, YURI, "please speak");
    let audio = until("audio", &gw, || {
        api.files_sent()
            .into_iter()
            .find(|f| f.method == "sendAudio")
    });
    assert_eq!(audio.bytes, b"ID3-fake-speech");
    assert_eq!(audio.mime, "audio/mpeg");
    assert_eq!(tg_next_reply(&api, &gw, before), "done");

    // A picture the agent made goes out as a photo.
    std::fs::write(dir.join("ws/chart.png"), &png).unwrap();
    let before = tg_replies(&api).len();
    api.push_text(YURI, YURI, "send the chart");
    let photo = until("photo", &gw, || {
        api.files_sent()
            .into_iter()
            .find(|f| f.method == "sendPhoto")
    });
    assert_eq!(photo.bytes, png);
    assert_eq!(
        (photo.name.as_str(), photo.field.as_str()),
        ("chart.png", "photo")
    );
    assert_eq!(tg_next_reply(&api, &gw, before), "done");
    assert!(!gw.log().contains(TG_TOKEN), "the token is never logged");
}

// ---- Discord -------------------------------------------------------------------

const DC_TOKEN: &str = "MTk4NjIy.fake.discord-media-token";
const DM: &str = "dm-5";

fn dc_replies(fake: &FakeDiscord) -> Vec<Posted> {
    fake.posted_in(DM)
        .into_iter()
        .filter(|p| p.flags & (1 << 12) == 0 && p.files.is_empty())
        .collect()
}

fn dc_next_reply(fake: &FakeDiscord, gw: &Proc, before: usize) -> String {
    until("reply", gw, || {
        dc_replies(fake).get(before).map(|p| p.content.clone())
    })
}

fn dc_message(fake: &FakeDiscord, id: &str, content: &str, flags: u64, attachments: Value) {
    fake.dispatch(
        "MESSAGE_CREATE",
        json!({
            "id": id, "channel_id": DM, "guild_id": null, "type": 0, "flags": flags,
            "author": {"id": "5", "username": "yuri"},
            "content": content, "mentions": [], "attachments": attachments,
        }),
    );
}

#[test]
fn discord_pictures_voice_and_files_both_ways() {
    let fake = FakeDiscord::start(DC_TOKEN);
    let dir = fresh_dir("dc-media");
    let (services, _log) = media_services();
    let mut env = vec![
        ("DISCORD_BOT_TOKEN", DC_TOKEN.to_string()),
        ("DISCORD_API_URL", fake.api.clone()),
        ("DISCORD_ALLOWED_USERS", "5".to_string()),
    ];
    env.extend(speech(&services));
    let gw = spawn(&dir, &services, &env, &["discord", "serve"]);
    fake.wait_until("gateway session", WAIT, &|| gw.log(), |f| {
        !f.identifies().is_empty()
    });
    std::thread::sleep(Duration::from_millis(200));

    let png = oscar_tools::image_prep::test_png(24, 16);
    let url = fake.add_file("cat.png", &png);
    let before = dc_replies(&fake).len();
    dc_message(
        &fake,
        "m1",
        "what is this?",
        0,
        json!([{"url": url, "content_type": "image/png", "size": png.len(), "filename": "cat.png"}]),
    );
    let reply = dc_next_reply(&fake, &gw, before);
    assert!(
        reply.contains("what is this?") && reply.contains("images: 1"),
        "{reply}"
    );
    assert_eq!(std::fs::read(&inbox(&dir)[0]).unwrap(), png);

    // A voice message (flag 8192): transcribed.
    let url = fake.add_file("voice-message.ogg", b"OggS fake voice");
    let before = dc_replies(&fake).len();
    dc_message(
        &fake,
        "m2",
        "",
        8192,
        json!([{"url": url, "content_type": "audio/ogg", "size": 15,
                "filename": "voice-message.ogg", "duration_secs": 1.5}]),
    );
    let reply = dc_next_reply(&fake, &gw, before);
    assert!(reply.contains("turn on the lights"), "{reply}");

    // Spoken audio and a picture go out as attachments.
    let before = dc_replies(&fake).len();
    dc_message(&fake, "m3", "please speak", 0, json!([]));
    let audio = until("audio upload", &gw, || {
        fake.posted_in(DM)
            .into_iter()
            .find_map(|p| p.files.first().filter(|f| f.1 == "audio/mpeg").cloned())
    });
    assert_eq!(audio.2, b"ID3-fake-speech");
    assert_eq!(dc_next_reply(&fake, &gw, before), "done");

    std::fs::write(dir.join("ws/chart.png"), &png).unwrap();
    let before = dc_replies(&fake).len();
    dc_message(&fake, "m4", "send the chart", 0, json!([]));
    let picture = until("picture upload", &gw, || {
        fake.posted_in(DM)
            .into_iter()
            .find_map(|p| p.files.first().filter(|f| f.1 == "image/png").cloned())
    });
    assert_eq!(
        (picture.0.as_str(), picture.2.as_slice()),
        ("chart.png", png.as_slice())
    );
    assert_eq!(dc_next_reply(&fake, &gw, before), "done");
    for p in fake.posted() {
        assert_eq!(p.allowed_mentions["parse"], json!([]), "never pings");
    }
}

// ---- Matrix --------------------------------------------------------------------

#[test]
fn matrix_sends_the_pictures_a_turn_makes() {
    const ROOM: &str = "!room:test";
    const OSCAR: &str = "@oscar:test";
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, "@yuri:test"], false);
    let dir = fresh_dir("mx-media");
    let (services, _log) = media_services();
    let token = hs.login(OSCAR, "OSCARDEV");
    let env = vec![
        ("MATRIX_HOMESERVER", hs.url.clone()),
        ("MATRIX_ACCESS_TOKEN", token),
        ("MATRIX_ALLOWED_USERS", "@yuri:test".to_string()),
    ];
    let gw = spawn(&dir, &services, &env, &["matrix", "serve"]);
    let png = oscar_tools::image_prep::test_png(24, 16);
    std::fs::write(dir.join("ws/chart.png"), &png).unwrap();
    hs.inject(
        ROOM,
        "@yuri:test",
        "m.room.message",
        json!({"msgtype": "m.text", "body": "send the chart"}),
    );
    let image = until("m.image", &gw, || {
        hs.timeline(ROOM)
            .into_iter()
            .find(|e| e["sender"] == OSCAR && e["content"]["msgtype"] == "m.image")
    });
    assert_eq!(image["content"]["info"]["mimetype"], "image/png");
    assert_eq!(image["content"]["body"], "chart.png");
    let (bytes, kind) = hs.media(image["content"]["url"].as_str().unwrap()).unwrap();
    assert_eq!((bytes, kind.as_str()), (png, "image/png"));
    until("reply", &gw, || {
        hs.timeline(ROOM)
            .into_iter()
            .find(|e| e["sender"] == OSCAR && e["content"]["body"] == "done")
    });
}

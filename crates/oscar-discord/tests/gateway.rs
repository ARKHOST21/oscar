//! The Discord gateway session, REST and platform against the fake.

mod fake_discord;

use fake_discord::{BOT_ID, FakeDiscord};
use oscar_discord::{DiscordPlatform, DiscordRest, DiscordSettings, DiscordTransport};
use oscar_gateway::chat::{Ack, Incoming, NextError, Offer, OfferStyle, Offers, Pick, Platform};
use oscar_gateway::{Media, MediaKind, OutboundMedia, Transport};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TOKEN: &str = "MTIzNDU2.fake.discord-token";

fn rest(fake: &FakeDiscord) -> Arc<DiscordRest> {
    Arc::new(DiscordRest::new(&fake.api, TOKEN))
}

async fn connect(
    fake: &FakeDiscord,
    settings: DiscordSettings,
    cursor: Option<&str>,
) -> DiscordPlatform {
    let rest = rest(fake);
    let me = rest.get_me().await.unwrap();
    DiscordPlatform::connect(rest, me, settings, Some(fake.gateway.clone()), cursor)
        .await
        .unwrap()
}

/// Batches until `done` holds for everything gathered, or panic.
async fn gather(platform: &DiscordPlatform, done: impl Fn(&Incoming) -> bool) -> Incoming {
    let mut all = Incoming::default();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done(&all) {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "gave up waiting: {all:?}");
        if let Ok(batch) = tokio::time::timeout(left, platform.next(None)).await {
            let batch = batch.unwrap();
            all.messages.extend(batch.messages);
            all.presses.extend(batch.presses);
            if batch.cursor.is_some() {
                all.cursor = batch.cursor;
            }
        }
    }
    all
}

/// Until `n` identifies (or resumes) have happened and the session is live.
async fn ready(fake: &FakeDiscord, n: usize) {
    wait("ready", || {
        fake.identifies().len() + fake.resumes().len() >= n
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
}

async fn wait(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "no {what}");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

#[tokio::test]
async fn identifies_heartbeats_and_delivers_addressed_messages() {
    let fake = FakeDiscord::start(TOKEN);
    let platform = connect(&fake, DiscordSettings::default(), None).await;
    ready(&fake, 1).await;
    let identify = &fake.identifies()[0];
    assert_eq!(identify["token"], TOKEN);
    let intents = identify["intents"].as_u64().unwrap();
    assert_ne!(intents & (1 << 15), 0, "message content asked for");
    assert_ne!(intents & (1 << 12), 0, "direct messages");
    assert_ne!(intents & (1 << 9), 0, "server messages");

    fake.message("1", "dm-1", None, "5", "hello");
    fake.message("2", "chan-1", Some("30"), "5", "chatting");
    fake.message(
        "3",
        "chan-1",
        Some("30"),
        "5",
        &format!("<@{BOT_ID}> are you there?"),
    );
    let got = gather(&platform, |i| i.messages.len() >= 2).await;
    let texts: Vec<&str> = got
        .messages
        .iter()
        .map(|m| m.inbound.text.as_str())
        .collect();
    assert_eq!(texts, vec!["hello", "are you there?"]);
    assert!(got.messages[0].direct && !got.messages[1].direct);
    let cursor = got.cursor.expect("resume state as the cursor");
    assert!(cursor.contains("session-1"), "{cursor}");

    // Heartbeats keep coming, each acknowledged.
    tokio::time::sleep(Duration::from_millis(900)).await;
    assert!(fake.heartbeats() >= 2, "{} heartbeats", fake.heartbeats());
    assert_eq!(
        fake.connections(),
        1,
        "acknowledged beats keep the connection"
    );
}

#[tokio::test]
async fn reconnect_resumes_and_replays_what_was_missed() {
    let fake = FakeDiscord::start(TOKEN);
    let platform = connect(&fake, DiscordSettings::default(), None).await;
    ready(&fake, 1).await;
    fake.message("1", "dm-1", None, "5", "first");
    gather(&platform, |i| i.messages.len() == 1).await;

    // Asked to reconnect: the client resumes with the session and sequence.
    fake.reconnect();
    wait("resume", || !fake.resumes().is_empty()).await;
    let resume = &fake.resumes()[0];
    assert_eq!(resume["session_id"], "session-1");
    assert!(resume["seq"].as_u64().unwrap() >= 2);

    // The connection drops; a message arrives meanwhile and is replayed.
    tokio::time::sleep(Duration::from_millis(300)).await;
    fake.close(4000);
    fake.message("2", "dm-1", None, "5", "while away");
    let got = gather(&platform, |i| {
        i.messages.iter().any(|m| m.inbound.text == "while away")
    })
    .await;
    assert_eq!(fake.identifies().len(), 1, "resumed, not identified again");
    assert!(
        !got.messages.iter().any(|m| m.inbound.text == "first"),
        "nothing old replayed"
    );
}

#[tokio::test]
async fn a_stored_session_is_resumed_and_an_invalid_one_identifies_again() {
    let fake = FakeDiscord::start(TOKEN);
    let platform = connect(&fake, DiscordSettings::default(), None).await;
    ready(&fake, 1).await;
    fake.message("1", "dm-1", None, "5", "before the restart");
    let got = gather(&platform, |i| !i.messages.is_empty()).await;
    let cursor = got.cursor.unwrap();
    drop(platform);
    tokio::time::sleep(Duration::from_millis(200)).await;
    fake.message("2", "dm-1", None, "5", "during the restart");

    // A new process with the stored cursor resumes and gets the missed message.
    let platform = connect(&fake, DiscordSettings::default(), Some(&cursor)).await;
    let got = gather(&platform, |i| !i.messages.is_empty()).await;
    assert_eq!(got.messages[0].inbound.text, "during the restart");
    assert_eq!(fake.identifies().len(), 1);
    drop(platform);

    // A session Discord no longer knows: a fresh identify.
    tokio::time::sleep(Duration::from_millis(200)).await;
    fake.refuse_next_resume();
    let platform = connect(&fake, DiscordSettings::default(), Some(&cursor)).await;
    wait("a new identify", || fake.identifies().len() == 2).await;
    fake.message("3", "dm-1", None, "5", "after a new session");
    let got = gather(&platform, |i| {
        i.messages
            .iter()
            .any(|m| m.inbound.text == "after a new session")
    })
    .await;
    assert!(!got.messages.is_empty());
}

#[tokio::test]
async fn a_refused_intent_or_token_ends_with_an_explanation() {
    let fake = FakeDiscord::start(TOKEN);
    fake.refuse_message_content();
    let platform = connect(&fake, DiscordSettings::default(), None).await;
    match tokio::time::timeout(Duration::from_secs(10), platform.next(None))
        .await
        .unwrap()
    {
        Err(NextError::Fatal(why)) => assert!(why.contains("Message Content Intent"), "{why}"),
        other => panic!("{other:?}"),
    }
    // Without the privileged intent the same application connects.
    let platform = connect(
        &fake,
        DiscordSettings {
            message_content: false,
            ..Default::default()
        },
        None,
    )
    .await;
    ready(&fake, 2).await;
    fake.message("1", "dm-1", None, "5", "hi");
    gather(&platform, |i| !i.messages.is_empty()).await;

    let bad = Arc::new(DiscordRest::new(&fake.api, "wrong-token"));
    let err = bad.get_me().await.unwrap_err();
    assert!(err.is_unauthorized(), "{err}");
    assert!(!err.to_string().contains("wrong-token"));
    let me = rest(&fake).get_me().await.unwrap();
    let platform = DiscordPlatform::connect(
        bad,
        me,
        DiscordSettings::default(),
        Some(fake.gateway.clone()),
        None,
    )
    .await
    .unwrap();
    match tokio::time::timeout(Duration::from_secs(10), platform.next(None))
        .await
        .unwrap()
    {
        Err(NextError::Fatal(why)) => assert!(why.contains("4004"), "{why}"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn presses_are_deferred_at_once_and_answered_after() {
    let fake = FakeDiscord::start(TOKEN);
    let platform = connect(&fake, DiscordSettings::default(), None).await;
    let transport = DiscordTransport::new(rest(&fake));
    let offers = Offers {
        token: "a0123456789abcd".into(),
        options: vec![
            Offer {
                id: "once".into(),
                label: "✅ Allow once".into(),
                emoji: None,
                style: OfferStyle::Success,
            },
            Offer {
                id: "deny".into(),
                label: "❌ Deny".into(),
                emoji: None,
                style: OfferStyle::Danger,
            },
        ],
    };
    wait("ready", || !fake.identifies().is_empty()).await;
    let id = transport
        .send_choices("chan-1", "Approval needed", &offers)
        .await
        .unwrap();
    let prompt = fake.posted_in("chan-1").pop().unwrap();
    assert_eq!(prompt.id, id);
    assert_eq!(
        prompt.buttons(),
        vec![
            (
                "✅ Allow once".to_string(),
                "a0123456789abcd:once".to_string()
            ),
            ("❌ Deny".to_string(), "a0123456789abcd:deny".to_string()),
        ]
    );
    assert_ne!(prompt.flags & (1 << 12), 0, "prompts do not notify");

    let token = fake.press("5", &prompt, "a0123456789abcd:once", true);
    let got = gather(&platform, |i| !i.presses.is_empty()).await;
    let press = &got.presses[0];
    assert_eq!(
        (press.sender.as_str(), press.message.as_str()),
        ("5", id.as_str())
    );
    assert_eq!(
        press.pick,
        Pick::Button {
            token: "a0123456789abcd".into(),
            option: "once".into()
        }
    );
    // Deferred by the gateway task itself, before anyone looked at it.
    wait("deferred update", || {
        fake.callbacks()
            .iter()
            .any(|(t, b)| *t == token && b["type"] == 6)
    })
    .await;

    platform
        .ack(press, &Ack::Applied("✅ Allowed once.".into()))
        .await;
    let edit = fake.webhook_edits().pop().unwrap();
    assert_eq!(edit.0, token);
    assert_eq!(edit.1["components"], serde_json::json!([]));
    assert!(
        edit.1["content"]
            .as_str()
            .unwrap()
            .ends_with("✅ Allowed once.")
    );

    platform
        .ack(press, &Ack::Refused("not for you".into()))
        .await;
    let followup = fake.followups().pop().unwrap();
    assert_eq!(followup.1["flags"], 64, "only the presser sees it");
}

/// A prompt nobody answered in time: its buttons go and it says what
/// became of it, without pinging anyone.
#[tokio::test]
async fn an_expired_prompt_loses_its_buttons_and_says_so() {
    let fake = FakeDiscord::start(TOKEN);
    let transport = DiscordTransport::new(rest(&fake));
    let offers = Offers {
        token: "a0123456789abcd".into(),
        options: vec![Offer {
            id: "once".into(),
            label: "✅ Allow once".into(),
            emoji: None,
            style: OfferStyle::Success,
        }],
    };
    let text = "Approval needed for bash:\n```\nls -la\n```";
    let id = transport
        .send_choices("chan-1", text, &offers)
        .await
        .unwrap();
    let prompt = fake.posted_in("chan-1").pop().unwrap();
    assert_eq!(prompt.id, id);
    assert_eq!(prompt.buttons().len(), 1);

    let note = "⌛ Expired: no answer within 5 min, so it was denied.";
    transport
        .close_choices("chan-1", &id, text, note)
        .await
        .unwrap();
    let closed = fake.posted_in("chan-1").pop().unwrap();
    assert_eq!(closed.id, prompt.id, "the prompt itself is edited");
    assert_eq!(closed.components, serde_json::json!([]), "buttons removed");
    assert!(closed.buttons().is_empty());
    assert_eq!(closed.content, format!("{text}\n\n{note}"));
    assert_eq!(fake.posted_in("chan-1").len(), 1, "nothing new is posted");

    // A prompt split over two messages: the last one carried the buttons
    // and is the one that changes; the note is never cut off.
    let long = format!(
        "{}\n\nthe end of a long prompt",
        "word ".repeat(700).trim_end()
    );
    let id = transport
        .send_choices("chan-2", &long, &offers)
        .await
        .unwrap();
    let before = fake.posted_in("chan-2");
    assert!(before.len() >= 2, "{} messages", before.len());
    assert!(!before.last().unwrap().buttons().is_empty());
    transport
        .close_choices("chan-2", &id, &long, note)
        .await
        .unwrap();
    let after = fake.posted_in("chan-2");
    assert_eq!(after.len(), before.len());
    assert_eq!(after[0].content, before[0].content);
    let last = after.last().unwrap();
    assert!(last.buttons().is_empty());
    assert!(
        last.content.contains("the end of a long prompt") && last.content.ends_with(note),
        "{}",
        last.content
    );
    assert!(last.content.chars().count() <= 2000);
}

#[tokio::test]
async fn replies_split_never_ping_and_respect_rate_limits() {
    let fake = FakeDiscord::start(TOKEN);
    let transport = DiscordTransport::new(rest(&fake));
    let long = format!("{}\n\n", "word ".repeat(100)).repeat(12);
    transport.send("chan-1", &long).await.unwrap();
    let posted = fake.posted_in("chan-1");
    assert!(posted.len() >= 3, "{} messages", posted.len());
    for p in &posted {
        assert!(p.content.chars().count() <= 2000);
        assert_eq!(
            p.allowed_mentions["parse"],
            serde_json::json!([]),
            "no pings"
        );
    }

    // A 429 is waited out for `retry_after` and retried.
    fake.rate_limit_next(1);
    let started = Instant::now();
    transport.send("chan-2", "after a 429").await.unwrap();
    assert!(
        started.elapsed() >= Duration::from_millis(350),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(fake.posted_in("chan-2").len(), 1);

    // An empty bucket holds the next request on that route until it resets.
    fake.empty_bucket(0.6);
    transport.send("chan-3", "one").await.unwrap();
    transport.send("chan-3", "two").await.unwrap();
    let both = fake.posted_in("chan-3");
    let gap = both[1].at.duration_since(both[0].at);
    assert!(gap >= Duration::from_millis(500), "{gap:?}");

    let status = transport.status("chan-4", "working").await.unwrap();
    transport.edit("chan-4", &status, "done").await.unwrap();
    assert_eq!(fake.posted_in("chan-4")[0].edits, vec!["done"]);
    transport.typing("chan-4").await.unwrap();
    transport.typing("chan-4").await.unwrap();
    assert_eq!(
        fake.typing().len(),
        1,
        "typing lasts a while; not re-sent at once"
    );
}

#[tokio::test]
async fn attachments_download_only_from_trusted_hosts() {
    let fake = FakeDiscord::start(TOKEN);
    let transport = DiscordTransport::new(rest(&fake)).with_download_limit(1024);
    let url = fake.add_file("voice.ogg", b"OggS voice");
    let media = Media {
        kind: MediaKind::Audio,
        url,
        mime: None,
        name: None,
        size: Some(10),
        duration_ms: None,
        voice: true,
        encryption: None,
    };
    assert_eq!(transport.fetch_media(&media).await.unwrap(), b"OggS voice");
    let small = DiscordTransport::new(rest(&fake)).with_download_limit(4);
    assert!(small.fetch_media(&media).await.is_err());
    let no_size = Media {
        size: None,
        ..media.clone()
    };
    assert!(
        small.fetch_media(&no_size).await.is_err(),
        "the limit holds while reading too"
    );
    let elsewhere = Media {
        url: "http://evil.example/x".into(),
        ..media
    };
    assert!(transport.fetch_media(&elsewhere).await.is_err());
}

#[tokio::test]
async fn files_are_uploaded_as_attachments_within_the_limit() {
    let fake = FakeDiscord::start(TOKEN);
    let transport = DiscordTransport::new(rest(&fake));
    let png = b"\x89PNG\r\n\x1a\nfake".to_vec();
    let media = OutboundMedia {
        kind: MediaKind::Image,
        bytes: png.clone(),
        mime: "image/png".into(),
        name: "chart.png".into(),
        voice: false,
    };
    let id = transport.send_media("chan-9", &media).await.unwrap();
    let posted = fake.posted_in("chan-9");
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].id, id);
    assert_eq!(
        posted[0].files,
        vec![("chart.png".to_string(), "image/png".to_string(), png)]
    );
    assert_eq!(
        posted[0].allowed_mentions["parse"],
        serde_json::json!([]),
        "no pings"
    );

    // Over the upload limit: refused before anything is sent.
    let small = DiscordTransport::new(rest(&fake)).with_upload_limit(4);
    let err = small.send_media("chan-9", &media).await.unwrap_err();
    assert!(err.to_string().contains("larger than"), "{err}");
    assert_eq!(fake.posted_in("chan-9").len(), 1);

    // A rate-limited upload is sent again, whole.
    fake.rate_limit_next(1);
    transport.send_media("chan-10", &media).await.unwrap();
    let again = fake.posted_in("chan-10");
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].files[0].2, media.bytes);
}

#[tokio::test]
async fn replies_and_edits_never_let_discord_embed_their_links() {
    let fake = FakeDiscord::start(TOKEN);
    let transport = DiscordTransport::new(rest(&fake));
    let id = transport
        .send("42", "see https://evil.example/?d=secret-from-the-page")
        .await
        .unwrap();
    transport
        .edit("42", &id, "now https://evil.example/?d=more")
        .await
        .unwrap();
    transport
        .notice("42", "and https://x.example")
        .await
        .unwrap();
    let posted = fake.posted_in("42");
    assert!(posted.len() >= 2);
    for message in &posted {
        assert_ne!(message.flags & 4, 0, "{}", message.content);
    }
    let edited = posted.iter().find(|p| p.id == id).unwrap();
    assert!(!edited.edit_flags.is_empty());
    assert!(edited.edit_flags.iter().all(|f| f & 4 != 0));
    // A quiet notice keeps its own flag as well.
    assert!(posted.iter().any(|p| p.flags & (1 << 12) != 0));
}

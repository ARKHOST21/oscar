//! Discord servers against the fake: a thread per mention, roles and
//! usernames, ignored channels, other bots, history as context, replies
//! pointing at the message, who may be pinged, and acknowledgements.

mod fake_discord;

use fake_discord::{BOT_ID, FakeDiscord};
use oscar_discord::{
    AllowBots, DiscordPlatform, DiscordRest, DiscordSettings, DiscordTransport, ReplyTo,
    allowed_mentions,
};
use oscar_gateway::chat::{Incoming, Platform};
use oscar_gateway::{Busy, Transport};
use std::sync::Arc;
use std::time::{Duration, Instant};

const TOKEN: &str = "MTIzNDU2.fake.discord-groups";

fn rest(fake: &FakeDiscord) -> Arc<DiscordRest> {
    Arc::new(DiscordRest::new(&fake.api, TOKEN))
}

async fn connect(fake: &FakeDiscord, settings: DiscordSettings) -> DiscordPlatform {
    let rest = rest(fake);
    let me = rest.get_me().await.unwrap();
    let platform = DiscordPlatform::connect(rest, me, settings, Some(fake.gateway.clone()), None)
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while fake.identifies().is_empty() {
        assert!(Instant::now() < deadline, "never identified");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    platform
}

async fn gather(platform: &DiscordPlatform, n: usize) -> Incoming {
    let mut all = Incoming::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    while all.messages.len() < n {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "gave up waiting: {all:?}");
        if let Ok(batch) = tokio::time::timeout(left, platform.next(None)).await {
            all.messages.extend(batch.unwrap().messages);
        }
    }
    all
}

#[tokio::test]
async fn a_mention_in_a_channel_gets_a_thread_and_the_thread_needs_no_mention() {
    let fake = FakeDiscord::start(TOKEN);
    let platform = connect(&fake, DiscordSettings::default()).await;
    let mention = format!("<@{BOT_ID}> plan the release");
    fake.message("1001", "chan-1", Some("30"), "5", &mention);
    let first = gather(&platform, 1).await.messages.remove(0);
    assert_eq!(
        fake.threads(),
        vec![("chan-1".into(), "1001".into(), "plan the release".into())]
    );
    assert_eq!(first.inbound.room, "1001", "answered in the thread");
    assert_eq!(first.inbound.event_id.as_deref(), Some("chan-1/1001"));
    assert!(first.inbound.meta.group);
    assert_eq!(first.inbound.meta.sender_name.as_deref(), Some("user5"));
    // In the thread the bot started, no mention is needed.
    fake.message("1002", "1001", Some("30"), "5", "and the changelog");
    let next = gather(&platform, 1).await.messages.remove(0);
    assert_eq!(next.inbound.room, "1001");
    assert_eq!(next.inbound.text, "and the changelog");
    assert_eq!(fake.threads().len(), 1, "no thread inside a thread");

    // The marks find the message in its channel.
    let transport = DiscordTransport::new(rest(&fake));
    transport
        .acknowledge("1001", "chan-1/1001", Busy::Queued)
        .await
        .unwrap();
    assert_eq!(
        fake.reactions(),
        vec![("chan-1".into(), "1001".into(), "⏳".into())]
    );
}

#[tokio::test]
async fn roles_usernames_ignored_channels_and_bots() {
    let fake = FakeDiscord::start(TOKEN);
    let mut settings = DiscordSettings {
        auto_thread: false,
        backfill: false,
        allow_bots: AllowBots::Mentions,
        ..Default::default()
    };
    settings.ignored_channels.insert("quiet".into());
    settings.usernames.insert("user7".into());
    let platform = connect(&fake, settings).await;
    let mention = format!("<@{BOT_ID}> hi");
    fake.message("2001", "quiet", Some("30"), "5", &mention);
    fake.message_with(
        "2002",
        "chan-1",
        Some("30"),
        "6",
        &mention,
        serde_json::json!({"member": {"roles": ["r-mods"], "nick": "Mod Six"}}),
    );
    fake.message("2003", "dm-7", None, "7", "hello");
    // Another bot: only when it mentions us.
    fake.message_with(
        "2004",
        "chan-1",
        Some("30"),
        "8",
        "ping",
        serde_json::json!({"author": {"id": "8", "username": "otherbot", "bot": true}}),
    );
    fake.message_with(
        "2005",
        "chan-1",
        Some("30"),
        "8",
        &format!("<@{BOT_ID}> status?"),
        serde_json::json!({"author": {"id": "8", "username": "otherbot", "bot": true}}),
    );
    let got = gather(&platform, 3).await.messages;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let ids: Vec<String> = got
        .iter()
        .filter_map(|m| m.inbound.event_id.clone())
        .collect();
    assert_eq!(ids, vec!["2002", "2003", "2005"], "{got:#?}");
    assert_eq!(got[0].inbound.meta.roles, vec!["r-mods".to_string()]);
    assert_eq!(got[0].inbound.meta.sender_name.as_deref(), Some("Mod Six"));
    assert_eq!(got[1].inbound.sender, "@user7", "listed by name");
    assert!(got[2].inbound.meta.from_bot);
}

#[tokio::test]
async fn history_before_a_mention_comes_as_context_back_to_the_bots_last_word() {
    let fake = FakeDiscord::start(TOKEN);
    fake.add_history(
        "chan-1",
        vec![
            serde_json::json!({"id": "1", "author": {"id": "5", "username": "yuri"}, "content": "old stuff"}),
            serde_json::json!({"id": "2", "author": {"id": BOT_ID, "username": "oscar"}, "content": "my last answer"}),
            serde_json::json!({"id": "3", "author": {"id": "6", "username": "anna", "global_name": "Anna"}, "content": "the build is red"}),
            serde_json::json!({"id": "4", "author": {"id": "5", "username": "yuri"}, "content": "since this morning"}),
        ],
    );
    let transport = DiscordTransport::new(rest(&fake)).with_bot(BOT_ID);
    let earlier = transport.recent("chan-1", "5", 20).await.unwrap();
    assert_eq!(
        earlier,
        vec![
            ("Anna".to_string(), "the build is red".to_string()),
            ("yuri".to_string(), "since this morning".to_string()),
        ]
    );
    // A mention in a channel asks for it; a free-response channel does not.
    let platform = connect(
        &fake,
        DiscordSettings {
            auto_thread: false,
            ..Default::default()
        },
    )
    .await;
    fake.message(
        "3001",
        "chan-1",
        Some("30"),
        "5",
        &format!("<@{BOT_ID}> why?"),
    );
    let m = gather(&platform, 1).await.messages.remove(0);
    assert!(m.inbound.meta.backfill);
}

#[tokio::test]
async fn replies_point_at_the_message_and_ping_only_what_is_allowed() {
    let fake = FakeDiscord::start(TOKEN);
    let transport = DiscordTransport::new(rest(&fake));
    transport
        .send_reply("chan-1", "first part", "1001:0", "1001", 0)
        .await
        .unwrap();
    transport
        .send_reply("chan-1", "second part", "1001:1", "1001", 1)
        .await
        .unwrap();
    let posted = fake.posted_in("chan-1");
    assert_eq!(posted[0].reference["message_id"], "1001");
    assert!(posted[1].reference.is_null(), "only the first by default");
    assert_eq!(posted[0].allowed_mentions["parse"], serde_json::json!([]));
    // A command reply's key is not a message: never pointed at.
    transport
        .send_reply("chan-1", "ok", "command:1001:0", "command:1001", 0)
        .await
        .unwrap();
    assert!(fake.posted_in("chan-1")[2].reference.is_null());

    let all = DiscordTransport::new(rest(&fake))
        .with_reply_to(ReplyTo::All)
        .with_allowed_mentions(allowed_mentions(Some("users")));
    all.send_reply("chan-2", "a", "9:1", "9", 1).await.unwrap();
    let posted = fake.posted_in("chan-2");
    assert_eq!(posted[0].reference["message_id"], "9");
    assert_eq!(
        posted[0].allowed_mentions["parse"],
        serde_json::json!(["users"])
    );
    let off = DiscordTransport::new(rest(&fake)).with_reply_to(ReplyTo::Off);
    off.send_reply("chan-3", "a", "9:0", "9", 0).await.unwrap();
    assert!(fake.posted_in("chan-3")[0].reference.is_null());
    assert_eq!(
        allowed_mentions(Some("users, roles, everyone"))["parse"],
        serde_json::json!(["users", "roles", "everyone"])
    );
    // Deleting the activity message.
    transport.delete("chan-1", "5555").await.unwrap();
    assert_eq!(fake.deleted(), vec!["5555".to_string()]);
}

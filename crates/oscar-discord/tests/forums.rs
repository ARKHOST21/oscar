//! Forum channels (type 15) as send targets: a message becomes a post named
//! after its first line (scheduled results, send_message), the rest of a
//! long text goes into that post, files go into the post a text just opened
//! (or open one named after the file), and a handed-over conversation opens
//! a post of its own.

mod fake_discord;

use fake_discord::FakeDiscord;
use oscar_discord::{DiscordRest, DiscordTransport};
use oscar_gateway::{MediaKind, OutboundMedia, Transport};
use serde_json::json;
use std::sync::Arc;

const TOKEN: &str = "fake-discord-token-forums";

fn transport(fake: &FakeDiscord) -> DiscordTransport {
    DiscordTransport::new(Arc::new(DiscordRest::new(&fake.api, TOKEN)))
}

#[tokio::test]
async fn a_message_to_a_forum_becomes_a_post() {
    let fake = FakeDiscord::start(TOKEN);
    fake.add_channel(
        "forum-1",
        json!({"id": "forum-1", "type": 15, "guild_id": "30"}),
    );
    let transport = transport(&fake);
    let id = transport
        .send("forum-1", "## Daily digest\nThree things happened today.")
        .await
        .unwrap();
    let threads = fake.threads();
    assert_eq!(threads.len(), 1, "{threads:?}");
    assert_eq!(threads[0].0, "forum-1");
    assert_eq!(threads[0].1, id, "the post's id is returned");
    assert_eq!(threads[0].2, "Daily digest");
    let posted = fake.posted_in(&id);
    assert_eq!(posted.len(), 1);
    assert!(posted[0].content.contains("Three things happened"));

    // A long text: the first piece opens the post, the rest go into it.
    let long = format!("Weekly report\n\n{}", "word ".repeat(600));
    let id = transport.send("forum-1", &long).await.unwrap();
    let posted = fake.posted_in(&id);
    assert!(posted.len() >= 2, "{} pieces", posted.len());
    assert!(
        fake.posted_in("forum-1").is_empty(),
        "nothing in the forum itself"
    );

    // An ordinary channel is unchanged.
    fake.add_channel("chan-1", json!({"id": "chan-1", "type": 0}));
    transport.send("chan-1", "plain").await.unwrap();
    assert_eq!(fake.posted_in("chan-1").len(), 1);
    assert_eq!(fake.threads().len(), 2);
}

#[tokio::test]
async fn files_sent_to_a_forum_open_a_post_or_join_the_one_a_text_opened() {
    let fake = FakeDiscord::start(TOKEN);
    fake.add_channel("forum-3", json!({"id": "forum-3", "type": 15}));
    let transport = transport(&fake);
    let pdf = OutboundMedia {
        kind: MediaKind::File,
        bytes: b"%PDF-1.4 fake".to_vec(),
        mime: "application/pdf".into(),
        name: "weekly-report.pdf".into(),
        voice: false,
    };
    // A file alone: a post named after it, with the file in it.
    let post = transport.send_media("forum-3", &pdf).await.unwrap();
    let threads = fake.threads();
    assert_eq!(
        threads,
        vec![(
            "forum-3".to_string(),
            post.clone(),
            "weekly-report.pdf".to_string()
        )]
    );
    let posted = fake.posted_in(&post);
    assert_eq!(posted.len(), 1);
    assert_eq!(posted[0].files[0].0, "weekly-report.pdf");
    assert_eq!(posted[0].files[0].2, pdf.bytes);
    assert!(fake.posted_in("forum-3").is_empty());

    // A reply with files: the text opens the post (named after the text)
    // and its files go into that post.
    let reply = transport
        .send("forum-3", "Report for week 47\nAttached.")
        .await
        .unwrap();
    let chart = OutboundMedia {
        kind: MediaKind::Image,
        bytes: b"\x89PNG\r\n\x1a\nfake".to_vec(),
        mime: "image/png".into(),
        name: "chart.png".into(),
        voice: false,
    };
    transport.send_media("forum-3", &chart).await.unwrap();
    transport.send_media("forum-3", &pdf).await.unwrap();
    let threads = fake.threads();
    assert_eq!(threads.len(), 2, "{threads:?}");
    assert_eq!(threads[1].2, "Report for week 47");
    let posted = fake.posted_in(&reply);
    assert_eq!(posted.len(), 3, "the text and both files: {posted:?}");
    assert_eq!(posted[1].files[0].0, "chart.png");
    assert_eq!(posted[2].files[0].0, "weekly-report.pdf");

    // An ordinary channel is unchanged.
    fake.add_channel("chan-3", json!({"id": "chan-3", "type": 0}));
    transport.send_media("chan-3", &chart).await.unwrap();
    assert_eq!(fake.posted_in("chan-3").len(), 1);
    assert_eq!(fake.threads().len(), 2);
}

#[tokio::test]
async fn a_conversation_handed_to_a_forum_opens_a_post() {
    let fake = FakeDiscord::start(TOKEN);
    fake.add_channel("forum-2", json!({"id": "forum-2", "type": 15}));
    let transport = transport(&fake);
    let room = transport
        .open_thread("forum-2", "Fix the build", "Continuing from the terminal.")
        .await
        .unwrap()
        .expect("a post");
    let threads = fake.threads();
    assert_eq!(
        threads,
        vec![(
            "forum-2".to_string(),
            room.clone(),
            "Fix the build".to_string()
        )]
    );
    assert!(fake.posted_in(&room)[0].content.contains("Continuing"));
    // Replies go into the post.
    transport.send(&room, "next step").await.unwrap();
    assert_eq!(fake.posted_in(&room).len(), 2);
}

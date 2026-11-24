//! Topics in private chats (where the user turned them on): each is a
//! conversation of its own (`chat/topic`), the bot can open one, and the
//! topic takes its conversation's title; group topics keep their names.

mod fake_bot_api;

use fake_bot_api::FakeBotApi;
use oscar_gateway::Transport;
use oscar_gateway::chat::Platform;
use oscar_telegram::{TelegramClient, TelegramPlatform, TelegramSettings, TelegramTransport};
use serde_json::json;
use std::sync::Arc;

const TOKEN: &str = "777:fake-telegram-topics-token";

fn client(api: &FakeBotApi) -> Arc<TelegramClient> {
    Arc::new(TelegramClient::new(&api.url, TOKEN))
}

#[tokio::test]
async fn a_private_topic_is_a_room_of_its_own() {
    let api = FakeBotApi::start(TOKEN);
    let client = client(&api);
    let me = client.get_me().await.unwrap();
    let platform = TelegramPlatform::new(
        client.clone(),
        me,
        TelegramSettings {
            poll_timeout: 1,
            ..Default::default()
        },
    );
    api.push_message(
        5,
        5,
        json!({"text": "in a topic", "message_thread_id": 901, "is_topic_message": true}),
    );
    api.push_text(5, 5, "in the chat itself");
    let batch = platform.next(None).await.unwrap();
    let rooms: Vec<(&str, &str)> = batch
        .messages
        .iter()
        .map(|m| (m.inbound.text.as_str(), m.inbound.room.as_str()))
        .collect();
    assert_eq!(
        rooms,
        vec![("in a topic", "5/901"), ("in the chat itself", "5")]
    );
}

#[tokio::test]
async fn topics_open_in_private_chats_that_have_them_and_take_the_title() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    // Without topics: the conversation stays in the chat.
    assert_eq!(
        transport.open_thread("5", "Trip", "Here.").await.unwrap(),
        None
    );
    api.enable_private_topics(5);
    let topic = transport
        .open_thread("5", "Trip", "Here.")
        .await
        .unwrap()
        .expect("a topic");
    assert!(topic.starts_with("5/") && topic.len() > 2, "{topic}");
    let created = api.calls("createForumTopic");
    assert_eq!(created.last().unwrap()["name"], "Trip");
    let sent = api.calls("sendMessage");
    assert_eq!(
        sent.last().unwrap()["message_thread_id"].as_i64(),
        topic.split('/').nth(1).and_then(|t| t.parse().ok())
    );

    // The conversation's title names a private chat's topic.
    assert!(
        transport
            .rename_thread(&topic, "Lisbon in May")
            .await
            .unwrap()
    );
    let renamed = api.calls("editForumTopic");
    assert_eq!(renamed.len(), 1);
    assert_eq!(renamed[0]["name"], "Lisbon in May");
    assert_eq!(renamed[0]["chat_id"], 5);
    // A group's topic and a chat without a topic are left as they are.
    assert!(!transport.rename_thread("-100/7", "x").await.unwrap());
    assert!(!transport.rename_thread("5", "x").await.unwrap());
    assert_eq!(api.calls("editForumTopic").len(), 1);
}

//! Topics in chats: separate conversations inside one chat.
//!
//! - A topic is addressed as a room of its own (Telegram `chat/topic`,
//!   Matrix `!room/$root`, a Discord thread's channel), so it has its own
//!   conversation; Telegram private chats with topics turned on work like
//!   forum groups.
//! - `!topic [name]` opens one (Telegram private chats with topics and
//!   forum groups, Discord threads and forum posts, Matrix threads).
//! - `[rooms."telegram:<chat>:<topic>"]` (or `<chat>/<topic>`) holds a
//!   topic's own settings, `skills = [...]` among them (see `rooms`).
//! - When a private chat's topic gets its conversation's title, the topic
//!   takes that name too.

use oscar_gateway::Transport;
use std::sync::Arc;

/// `!topic [name]` in `room` of `platform`: open the topic (in the chat a
/// topic belongs to, when typed in one) and say where it is.
pub async fn open(
    transport: &dyn Transport,
    platform: &str,
    room: &str,
    name: Option<&str>,
    prefix: &str,
) -> String {
    let parent = crate::rooms::parent_room(platform, room).unwrap_or(room);
    let title = name
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .unwrap_or("New conversation");
    let opening = format!("New topic: {title}. Talk to me here: it is a conversation of its own.");
    match transport.open_thread(parent, title, &opening).await {
        Ok(Some(topic)) if topic != parent => format!(
            "Opened the topic “{title}”: talk to me there, it is a conversation of its own \
             (its own history, model and settings)."
        ),
        Ok(_) => format!(
            "Topics are not available here. In Telegram, turn topics on for this chat with me \
             (or use a group with topics); elsewhere, {prefix}new starts a fresh conversation."
        ),
        Err(e) => format!("Could not open a topic: {e}"),
    }
}

/// What renames `room`'s topic when its conversation gets a title (the
/// platform decides whether it renames; most do not).
pub fn rename_on_title(transport: Arc<dyn Transport>, room: &str) -> crate::titles::Notify {
    let room = room.to_string();
    Arc::new(move |title: String| {
        let transport = transport.clone();
        let room = room.clone();
        tokio::spawn(async move {
            if let Err(e) = transport.rename_thread(&room, &title).await {
                tracing::debug!("topic not renamed: {e}");
            }
        });
    })
}

/// A Telegram room key as written in config.toml: `<chat>:<topic>` is the
/// topic `<chat>/<topic>`.
pub fn telegram_room_key(key: &str) -> String {
    if let Some((chat, topic)) = key.split_once(':')
        && chat.parse::<i64>().is_ok()
        && topic.parse::<i64>().is_ok()
    {
        return format!("{chat}/{topic}");
    }
    key.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use oscar_gateway::GatewayError;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Chat {
        topics: bool,
        opened: Mutex<Vec<(String, String)>>,
    }

    #[async_trait]
    impl Transport for Chat {
        async fn send(&self, _room: &str, _text: &str) -> Result<String, GatewayError> {
            Ok("1".into())
        }
        async fn open_thread(
            &self,
            room: &str,
            title: &str,
            _opening: &str,
        ) -> Result<Option<String>, GatewayError> {
            if !self.topics {
                return Ok(None);
            }
            self.opened
                .lock()
                .unwrap()
                .push((room.to_string(), title.to_string()));
            Ok(Some(format!("{room}/77")))
        }
    }

    #[tokio::test]
    async fn a_topic_opens_in_the_chat_it_is_typed_in() {
        let chat = Chat {
            topics: true,
            ..Default::default()
        };
        let said = open(&chat, "telegram", "42/5", Some("Trip"), "/").await;
        assert!(said.contains("Opened the topic “Trip”"), "{said}");
        // Typed in a topic: the new one is in the same chat.
        assert_eq!(
            chat.opened.lock().unwrap()[0],
            ("42".to_string(), "Trip".to_string())
        );
        let said = open(&chat, "telegram", "42", None, "/").await;
        assert!(said.contains("New conversation"), "{said}");
    }

    #[tokio::test]
    async fn without_topics_it_says_how_to_get_them() {
        let said = open(&Chat::default(), "telegram", "42", Some("x"), "/").await;
        assert!(said.contains("turn topics on"), "{said}");
        assert!(said.contains("/new"), "{said}");
    }

    #[test]
    fn telegram_topic_keys_take_either_form() {
        assert_eq!(telegram_room_key("42:7"), "42/7");
        assert_eq!(telegram_room_key("-100123:7"), "-100123/7");
        assert_eq!(telegram_room_key("42/7"), "42/7");
        assert_eq!(telegram_room_key("42"), "42");
        assert_eq!(telegram_room_key("default"), "default");
    }
}

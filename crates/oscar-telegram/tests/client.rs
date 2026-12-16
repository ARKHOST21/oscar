//! The Telegram client, transport and platform against the fake Bot API.

mod fake_bot_api;

use fake_bot_api::FakeBotApi;
use oscar_gateway::chat::{Ack, Offer, OfferStyle, Offers, Pick, Platform};
use oscar_gateway::{Media, MediaKind, OutboundMedia, Transport};
use oscar_telegram::{TelegramClient, TelegramPlatform, TelegramSettings, TelegramTransport};
use serde_json::json;
use std::sync::Arc;

const TOKEN: &str = "123456:test-token-ABCDEF";

fn client(api: &FakeBotApi) -> Arc<TelegramClient> {
    Arc::new(TelegramClient::new(&api.url, TOKEN))
}

fn settings() -> TelegramSettings {
    TelegramSettings {
        require_mention: true,
        poll_timeout: 1,
        ..Default::default()
    }
}

#[tokio::test]
async fn probe_names_the_bot_and_a_bad_token_never_shows_up_in_errors() {
    let api = FakeBotApi::start(TOKEN);
    let me = client(&api).get_me().await.unwrap();
    assert_eq!(me.id, 99);
    assert_eq!(me.username, "oscar_test_bot");

    let wrong = TelegramClient::new(&api.url, "999:wrong-secret-token");
    let err = wrong.get_me().await.unwrap_err();
    assert!(err.is_unauthorized(), "{err}");
    assert!(!err.to_string().contains("wrong-secret-token"), "{err}");

    // A connection error names no URL, so the token cannot leak through it.
    let down = TelegramClient::new("http://127.0.0.1:1", "999:wrong-secret-token");
    let err = down.get_me().await.unwrap_err().to_string();
    assert!(!err.contains("wrong-secret-token"), "{err}");
}

#[tokio::test]
async fn long_replies_are_split_and_sent_as_html() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    let paragraph = format!("**{}**\n\n", "word ".repeat(150).trim_end());
    let long = paragraph.repeat(14);
    assert!(long.chars().count() > 9000);
    transport.send("5", &long).await.unwrap();
    let sent = api.sent_to(5);
    assert!(sent.len() >= 3, "{} messages", sent.len());
    for message in &sent {
        assert!(message.html);
        let visible = message.text.replace("<b>", "").replace("</b>", "");
        assert!(visible.chars().count() <= 4096, "{}", visible.len());
        assert!(message.text.contains("<b>word"), "{}", message.text);
    }
}

#[tokio::test]
async fn refused_markup_falls_back_to_plain_text_and_flood_control_is_waited_out() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    api.refuse_html_containing("BROKEN");
    transport.send("5", "a **BROKEN** reply").await.unwrap();
    let sent = api.sent_to(5);
    assert_eq!(sent.len(), 1);
    assert!(!sent[0].html);
    assert_eq!(sent[0].text, "a **BROKEN** reply");

    api.flood(1);
    let started = std::time::Instant::now();
    transport.send("5", "after the flood").await.unwrap();
    assert!(started.elapsed() >= std::time::Duration::from_millis(900));
    assert_eq!(api.sent_to(5).last().unwrap().text, "after the flood");
}

/// A proxy's 502 page in front of the Bot API is a server error, worth
/// sending again later (an approval prompt is posted again), told on one
/// line by its title.
#[tokio::test]
async fn a_proxys_error_page_is_a_temporary_failure_said_in_one_line() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    api.bad_gateway(1);
    let error = transport.send("5", "during the outage").await.unwrap_err();
    assert!(error.is_temporary(), "{error}");
    let said = error.to_string();
    assert!(said.contains("502: 502 Bad Gateway"), "{said}");
    assert!(!said.contains('<') && !said.contains('\n'), "{said}");
    transport.send("5", "after it").await.unwrap();
    assert_eq!(api.sent_to(5).last().unwrap().text, "after it");
}

#[tokio::test]
async fn choices_are_an_inline_keyboard_and_edits_tolerate_no_change() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    let offers = Offers {
        token: "a0123456789abcd".into(),
        options: vec![
            Offer {
                id: "once".into(),
                label: "✅ Allow once".into(),
                emoji: Some("✅".into()),
                style: OfferStyle::Success,
            },
            Offer {
                id: "deny".into(),
                label: "❌ Deny".into(),
                emoji: Some("❌".into()),
                style: OfferStyle::Danger,
            },
        ],
    };
    let id = transport
        .send_choices("-100/7", "Approval needed", &offers)
        .await
        .unwrap();
    let sent = api.sent_to(-100);
    assert_eq!(sent[0].id.to_string(), id);
    assert_eq!(sent[0].thread, Some(7), "forum topic kept");
    assert!(sent[0].silent);
    assert_eq!(
        sent[0].buttons(),
        vec![
            (
                "✅ Allow once".to_string(),
                "a0123456789abcd:once".to_string()
            ),
            ("❌ Deny".to_string(), "a0123456789abcd:deny".to_string()),
        ]
    );

    let status = transport.status("5", "working").await.unwrap();
    transport.edit("5", &status, "working").await.unwrap();
    transport.edit("5", &status, "done").await.unwrap();
    assert_eq!(api.sent_to(5)[0].edits, vec!["done"]);
    transport.typing("5").await.unwrap();
    assert_eq!(api.calls("sendChatAction")[0]["action"], "typing");
    assert_eq!(transport.command_prefix(), "/");
}

#[tokio::test]
async fn polling_advances_the_cursor_and_presses_are_answered() {
    let api = FakeBotApi::start(TOKEN);
    let client = client(&api);
    let me = client.get_me().await.unwrap();
    let platform = TelegramPlatform::new(client.clone(), me, settings());

    api.push_text(5, 5, "hello");
    api.push_text(-100, 5, "group chatter");
    let batch = platform.next(None).await.unwrap();
    assert_eq!(batch.messages.len(), 1, "group chatter is not addressed");
    assert_eq!(batch.messages[0].inbound.text, "hello");
    let cursor = batch.cursor.clone().unwrap();
    assert_eq!(cursor, "3");

    // The next poll confirms what came before; nothing comes back twice.
    let again = platform.next(Some(&cursor)).await.unwrap();
    assert!(again.messages.is_empty());
    assert_eq!(api.confirmed(), 3);

    // A press on a prompt: answered, buttons gone, the decision noted.
    let transport = TelegramTransport::new(client.clone());
    let offers = Offers {
        token: "a0123456789abcd".into(),
        options: vec![Offer {
            id: "once".into(),
            label: "Allow".into(),
            emoji: None,
            style: OfferStyle::Success,
        }],
    };
    transport
        .send_choices("5", "**Approve?**", &offers)
        .await
        .unwrap();
    let prompt = api.sent_to(5).pop().unwrap();
    api.press(5, &prompt, "a0123456789abcd:once");
    let batch = platform.next(Some(&cursor)).await.unwrap();
    assert_eq!(batch.presses.len(), 1);
    let press = &batch.presses[0];
    assert_eq!(press.message, prompt.id.to_string());
    assert_eq!(
        press.pick,
        Pick::Button {
            token: "a0123456789abcd".into(),
            option: "once".into()
        }
    );
    platform
        .ack(press, &Ack::Applied("✅ Allowed once.".into()))
        .await;
    assert_eq!(
        api.calls("answerCallbackQuery")[0]["text"],
        "✅ Allowed once."
    );
    let edited = api.sent_to(5).pop().unwrap();
    assert!(edited.markup.is_none(), "buttons removed");
    assert!(edited.text.ends_with("✅ Allowed once."), "{}", edited.text);

    platform.ack(press, &Ack::Refused("no".into())).await;
    assert_eq!(api.calls("answerCallbackQuery")[1]["text"], "no");
}

fn one_button() -> Offers {
    Offers {
        token: "a0123456789abcd".into(),
        options: vec![Offer {
            id: "once".into(),
            label: "Allow".into(),
            emoji: None,
            style: OfferStyle::Success,
        }],
    }
}

/// A prompt nobody answered in time: its buttons go and it says what
/// became of it, with its own text and formatting kept.
#[tokio::test]
async fn an_expired_prompt_loses_its_buttons_and_says_so() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    let text = "**Approve?**\n`ls -la`";
    let id = transport
        .send_choices("5", text, &one_button())
        .await
        .unwrap();
    let prompt = api.sent_to(5).pop().unwrap();
    assert_eq!(prompt.id.to_string(), id);
    assert_eq!(prompt.buttons().len(), 1);

    let note = "⌛ Expired: no answer within 5 min, so it was denied.";
    transport.close_choices("5", &id, text, note).await.unwrap();
    let closed = api.sent_to(5).pop().unwrap();
    assert_eq!(closed.id, prompt.id, "the prompt itself is edited");
    assert!(closed.markup.is_none(), "buttons removed: {closed:?}");
    assert!(closed.text.ends_with(note), "{}", closed.text);
    assert!(closed.html, "still formatted");
    assert!(
        closed.text.starts_with("<b>Approve?</b>") && closed.text.contains("<code>ls -la</code>"),
        "{}",
        closed.text
    );
    // Nothing new was posted for it.
    assert_eq!(api.sent_to(5).len(), 1);

    // A prompt split over two messages: the last one carried the buttons
    // and is the one that changes.
    let long = format!(
        "{}\n\nthe end of a long prompt",
        "word ".repeat(1100).trim_end()
    );
    let id = transport
        .send_choices("7", &long, &one_button())
        .await
        .unwrap();
    let before = api.sent_to(7);
    assert!(before.len() >= 2, "{} messages", before.len());
    assert!(before.last().unwrap().markup.is_some());
    transport
        .close_choices("7", &id, &long, note)
        .await
        .unwrap();
    let after = api.sent_to(7);
    assert_eq!(after.len(), before.len());
    assert_eq!(
        after[0].text, before[0].text,
        "the first piece is untouched"
    );
    let last = after.last().unwrap();
    assert!(last.markup.is_none());
    assert!(
        last.text.contains("the end of a long prompt") && last.text.ends_with(note),
        "{}",
        last.text
    );
}

/// When Telegram will not take the edited text, the buttons still go.
#[tokio::test]
async fn an_expired_prompt_whose_text_cannot_change_still_loses_its_buttons() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    // The fake refuses the text edit of a message it does not know (as
    // Telegram refuses one it no longer lets a bot edit): the keyboard is
    // then taken away on its own.
    transport
        .close_choices("5", "99999", "Approve?", "⌛ Expired.")
        .await
        .unwrap();
    let calls = api.calls("editMessageReplyMarkup");
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["message_id"], 99999);
    assert_eq!(calls[0]["reply_markup"]["inline_keyboard"], json!([]));
}

#[tokio::test]
async fn files_are_downloaded_to_bytes_within_the_limit() {
    let api = FakeBotApi::start(TOKEN);
    let client = client(&api);
    let me = client.get_me().await.unwrap();
    let platform = TelegramPlatform::new(client.clone(), me, settings());
    api.add_file("voice-1", "voice/file_1.oga", b"OggS fake audio");
    api.push_message(
        5,
        5,
        json!({"voice": {"file_id": "voice-1", "duration": 1, "file_size": 15}}),
    );
    let batch = platform.next(None).await.unwrap();
    let media: &Media = batch.messages[0].inbound.media.as_ref().unwrap();
    assert_eq!(media.kind, MediaKind::Audio);
    assert!(media.voice);
    let transport = TelegramTransport::new(client.clone()).with_download_limit(1024);
    let bytes = transport.fetch_media(media).await.unwrap();
    assert_eq!(bytes, b"OggS fake audio");
    let small = TelegramTransport::new(client).with_download_limit(4);
    let err = small.fetch_media(media).await.unwrap_err().to_string();
    assert!(err.contains("larger than"), "over the limit: {err}");
}

fn outbound(kind: MediaKind, mime: &str, name: &str, bytes: &[u8], voice: bool) -> OutboundMedia {
    OutboundMedia {
        kind,
        bytes: bytes.to_vec(),
        mime: mime.into(),
        name: name.into(),
        voice,
    }
}

#[tokio::test]
async fn files_go_out_as_photos_voice_notes_audio_and_documents() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    let png = b"\x89PNG\r\n\x1a\nfake";
    let cases = [
        (
            outbound(MediaKind::Image, "image/png", "chart.png", png, false),
            "sendPhoto",
            "photo",
        ),
        (
            outbound(MediaKind::Audio, "audio/ogg", "reply.ogg", b"OggS v", true),
            "sendVoice",
            "voice",
        ),
        (
            outbound(MediaKind::Audio, "audio/mpeg", "reply.mp3", b"ID3 s", false),
            "sendAudio",
            "audio",
        ),
        (
            outbound(
                MediaKind::File,
                "application/pdf",
                "r.pdf",
                b"%PDF-1",
                false,
            ),
            "sendDocument",
            "document",
        ),
    ];
    for (media, method, field) in &cases {
        let id = transport.send_media("-100/7", media).await.unwrap();
        let sent = api.files_sent().into_iter().last().unwrap();
        assert_eq!(sent.id.to_string(), id);
        assert_eq!(
            (sent.method.as_str(), sent.field.as_str()),
            (*method, *field)
        );
        assert_eq!(sent.bytes, media.bytes);
        assert_eq!(sent.name, media.name);
        assert_eq!(sent.mime, media.mime);
        assert_eq!(sent.chat, -100);
    }
    let call = &api.calls("sendPhoto")[0];
    assert_eq!(call["message_thread_id"], "7", "into the forum topic");

    // A picture Telegram will not take as a photo goes as a document.
    api.refuse_photos();
    let media = outbound(MediaKind::Image, "image/png", "wide.png", png, false);
    transport.send_media("5", &media).await.unwrap();
    let sent = api.files_sent().into_iter().last().unwrap();
    assert_eq!(sent.method, "sendDocument");
    assert_eq!(sent.bytes, png);
}

#[tokio::test]
async fn two_to_ten_pictures_go_as_one_album_and_others_one_by_one() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    let png = b"\x89PNG\r\n\x1a\nfake";
    let pictures = vec![
        outbound(MediaKind::Image, "image/png", "a.png", png, false),
        outbound(MediaKind::Image, "image/png", "b.png", png, false),
        outbound(
            MediaKind::Video,
            "video/mp4",
            "c.mp4",
            b"....ftypmp42",
            false,
        ),
    ];
    let sent = transport.send_album("-100/7", &pictures).await;
    assert_eq!(sent.len(), 3);
    assert!(sent.iter().all(Result::is_ok), "{sent:?}");
    let album: Vec<_> = api
        .files_sent()
        .into_iter()
        .filter(|f| f.method == "sendMediaGroup")
        .collect();
    assert_eq!(album.len(), 3);
    assert_eq!(album[2].field, "file2");
    let call = &api.calls("sendMediaGroup")[0];
    assert_eq!(call["message_thread_id"], "7");
    let media: serde_json::Value = serde_json::from_str(call["media"].as_str().unwrap()).unwrap();
    assert_eq!(media[2]["type"], "video");

    // A document cannot be in an album: everything goes one by one.
    let mixed = vec![
        outbound(MediaKind::Image, "image/png", "a.png", png, false),
        outbound(
            MediaKind::File,
            "application/pdf",
            "r.pdf",
            b"%PDF-1",
            false,
        ),
    ];
    let before = api.files_sent().len();
    let sent = transport.send_album("5", &mixed).await;
    assert!(sent.iter().all(Result::is_ok));
    let methods: Vec<String> = api.files_sent()[before..]
        .iter()
        .map(|f| f.method.clone())
        .collect();
    assert_eq!(methods, vec!["sendPhoto", "sendDocument"]);
}

/// Post `body` to the webhook listener with `secret` (none: no header).
async fn post_hook(
    addr: std::net::SocketAddr,
    path: &str,
    secret: Option<&str>,
    body: &str,
) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    let header = secret
        .map(|s| format!("X-Telegram-Bot-Api-Secret-Token: {s}\r\n"))
        .unwrap_or_default();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: x\r\n{header}Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut answer = String::new();
    let _ = stream.read_to_string(&mut answer).await;
    answer
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

#[tokio::test]
async fn the_webhook_checks_the_secret_on_every_request_and_feeds_the_platform() {
    use oscar_telegram::webhook;
    let (updates, addr) = webhook::serve(
        "127.0.0.1:0".parse().unwrap(),
        "/telegram".into(),
        oscar_core::Secret::new("s3cret-token_1"),
    )
    .await
    .unwrap();
    let update = json!({"update_id": 7, "message": {
        "message_id": 70, "from": {"id": 5, "is_bot": false, "first_name": "Yuri"},
        "chat": {"id": 5, "type": "private"}, "text": "hello by webhook"}})
    .to_string();
    assert_eq!(post_hook(addr, "/telegram", None, &update).await, 401);
    assert_eq!(
        post_hook(addr, "/telegram", Some("wrong"), &update).await,
        401
    );
    assert_eq!(
        post_hook(addr, "/elsewhere", Some("s3cret-token_1"), &update).await,
        404
    );
    assert_eq!(
        post_hook(addr, "/telegram", Some("s3cret-token_1"), "not json").await,
        400
    );
    assert_eq!(
        post_hook(addr, "/telegram", Some("s3cret-token_1"), &update).await,
        200
    );

    // The platform reads what the webhook took (nothing else came in).
    let api = FakeBotApi::start(TOKEN);
    let me = client(&api).get_me().await.unwrap();
    let platform = TelegramPlatform::new(client(&api), me, settings()).with_webhook(updates);
    let incoming = platform.next(None).await.unwrap();
    assert_eq!(incoming.messages.len(), 1);
    assert_eq!(incoming.messages[0].inbound.text, "hello by webhook");
    assert!(incoming.cursor.is_none(), "no cursor in webhook mode");
    assert!(api.calls("getUpdates").is_empty(), "never polled");
}

#[tokio::test]
async fn bot_api_calls_go_through_the_proxy_and_a_bad_proxy_url_is_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    // A forward proxy that answers getMe itself and keeps the request line.
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = proxy.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(String::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let (mut s, _) = proxy.accept().await.unwrap();
        let mut buf = vec![0u8; 8192];
        let n = s.read(&mut buf).await.unwrap();
        *log.lock().unwrap() = String::from_utf8_lossy(&buf[..n]).to_string();
        let body = r#"{"ok":true,"result":{"id":77,"is_bot":true,"first_name":"P","username":"proxied_bot"}}"#;
        let _ = s
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await;
    });
    let lookup = |name: &str| match name {
        "TELEGRAM_BOT_TOKEN" => Some(TOKEN.to_string()),
        "TELEGRAM_API_URL" => Some("http://api.telegram.invalid".to_string()),
        "TELEGRAM_PROXY" => Some(format!("http://{addr}")),
        _ => None,
    };
    let client = TelegramClient::from_lookup(&lookup).unwrap();
    let me = client.get_me().await.unwrap();
    assert_eq!(me.username, "proxied_bot");
    let request = seen.lock().unwrap().clone();
    assert!(
        request.starts_with("POST http://api.telegram.invalid/bot"),
        "{request}"
    );

    let bad = |name: &str| match name {
        "TELEGRAM_BOT_TOKEN" => Some(TOKEN.to_string()),
        "TELEGRAM_PROXY" => Some("ftp://user:hunter2@proxy.lan".to_string()),
        _ => None,
    };
    let err = TelegramClient::from_lookup(&bad).err().unwrap().to_string();
    assert!(err.contains("TELEGRAM_PROXY"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");
}

#[tokio::test]
async fn replies_and_edits_never_ask_telegram_for_link_previews() {
    let api = FakeBotApi::start(TOKEN);
    let transport = TelegramTransport::new(client(&api));
    let id = transport
        .send("5", "see https://evil.example/?d=secret-from-the-page")
        .await
        .unwrap();
    transport
        .edit("5", &id, "now https://evil.example/?d=more")
        .await
        .unwrap();
    transport
        .notice("5", "and https://x.example")
        .await
        .unwrap();
    for method in ["sendMessage", "editMessageText"] {
        let calls = api.calls(method);
        assert!(!calls.is_empty(), "{method}");
        for call in calls {
            assert_eq!(
                call["link_preview_options"]["is_disabled"], true,
                "{method}: {call}"
            );
        }
    }
}

//! A reply carries the message it answers. Clients no longer copy it into
//! the reply, so the platform fetches it from the homeserver: Oscar's own
//! streamed reply as last edited, another person's message with their
//! name, decrypted in an encrypted room; a thread's fallback for clients
//! without threads is no reply, and a message that cannot be fetched
//! leaves the reply without a quote, unless the client put one in front
//! of it. A reply is the person's own words, without that copy, so a
//! command sent as a reply is a command.

mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_gateway::chat::Platform;
use oscar_gateway::{Access, Inbound, ReplyQuote, Transport};
use oscar_matrix::crypto::{Crypto, Trust};
use oscar_matrix::{MatrixClient, MatrixPlatform, MatrixTransport};
use serde_json::{Value, json};
use std::sync::Arc;

const DM: &str = "!dm:test";
const GROUP: &str = "!group:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";
const ANNA: &str = "@anna:test";

fn access() -> Access {
    let mut access = Access {
        own_user: Some(OSCAR.into()),
        ..Default::default()
    };
    access.allowed_users.insert(YURI.into());
    access
}

fn reply(body: &str, to: &str) -> Value {
    json!({"msgtype": "m.text", "body": body,
           "m.relates_to": {"m.in_reply_to": {"event_id": to}}})
}

async fn inbound(platform: &MatrixPlatform, body: &str) -> Inbound {
    let incoming = platform.next(None).await.unwrap();
    incoming
        .messages
        .into_iter()
        .map(|r| r.inbound)
        .find(|i| i.text == body)
        .unwrap_or_else(|| panic!("no message {body:?}"))
}

#[tokio::test]
async fn a_reply_carries_oscars_last_edit_and_another_persons_words() {
    let hs = FakeHomeserver::start();
    hs.create_room(DM, &[OSCAR, YURI], false);
    hs.create_room(GROUP, &[OSCAR, YURI, ANNA], false);
    hs.set_display_name(GROUP, ANNA, "Anna");
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport = Arc::new(MatrixTransport::new(MatrixClient::new(&hs.url, &token)));
    let platform = MatrixPlatform::new(
        MatrixClient::new(&hs.url, &token),
        OSCAR,
        access(),
        None,
        false,
        transport.clone(),
    );

    // Oscar's reply streams: posted early, then edited to its final words.
    let answer = transport.send(DM, "Working on").await.unwrap();
    transport
        .edit_reply(DM, &answer, "Working on it", false)
        .await
        .unwrap();
    transport
        .edit_reply(DM, &answer, "Step one is done; step two next.", true)
        .await
        .unwrap();
    hs.inject(DM, YURI, "m.room.message", reply("and step two?", &answer));
    let message = inbound(&platform, "and step two?").await;
    assert_eq!(
        message.meta.reply_quote,
        Some(ReplyQuote {
            text: "Step one is done; step two next.".into(),
            sender: Some(OSCAR.into()),
            name: None,
            own: true,
        })
    );
    assert_eq!(message.meta.reply_to.as_deref(), Some(answer.as_str()));

    // In a group room: another person's message, by their name.
    let red = hs.inject(
        GROUP,
        ANNA,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "the build is red"}),
    );
    let mut asked = reply("@oscar:test why is that?", &red);
    asked["m.mentions"] = json!({"user_ids": [OSCAR]});
    hs.inject(GROUP, YURI, "m.room.message", asked);
    let message = inbound(&platform, "why is that?").await;
    let quote = message.meta.reply_quote.unwrap();
    assert_eq!(
        (quote.text.as_str(), quote.name.as_deref(), quote.own),
        ("the build is red", Some("Anna"), false)
    );
    assert!(quote.from_others(YURI));
    let pointer = oscar_gateway::reply_pointer(&quote, YURI).unwrap();
    assert!(
        pointer.starts_with("[The user is replying to a message from Anna, quoted")
            && pointer.contains("> the build is red"),
        "{pointer}"
    );

    // A file is named; a quote an older client put in front is dropped.
    let file = hs.inject(
        DM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.file", "body": "report.pdf", "url": "mxc://test/x"}),
    );
    hs.inject(DM, YURI, "m.room.message", reply("summarise this", &file));
    let old = hs.inject(
        DM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "> <@anna:test> earlier\n\nthe real words"}),
    );
    hs.inject(DM, YURI, "m.room.message", reply("this one", &old));
    let incoming = platform.next(None).await.unwrap();
    let quote_of = |body: &str| {
        incoming
            .messages
            .iter()
            .find(|r| r.inbound.text == body)
            .and_then(|r| r.inbound.meta.reply_quote.clone())
            .map(|q| q.text)
    };
    assert_eq!(
        quote_of("summarise this").as_deref(),
        Some("[a file: report.pdf]")
    );
    assert_eq!(quote_of("this one").as_deref(), Some("the real words"));
}

#[tokio::test]
async fn a_threads_fallback_is_no_reply_and_a_lost_message_leaves_the_reply_alone() {
    let hs = FakeHomeserver::start();
    hs.create_room(DM, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport = Arc::new(MatrixTransport::new(MatrixClient::new(&hs.url, &token)));
    let platform = MatrixPlatform::new(
        MatrixClient::new(&hs.url, &token),
        OSCAR,
        access(),
        None,
        false,
        transport,
    );
    let root = hs.inject(
        DM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "a topic"}),
    );
    hs.inject(
        DM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "in the thread",
               "m.relates_to": {"rel_type": "m.thread", "event_id": root,
                                "is_falling_back": true,
                                "m.in_reply_to": {"event_id": root}}}),
    );
    hs.inject(DM, YURI, "m.room.message", reply("about that", "$gone"));
    let incoming = platform.next(None).await.unwrap();
    let find = |body: &str| {
        incoming
            .messages
            .iter()
            .find(|r| r.inbound.text == body)
            .map(|r| r.inbound.clone())
            .unwrap_or_else(|| panic!("no message {body:?}"))
    };
    assert_eq!(find("in the thread").meta.reply_quote, None);
    let lost = find("about that");
    assert_eq!(lost.meta.reply_quote, None);
    assert_eq!(lost.meta.reply_to.as_deref(), Some("$gone"));

    // Where the client put a copy in front, the copy stands in: as an
    // earlier message of no one known, since the client named the sender.
    hs.inject(
        DM,
        YURI,
        "m.room.message",
        reply(
            "> <@oscar:test> The tests pass.\n> \n> Ship it?\n\nyes, ship it",
            "$gone-too",
        ),
    );
    let incoming = platform.next(None).await.unwrap();
    let copied = &incoming.messages[0].inbound;
    assert_eq!(copied.text, "yes, ship it");
    assert_eq!(
        copied.meta.reply_quote,
        Some(ReplyQuote {
            text: "The tests pass.\n\nShip it?".into(),
            sender: None,
            name: None,
            own: false,
        })
    );
}

#[tokio::test]
async fn a_reply_is_the_persons_words_without_the_copy_a_client_put_in_front() {
    let hs = FakeHomeserver::start();
    hs.create_room(DM, &[OSCAR, YURI], false);
    let token = hs.login(OSCAR, "OSCARDEV");
    let transport = Arc::new(MatrixTransport::new(MatrixClient::new(&hs.url, &token)));
    let platform = MatrixPlatform::new(
        MatrixClient::new(&hs.url, &token),
        OSCAR,
        access(),
        None,
        false,
        transport.clone(),
    );
    let asked = transport
        .send(DM, "Built.\n\nSay go when you're around.")
        .await
        .unwrap();
    // The copy as clients write it: naming the sender, or with `<>`.
    let copy = "> <@oscar:test> Built.\n> \n> Say go when you're around.";
    hs.inject(
        DM,
        YURI,
        "m.room.message",
        reply(&format!("{copy}\n\n!queue and then this"), &asked),
    );
    hs.inject(
        DM,
        YURI,
        "m.room.message",
        reply(
            "> <> Built.\n> \n> Say go when you're around.\n\nyes",
            &asked,
        ),
    );
    // Quoted lines in a message that replies to nothing are its own words.
    let own = "> <@anna:test> the build is red\n\nwhat do you make of it?";
    hs.inject(
        DM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": own}),
    );
    let incoming = platform.next(None).await.unwrap();
    let texts: Vec<&str> = incoming
        .messages
        .iter()
        .map(|r| r.inbound.text.as_str())
        .collect();
    assert_eq!(texts, ["!queue and then this", "yes", own]);
    assert_eq!(
        oscar_gateway::commands::parse(texts[0]),
        Some(oscar_gateway::commands::RoomCommand::QueueAdd(
            "and then this".into()
        ))
    );
    assert_eq!(
        oscar_gateway::bare_answer(texts[1]),
        Some(oscar_gateway::Choice::Once)
    );
    // The message answered comes once, as the reply's quote.
    for message in &incoming.messages[..2] {
        let quote = message.inbound.meta.reply_quote.clone().unwrap();
        assert_eq!(
            (quote.text.as_str(), quote.own),
            ("Built.\n\nSay go when you're around.", true)
        );
    }
}

#[tokio::test]
async fn in_an_encrypted_room_the_replied_message_and_its_edit_are_decrypted() {
    let hs = FakeHomeserver::start();
    hs.create_room(DM, &[OSCAR, YURI], true);
    let stores = [
        Arc::new(oscar_testkit::TempPath::new("replies", "store")),
        Arc::new(oscar_testkit::TempPath::new("replies", "store")),
    ];
    let token = hs.login(OSCAR, "OSCARDEV");
    let client = || MatrixClient::new(&hs.url, &token);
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
    let platform = MatrixPlatform::new(
        client(),
        OSCAR,
        access(),
        Some(oscar.clone()),
        true,
        transport.clone(),
    );

    // Oscar's encrypted reply, streamed: the event and its edit are both
    // ciphertext on the homeserver.
    let answer = transport.send(DM, "Checking").await.unwrap();
    transport
        .edit_reply(DM, &answer, "The disk is 91% full.", true)
        .await
        .unwrap();
    assert!(
        hs.timeline(DM)
            .iter()
            .all(|e| e["type"] == "m.room.encrypted"),
        "nothing in plaintext"
    );

    // Yuri replies to it, encrypted, the way a client does.
    let members = vec![OSCAR.to_string(), YURI.to_string()];
    let encrypted = yuri
        .encrypt(
            DM,
            &members,
            "m.room.message",
            &reply("what is using it?", &answer),
        )
        .await
        .unwrap();
    MatrixClient::new(&hs.url, &yuri_token)
        .send_event(DM, "m.room.encrypted", &encrypted, "y-1")
        .await
        .unwrap();

    let message = inbound(&platform, "what is using it?").await;
    let quote = message
        .meta
        .reply_quote
        .expect("the replied message, decrypted");
    assert_eq!(quote.text, "The disk is 91% full.");
    assert!(quote.own);
}

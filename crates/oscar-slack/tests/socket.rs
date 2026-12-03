//! The Slack adapter against the fake Slack: Socket Mode (acknowledged
//! envelopes, reconnects), the Web API (posts, threads, rate limits,
//! files) and button presses.

mod fake_slack;

use fake_slack::{BOT_USER, FakeSlack};
use oscar_gateway::chat::{Ack, Incoming, Platform};
use oscar_gateway::{Media, MediaKind, OutboundMedia, Transport};
use oscar_slack::{SlackApi, SlackPlatform, SlackSettings, SlackTransport};
use std::sync::Arc;
use std::time::Duration;

// Fake tokens, split so code scanners don't take the fake for a real token.
const BOT: &str = concat!("xox", "b-1111-2222-faketokenfaketoken");
const APP: &str = concat!("xap", "p-1-A111-3333-fakeappfakeapp");

fn api(fake: &FakeSlack) -> Arc<SlackApi> {
    Arc::new(SlackApi::new(&fake.api, BOT).with_app_token(APP))
}

async fn batch(platform: &SlackPlatform) -> Incoming {
    tokio::time::timeout(Duration::from_secs(10), platform.next(None))
        .await
        .expect("a batch in time")
        .expect("no error")
}

/// Batches until one has a message or a press.
async fn something(platform: &SlackPlatform) -> Incoming {
    loop {
        let b = batch(platform).await;
        if !b.messages.is_empty() || !b.presses.is_empty() {
            return b;
        }
    }
}

async fn wait_for(what: &str, done: impl Fn() -> bool) {
    for _ in 0..300 {
        if done() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("no {what}");
}

async fn connected(fake: &FakeSlack, platform: &SlackPlatform, n: usize) {
    // The Ready event comes as a batch of its own.
    while fake.connections() < n {
        let _ = tokio::time::timeout(Duration::from_millis(200), platform.next(None)).await;
    }
}

#[tokio::test]
async fn envelopes_are_acknowledged_and_mentions_taken_once() {
    let fake = FakeSlack::start(BOT, APP);
    let api = api(&fake);
    let me = api.auth_test().await.unwrap();
    assert_eq!(me.user_id, BOT_USER);
    let platform = SlackPlatform::connect(api.clone(), me, SlackSettings::default());
    connected(&fake, &platform, 1).await;

    fake.message("D1", "U5", "hello", None);
    let b = something(&platform).await;
    assert_eq!(b.messages.len(), 1);
    assert!(b.messages[0].direct);
    assert_eq!(b.messages[0].inbound.text, "hello");
    assert_eq!(
        b.messages[0].inbound.meta.sender_name.as_deref(),
        Some("name-U5")
    );

    // A mention arrives as a message and as app_mention: one turn.
    let ts = fake.message("C1", "U5", &format!("<@{BOT_USER}> hi"), None);
    let mut got = something(&platform).await.messages;
    if let Ok(Ok(more)) =
        tokio::time::timeout(Duration::from_millis(500), platform.next(None)).await
    {
        got.extend(more.messages);
    }
    assert_eq!(got.len(), 1, "{got:?}");
    // It is answered in a thread under it.
    assert_eq!(got[0].inbound.room, format!("C1/{ts}"));
    wait_for("every envelope acknowledged", || fake.unacked().is_empty()).await;
}

#[tokio::test]
async fn a_disconnect_is_followed_by_a_new_connection() {
    let fake = FakeSlack::start(BOT, APP);
    let api = api(&fake);
    let me = api.auth_test().await.unwrap();
    let platform = SlackPlatform::connect(api, me, SlackSettings::default());
    connected(&fake, &platform, 1).await;
    fake.disconnect("refresh_requested");
    connected(&fake, &platform, 2).await;
    fake.message("D1", "U5", "still there?", None);
    let b = something(&platform).await;
    assert_eq!(b.messages[0].inbound.text, "still there?");
}

#[tokio::test]
async fn a_bot_token_in_place_of_the_app_token_is_fatal() {
    let fake = FakeSlack::start(BOT, APP);
    let api = Arc::new(SlackApi::new(&fake.api, BOT).with_app_token(BOT));
    let me = api.auth_test().await.unwrap();
    let platform = SlackPlatform::connect(api, me, SlackSettings::default());
    let err = tokio::time::timeout(Duration::from_secs(10), platform.next(None))
        .await
        .unwrap()
        .unwrap_err();
    let text = err.to_string();
    assert!(
        text.contains("xapp-") && text.contains("connections:write"),
        "{text}"
    );
    assert!(!text.contains("faketoken"), "{text}");
}

#[tokio::test]
async fn replies_go_to_the_thread_unfurl_nothing_and_wait_out_rate_limits() {
    let fake = FakeSlack::start(BOT, APP);
    let transport = SlackTransport::new(api(&fake));
    fake.rate_limit_next(1);
    let id = transport
        .send("C1/1700.000100", "**done**: see [it](https://x.example)")
        .await
        .unwrap();
    let posted = fake.posted();
    assert_eq!(posted.len(), 1);
    let p = &posted[0];
    assert_eq!(p.ts, id);
    assert_eq!(p.channel, "C1");
    assert_eq!(p.thread_ts.as_deref(), Some("1700.000100"));
    assert_eq!(p.text, "*done*: see <https://x.example|it>");
    assert_eq!(p.body["unfurl_links"], false);
    assert_eq!(p.body["unfurl_media"], false);

    transport
        .edit("C1/1700.000100", &id, "edited")
        .await
        .unwrap();
    assert_eq!(fake.posted()[0].edits, vec!["edited"]);

    // A long reply is split.
    let long = format!("{}\n\n{}", "a".repeat(3000), "b".repeat(3000));
    transport.send("D1", &long).await.unwrap();
    assert_eq!(fake.posted_in("D1", None).len(), 2);

    // The marks are reactions by name.
    transport.mark_working("C1", "C1/1700.5").await.unwrap();
    transport
        .mark_done("C1", "C1/1700.5", oscar_gateway::TurnOutcome::Done)
        .await
        .unwrap();
    let names: Vec<(String, bool)> = fake
        .reactions()
        .into_iter()
        .map(|(c, ts, n, add)| {
            assert_eq!((c.as_str(), ts.as_str()), ("C1", "1700.5"));
            (n, add)
        })
        .collect();
    assert_eq!(
        names,
        vec![
            ("eyes".to_string(), true),
            ("eyes".to_string(), false),
            ("white_check_mark".to_string(), true)
        ]
    );
}

#[tokio::test]
async fn files_go_up_without_the_token_and_come_down_with_it() {
    let fake = FakeSlack::start(BOT, APP);
    let transport = SlackTransport::new(api(&fake));
    let out = OutboundMedia {
        kind: MediaKind::File,
        bytes: b"report".to_vec(),
        mime: "text/plain".into(),
        name: "report.txt".into(),
        voice: false,
    };
    let id = transport.send_media("C1/1700.1", &out).await.unwrap();
    let uploads = fake.uploads();
    let (name, bytes, auth) = uploads.get(&id).unwrap();
    assert_eq!(name, "report.txt");
    assert_eq!(bytes, b"report");
    assert_eq!(auth, &None, "the upload URL gets no token");
    assert_eq!(
        fake.shared(),
        vec![(id, "C1".to_string(), Some("1700.1".to_string()))]
    );

    let url = fake.add_file("T1-F9/download/a.txt", b"hello file");
    let media = Media {
        kind: MediaKind::File,
        url,
        mime: Some("text/plain".into()),
        name: Some("a.txt".into()),
        size: Some(10),
        duration_ms: None,
        voice: false,
        encryption: None,
    };
    assert_eq!(transport.fetch_media(&media).await.unwrap(), b"hello file");
    let downloads = fake.downloads();
    assert_eq!(downloads[0].1.as_deref(), Some(&*format!("Bearer {BOT}")));
    // Elsewhere: refused before any request, so the token goes nowhere.
    let elsewhere = Media {
        url: "https://evil.example/a.txt".into(),
        ..media
    };
    assert!(transport.fetch_media(&elsewhere).await.is_err());
    assert_eq!(fake.downloads().len(), 1);
}

#[tokio::test]
async fn presses_are_answered_on_the_message_or_to_the_presser() {
    let fake = FakeSlack::start(BOT, APP);
    let api = api(&fake);
    let me = api.auth_test().await.unwrap();
    let transport = SlackTransport::new(api.clone());
    let platform = SlackPlatform::connect(api, me, SlackSettings::default());
    connected(&fake, &platform, 1).await;
    let offers = oscar_gateway::chat::Offers {
        token: "a1b2".into(),
        options: vec![oscar_gateway::chat::Offer {
            id: "once".into(),
            label: "✅ Allow once".into(),
            emoji: None,
            style: oscar_gateway::chat::OfferStyle::Success,
        }],
    };
    let ts = transport
        .send_choices("D1", "Approval needed for `ls`", &offers)
        .await
        .unwrap();
    let prompt = fake.posted().into_iter().find(|p| p.ts == ts).unwrap();
    assert_eq!(
        prompt.buttons(),
        vec![("✅ Allow once".into(), "a1b2:once".into())]
    );

    fake.press("U6", &prompt, "a1b2:once");
    let press = something(&platform).await.presses.remove(0);
    assert_eq!(press.room, "D1");
    assert_eq!(press.message, ts);
    platform
        .ack(
            &press,
            &Ack::Refused("You are not on this bot's list.".into()),
        )
        .await;
    let ephemeral = fake.ephemeral();
    assert_eq!(ephemeral[0]["user"], "U6");
    assert_eq!(ephemeral[0]["channel"], "D1");

    platform
        .ack(&press, &Ack::Applied("✅ Allowed once.".into()))
        .await;
    let decided = fake.posted().into_iter().find(|p| p.ts == ts).unwrap();
    assert!(decided.buttons().is_empty(), "buttons removed");
    assert!(
        decided.text.ends_with("✅ Allowed once."),
        "{}",
        decided.text
    );
}

/// The text Slack shows for posted mrkdwn: the escapes undone.
fn shown(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

#[tokio::test]
async fn escapes_never_cut_a_reply_short() {
    let fake = FakeSlack::start(BOT, APP);
    let transport = SlackTransport::new(api(&fake));
    // About one piece of Markdown that grows four- or fivefold when escaped,
    // in and out of a code block, numbered so a lost line shows.
    let mut text = String::new();
    for i in 0..60 {
        text.push_str(&format!("{i:03} a<b && c>d <<>> &&&\n"));
    }
    text.push_str("```\n");
    for i in 60..120 {
        text.push_str(&format!("{i:03} if a<b && c>d {{ x <<= 1 }} &&\n"));
    }
    text.push_str("```\nthe end");
    assert!(text.chars().count() < 3900, "one piece before escaping");
    transport.send("D1", &text).await.unwrap();
    let posted = fake.posted_in("D1", None);
    assert!(
        posted.len() > 1,
        "split on the escaped length: {}",
        posted.len()
    );
    let mut joined = String::new();
    for p in &posted {
        assert!(p.text.chars().count() <= 3900, "{}", p.text.chars().count());
        assert!(!p.text.contains('…'), "nothing cut off");
        assert_eq!(p.text.matches("```").count() % 2, 0, "fences balanced");
        joined.push_str(&shown(&p.text));
        joined.push('\n');
    }
    for i in 0..60 {
        assert!(
            joined.contains(&format!("{i:03} a<b && c>d <<>> &&&")),
            "line {i}"
        );
    }
    for i in 60..120 {
        assert!(
            joined.contains(&format!("{i:03} if a<b && c>d {{ x <<= 1 }} &&")),
            "line {i}"
        );
    }
    assert!(joined.contains("the end"));

    // A prompt with buttons: every piece fits a section (3,000), and the
    // last one carries the buttons.
    let offers = oscar_gateway::chat::Offers {
        token: "t1".into(),
        options: vec![oscar_gateway::chat::Offer {
            id: "once".into(),
            label: "Allow once".into(),
            emoji: None,
            style: oscar_gateway::chat::OfferStyle::Primary,
        }],
    };
    let before = fake.posted_in("D2", None).len();
    transport.send_choices("D2", &text, &offers).await.unwrap();
    let prompt = fake.posted_in("D2", None);
    let new = &prompt[before..];
    for p in new {
        assert!(p.text.chars().count() <= 3000);
    }
    let last = new.last().unwrap();
    assert!(!last.buttons().is_empty());
    let section = last.blocks[0]["text"]["text"].as_str().unwrap();
    assert!(section.chars().count() <= 3000 && section.ends_with("the end"));
}

#[tokio::test]
async fn names_come_from_users_info_once_and_never_hold_a_message_up() {
    let fake = FakeSlack::start(BOT, APP);
    let api = api(&fake);
    let me = api.auth_test().await.unwrap();
    let platform = SlackPlatform::connect(api, me, SlackSettings::default());
    connected(&fake, &platform, 1).await;
    fake.message("D1", "U5", "one", None);
    fake.message("D1", "U5", "two", None);
    let mut got = Vec::new();
    while got.len() < 2 {
        got.extend(something(&platform).await.messages);
    }
    assert!(
        got.iter()
            .all(|m| m.inbound.meta.sender_name.as_deref() == Some("name-U5"))
    );
    assert_eq!(fake.lookups(), vec!["U5"], "looked up once");
    // A profile in the event wins, without a lookup.
    fake.message_with(
        "D1",
        "U7",
        "three",
        None,
        serde_json::json!({"user_profile": {"display_name": "Seven"}}),
    );
    let m = something(&platform).await.messages.remove(0);
    assert_eq!(m.inbound.meta.sender_name.as_deref(), Some("Seven"));
    // Unknown: the member id alone, and not asked again soon.
    fake.message("D1", "UX9", "four", None);
    fake.message("D1", "UX9", "five", None);
    let mut got = Vec::new();
    while got.len() < 2 {
        got.extend(something(&platform).await.messages);
    }
    assert!(got.iter().all(|m| m.inbound.meta.sender_name.is_none()));
    assert_eq!(fake.lookups(), vec!["U5", "UX9"]);
}

#[tokio::test]
async fn a_disconnect_warning_opens_the_next_connection_before_closing() {
    let fake = FakeSlack::start(BOT, APP);
    let api = api(&fake);
    let me = api.auth_test().await.unwrap();
    let platform = SlackPlatform::connect(api, me, SlackSettings::default());
    connected(&fake, &platform, 1).await;
    fake.warn_disconnect("refresh_requested");
    // Sent at once: on the old connection (or the new one), taken once.
    fake.message("D1", "U5", "during the switch", None);
    let b = something(&platform).await;
    assert_eq!(b.messages.len(), 1);
    assert_eq!(b.messages[0].inbound.text, "during the switch");
    wait_for("the new connection", || fake.connections() >= 2).await;
    wait_for("the old one closed by Oscar", || {
        fake.closed_by_client() >= 1
    })
    .await;
    wait_for("every envelope acknowledged", || fake.unacked().is_empty()).await;
    fake.message("D1", "U5", "after", None);
    let b = something(&platform).await;
    assert_eq!(b.messages[0].inbound.text, "after");
}

#[tokio::test]
async fn an_html_attachment_is_a_file_not_the_sign_in_page() {
    let fake = FakeSlack::start(BOT, APP);
    let transport = SlackTransport::new(api(&fake));
    let url = fake.add_file("T1-F3/download/page.html", b"<html>my page</html>");
    let media = Media {
        kind: MediaKind::File,
        url,
        mime: Some("text/html".into()),
        name: Some("page.html".into()),
        size: Some(20),
        duration_ms: None,
        voice: false,
        encryption: None,
    };
    assert_eq!(
        transport.fetch_media(&media).await.unwrap(),
        b"<html>my page</html>"
    );
    // A file that is not HTML, answered with a page: Slack's sign-in.
    let refused = SlackTransport::new(Arc::new(
        SlackApi::new(&fake.api, concat!("xox", "b-9999-9999-otherbotother")).with_app_token(APP),
    ));
    let other = Media {
        mime: Some("text/plain".into()),
        name: Some("notes.txt".into()),
        ..media
    };
    let err = refused.fetch_media(&other).await.unwrap_err().to_string();
    assert!(err.contains("files:read"), "{err}");
}

#[tokio::test]
async fn names_follow_who_may_talk_as_it_changes() {
    let fake = FakeSlack::start(BOT, APP);
    let api = api(&fake);
    let me = api.auth_test().await.unwrap();
    let allowed: Arc<std::sync::Mutex<std::collections::HashSet<String>>> = Arc::default();
    let check = allowed.clone();
    let platform = SlackPlatform::connect(api, me, SlackSettings::default()).with_named_users(
        Arc::new(move |user: &str| check.lock().unwrap().contains(user)),
    );
    connected(&fake, &platform, 1).await;
    // A stranger: no lookup.
    assert_eq!(name_from(&fake, &platform, "hello?").await, None);
    assert!(fake.lookups().is_empty());
    // Approved (by pairing, say) while running: named from the next message.
    allowed.lock().unwrap().insert("U8".into());
    assert_eq!(
        name_from(&fake, &platform, "approved now").await.as_deref(),
        Some("name-U8")
    );
    assert_eq!(fake.lookups(), vec!["U8"]);
    // Revoked: not named any more, and no lookup.
    allowed.lock().unwrap().clear();
    assert_eq!(name_from(&fake, &platform, "revoked").await, None);
    assert_eq!(fake.lookups(), vec!["U8"]);
}

/// The name a direct message from U8 arrives with.
async fn name_from(fake: &FakeSlack, platform: &SlackPlatform, text: &str) -> Option<String> {
    fake.message("D1", "U8", text, None);
    something(platform)
        .await
        .messages
        .remove(0)
        .inbound
        .meta
        .sender_name
}

#[tokio::test]
async fn a_prompt_nobody_answered_loses_its_buttons_and_says_so() {
    let fake = FakeSlack::start(BOT, APP);
    let transport = SlackTransport::new(api(&fake));
    let offers = oscar_gateway::chat::Offers {
        token: "a9".into(),
        options: vec![oscar_gateway::chat::Offer {
            id: "once".into(),
            label: "✅ Allow once".into(),
            emoji: None,
            style: oscar_gateway::chat::OfferStyle::Success,
        }],
    };
    let note = "⌛ Expired: no answer within 5 min, so it was denied.";
    let text = "Approval needed for `ls`";
    let id = transport
        .send_choices("C1/1700.1", text, &offers)
        .await
        .unwrap();
    transport
        .close_choices("C1/1700.1", &id, text, note)
        .await
        .unwrap();
    let posted = fake.posted();
    assert_eq!(posted.len(), 1, "nothing new is posted");
    let closed = &posted[0];
    assert_eq!(closed.ts, id, "the prompt itself is edited");
    assert!(closed.buttons().is_empty(), "buttons removed");
    assert_eq!(closed.text, format!("Approval needed for `ls`\n\n{note}"));
    assert_eq!(closed.blocks[1]["text"]["text"], note);

    // A prompt split over several messages: the last one carried the
    // buttons and is the one that changes; the note is never cut off.
    let long = format!(
        "{}\n\nthe end of a long prompt",
        "word ".repeat(1200).trim_end()
    );
    let id = transport.send_choices("D2", &long, &offers).await.unwrap();
    let before = fake.posted_in("D2", None);
    assert!(before.len() >= 2, "{} messages", before.len());
    transport
        .close_choices("D2", &id, &long, note)
        .await
        .unwrap();
    let after = fake.posted_in("D2", None);
    assert_eq!(after.len(), before.len());
    assert_eq!(after[0].text, before[0].text);
    let last = after.last().unwrap();
    assert_eq!(last.ts, id);
    assert!(last.buttons().is_empty());
    assert!(
        last.text.contains("the end of a long prompt") && last.text.ends_with(note),
        "{}",
        last.text
    );
    // A prompt that is gone: an error, not a panic.
    assert!(
        transport
            .close_choices("D2", "1.999", "x", note)
            .await
            .is_err()
    );
}

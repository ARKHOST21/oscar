use oscar_gateway::Transport;
use oscar_matrix::{MatrixClient, MatrixTransport};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug)]
struct Recorded {
    method: String,
    path: String,
    body: String,
}

fn mock() -> (String, Arc<Mutex<Vec<Recorded>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let log = recorded.clone();

    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = find(&buf, b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            let header_end = find(&buf, b"\r\n\r\n").map(|p| p + 4).unwrap_or(0);
            let head = String::from_utf8_lossy(&buf[..header_end.min(buf.len())]).to_string();
            let mut lines = head.lines();
            let request_line = lines.next().unwrap_or("").to_string();
            let mut parts = request_line.split_whitespace();
            let method = parts.next().unwrap_or("").to_string();
            let path = parts.next().unwrap_or("").to_string();
            let body = String::from_utf8_lossy(&buf[header_end..]).to_string();
            log.lock().unwrap().push(Recorded {
                method: method.clone(),
                path: path.clone(),
                body,
            });

            let (status, payload) = if path.contains("/account/whoami") {
                ("200 OK", r#"{"user_id":"@oscar:test"}"#.to_string())
            } else if path.contains("/sync") {
                ("200 OK", sync_payload())
            } else if path.contains("m.room.encryption") && path.contains("enc%3A") {
                ("200 OK", "{}".to_string())
            } else if path.contains("m.room.encryption") {
                ("404 Not Found", r#"{"errcode":"M_NOT_FOUND"}"#.to_string())
            } else if method == "PUT" && path.contains("/send/m.reaction/") {
                ("200 OK", r#"{"event_id":"$reaction:test"}"#.to_string())
            } else if method == "PUT" && path.contains("/send/") {
                ("200 OK", r#"{"event_id":"$sent:test"}"#.to_string())
            } else {
                ("404 Not Found", "{}".to_string())
            };

            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
    });
    (addr, recorded)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn sync_payload() -> String {
    serde_json::json!({
        "next_batch": "s2",
        "rooms": {
            "join": {
                "!dm:test": {
                    "timeline": {"events": [
                        {"type": "m.room.message", "sender": "@alice:test", "event_id": "$msg1",
                         "content": {"msgtype": "m.text", "body": "who owns billing?",
                                     "m.relates_to": {"rel_type": "m.thread", "event_id": "$root"}}},
                        {"type": "m.reaction", "sender": "@alice:test",
                         "content": {"m.relates_to": {"rel_type": "m.annotation",
                                     "event_id": "$msg1", "key": "✅"}}}
                    ]}
                },
                "!enc:test": {
                    "state": {"events": [{"type": "m.room.encryption", "content": {}}]},
                    "timeline": {"events": []}
                }
            },
            "invite": {"!invite:test": {}}
        }
    })
    .to_string()
}

#[tokio::test]
async fn whoami_sync_and_invites() {
    let (url, _log) = mock();
    let client = MatrixClient::new(&url, "token");
    assert_eq!(client.whoami().await.unwrap(), "@oscar:test");

    let batch = client.sync(None).await.unwrap();
    assert_eq!(batch.next_batch.as_deref(), Some("s2"));
    assert_eq!(batch.messages.len(), 1);
    assert_eq!(batch.messages[0].sender, "@alice:test");
    assert_eq!(batch.messages[0].room, "!dm:test");
    assert!(batch.messages[0].thread.is_some());
    assert!(batch.encrypted_rooms.contains("!enc:test"));
    assert_eq!(batch.invites, vec!["!invite:test".to_string()]);
    assert_eq!(batch.reactions.len(), 1);
    assert_eq!(batch.reactions[0].target, "$msg1");
    assert_eq!(batch.reactions[0].decision(), Some(true));
}

#[tokio::test]
async fn sends_to_a_plain_room() {
    let (url, log) = mock();
    let transport = MatrixTransport::new(MatrixClient::new(&url, "token"));
    let event = transport
        .send_keyed("!dm:test", "hello", "evt-1:0")
        .await
        .unwrap();
    assert_eq!(event, "$sent:test");
    // A retry of the same ledger key must reuse the transaction id.
    let _ = transport
        .send_keyed("!dm:test", "hello", "evt-1:0")
        .await
        .unwrap();

    let puts: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "PUT")
        .cloned()
        .collect();
    assert_eq!(puts.len(), 2, "both attempts reach the server in this test");
    assert_eq!(
        puts[0].path, puts[1].path,
        "txn id changed between attempts"
    );
    assert!(
        puts[0]
            .path
            .contains("/rooms/%21dm%3Atest/send/m.room.message/")
    );
    assert!(puts[0].body.contains("hello"));
}

#[tokio::test]
async fn refuses_to_speak_plaintext_in_an_encrypted_room() {
    let (url, log) = mock();
    let transport = MatrixTransport::new(MatrixClient::new(&url, "token"));
    transport.mark_encrypted("!enc:test");

    let err = transport.send("!enc:test", "secret").await.unwrap_err();
    assert!(format!("{err}").contains("encrypted"), "{err}");

    let puts = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "PUT")
        .count();
    assert_eq!(puts, 0, "a message was posted into an encrypted room");
}

#[tokio::test]
async fn detects_encryption_from_state_before_sending() {
    let (url, log) = mock();
    let transport = MatrixTransport::new(MatrixClient::new(&url, "token"));
    let err = transport.send("!enc:test", "x").await.unwrap_err();
    assert!(format!("{err}").contains("encrypted"), "{err}");
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.method == "PUT")
            .count(),
        0
    );
}

#[test]
fn reaction_keys_normalise_variation_selectors() {
    use oscar_matrix::Reaction;
    let mk = |key: &str| Reaction {
        room: "!r".into(),
        sender: "@a:b".into(),
        target: "$m".into(),
        key: key.into(),
    };
    assert_eq!(mk("✅").decision(), Some(true));
    assert_eq!(mk("✅️").decision(), Some(true), "U+2705 U+FE0F");
    assert_eq!(mk("❌️").decision(), Some(false));
    assert_eq!(mk("👍").decision(), Some(true));
    assert_eq!(mk("✅️ ").decision(), Some(true));
    assert_eq!(mk("maybe").decision(), None);
    use oscar_gateway::Choice;
    assert_eq!(mk("🔁").choice(), Some(Choice::Session));
    assert_eq!(mk("✅️").choice(), Some(Choice::Once));
    assert_eq!(mk("❌").choice(), Some(Choice::Deny));
    assert_eq!(mk("maybe").choice(), None);
}

#[tokio::test]
async fn seeds_an_approval_message_with_reactions() {
    let (url, log) = mock();
    let client = MatrixClient::new(&url, "token");
    client.react("!dm:test", "$msg", "✅").await.unwrap();
    let puts: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "PUT" && r.path.contains("m.reaction"))
        .cloned()
        .collect();
    assert_eq!(puts.len(), 1);
    assert!(puts[0].body.contains("m.annotation"));
    assert!(puts[0].body.contains("$msg"));
    assert!(puts[0].body.contains("✅"));
}

#[tokio::test]
async fn every_request_goes_through_matrix_proxy_and_a_bad_url_is_refused() {
    // The mock is the proxy: requests reach it in absolute form.
    let (proxy, log) = mock();
    let client = MatrixClient::new("http://homeserver.invalid", "token")
        .with_proxy(&proxy)
        .unwrap();
    assert_eq!(client.whoami().await.unwrap(), "@oscar:test");
    let seen = log.lock().unwrap().clone();
    assert!(
        seen.iter()
            .any(|r| r.path.starts_with("http://homeserver.invalid/_matrix/")),
        "{seen:?}"
    );

    let err = MatrixClient::new("http://homeserver.invalid", "token")
        .with_proxy("ftp://me:hunter2@proxy.lan")
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("MATRIX_PROXY"), "{err}");
    assert!(!err.contains("hunter2"), "{err}");
    assert!(
        MatrixClient::new("http://homeserver.invalid", "token")
            .with_proxy("socks5h://127.0.0.1:1080")
            .is_ok()
    );
}

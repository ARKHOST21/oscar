//! The encrypted path end to end through the real binary: `oscar matrix
//! serve` against an in-process fake homeserver and a scripted model. A test
//! user's crypto client sends an encrypted question; the reply must come back
//! encrypted and decrypt to the model's answer. Without `MATRIX_E2EE=on` the
//! room stays refused and nothing is sent into it.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use oscar_matrix::crypto::{Crypto, Decryption, Trust};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROOM: &str = "!dm:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// OpenAI-compatible SSE responder that always answers `answer`.
fn model(answer: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= p + 4 + len {
                        break;
                    }
                }
            }
            let chunk = serde_json::json!({"choices": [{"delta": {"content": answer}}]});
            let body = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = stream.write_all(
                format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes(),
            );
        }
    });
    url
}

struct Gateway(Child);

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn gateway(
    hs: &FakeHomeserver,
    model_url: &str,
    dir: &std::path::Path,
    e2ee: Option<&str>,
) -> Gateway {
    let token = hs.login(OSCAR, "OSCARDEV");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model_url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        // Default trust (cross-signed devices only): both sides bootstrap
        // cross-signing against the fake homeserver.
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ));
    if let Some(mode) = e2ee {
        cmd.env("MATRIX_E2EE", mode);
    }
    Gateway(cmd.spawn().unwrap())
}

async fn yuri(hs: &FakeHomeserver, dir: &std::path::Path) -> (Crypto, String) {
    let token = hs.login(YURI, "YURIDEV");
    let crypto = Crypto::open(
        &hs.url,
        &token,
        YURI,
        "YURIDEV",
        &dir.join("yuri-store"),
        Trust::CrossSigned,
    )
    .await
    .unwrap();
    crypto.ensure_cross_signing().await.unwrap();
    (crypto, token)
}

async fn wait_for_oscar_keys(hs: &FakeHomeserver) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while hs.published_ed25519(OSCAR, "OSCARDEV").is_none()
        || !fake_homeserver::has_master_key(hs, OSCAR)
    {
        assert!(
            Instant::now() < deadline,
            "the gateway never published its device keys"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn send_encrypted(hs: &FakeHomeserver, crypto: &Crypto, token: &str, body: &str) {
    let content = serde_json::json!({"msgtype": "m.text", "body": body});
    let encrypted = crypto
        .encrypt(
            ROOM,
            &[OSCAR.into(), YURI.into()],
            "m.room.message",
            &content,
        )
        .await
        .unwrap();
    reqwest::Client::new()
        .put(format!(
            "{}/_matrix/client/v3/rooms/%21dm%3Atest/send/m.room.encrypted/q1",
            hs.url
        ))
        .bearer_auth(token)
        .json(&encrypted)
        .send()
        .await
        .unwrap();
}

fn dir(tag: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("matrix-e2ee-{tag}"))
}

#[tokio::test]
async fn an_encrypted_question_gets_an_encrypted_answer() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let dir = dir("on");
    let _gw = gateway(
        &hs,
        &model("The billing schema is owned by A."),
        &dir,
        Some("on"),
    );
    wait_for_oscar_keys(&hs).await;
    let (yuri, token) = yuri(&hs, &dir).await;
    send_encrypted(&hs, &yuri, &token, "who owns the billing schema?").await;

    let deadline = Instant::now() + Duration::from_secs(45);
    let answer = loop {
        assert!(
            Instant::now() < deadline,
            "no encrypted reply; gateway log:\n{}",
            std::fs::read_to_string(dir.join("serve.log")).unwrap_or_default()
        );
        tokio::time::sleep(Duration::from_millis(300)).await;
        let sync: serde_json::Value = reqwest::Client::new()
            .get(format!("{}/_matrix/client/v3/sync", hs.url))
            .bearer_auth(&token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        yuri.receive_sync(&sync).await.unwrap();
        let events = sync
            .pointer("/rooms/join/!dm:test/timeline/events")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let mut found = None;
        for event in events.iter().filter(|e| e["sender"] == OSCAR) {
            if let Decryption::Plain(p) = yuri.decrypt(ROOM, event).await
                && p["type"] == "m.room.message"
                && p["content"]["body"]
                    .as_str()
                    .unwrap_or("")
                    .contains("owned by A")
            {
                found = Some(p);
            }
        }
        if let Some(p) = found {
            break p;
        }
    };
    assert_eq!(answer["sender"], OSCAR);
    let stored = hs.timeline(ROOM);
    // Only ciphertext in the room, besides the 👀/✅ reactions: those go in
    // the clear, as the usual Matrix clients send them.
    assert!(
        stored
            .iter()
            .filter(|e| e["type"] != "m.reaction")
            .all(|e| e["type"] == "m.room.encrypted"),
        "only ciphertext in the room"
    );
    assert!(stored.iter().any(|e| e["type"] == "m.room.encrypted"));
    assert!(!stored.iter().any(|e| e.to_string().contains("owned by A")));
    assert!(
        !stored
            .iter()
            .any(|e| e.to_string().contains("billing schema?"))
    );
}

#[tokio::test]
async fn without_e2ee_on_the_room_stays_refused_and_nothing_is_sent() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], true);
    let dir = dir("off");
    let _gw = gateway(&hs, &model("should never be sent"), &dir, None);
    wait_for_oscar_keys(&hs).await;
    let (yuri, token) = yuri(&hs, &dir).await;
    send_encrypted(&hs, &yuri, &token, "hello?").await;
    tokio::time::sleep(Duration::from_secs(4)).await;
    let stored = hs.timeline(ROOM);
    assert_eq!(stored.len(), 1, "only yuri's message: {stored:?}");
    assert_eq!(stored[0]["sender"], YURI);
    let log = std::fs::read_to_string(dir.join("serve.log")).unwrap_or_default();
    assert!(log.contains("refused until MATRIX_E2EE=on"), "{log}");
}

//! Pictures and voice through the real gateway: `oscar matrix serve`
//! against the fake homeserver (with its media repository), a scripted
//! model, and fake speech endpoints. No network.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

type Log = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// One server for everything Oscar calls besides the homeserver:
/// - `/chat/completions`: the model. It echoes the last user text and how
///   many images it got; "speak" makes it call `text_to_speech` first.
/// - `/audio/speech`: TTS, answers fake MP3 bytes.
/// - `/audio/transcriptions`: STT, answers a fixed transcript.
fn services() -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                let head_end = loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .and_then(|v| v.trim().parse().ok())
                    .unwrap_or(0);
                while buf.len() < head_end + 4 + len {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let path = head
                    .lines()
                    .next()
                    .unwrap_or("")
                    .split(' ')
                    .nth(1)
                    .unwrap_or("")
                    .to_string();
                let body = buf[head_end + 4..].to_vec();
                seen.lock().unwrap().push((path.clone(), body.clone()));
                let (kind, reply): (&str, Vec<u8>) = if path.ends_with("/audio/speech") {
                    ("audio/mpeg", b"ID3-fake-speech".to_vec())
                } else if path.ends_with("/audio/transcriptions") {
                    (
                        "application/json",
                        br#"{"text":"turn on the lights"}"#.to_vec(),
                    )
                } else {
                    ("text/event-stream", model_reply(&body).into_bytes())
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        reply.len()
                    )
                    .as_bytes(),
                );
                let _ = stream.write_all(&reply);
            });
        }
    });
    (url, log)
}

fn model_reply(body: &[u8]) -> String {
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let chunk = |delta: Value, finish: Option<&str>| {
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": delta, "finish_reason": finish}]})
        )
    };
    if messages.last().is_some_and(|m| m["role"] == "tool") {
        return chunk(json!({"content": "done speaking"}), Some("stop"));
    }
    let last = messages
        .iter()
        .rev()
        .find(|m| m["role"] == "user")
        .cloned()
        .unwrap_or_default();
    let (text, images) = match &last["content"] {
        Value::String(s) => (s.clone(), 0),
        Value::Array(parts) => (
            parts
                .iter()
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(" "),
            parts.iter().filter(|p| p["type"] == "image_url").count(),
        ),
        _ => (String::new(), 0),
    };
    if text.contains("speak") {
        return chunk(
            json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function",
                "function": {"name": "text_to_speech", "arguments": "{\"text\":\"hello there\"}"}}]}),
            Some("tool_calls"),
        );
    }
    chunk(
        json!({"content": format!("echo: {text} | images: {images}")}),
        Some("stop"),
    )
}

struct Gateway(Child, oscar_testkit::TempDir);

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(hs: &FakeHomeserver, tag: &str, services: &str, speech: bool) -> Gateway {
    let dir = oscar_testkit::TempDir::new(&format!("matrix-media-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", services)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI);
    if speech {
        cmd.env("OSCAR_TTS_BASE_URL", services)
            .env("OSCAR_TTS_FORMAT", "mp3")
            .env("OSCAR_STT_BASE_URL", services);
    }
    let child = cmd
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    Gateway(child, dir)
}

/// Oscar's events in the room with `msgtype`, after the first `skip`.
fn from_oscar(hs: &FakeHomeserver, msgtype: &str) -> Vec<Value> {
    hs.timeline(ROOM)
        .into_iter()
        .filter(|e| e["sender"] == OSCAR && e["content"]["msgtype"] == msgtype)
        .collect()
}

/// Wait until Oscar has posted more than `before` events of `msgtype`.
fn wait_for(hs: &FakeHomeserver, gw: &Gateway, msgtype: &str, before: usize) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let events = from_oscar(hs, msgtype);
        if events.len() > before {
            return events[before].clone();
        }
        assert!(
            Instant::now() < deadline,
            "no {msgtype} from oscar; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn pictures_voice_notes_and_spoken_replies() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let (services, log) = services();
    let gw = start(&hs, "full", &services, true);

    // A picture with a caption: the model gets it as an image part.
    let png = oscar_tools::image_prep::test_png(24, 16);
    let mxc = hs.put_media(&png, "image/png");
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.image", "body": "what is this?", "filename": "cat.png",
               "url": mxc, "info": {"mimetype": "image/png", "size": png.len()}}),
    );
    let reply = wait_for(&hs, &gw, "m.text", 0);
    let body = reply["content"]["body"].as_str().unwrap();
    assert!(body.contains("what is this?"), "{body}");
    assert!(body.contains("images: 1"), "{body}");
    let request = log
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| p.ends_with("/chat/completions"))
        .cloned()
        .unwrap();
    let request: Value = serde_json::from_slice(&request.1).unwrap();
    let user = request["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()
        .clone();
    let url = user["content"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|p| p["image_url"]["url"].as_str())
        .unwrap();
    assert!(url.starts_with("data:image/png;base64,"), "{url}");
    // Saved for tools, under inbox/ in the workspace.
    let inbox: Vec<_> = std::fs::read_dir(gw.1.join("ws/inbox"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(inbox.len(), 1);
    assert_eq!(std::fs::read(&inbox[0]).unwrap(), png);

    // A voice note: transcribed, echoed, and answered as text.
    let ogg = hs.put_media(b"OggS fake voice", "audio/ogg");
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.audio", "body": "Voice message.ogg", "url": ogg,
               "info": {"mimetype": "audio/ogg"}, "org.matrix.msc3245.voice": {}}),
    );
    let reply = wait_for(&hs, &gw, "m.text", 1);
    let body = reply["content"]["body"].as_str().unwrap();
    assert!(body.contains("turn on the lights"), "{body}");
    assert!(body.contains("Voice message"), "{body}");
    assert!(
        from_oscar(&hs, "m.notice")
            .iter()
            .any(|e| e["content"]["body"]
                .as_str()
                .unwrap_or("")
                .contains("turn on the lights")),
        "the transcript is echoed"
    );
    let upload = log
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| p.ends_with("/audio/transcriptions"))
        .cloned()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&upload.1).contains("OggS fake voice"),
        "the decoded voice note went to STT"
    );

    // A spoken reply: text_to_speech runs, and the audio is posted.
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "please speak"}),
    );
    let audio = wait_for(&hs, &gw, "m.audio", 0);
    let content = &audio["content"];
    assert_eq!(content["info"]["mimetype"], "audio/mpeg");
    let (bytes, kind) = hs.media(content["url"].as_str().unwrap()).unwrap();
    assert_eq!(bytes, b"ID3-fake-speech");
    assert_eq!(kind, "audio/mpeg");
    let reply = wait_for(&hs, &gw, "m.text", 2);
    assert_eq!(reply["content"]["body"], "done speaking");
    let speech = log
        .lock()
        .unwrap()
        .iter()
        .find(|(p, _)| p.ends_with("/audio/speech"))
        .cloned()
        .unwrap();
    let speech: Value = serde_json::from_slice(&speech.1).unwrap();
    assert_eq!(speech["input"], "hello there");
}

#[test]
fn voice_notes_without_speech_to_text_get_a_how_to() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let (services, log) = services();
    let gw = start(&hs, "nostt", &services, false);
    let ogg = hs.put_media(b"OggS fake voice", "audio/ogg");
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.audio", "body": "Voice message.ogg", "url": ogg,
               "info": {"mimetype": "audio/ogg"}, "org.matrix.msc3245.voice": {}}),
    );
    let reply = wait_for(&hs, &gw, "m.text", 0);
    let body = reply["content"]["body"].as_str().unwrap();
    assert!(body.contains("speech-to-text"), "{body}");
    assert!(body.contains("stt_backend"), "{body}");
    // Neither the model nor any STT endpoint was asked.
    assert!(log.lock().unwrap().is_empty(), "{:?}", log.lock().unwrap());
}

//! Text longer than the speech backend takes in one request: spoken in
//! parts cut after sentences, joined into one MP3, or saved as numbered
//! Ogg Opus parts that cannot be joined. Against a local fake only.

use oscar_core::{Tool, ToolContext};
use oscar_tools::TextToSpeech;
use oscar_tools::voice::{Plan, tts_effective};
use serde_json::json;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

/// A speech endpoint that answers each request with `audio` and keeps the
/// text it was asked to say.
fn speech_server(audio: &'static [u8], kind: &'static str) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let inputs = Arc::new(Mutex::new(Vec::new()));
    let log = inputs.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let head_end = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(p);
                }
            };
            let Some(head_end) = head_end else { continue };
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
            let body: serde_json::Value =
                serde_json::from_slice(&buf[head_end + 4..]).unwrap_or_default();
            log.lock()
                .unwrap()
                .push(body["input"].as_str().unwrap_or("").to_string());
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                audio.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(audio);
        }
    });
    (url, inputs)
}

fn tts(url: &str, format: &str) -> TextToSpeech {
    let pairs = [
        ("OSCAR_TTS_BACKEND", "openai"),
        ("OPENAI_API_KEY", "sk-test-long-speech-key"),
        ("OSCAR_TTS_BASE_URL", url),
        ("OSCAR_TTS_FORMAT", format),
    ];
    let lookup = move |name: &str| {
        pairs
            .iter()
            .find(|(k, _)| *k == name)
            .map(|(_, v)| v.to_string())
    };
    match tts_effective(&lookup) {
        Plan::Use(config) => TextToSpeech::new(config),
        other => panic!("not ready: {other:?}"),
    }
}

fn long_text() -> String {
    "Oscar reads this sentence aloud for the test. ".repeat(250)
}

#[tokio::test]
async fn long_text_is_spoken_in_parts_and_joined_into_one_mp3() {
    let (url, inputs) = speech_server(b"\xff\xfbMP3", "audio/mpeg");
    let ws = oscar_testkit::TempDir::new("voice-long-mp3");
    let out = tts(&url, "mp3")
        .run(json!({"text": long_text()}), &ToolContext::new(ws.path()))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let inputs = inputs.lock().unwrap().clone();
    assert!(inputs.len() >= 3, "{} requests", inputs.len());
    for input in &inputs {
        assert!(input.chars().count() <= 4096, "{}", input.chars().count());
        assert!(input.ends_with("test."), "cut after a sentence");
    }
    assert_eq!(out.attachments.len(), 1, "one file");
    let bytes = std::fs::read(&out.attachments[0].path).unwrap();
    assert_eq!(bytes, b"\xff\xfbMP3".repeat(inputs.len()));
}

#[tokio::test]
async fn opus_parts_are_saved_in_order() {
    let (url, inputs) = speech_server(b"OggS-part", "audio/ogg");
    let ws = oscar_testkit::TempDir::new("voice-long-opus");
    let out = tts(&url, "opus")
        .run(
            json!({"text": long_text(), "path": "audio/reply.ogg"}),
            &ToolContext::new(ws.path()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let parts = inputs.lock().unwrap().len();
    assert_eq!(out.attachments.len(), parts);
    assert!(
        out.content.contains(&format!("{parts} parts")),
        "{}",
        out.content
    );
    let names: Vec<String> = out
        .attachments
        .iter()
        .map(|a| a.path.file_name().unwrap().to_string_lossy().to_string())
        .collect();
    assert_eq!(names[0], "reply-1.ogg");
    assert_eq!(names[1], "reply-2.ogg");
}

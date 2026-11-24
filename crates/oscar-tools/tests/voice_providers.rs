//! The voice backends added beside OpenAI and ElevenLabs, against local
//! fakes only: a fake Edge read-aloud websocket, fake MiniMax, Mistral,
//! Gemini, xAI and DeepInfra endpoints, a fake whisper.cpp found on PATH,
//! and a fake ffmpeg. No network.

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use oscar_core::{Tool, ToolContext};
use oscar_tools::TextToSpeech;
use oscar_tools::voice::{
    AudioFormat, Plan, edge_token, stt_plan, to_ogg_opus, tts_effective, tts_plan,
};
use serde_json::json;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};

struct TempDir(oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(oscar_testkit::TempDir::canonical(&format!(
            "voice-test-{tag}"
        )))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name| map.get(name).cloned()
}

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
    body: Vec<u8>,
}

/// Answers every request with `(status, content type, body)` and keeps it.
fn server(status: u16, kind: &'static str, reply: Vec<u8>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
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
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut lines = head.lines();
            let path = lines
                .next()
                .unwrap_or("")
                .split(' ')
                .nth(1)
                .unwrap_or("")
                .to_string();
            let headers: HashMap<String, String> = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
                .collect();
            let len: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            while buf.len() < head_end + 4 + len {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            log.lock().unwrap().push(Seen {
                path,
                headers,
                body: buf[head_end + 4..].to_vec(),
            });
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reply.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&reply);
        }
    });
    (url, seen)
}

async fn speak(lookup: &dyn Fn(&str) -> Option<String>, text: &str) -> (Vec<u8>, String) {
    let config = match tts_effective(lookup) {
        Plan::Use(c) => c,
        other => panic!("not ready: {other:?}"),
    };
    let ws = TempDir::new("speak");
    let out = TextToSpeech::new(config)
        .run(json!({"text": text}), &ToolContext::new(ws.path()))
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let file = &out.attachments[0];
    (std::fs::read(&file.path).unwrap(), file.mime.clone())
}

// --- Edge TTS -------------------------------------------------------------------

/// What the fake Edge service saw on one connection.
#[derive(Debug, Default, Clone)]
struct EdgeSeen {
    query: String,
    origin: String,
    texts: Vec<String>,
}

/// A fake read-aloud service: answers an `ssml` message with two audio
/// frames and `turn.end`. With `refuse_first`, the first handshake gets 403
/// and a `Date` an hour ahead (a skewed clock).
async fn fake_edge(refuse_first: bool) -> (String, Arc<Mutex<Vec<EdgeSeen>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/edge/v1", listener.local_addr().unwrap());
    let seen: Arc<Mutex<Vec<EdgeSeen>>> = Arc::default();
    let log = seen.clone();
    tokio::spawn(async move {
        let mut first = true;
        while let Ok((stream, _)) = listener.accept().await {
            let log = log.clone();
            let refuse = refuse_first && first;
            first = false;
            tokio::spawn(async move {
                let entry: Arc<Mutex<EdgeSeen>> = Arc::default();
                let captured = entry.clone();
                #[allow(clippy::result_large_err)]
                let callback = move |req: &Request, resp: Response| {
                    let mut e = captured.lock().unwrap();
                    e.query = req.uri().query().unwrap_or("").to_string();
                    e.origin = req
                        .headers()
                        .get("origin")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("")
                        .to_string();
                    if refuse {
                        let date = (chrono::Utc::now() + chrono::Duration::hours(1)).to_rfc2822();
                        let mut refusal = ErrorResponse::new(None);
                        *refusal.status_mut() =
                            tokio_tungstenite::tungstenite::http::StatusCode::FORBIDDEN;
                        refusal.headers_mut().insert("date", date.parse().unwrap());
                        return Err(refusal);
                    }
                    Ok(resp)
                };
                let socket = tokio_tungstenite::accept_hdr_async(stream, callback).await;
                log.lock().unwrap().push(entry.lock().unwrap().clone());
                let Ok(mut socket) = socket else { return };
                while let Some(Ok(msg)) = socket.next().await {
                    let Message::Text(text) = msg else { continue };
                    let text = text.to_string();
                    if let Some(last) = log.lock().unwrap().last_mut() {
                        last.texts.push(text.clone());
                    }
                    if text.contains("Path:ssml") {
                        let _ = socket
                            .send(Message::Text(
                                "X-RequestId:1\r\nPath:turn.start\r\n\r\n{}".into(),
                            ))
                            .await;
                        for part in [&b"MP3-PART-1"[..], &b"MP3-PART-2"[..]] {
                            let header =
                                b"X-RequestId:1\r\nContent-Type:audio/mpeg\r\nPath:audio\r\n";
                            let mut frame = (header.len() as u16).to_be_bytes().to_vec();
                            frame.extend_from_slice(header);
                            frame.extend_from_slice(part);
                            let _ = socket.send(Message::Binary(frame.into())).await;
                        }
                        let _ = socket
                            .send(Message::Text(
                                "X-RequestId:1\r\nPath:turn.end\r\n\r\n{}".into(),
                            ))
                            .await;
                    }
                }
            });
        }
    });
    (url, seen)
}

#[tokio::test]
async fn the_free_default_speaks_through_the_edge_websocket() {
    let (url, seen) = fake_edge(false).await;
    let l = lookup(&[("OSCAR_EDGE_TTS_URL", &url)]);
    let (audio, mime) = speak(&l, "Hello <world> & 'you'").await;
    assert_eq!(audio, b"MP3-PART-1MP3-PART-2");
    assert_eq!(mime, "audio/mpeg");

    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1, "one connection for a short text");
    let conn = &seen[0];
    assert!(
        conn.query
            .contains("TrustedClientToken=6A5AA1D4EAFF4E9FB37E23D68491D6F4"),
        "{}",
        conn.query
    );
    let token = conn
        .query
        .split('&')
        .find_map(|p| p.strip_prefix("Sec-MS-GEC="))
        .unwrap();
    assert_eq!(token.len(), 64);
    assert!(conn.query.contains("Sec-MS-GEC-Version=1-"));
    assert!(conn.query.contains("ConnectionId="));
    assert!(conn.origin.starts_with("chrome-extension://"));
    assert!(conn.texts[0].contains("Path:speech.config"));
    assert!(conn.texts[0].contains("audio-24khz-48kbitrate-mono-mp3"));
    let ssml = &conn.texts[1];
    assert!(ssml.contains("Path:ssml"));
    assert!(
        ssml.contains("Microsoft Server Speech Text to Speech Voice (en-US, AriaNeural)"),
        "{ssml}"
    );
    assert!(ssml.contains("rate='+0%'"));
    assert!(
        ssml.contains("Hello &lt;world&gt; &amp; &apos;you&apos;"),
        "the text is escaped: {ssml}"
    );
}

#[tokio::test]
async fn edge_voice_and_speed_are_configurable_and_a_skewed_clock_is_corrected() {
    let (url, seen) = fake_edge(true).await;
    let l = lookup(&[
        ("OSCAR_TTS_BACKEND", "edge"),
        ("OSCAR_EDGE_TTS_URL", &url),
        ("OSCAR_TTS_VOICE", "de-DE-KatjaNeural"),
        ("OSCAR_TTS_SPEED", "1.5"),
    ]);
    let (audio, _) = speak(&l, "Guten Tag").await;
    assert_eq!(audio, b"MP3-PART-1MP3-PART-2");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2, "refused once, then retried: {seen:?}");
    let token = |q: &str| {
        q.split('&')
            .find_map(|p| p.strip_prefix("Sec-MS-GEC="))
            .unwrap()
            .to_string()
    };
    let (first, second) = (token(&seen[0].query), token(&seen[1].query));
    assert_ne!(first, second, "the retry uses the server's clock");
    let ahead = chrono::Utc::now().timestamp() + 3600;
    assert!(
        [ahead - 300, ahead, ahead + 300]
            .iter()
            .any(|t| edge_token(*t) == second),
        "the token follows the server's time"
    );
    let ssml = &seen[1].texts[1];
    assert!(ssml.contains("(de-DE, KatjaNeural)"), "{ssml}");
    assert!(ssml.contains("rate='+50%'"), "{ssml}");
}

#[tokio::test]
async fn edge_without_a_server_fails_in_plain_words() {
    // A port nobody listens on.
    let free = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/edge", free.local_addr().unwrap());
    drop(free);
    let config = tts_plan(&lookup(&[
        ("OSCAR_TTS_BACKEND", "edge"),
        ("OSCAR_EDGE_TTS_URL", &url),
    ]))
    .ready()
    .unwrap();
    let err = config.synthesize("hi", None).await.unwrap_err();
    assert!(err.contains("Edge TTS"), "{err}");
}

// --- HTTP TTS backends ----------------------------------------------------------

#[tokio::test]
async fn minimax_gets_its_payload_and_hex_audio_comes_back() {
    let reply = json!({"data": {"audio": "4944332d6d6d"}, "base_resp": {"status_code": 0}});
    let (url, seen) = server(200, "application/json", reply.to_string().into_bytes());
    let l = lookup(&[
        ("OSCAR_TTS_BACKEND", "minimax"),
        ("MINIMAX_API_KEY", "mm-secret"),
        ("MINIMAX_GROUP_ID", "g1"),
        ("OSCAR_TTS_BASE_URL", &format!("{url}/v1/t2a_v2")),
        ("OSCAR_TTS_SPEED", "1.25"),
    ]);
    let (audio, mime) = speak(&l, "Hi there").await;
    assert_eq!(audio, b"ID3-mm");
    assert_eq!(mime, "audio/mpeg");
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.path, "/v1/t2a_v2?GroupId=g1");
    assert_eq!(request.headers["authorization"], "Bearer mm-secret");
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["text"], "Hi there");
    assert_eq!(body["model"], "speech-02-hd");
    assert_eq!(body["voice_setting"]["speed"], 1.25);
    assert_eq!(body["audio_setting"]["format"], "mp3");

    // A refusal in the body is reported, without the key.
    let refusal = json!({"base_resp": {"status_code": 1004, "status_msg": "auth failed"}});
    let (url, _) = server(200, "application/json", refusal.to_string().into_bytes());
    let config = tts_plan(&lookup(&[
        ("OSCAR_TTS_BACKEND", "minimax"),
        ("MINIMAX_API_KEY", "mm-secret"),
        ("OSCAR_TTS_BASE_URL", &url),
    ]))
    .ready()
    .unwrap();
    let err = config.synthesize("x", None).await.unwrap_err();
    assert!(err.contains("1004") && err.contains("auth failed"), "{err}");
    assert!(!err.contains("mm-secret"));
}

#[tokio::test]
async fn mistral_speech_decodes_base64_audio() {
    let audio = base64::engine::general_purpose::STANDARD.encode(b"OggS-mistral");
    let reply = json!({"audio_data": audio});
    let (url, seen) = server(200, "application/json", reply.to_string().into_bytes());
    let l = lookup(&[
        ("OSCAR_TTS_BACKEND", "mistral"),
        ("MISTRAL_API_KEY", "mi-secret"),
        ("OSCAR_TTS_BASE_URL", &url),
        ("OSCAR_TTS_FORMAT", "opus"),
        ("OSCAR_TTS_VOICE", "paul"),
    ]);
    let (bytes, mime) = speak(&l, "Bonjour").await;
    assert_eq!(bytes, b"OggS-mistral");
    assert_eq!(mime, "audio/ogg");
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.path, "/audio/speech");
    assert_eq!(request.headers["authorization"], "Bearer mi-secret");
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["input"], "Bonjour");
    assert_eq!(body["voice_id"], "paul");
    assert_eq!(body["response_format"], "opus");
}

#[tokio::test]
async fn gemini_pcm_becomes_wav_and_the_key_stays_in_a_header() {
    let pcm = base64::engine::general_purpose::STANDARD.encode([0u8, 1, 2, 3]);
    let reply = json!({"candidates": [{"content": {"parts": [{"inlineData": {"mimeType": "audio/L16;rate=24000", "data": pcm}}]}}]});
    let (url, seen) = server(200, "application/json", reply.to_string().into_bytes());
    let l = lookup(&[
        ("OSCAR_TTS_BACKEND", "gemini"),
        ("GEMINI_API_KEY", "gm-secret"),
        ("OSCAR_TTS_BASE_URL", &url),
    ]);
    let (bytes, mime) = speak(&l, "Hello").await;
    assert_eq!(mime, "audio/wav");
    assert_eq!(&bytes[..4], b"RIFF");
    assert_eq!(&bytes[44..], &[0, 1, 2, 3]);
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(
        request.path,
        "/models/gemini-2.5-flash-preview-tts:generateContent"
    );
    assert_eq!(request.headers["x-goog-api-key"], "gm-secret");
    assert!(!request.path.contains("gm-secret"), "never in the URL");
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["generationConfig"]["responseModalities"][0], "AUDIO");
    assert_eq!(
        body["generationConfig"]["speechConfig"]["voiceConfig"]["prebuiltVoiceConfig"]["voiceName"],
        "Kore"
    );
}

#[tokio::test]
async fn xai_and_deepinfra_speech() {
    let (url, seen) = server(200, "audio/mpeg", b"ID3-xai".to_vec());
    let l = lookup(&[
        ("OSCAR_TTS_BACKEND", "xai"),
        ("XAI_API_KEY", "xai-secret"),
        ("OSCAR_TTS_BASE_URL", &url),
        ("OSCAR_TTS_SPEED", "3"),
    ]);
    let (bytes, _) = speak(&l, "Howdy").await;
    assert_eq!(bytes, b"ID3-xai");
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.path, "/tts");
    assert_eq!(request.headers["authorization"], "Bearer xai-secret");
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        (body["text"].as_str(), body["voice_id"].as_str()),
        (Some("Howdy"), Some("eve"))
    );
    assert_eq!(body["speed"], 1.5, "clamped to what xAI takes");

    let (url, seen) = server(200, "audio/mpeg", b"ID3-di".to_vec());
    let l = lookup(&[
        ("OSCAR_TTS_BACKEND", "deepinfra"),
        ("DEEPINFRA_API_KEY", "di-secret"),
        ("OSCAR_TTS_BASE_URL", &url),
    ]);
    let (bytes, _) = speak(&l, "Hi").await;
    assert_eq!(bytes, b"ID3-di");
    let request = seen.lock().unwrap()[0].clone();
    assert_eq!(request.path, "/audio/speech");
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["model"], "hexgrad/Kokoro-82M");
    assert!(body.get("speed").is_none(), "no speed unless asked for");
}

// --- STT backends ---------------------------------------------------------------

#[tokio::test]
async fn mistral_xai_elevenlabs_and_deepinfra_transcribe() {
    let reply = br#"{"text":" heard  you "}"#.to_vec();
    for (backend, var, path, auth, model_field) in [
        (
            "mistral",
            "MISTRAL_API_KEY",
            "/audio/transcriptions",
            "authorization",
            "model",
        ),
        ("xai", "XAI_API_KEY", "/stt", "authorization", ""),
        (
            "elevenlabs",
            "ELEVENLABS_API_KEY",
            "/v1/speech-to-text",
            "xi-api-key",
            "model_id",
        ),
        (
            "deepinfra",
            "DEEPINFRA_API_KEY",
            "/audio/transcriptions",
            "authorization",
            "model",
        ),
    ] {
        let (url, seen) = server(200, "application/json", reply.clone());
        let transcriber = stt_plan(&lookup(&[
            ("OSCAR_STT_BACKEND", backend),
            (var, "stt-key"),
            ("OSCAR_STT_BASE_URL", &url),
            ("OSCAR_STT_LANGUAGE", "de"),
        ]))
        .ready()
        .unwrap();
        assert!(transcriber.is_cloud());
        let text = transcriber
            .transcribe(b"OggS-voice", "voice.ogg", "audio/ogg")
            .await
            .unwrap();
        assert_eq!(text, "heard you", "{backend}");
        let request = seen.lock().unwrap()[0].clone();
        assert_eq!(request.path, path, "{backend}");
        assert!(request.headers[auth].contains("stt-key"), "{backend}");
        let body = String::from_utf8_lossy(&request.body);
        assert!(body.contains("filename=\"voice.ogg\""), "{backend}: {body}");
        if !model_field.is_empty() {
            assert!(
                body.contains(&format!("name=\"{model_field}\"")),
                "{backend}: {body}"
            );
        }
        let language_field = if backend == "elevenlabs" {
            "language_code"
        } else {
            "language"
        };
        assert!(
            body.contains(&format!("name=\"{language_field}\"\r\n\r\nde")),
            "{backend}: {body}"
        );
    }
}

fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}\n"));
    path
}

#[tokio::test]
async fn a_local_whisper_cpp_with_a_model_needs_no_configuration() {
    let dir = TempDir::new("whisper");
    let bin = dir.path().join("bin");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&bin).unwrap();
    // A whisper-cli that prints what it was asked to read.
    script(
        &bin,
        "whisper-cli",
        r#"while [ $# -gt 0 ]; do case "$1" in -m) m="$2"; shift;; -f) f="$2"; shift;; esac; shift; done
echo "model=$(basename "$m") words=$(cat "$f")""#,
    );
    let path = bin.display().to_string();
    let home_text = home.display().to_string();
    let l = lookup(&[("PATH", &path), ("OSCAR_HOME", &home_text)]);
    // No model yet: off, with the way to get one.
    match stt_plan(&l) {
        Plan::Off { hint } => assert!(hint.contains("oscar voice setup"), "{hint}"),
        other => panic!("{other:?}"),
    }
    let models = home.join("models/whisper");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-base.bin"), b"model").unwrap();
    let transcriber = stt_plan(&l).ready().expect("found by itself");
    assert!(!transcriber.is_cloud());
    assert!(
        transcriber.describe().contains("whisper.cpp"),
        "{}",
        transcriber.describe()
    );
    // WAV goes in as it is (the full-screen chat records WAV).
    let text = transcriber
        .transcribe(b"spoken", "note.wav", "audio/wav")
        .await
        .unwrap();
    assert_eq!(text, "model=ggml-base.bin words=spoken");

    // A Python `whisper` (OpenAI's own tool) is not whisper.cpp.
    let other = dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    let python = other.join("whisper");
    oscar_testkit::write_executable(&python, "#!/usr/bin/env python3\nprint('x')\n");
    let other_path = other.display().to_string();
    let l = lookup(&[("PATH", &other_path), ("OSCAR_HOME", &home_text)]);
    assert!(matches!(stt_plan(&l), Plan::Off { .. }));

    // A configured model name is looked for in the model folder.
    let l = lookup(&[
        ("PATH", &path),
        ("OSCAR_HOME", &home_text),
        ("OSCAR_STT_BACKEND", "whisper-cpp"),
        ("OSCAR_STT_MODEL", "tiny"),
    ]);
    assert!(matches!(stt_plan(&l), Plan::Unavailable { .. }));
    std::fs::write(models.join("ggml-tiny.bin"), b"model").unwrap();
    let text = stt_plan(&l)
        .ready()
        .unwrap()
        .transcribe(b"x", "a.wav", "audio/wav")
        .await
        .unwrap();
    assert!(text.contains("ggml-tiny.bin"), "{text}");
}

#[tokio::test]
async fn audio_becomes_ogg_opus_with_ffmpeg_and_stays_put_without() {
    let dir = TempDir::new("ffmpeg");
    // Already Ogg: unchanged, no ffmpeg needed.
    assert_eq!(
        to_ogg_opus(b"OggS-already", Some("/nonexistent")).await,
        Some(b"OggS-already".to_vec())
    );
    // No ffmpeg: nothing.
    assert_eq!(to_ogg_opus(b"ID3-mp3", Some("/nonexistent")).await, None);
    // A fake ffmpeg that writes an Ogg file where it was told to.
    script(
        dir.path(),
        "ffmpeg",
        r#"for a in "$@"; do out="$a"; done; printf 'OggS-converted' > "$out""#,
    );
    let path = dir.path().display().to_string();
    assert_eq!(
        to_ogg_opus(b"ID3-mp3", Some(&path)).await,
        Some(b"OggS-converted".to_vec())
    );
    // An ffmpeg that fails: nothing (the caller sends the audio as it is).
    let broken = TempDir::new("ffmpeg-broken");
    script(broken.path(), "ffmpeg", "exit 1");
    let path = broken.path().display().to_string();
    assert_eq!(to_ogg_opus(b"ID3-mp3", Some(&path)).await, None);
    assert_eq!(AudioFormat::Opus.mime(), "audio/ogg");
}

//! Images and voice: `read_file` on pictures, `vision_analyze`, and the TTS
//! and STT backends against local fake servers. No network.

use async_trait::async_trait;
use base64::Engine;
use oscar_core::{
    Completion, CompletionRequest, DeltaSink, Message, Provider, ProviderError, StopReason, Tool,
    ToolContext, Usage, Vision,
};
use oscar_tools::image_prep::test_png;
use oscar_tools::voice::{Plan, stt_plan, tts_plan};
use oscar_tools::{AuxVision, ReadFile, TextToSpeech, VisionAnalyze};
use serde_json::json;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

struct TempDir(oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        Self(oscar_testkit::TempDir::canonical(&format!(
            "media-test-{tag}"
        )))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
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

fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name| map.get(name).cloned()
}

// --- read_file ----------------------------------------------------------------

#[tokio::test]
async fn read_file_shows_an_image_to_a_model_that_may_see() {
    let ws = TempDir::new("read");
    std::fs::write(ws.path().join("shot.png"), test_png(64, 48)).unwrap();
    let ctx = ToolContext::new(ws.path());
    let out = ReadFile
        .run(json!({"path": "shot.png"}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("PNG, 64×48"), "{}", out.content);
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].mime, "image/png");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&out.images[0].data)
        .unwrap();
    assert_eq!(bytes, test_png(64, 48));
    assert!(
        out.images[0]
            .source
            .as_deref()
            .unwrap()
            .ends_with("shot.png")
    );
}

#[tokio::test]
async fn read_file_scales_down_big_images() {
    let ws = TempDir::new("big");
    std::fs::write(ws.path().join("wide.png"), test_png(3200, 100)).unwrap();
    let ctx = ToolContext::new(ws.path()).with_vision(Vision::Yes);
    let out = ReadFile
        .run(json!({"path": "wide.png"}), &ctx)
        .await
        .unwrap();
    assert!(
        out.content.contains("sent as JPEG 1568×49"),
        "{}",
        out.content
    );
    assert_eq!(out.images[0].mime, "image/jpeg");
}

#[tokio::test]
async fn read_file_tells_a_blind_model_what_the_file_is() {
    let ws = TempDir::new("blind");
    std::fs::write(ws.path().join("shot.png"), test_png(8, 8)).unwrap();
    let ctx = ToolContext::new(ws.path()).with_vision(Vision::No);
    let out = ReadFile
        .run(json!({"path": "shot.png"}), &ctx)
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.images.is_empty());
    assert!(
        out.content.contains("cannot see images") && out.content.contains("vision_analyze"),
        "{}",
        out.content
    );
    // Other binary files keep the old answer.
    std::fs::write(ws.path().join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
    let out = ReadFile
        .run(json!({"path": "blob.bin"}), &ctx)
        .await
        .unwrap();
    assert!(out.content.contains("is binary"), "{}", out.content);
}

// --- vision_analyze -----------------------------------------------------------

/// A vision model that answers from a script and keeps what it was asked.
struct Eyes {
    seen: Arc<Mutex<Vec<CompletionRequest>>>,
}

#[async_trait]
impl Provider for Eyes {
    fn name(&self) -> &str {
        "eyes"
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        _sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        self.seen.lock().unwrap().push(request);
        Ok(Completion {
            message: Message::assistant("A red square on white.", Vec::new()),
            usage: Usage::default(),
            stop: StopReason::EndTurn,
        })
    }
}

#[tokio::test]
async fn vision_analyze_asks_the_auxiliary_model_with_the_image() {
    let ws = TempDir::new("aux");
    std::fs::write(ws.path().join("a.png"), test_png(10, 10)).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let tool = VisionAnalyze::new(Some(AuxVision {
        provider: Arc::new(Eyes { seen: seen.clone() }),
        model: "looker-1".into(),
    }));
    // A blind main model still gets an answer through the auxiliary one.
    let ctx = ToolContext::new(ws.path()).with_vision(Vision::No);
    let out = tool
        .run(
            json!({"image_url": "a.png", "question": "what shape?"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("A red square on white."));
    assert!(out.content.contains("looker-1"));
    assert!(out.images.is_empty(), "the answer is text");
    let asked = seen.lock().unwrap();
    assert_eq!(asked[0].model, "looker-1");
    let message = &asked[0].messages[0];
    assert!(message.content.contains("what shape?"));
    assert_eq!(message.images.len(), 1);
}

/// A reasoning vision model whose thinking uses the budget: the first
/// `empty` answers are empty (with reasoning streamed), then it answers.
struct Thinker {
    empty: usize,
    calls: Arc<Mutex<Vec<u32>>>,
}

#[async_trait]
impl Provider for Thinker {
    fn name(&self) -> &str {
        "thinker"
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(request.max_tokens);
            calls.len()
        };
        let text = if n <= self.empty {
            let _ = sink.send(oscar_core::Delta::Reasoning(
                "A wide night street in pixel art, no person in it.".into(),
            ));
            String::new()
        } else {
            "A wide pixel-art banner of a night street.".into()
        };
        Ok(Completion {
            message: Message::assistant(&text, Vec::new()),
            usage: Usage::default(),
            stop: StopReason::EndTurn,
        })
    }
}

#[tokio::test]
async fn an_empty_vision_answer_is_asked_again_then_its_reasoning_is_used() {
    let ws = TempDir::new("aux-empty");
    std::fs::write(ws.path().join("b.png"), test_png(40, 10)).unwrap();
    let ctx = ToolContext::new(ws.path()).with_vision(Vision::No);
    let ask = |empty: usize, calls: Arc<Mutex<Vec<u32>>>| {
        VisionAnalyze::new(Some(AuxVision {
            provider: Arc::new(Thinker { empty, calls }),
            model: "thinker-1".into(),
        }))
    };
    let args = json!({"image_url": "b.png", "question": "what is it?"});
    // Empty once: the second answer is the answer.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let out = ask(1, calls.clone()).run(args.clone(), &ctx).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("A wide pixel-art banner"),
        "{}",
        out.content
    );
    assert_eq!(calls.lock().unwrap().len(), 2);
    assert!(calls.lock().unwrap()[0] >= 8192, "room for the thinking");
    // Empty both times: what it reasoned, said to be that.
    let calls = Arc::new(Mutex::new(Vec::new()));
    let out = ask(9, calls.clone()).run(args, &ctx).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("gave no answer"), "{}", out.content);
    assert!(out.content.contains("no person in it"), "{}", out.content);
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn vision_analyze_shows_the_main_model_a_fetched_image() {
    let (url, _) = server(200, "image/png", test_png(12, 6));
    let ws = TempDir::new("native");
    let tool = VisionAnalyze::new(None).allow_private(true);
    let ctx = ToolContext::new(ws.path()).with_vision(Vision::Yes);
    let out = tool
        .run(
            json!({"image_url": format!("{url}/pic.png"), "question": "colours?"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(out.images.len(), 1);
    assert!(out.content.contains("colours?"));

    // The SSRF guard is on by default: a loopback URL is refused.
    let guarded = VisionAnalyze::new(None)
        .run(
            json!({"image_url": format!("{url}/pic.png"), "question": "?"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(guarded.is_error);
    assert!(
        guarded.content.contains("not a public address"),
        "{}",
        guarded.content
    );

    // Not an image.
    std::fs::write(ws.path().join("notes.txt"), "hello").unwrap();
    let out = tool
        .run(json!({"image_url": "notes.txt", "question": "?"}), &ctx)
        .await
        .unwrap();
    assert!(out.is_error && out.content.contains("not a PNG"));
}

// --- TTS ----------------------------------------------------------------------

fn tts(lookup: &dyn Fn(&str) -> Option<String>) -> TextToSpeech {
    match tts_plan(lookup) {
        Plan::Use(config) => TextToSpeech::new(config),
        other => panic!("tts not ready: {other:?}"),
    }
}

#[tokio::test]
async fn openai_compatible_speech_writes_the_audio_into_the_workspace() {
    let (url, seen) = server(200, "audio/mpeg", b"ID3-fake-mp3".to_vec());
    let tool = tts(&lookup(&[
        ("OSCAR_TTS_BASE_URL", &url),
        ("OSCAR_TTS_API_KEY", "tts-secret"),
        ("OSCAR_TTS_VOICE", "nova"),
    ]));
    assert_eq!(tool.spec().name, "text_to_speech");
    let ws = TempDir::new("tts");
    let ctx = ToolContext::new(ws.path());
    let out = tool
        .run(json!({"text": "**Hello** there"}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);

    let request = &seen.lock().unwrap()[0];
    assert_eq!(request.path, "/audio/speech");
    assert_eq!(request.headers["authorization"], "Bearer tts-secret");
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(
        body,
        json!({"model": "gpt-4o-mini-tts", "voice": "nova", "input": "Hello there", "response_format": "mp3"})
    );

    let file = &out.attachments[0];
    assert_eq!(file.mime, "audio/mpeg");
    assert!(file.path.starts_with(ws.path().join("audio")));
    assert_eq!(std::fs::read(&file.path).unwrap(), b"ID3-fake-mp3");
    assert!(out.content.contains(&file.path.display().to_string()));
    assert!(!out.content.contains("tts-secret"));
}

#[tokio::test]
async fn elevenlabs_speech_uses_its_own_path_and_header() {
    let (url, seen) = server(200, "audio/ogg", b"OggS-fake".to_vec());
    let tool = tts(&lookup(&[
        ("ELEVENLABS_API_KEY", "el-secret"),
        ("ELEVENLABS_BASE_URL", &url),
        ("OSCAR_TTS_FORMAT", "opus"),
    ]));
    let ws = TempDir::new("eleven");
    let out = tool
        .run(
            json!({"text": "Hi", "path": "out/hi.ogg"}),
            &ToolContext::new(ws.path()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let request = &seen.lock().unwrap()[0];
    assert_eq!(
        request.path,
        "/v1/text-to-speech/pNInz6obpgDQGcFmaJgB?output_format=opus_48000_64"
    );
    assert_eq!(request.headers["xi-api-key"], "el-secret");
    let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["text"], "Hi");
    assert_eq!(body["model_id"], "eleven_multilingual_v2");
    assert_eq!(out.attachments[0].path, ws.path().join("out/hi.ogg"));
    assert_eq!(out.attachments[0].mime, "audio/ogg");
}

#[tokio::test]
async fn tts_errors_are_reported_without_the_key() {
    let (url, _) = server(401, "application/json", br#"{"error":"bad key"}"#.to_vec());
    let tool = tts(&lookup(&[
        ("OSCAR_TTS_BASE_URL", &url),
        ("OSCAR_TTS_API_KEY", "sk-proj-SECRETSECRETSECRET1234"),
    ]));
    let ws = TempDir::new("tts-err");
    let out = tool
        .run(json!({"text": "Hi"}), &ToolContext::new(ws.path()))
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("HTTP 401"), "{}", out.content);
    assert!(!out.content.contains("SECRETSECRET"));
    assert!(out.attachments.is_empty());
}

#[tokio::test]
async fn a_command_backend_gets_the_text_file_and_writes_the_output() {
    let tool = tts(&lookup(&[(
        "OSCAR_TTS_COMMAND",
        "cp {text_path} {output_path} && printf ' %s' {voice} >> {output_path}",
    )]));
    let ws = TempDir::new("cmd");
    let out = tool
        .run(
            json!({"text": "It's spoken", "voice": "en-gb"}),
            &ToolContext::new(ws.path()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    let file = &out.attachments[0];
    assert_eq!(file.mime, "audio/wav");
    assert_eq!(
        std::fs::read_to_string(&file.path).unwrap(),
        "It's spoken en-gb"
    );
}

// --- STT ----------------------------------------------------------------------

#[tokio::test]
async fn openai_compatible_transcription_posts_multipart() {
    let (url, seen) = server(
        200,
        "application/json",
        br#"{"text":" hello  there "}"#.to_vec(),
    );
    let transcriber = stt_plan(&lookup(&[
        ("OSCAR_STT_BASE_URL", &url),
        ("OSCAR_STT_API_KEY", "stt-secret"),
        ("OSCAR_STT_LANGUAGE", "en"),
    ]))
    .ready()
    .unwrap();
    let text = transcriber
        .transcribe(b"OggS-voice", "voice.ogg", "audio/ogg")
        .await
        .unwrap();
    assert_eq!(text, "hello there");

    let request = &seen.lock().unwrap()[0];
    assert_eq!(request.path, "/audio/transcriptions");
    assert_eq!(request.headers["authorization"], "Bearer stt-secret");
    assert!(request.headers["content-type"].starts_with("multipart/form-data"));
    let body = String::from_utf8_lossy(&request.body);
    assert!(
        body.contains(r#"name="file"; filename="voice.ogg""#),
        "{body}"
    );
    assert!(body.contains("Content-Type: audio/ogg"), "{body}");
    assert!(body.contains("OggS-voice"));
    assert!(body.contains("name=\"model\"\r\n\r\nwhisper-1"), "{body}");
    assert!(body.contains("name=\"language\"\r\n\r\nen"), "{body}");
}

#[tokio::test]
async fn transcription_errors_name_the_status() {
    let (url, _) = server(500, "text/plain", b"boom".to_vec());
    let transcriber = stt_plan(&lookup(&[("OSCAR_STT_BASE_URL", &url)]))
        .ready()
        .unwrap();
    let err = transcriber
        .transcribe(b"x", "a.ogg", "audio/ogg")
        .await
        .unwrap_err();
    assert!(err.contains("HTTP 500") && err.contains("boom"), "{err}");
}

#[tokio::test]
async fn a_command_backend_transcribes_from_stdout_or_the_output_file() {
    let from_stdout = stt_plan(&lookup(&[("OSCAR_STT_COMMAND", "cat {input_path}")]))
        .ready()
        .unwrap();
    assert!(!from_stdout.is_cloud());
    assert_eq!(
        from_stdout
            .transcribe(b"spoken words\n", "v.ogg", "audio/ogg")
            .await
            .unwrap(),
        "spoken words"
    );
    let from_file = stt_plan(&lookup(&[(
        "OSCAR_STT_COMMAND",
        "echo noise; echo written > {output_path}",
    )]))
    .ready()
    .unwrap();
    assert_eq!(
        from_file
            .transcribe(b"x", "v.ogg", "audio/ogg")
            .await
            .unwrap(),
        "written"
    );
}

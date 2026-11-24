//! Voice through the real binary: `oscar voice status` and `setup`, the
//! free Edge voice as the default (and off with web_keyless), and spoken
//! chat replies sent as Ogg/Opus voice bubbles when ffmpeg is there. Local
//! fakes only: a fake model download server, fake programs on PATH, the
//! fake Telegram Bot API.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{fresh_dir, media_services, spawn};
use fake_bot_api::FakeBotApi;
use sha1::{Digest, Sha1};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const TOKEN: &str = "434343:fake-telegram-token-voice";
const YURI: i64 = 5;

fn oscar(dir: &Path, env: &[(&str, &str)], args: &[&str]) -> (bool, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OSCAR_REVIEW", "0");
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd.args(args).output().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn script(dir: &Path, name: &str, body: &str) {
    std::fs::create_dir_all(dir).unwrap();
    let path = dir.join(name);
    oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}\n"));
}

/// Serves `body` for every GET and counts the requests.
fn file_server(body: Vec<u8>) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/ggml-base.bin", listener.local_addr().unwrap());
    let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = hits.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        }
    });
    (url, hits)
}

#[test]
fn setup_downloads_a_model_only_when_its_checksum_matches() {
    let dir = fresh_dir("voice-setup");
    let model = b"fake ggml model bytes".to_vec();
    let sha: String = Sha1::digest(&model)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let (url, hits) = file_server(model.clone());
    let target = dir.join("home/models/whisper/ggml-base.bin");

    // The published checksum of the real model does not match: refused,
    // nothing installed, no partial file left.
    let (ok, _, err) = oscar(&dir, &[], &["voice", "setup", "--url", &url]);
    assert!(!ok);
    assert!(err.contains("SHA-1"), "{err}");
    assert!(!target.exists());
    let leftovers: Vec<_> = std::fs::read_dir(dir.join("home/models/whisper"))
        .unwrap()
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // With the file's own checksum: installed.
    let (ok, out, err) = oscar(
        &dir,
        &[],
        &["voice", "setup", "--url", &url, "--sha1", &sha],
    );
    assert!(ok, "{err}");
    assert!(out.contains("SHA-1 checked"), "{out}");
    assert_eq!(std::fs::read(&target).unwrap(), model);

    // Already there: no second download.
    let before = hits.load(std::sync::atomic::Ordering::SeqCst);
    let (ok, out, _) = oscar(
        &dir,
        &[],
        &["voice", "setup", "--url", &url, "--sha1", &sha],
    );
    assert!(ok && out.contains("already there"), "{out}");
    assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), before);

    let (ok, _, err) = oscar(&dir, &[], &["voice", "setup", "--model", "huge"]);
    assert!(!ok && err.contains("unknown model"), "{err}");
}

#[test]
fn status_shows_what_voice_uses_and_a_local_whisper_works_by_itself() {
    let dir = fresh_dir("voice-status");
    let bin = dir.join("bin");
    script(
        &bin,
        "whisper-cli",
        r#"while [ $# -gt 0 ]; do case "$1" in -f) f="$2"; shift;; esac; shift; done; echo "heard $(cat "$f")""#,
    );
    script(&bin, "arecord", "exit 0");
    script(&bin, "ffplay", "exit 0");
    let path = format!("{}:/usr/bin:/bin", bin.display());
    let env = [("PATH", path.as_str()), ("OSCAR_WEB_KEYLESS", "off")];

    let (ok, out, err) = oscar(&dir, &env, &["voice", "status"]);
    assert!(ok, "{err}");
    assert!(out.contains("oscar voice setup"), "no model yet: {out}");
    assert!(out.contains("arecord"), "{out}");
    assert!(out.contains("ffplay"), "{out}");
    assert!(out.contains("whisper-cli"), "{out}");
    assert!(out.contains("tts         off"), "web_keyless is off: {out}");

    // With a model, speech-to-text runs here with nothing configured.
    let models = dir.join("home/models/whisper");
    std::fs::create_dir_all(&models).unwrap();
    std::fs::write(models.join("ggml-base.bin"), b"model").unwrap();
    let (_, out, _) = oscar(&dir, &env, &["voice", "status"]);
    assert!(out.contains("stt         on: whisper.cpp"), "{out}");
    let note = dir.join("note.wav");
    std::fs::write(&note, b"RIFF-words").unwrap();
    let (ok, out, err) = oscar(
        &dir,
        &[
            ("PATH", path.as_str()),
            ("OPENAI_API_KEY", "x"),
            ("OPENAI_BASE_URL", "http://127.0.0.1:9/v1"),
            ("OSCAR_MODEL", "fake"),
        ],
        &["transcribe", note.to_str().unwrap()],
    );
    assert!(ok, "{err}");
    assert_eq!(out.trim(), "heard RIFF-words");

    // The free voice is the default unless keyless services are off.
    let (_, out, _) = oscar(&dir, &[("PATH", path.as_str())], &["voice", "status"]);
    assert!(out.contains("tts         on: edge-tts"), "{out}");
    assert!(out.contains("free default"), "{out}");
}

fn wait_for(what: &str, log: &dyn Fn() -> String, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !done() {
        assert!(Instant::now() < deadline, "no {what}; log:\n{}", log());
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn spoken_replies_go_out_as_ogg_voice_bubbles_when_ffmpeg_is_there() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("voice-bubbles");
    let (services, _) = media_services();
    let bin = dir.join("bin");
    // An ffmpeg that writes an Ogg file where it was told to.
    script(
        &bin,
        "ffmpeg",
        r#"for a in "$@"; do out="$a"; done; printf 'OggS-converted' > "$out""#,
    );
    let gw = spawn(
        &dir,
        &services,
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("OSCAR_TTS_BASE_URL", services.clone()),
            ("OSCAR_TTS_FORMAT", "mp3".into()),
            ("OSCAR_VOICE_REPLIES", "always".into()),
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
        ],
        &["telegram", "serve"],
    );
    api.push_text(YURI, YURI, "hello");
    wait_for("voice reply", &|| gw.log(), || {
        api.files_sent().iter().any(|f| f.method == "sendVoice")
    });
    let voice = api
        .files_sent()
        .into_iter()
        .find(|f| f.method == "sendVoice")
        .unwrap();
    assert_eq!(voice.mime, "audio/ogg");
    assert_eq!(voice.bytes, b"OggS-converted");
    assert!(voice.name.ends_with(".ogg"), "{}", voice.name);
}

#[test]
fn without_a_working_ffmpeg_the_reply_is_sent_as_it_is() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("voice-no-ffmpeg");
    let (services, _) = media_services();
    let bin = dir.join("bin");
    script(&bin, "ffmpeg", "exit 1");
    let gw = spawn(
        &dir,
        &services,
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("OSCAR_TTS_BASE_URL", services.clone()),
            ("OSCAR_TTS_FORMAT", "mp3".into()),
            ("OSCAR_VOICE_REPLIES", "always".into()),
            ("PATH", format!("{}:/usr/bin:/bin", bin.display())),
        ],
        &["telegram", "serve"],
    );
    api.push_text(YURI, YURI, "hello");
    wait_for("voice reply", &|| gw.log(), || {
        api.files_sent().iter().any(|f| f.method == "sendVoice")
    });
    let voice = api
        .files_sent()
        .into_iter()
        .find(|f| f.method == "sendVoice")
        .unwrap();
    assert_eq!(voice.mime, "audio/mpeg", "MP3 as it came");
    assert_eq!(voice.bytes, b"ID3-fake-speech");
}

#[test]
fn with_stt_backend_path_a_voice_note_reaches_the_model_as_a_file() {
    let api = FakeBotApi::start(TOKEN);
    let dir = fresh_dir("voice-path");
    let (services, log) = media_services();
    let gw = spawn(
        &dir,
        &services,
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("OSCAR_STT_BACKEND", "path".into()),
        ],
        &["telegram", "serve"],
    );
    api.add_file("voice-1", "voice/file_1.oga", b"OggS fake voice");
    api.push_message(
        YURI,
        YURI,
        serde_json::json!({"voice": {"file_id": "voice-1", "duration": 2, "file_size": 15}}),
    );
    wait_for("reply", &|| gw.log(), || {
        api.sent_to(YURI)
            .iter()
            .any(|s| !s.silent && s.text.contains("echo:"))
    });
    let reply = api
        .sent_to(YURI)
        .into_iter()
        .find(|s| s.text.contains("echo:"))
        .unwrap();
    assert!(reply.text.contains("saved at inbox/"), "{}", reply.text);
    assert!(reply.text.contains("not transcribed"), "{}", reply.text);
    // Nothing was sent to a transcription service.
    assert!(
        !log.lock()
            .unwrap()
            .iter()
            .any(|(path, _)| path.ends_with("/audio/transcriptions"))
    );
    let saved: Vec<_> = std::fs::read_dir(dir.join("ws/inbox"))
        .unwrap()
        .filter_map(|e| e.ok())
        .collect();
    assert_eq!(saved.len(), 1);
    assert_eq!(std::fs::read(saved[0].path()).unwrap(), b"OggS fake voice");
}

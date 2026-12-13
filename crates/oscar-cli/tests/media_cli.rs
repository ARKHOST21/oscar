//! Vision and voice through the real binary: `doctor` lines, optional tool
//! registration, `oscar transcribe`, and an image read by a tool reaching
//! the model. Local fakes only.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// Records every request; `/audio/transcriptions` gets a transcript, the
/// model calls `read_file` on `shot.png` once and then answers "seen".
fn services() -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let seen = log.clone();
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
            let (kind, reply) = if path.ends_with("/audio/transcriptions") {
                (
                    "application/json",
                    r#"{"text":"hello from the file"}"#.to_string(),
                )
            } else {
                let request: Value = serde_json::from_slice(&body).unwrap_or_default();
                let after_tool = request["messages"]
                    .as_array()
                    .is_some_and(|m| m.iter().any(|x| x["role"] == "tool"));
                let delta = if after_tool {
                    json!({"choices": [{"delta": {"content": "seen"}, "finish_reason": "stop"}]})
                } else {
                    json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "type": "function",
                        "function": {"name": "read_file", "arguments": "{\"path\":\"shot.png\"}"}}]},
                        "finish_reason": "tool_calls"}]})
                };
                (
                    "text/event-stream",
                    format!("data: {delta}\n\ndata: [DONE]\n\n"),
                )
            };
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                )
                .as_bytes(),
            );
        }
    });
    (url, log)
}

fn setup(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("media-cli-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

fn oscar(
    dir: &std::path::Path,
    url: &str,
    env: &[(&str, &str)],
    args: &[&str],
) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.args(args).output().unwrap()
}

fn tool_names(body: &[u8]) -> Vec<String> {
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    body["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|t| t["function"]["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn doctor_reports_vision_and_voice_without_printing_keys() {
    let dir = setup("doctor");
    let (url, _) = services();

    // Nothing configured: off, with a way to turn each on.
    let out = oscar(&dir, &url, &[], &["doctor"]);
    let doctor = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        doctor.contains("vision      fake sees images: unknown"),
        "{doctor}"
    );
    assert!(doctor.contains("vision_analyze off"), "{doctor}");
    assert!(doctor.contains("tts         off — "), "{doctor}");
    assert!(doctor.contains("stt         off — "), "{doctor}");

    // Configured in config.toml and credentials.env.
    std::fs::write(
        dir.join("home/config.toml"),
        "model_vision = \"yes\"\ntts_backend = \"elevenlabs\"\nstt_backend = \"groq\"\ntts_voice = \"rachel\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("home/credentials.env"),
        "ELEVENLABS_API_KEY=el-SECRET-123\n",
    )
    .unwrap();
    let out = oscar(&dir, &url, &[], &["doctor"]);
    let doctor = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        doctor.contains("sees images: yes (model_vision = yes)"),
        "{doctor}"
    );
    assert!(
        doctor.contains("vision_analyze on (the main model looks)"),
        "{doctor}"
    );
    assert!(doctor.contains("tts         on: elevenlabs"), "{doctor}");
    assert!(doctor.contains("voice rachel"), "{doctor}");
    assert!(
        doctor.contains("stt         NOT ACTIVE: stt_backend is groq but GROQ_API_KEY is not set"),
        "{doctor}"
    );
    assert!(!doctor.contains("el-SECRET-123"), "a key was printed");
}

#[test]
fn media_tools_are_registered_only_when_usable() {
    let dir = setup("tools");
    let (url, log) = services();
    std::fs::write(
        dir.join("ws/shot.png"),
        oscar_tools::image_prep::test_png(20, 10),
    )
    .unwrap();

    let out = oscar(
        &dir,
        &url,
        &[],
        &["run", "look", "--new-session-id", "media-1"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let first = log.lock().unwrap()[0].1.clone();
    let names = tool_names(&first);
    assert!(names.contains(&"read_file".to_string()));
    assert!(!names.contains(&"vision_analyze".to_string()), "{names:?}");
    assert!(!names.contains(&"text_to_speech".to_string()), "{names:?}");

    // The image read_file returned reached the model: a user message with
    // the picture right after the tool result (chat completions).
    let second: Value = serde_json::from_slice(&log.lock().unwrap()[1].1).unwrap();
    let messages = second["messages"].as_array().unwrap();
    let tool = messages.iter().position(|m| m["role"] == "tool").unwrap();
    assert!(
        messages[tool]["content"]
            .as_str()
            .unwrap()
            .contains("PNG, 20×10")
    );
    let follow = &messages[tool + 1];
    assert_eq!(follow["role"], "user");
    assert!(follow["content"].as_array().unwrap().iter().any(|p| {
        p["image_url"]["url"]
            .as_str()
            .is_some_and(|u| u.starts_with("data:image/png;base64,"))
    }));

    // With a vision model and a TTS endpoint, both tools appear.
    log.lock().unwrap().clear();
    let out = oscar(
        &dir,
        &url,
        &[
            ("OSCAR_VISION_MODEL", "looker"),
            ("OSCAR_TTS_BASE_URL", &url),
        ],
        &["run", "look", "--new-session-id", "media-2"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = tool_names(&log.lock().unwrap()[0].1);
    assert!(names.contains(&"vision_analyze".to_string()), "{names:?}");
    assert!(names.contains(&"text_to_speech".to_string()), "{names:?}");

    // A model known not to see gets the path, not the picture.
    log.lock().unwrap().clear();
    let out = oscar(
        &dir,
        &url,
        &[("OSCAR_MODEL_VISION", "no")],
        &["run", "look", "--new-session-id", "media-3"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let second: Value = serde_json::from_slice(&log.lock().unwrap()[1].1).unwrap();
    assert!(!second.to_string().contains("data:image/png"));
    assert!(second.to_string().contains("cannot see images"));
}

#[test]
fn transcribe_prints_the_transcript_or_says_how_to_set_it_up() {
    let dir = setup("transcribe");
    let (url, log) = services();
    let file = dir.join("note.ogg");
    std::fs::write(&file, b"OggS fake").unwrap();

    let out = oscar(&dir, &url, &[], &["transcribe", file.to_str().unwrap()]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("speech-to-text is not configured"), "{err}");

    let out = oscar(
        &dir,
        &url,
        &[("OSCAR_STT_BASE_URL", &url), ("OSCAR_STT_API_KEY", "stt-k")],
        &["transcribe", file.to_str().unwrap()],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "hello from the file"
    );
    let sent = log.lock().unwrap().last().cloned().unwrap();
    assert!(sent.0.ends_with("/audio/transcriptions"));
    assert!(String::from_utf8_lossy(&sent.1).contains("filename=\"note.ogg\""));
}

/// Line chat: an absolute image path pasted into a message goes with it as
/// an image; a file named in prose does not.
#[test]
fn a_pasted_image_path_goes_with_the_message() {
    use std::process::Stdio;
    let dir = setup("paste");
    let (url, log) = services();
    let shot = dir.join("ws/my shot.png");
    std::fs::write(&shot, oscar_tools::image_prep::test_png(30, 20)).unwrap();
    let pasted = format!(
        "what is in {}",
        shot.display().to_string().replace(' ', "\\ ")
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args([
            "--workspace",
            dir.join("ws").to_str().unwrap(),
            "--line",
            "chat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "{pasted}").unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let first: Value = serde_json::from_slice(&log.lock().unwrap()[0].1).unwrap();
    let user = first["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "user")
        .unwrap()
        .clone();
    let parts = user["content"].as_array().expect("text and image parts");
    assert_eq!(parts[0]["text"], pasted.as_str(), "the text stays as typed");
    assert!(
        parts[1]["image_url"]["url"]
            .as_str()
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
}

/// Line chat: an image path alone is a message with that picture, not a
/// command, whether its blanks are escaped or not; a path to nothing is
/// still a command nobody knows.
#[test]
fn a_pasted_image_path_alone_is_a_message() {
    use std::process::Stdio;
    let dir = setup("paste-alone");
    let (url, log) = services();
    let png = oscar_tools::image_prep::test_png(30, 20);
    let shots = dir.join("shots");
    std::fs::create_dir_all(&shots).unwrap();
    for name in [
        "one.png",
        "Screenshot 2026-12-12 at 10.00.02.png",
        "Screenshot 2026-12-12 at 10.00.03.png",
    ] {
        std::fs::write(shots.join(name), &png).unwrap();
    }
    let at = |name: &str| shots.join(name).display().to_string();
    let lines = [
        at("one.png"),
        at("Screenshot 2026-12-12 at 10.00.02.png").replace(' ', "\\ "),
        at("Screenshot 2026-12-12 at 10.00.03.png"),
        at("gone.png"),
    ];
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args([
            "--workspace",
            dir.join("ws").to_str().unwrap(),
            "--line",
            "chat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for line in &lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");

    // Each of the three went to the model with its text as typed and its
    // picture.
    let users: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .filter_map(|(_, body)| serde_json::from_slice::<Value>(body).ok())
        .flat_map(|request| request["messages"].as_array().cloned().unwrap_or_default())
        .filter(|m| m["role"] == "user")
        .collect();
    for line in &lines[..3] {
        let sent = users
            .iter()
            .find(|m| m["content"][0]["text"] == line.as_str())
            .unwrap_or_else(|| panic!("{line} was not sent with a picture: {stderr}"));
        assert!(
            sent["content"][1]["image_url"]["url"]
                .as_str()
                .unwrap()
                .starts_with("data:image/png;base64,")
        );
    }
    assert!(
        !users.iter().any(|m| m.to_string().contains("gone.png")),
        "a path to nothing is not a message"
    );
    // A command is read in any case: the path comes back in lower case.
    assert!(
        stderr
            .to_lowercase()
            .contains(&format!("unknown command {}", at("gone.png")).to_lowercase()),
        "{stderr}"
    );
}

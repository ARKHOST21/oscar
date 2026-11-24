//! `image_generate` through the real binary: registered only when an image
//! backend is configured, asks for approval (auto approves it with an audit
//! line, never refuses it), saves into the workspace, and the Matrix
//! gateway posts the image. Local fakes only.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use base64::Engine;
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Log = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// The model and the images endpoint. The model calls `image_generate`
/// when asked to draw, then says what the tool said.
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
                let (kind, reply) = if path.ends_with("/images/generations") {
                    let png = oscar_tools::image_prep::test_png(8, 8);
                    let b64 = base64::engine::general_purpose::STANDARD.encode(png);
                    (
                        "application/json",
                        json!({"data": [{"b64_json": b64}]}).to_string(),
                    )
                } else {
                    ("text/event-stream", model_reply(&body))
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                        reply.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    (url, log)
}

fn model_reply(body: &[u8]) -> String {
    let body: Value = serde_json::from_slice(body).unwrap_or_default();
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let chunk = |delta: Value| {
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            json!({"choices": [{"delta": delta}]})
        )
    };
    if let Some(last) = messages.last().filter(|m| m["role"] == "tool") {
        return chunk(json!({"content": last["content"]}));
    }
    let tools: Vec<String> = body["tools"]
        .as_array()
        .map(|t| {
            t.iter()
                .filter_map(|t| t["function"]["name"].as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    if !tools.iter().any(|t| t == "image_generate") {
        return chunk(json!({"content": "no image tool"}));
    }
    chunk(
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function", "function": {
        "name": "image_generate",
        "arguments": json!({"prompt": "a red fox in the snow", "size": "1024x1024"}).to_string()}}]}),
    )
}

fn dir(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("image-cli-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

fn oscar(dir: &std::path::Path, url: &str, image: bool, args: &[&str]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "sk-image-cli-secret")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    if image {
        cmd.env("OSCAR_IMAGE_BACKEND", "openai")
            .env("OSCAR_IMAGE_BASE_URL", url)
            .env("OSCAR_IMAGE_MODEL", "fake-image");
    }
    cmd.args(args).output().unwrap()
}

fn text(out: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| {
        panic!(
            "stdout: {stdout}\nstderr: {}",
            String::from_utf8_lossy(&out.stderr)
        )
    });
    v["text"].as_str().unwrap_or_default().to_string()
}

fn image_requests(log: &Log) -> Vec<Value> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|(p, _)| p.ends_with("/images/generations"))
        .map(|(_, b)| serde_json::from_slice(b).unwrap())
        .collect()
}

#[test]
fn auto_approval_generates_and_saves_the_image_with_an_audit_line() {
    let d = dir("auto");
    let (url, log) = services();
    let out = oscar(
        &d,
        &url,
        true,
        &["run", "draw", "--json", "--approve", "auto"],
    );
    let reply = text(&out);
    assert!(reply.contains("Saved the image to"), "{reply}");
    let requests = image_requests(&log);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0]["prompt"], "a red fox in the snow");
    assert_eq!(requests[0]["model"], "fake-image");
    let saved: Vec<_> = std::fs::read_dir(d.join("ws/images"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(saved.len(), 1);
    assert!(
        saved[0]
            .to_string_lossy()
            .ends_with("a-red-fox-in-the-snow.png")
    );
    let audit = std::fs::read_to_string(d.join("home/audit/approvals.jsonl")).unwrap();
    assert!(
        audit.contains("\"tool\":\"image_generate\"") && audit.contains("red fox"),
        "{audit}"
    );
}

#[test]
fn approve_never_refuses_and_nothing_is_paid_for() {
    let d = dir("never");
    let (url, log) = services();
    let out = oscar(
        &d,
        &url,
        true,
        &["run", "draw", "--json", "--approve", "never"],
    );
    let reply = text(&out);
    assert!(reply.contains("denied"), "{reply}");
    assert!(image_requests(&log).is_empty());
    assert!(!d.join("ws/images").exists());
}

#[test]
fn the_tool_exists_only_when_configured_and_doctor_says_why() {
    let d = dir("off");
    let (url, log) = services();
    let out = oscar(
        &d,
        &url,
        false,
        &["run", "draw", "--json", "--approve", "auto"],
    );
    assert_eq!(text(&out), "no image tool");
    assert!(image_requests(&log).is_empty());

    let off = oscar(&d, &url, false, &["doctor"]);
    let off = String::from_utf8_lossy(&off.stdout);
    assert!(off.contains("image       off — set image_backend"), "{off}");
    let on = oscar(&d, &url, true, &["doctor"]);
    let on = String::from_utf8_lossy(&on.stdout);
    assert!(
        on.contains("image       on: image_generate with openai fake-image at"),
        "{on}"
    );
    assert!(
        !on.contains("sk-image-cli-secret"),
        "no key in doctor output: {on}"
    );
}

struct Gateway(Child, oscar_testkit::TempDir);

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn the_matrix_gateway_posts_the_generated_image() {
    const ROOM: &str = "!room:test";
    const OSCAR: &str = "@oscar:test";
    const YURI: &str = "@yuri:test";
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let (url, _log) = services();
    let d = dir("matrix");
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &d)
        .env("OSCAR_HOME", d.join("home"))
        .env("OSCAR_WORKSPACE", d.join("ws"))
        .env("OPENAI_API_KEY", "sk-image-cli-secret")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_APPROVE", "auto")
        .env("OSCAR_IMAGE_BACKEND", "openai")
        .env("OSCAR_IMAGE_BASE_URL", &url)
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(d.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    let gw = Gateway(child, d);
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": "draw me a fox"}),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let image = loop {
        let posted: Vec<Value> = hs
            .timeline(ROOM)
            .into_iter()
            .filter(|e| e["sender"] == OSCAR && e["content"]["msgtype"] == "m.image")
            .collect();
        if let Some(first) = posted.first() {
            break first.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no m.image from oscar; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(150));
    };
    assert_eq!(image["content"]["info"]["mimetype"], "image/png");
    let (bytes, kind) = hs.media(image["content"]["url"].as_str().unwrap()).unwrap();
    assert_eq!(bytes, oscar_tools::image_prep::test_png(8, 8));
    assert_eq!(kind, "image/png");
}

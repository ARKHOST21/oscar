//! `!rollback` through the real Matrix gateway: it lists the automatic
//! checkpoints, and restoring one asks in the room like any write.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// Makes the given tool calls one per request, then answers "done".
fn scripted_model(calls: Vec<(&'static str, serde_json::Value)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let calls = std::sync::Arc::new(calls);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let calls = calls.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        return;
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
                let start = buf.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                let body: serde_json::Value =
                    serde_json::from_slice(&buf[start..]).unwrap_or_default();
                let done = body["messages"]
                    .as_array()
                    .map(|m| m.iter().filter(|x| x["role"] == "tool").count())
                    .unwrap_or(0);
                let delta = match calls.get(done) {
                    Some((name, args)) => serde_json::json!({"tool_calls":[{"index":0,
                        "id": format!("c{done}"),
                        "function":{"name": name, "arguments": args.to_string()}}]}),
                    None => serde_json::json!({"content": "done"}),
                };
                let chunk = serde_json::json!({"choices": [{"delta": delta}]});
                let out = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let _ = stream.write_all(
                    format!("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}", out.len()).as_bytes(),
                );
            });
        }
    });
    url
}

struct Gateway(Child, oscar_testkit::TempDir);

impl Drop for Gateway {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(hs: &FakeHomeserver, model_url: String) -> Gateway {
    let dir = oscar_testkit::TempDir::new("matrix-rollback");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model_url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        // Approvals are asked in the room: `ask` (the default is `auto`).
        .env("OSCAR_APPROVE", "ask")
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    Gateway(child, dir)
}

fn say(hs: &FakeHomeserver, text: &str) {
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": text}),
    );
}

fn react(hs: &FakeHomeserver, event: &serde_json::Value, key: &str) {
    hs.inject(
        ROOM,
        YURI,
        "m.reaction",
        serde_json::json!({"m.relates_to": {"rel_type": "m.annotation",
            "event_id": event["event_id"], "key": key}}),
    );
}

/// Oscar's messages whose body satisfies `pred`, oldest first.
fn from_oscar(hs: &FakeHomeserver, pred: impl Fn(&str) -> bool) -> Vec<serde_json::Value> {
    hs.timeline(ROOM)
        .into_iter()
        .filter(|e| {
            e["sender"] == OSCAR
                && e["type"] == "m.room.message"
                && pred(e["content"]["body"].as_str().unwrap_or(""))
        })
        .collect()
}

/// Wait until Oscar has posted `count` messages matching `pred`; the last.
fn wait_for(
    hs: &FakeHomeserver,
    gw: &Gateway,
    what: &str,
    count: usize,
    pred: impl Fn(&str) -> bool,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let found = from_oscar(hs, &pred);
        if found.len() >= count {
            return found[count - 1].clone();
        }
        assert!(
            Instant::now() < deadline,
            "no {what}; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn rollback_lists_and_restores_after_asking_in_the_room() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let model = scripted_model(vec![(
        "write_file",
        serde_json::json!({"path": "a.txt", "content": "new file"}),
    )]);
    let gw = start(&hs, model);
    let file = gw.1.join("ws/a.txt");

    // A turn that writes a file (approved in the room).
    say(&hs, "write it");
    let prompt = wait_for(&hs, &gw, "write approval", 1, |b| {
        b.starts_with("Approval needed for write_file")
    });
    react(&hs, &prompt, "✅");
    wait_for(&hs, &gw, "the reply", 1, |b| b == "done");
    assert!(file.exists());

    // The listing names the file.
    say(&hs, "!rollback");
    let list = wait_for(&hs, &gw, "the listing", 1, |b| {
        b.starts_with("Recent checkpoints")
    });
    let body = list["content"]["body"].as_str().unwrap();
    assert!(body.contains("1. ") && body.contains("a.txt"), "{body}");
    assert!(body.contains("!rollback <number or id>"), "{body}");

    // Restoring asks; a refusal restores nothing.
    say(&hs, "!rollback 1");
    let ask = |n| {
        wait_for(&hs, &gw, "restore approval", n, |b| {
            b.starts_with("Approval needed for checkpoint")
        })
    };
    let first = ask(1);
    react(&hs, &first, "❌");
    wait_for(&hs, &gw, "the refusal", 1, |b| {
        b.starts_with("Nothing restored")
    });
    assert!(file.exists(), "a refused restore changes nothing");

    // Approved: the file the turn created is removed again.
    say(&hs, "!rollback 1");
    let second = ask(2);
    react(&hs, &second, "✅");
    let done = wait_for(&hs, &gw, "the restore", 1, |b| b.starts_with("Restored"));
    let body = done["content"]["body"].as_str().unwrap();
    assert!(body.contains("removed 1 file(s)"), "{body}");
    assert!(!file.exists());
}

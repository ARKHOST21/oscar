//! Room commands through the real gateway: `oscar matrix serve` against the
//! fake homeserver and a scripted model, in a plaintext room.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use fake_homeserver::FakeHomeserver;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// Answers "echo: <last user text>"; holds requests mentioning "slow" for 8 s.
fn model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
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
                let last = body["messages"]
                    .as_array()
                    .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("")
                    .to_string();
                if last.contains("slow") {
                    std::thread::sleep(Duration::from_secs(8));
                }
                let chunk = serde_json::json!({"choices": [{"delta": {"content": format!("echo: {last}")}}]});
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

fn start(hs: &FakeHomeserver, tag: &str) -> Gateway {
    let dir = oscar_testkit::TempDir::new(&format!("matrix-cmd-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model())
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

/// Send as yuri and wait for the next reply from oscar.
fn ask(hs: &FakeHomeserver, gw: &Gateway, text: &str) -> String {
    let before = hs
        .timeline(ROOM)
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .count();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": text}),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let replies: Vec<String> = hs
            .timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
            .collect();
        if replies.len() > before {
            return replies[before].clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {text:?}; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn room_commands_answer_without_the_model() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start(&hs, "basic");
    assert!(ask(&hs, &gw, "!help").contains("!new"));
    assert_eq!(ask(&hs, &gw, "hello"), "echo: hello");
    let status = ask(&hs, &gw, "!status");
    assert!(
        status.contains("fake") && status.contains("messages"),
        "{status}"
    );
    assert_eq!(
        ask(&hs, &gw, "!undo"),
        "Removed your last message and my reply."
    );
    assert_eq!(ask(&hs, &gw, "!undo"), "Nothing to undo.");
    assert_eq!(ask(&hs, &gw, "again"), "echo: again");
    assert_eq!(
        ask(&hs, &gw, "!retry"),
        "echo: again",
        "retry asks the last message again"
    );
    assert!(ask(&hs, &gw, "!new").starts_with("Started a new conversation"));
    assert!(
        ask(&hs, &gw, "!usage").contains("0 prompt"),
        "a new conversation starts empty"
    );
    assert_eq!(
        ask(&hs, &gw, "!wow that worked"),
        "echo: !wow that worked",
        "unknown ! is chat"
    );
    assert_eq!(ask(&hs, &gw, "!stop"), "Nothing is running right now.");
    assert_eq!(
        ask(&hs, &gw, "!approve"),
        "Nothing is waiting for approval."
    );
}

#[test]
fn stop_cuts_a_running_turn_short() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start(&hs, "stop");
    assert_eq!(ask(&hs, &gw, "warm up"), "echo: warm up");
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "a slow question"}),
    );
    std::thread::sleep(Duration::from_millis(1500));
    let started = Instant::now();
    let before = hs
        .timeline(ROOM)
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .count();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "!stop"}),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    let reply = loop {
        let replies: Vec<String> = hs
            .timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
            .collect();
        if replies.len() > before {
            break replies[before].clone();
        }
        assert!(Instant::now() < deadline, "no reply after !stop");
        std::thread::sleep(Duration::from_millis(100));
    };
    assert_eq!(reply, "Stopped.");
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "stopped before the slow answer arrived"
    );
    // The room keeps working afterwards.
    assert_eq!(ask(&hs, &gw, "still there?"), "echo: still there?");
}

#[test]
fn markdown_replies_carry_html_for_matrix_clients() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start(&hs, "md");
    assert_eq!(
        ask(&hs, &gw, "**bold** and `code`"),
        "echo: **bold** and `code`"
    );
    let reply = hs
        .timeline(ROOM)
        .into_iter()
        .rev()
        .find(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .unwrap();
    assert_eq!(reply["content"]["format"], "org.matrix.custom.html");
    let html = reply["content"]["formatted_body"].as_str().unwrap();
    assert!(
        html.contains("<strong>bold</strong>") && html.contains("<code>code</code>"),
        "{html}"
    );
    // Plain prose stays plain.
    ask(&hs, &gw, "plain words");
    let plain = hs
        .timeline(ROOM)
        .into_iter()
        .rev()
        .find(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .unwrap();
    assert!(plain["content"].get("formatted_body").is_none());
}

/// Asks for `write_file` a.txt, then b.txt, then answers "done".
fn two_writes_model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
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
                let tools = body["messages"]
                    .as_array()
                    .map(|m| m.iter().filter(|x| x["role"] == "tool").count())
                    .unwrap_or(0);
                let delta = match tools {
                    0 => serde_json::json!({"tool_calls":[{"index":0,"id":"w1","function":{
                        "name":"write_file","arguments":"{\"path\":\"a.txt\",\"content\":\"a\"}"}}]}),
                    1 => serde_json::json!({"tool_calls":[{"index":0,"id":"w2","function":{
                        "name":"write_file","arguments":"{\"path\":\"b.txt\",\"content\":\"b\"}"}}]}),
                    _ => serde_json::json!({"content": "done"}),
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

#[test]
fn allow_for_the_session_is_a_pill_and_stops_the_second_prompt() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = oscar_testkit::TempDir::new("matrix-session");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", two_writes_model())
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
    let gw = Gateway(child, dir);

    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "write two files"}),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    let approval = loop {
        if let Some(e) = hs.timeline(ROOM).into_iter().find(|e| {
            e["sender"] == OSCAR
                && e["content"]["body"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("Approval needed for write_file")
        }) {
            break e;
        }
        assert!(
            Instant::now() < deadline,
            "no approval prompt; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    let target = approval["event_id"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(500));
    let pills: Vec<String> = hs
        .timeline(ROOM)
        .iter()
        .filter(|e| {
            e["type"] == "m.reaction"
                && e["sender"] == OSCAR
                && e["content"]["m.relates_to"]["event_id"] == target.as_str()
        })
        .filter_map(|e| {
            e["content"]["m.relates_to"]["key"]
                .as_str()
                .map(str::to_string)
        })
        .collect();
    assert_eq!(pills, vec!["✅", "🔁", "❌"], "pre-seeded options");

    hs.inject(
        ROOM,
        YURI,
        "m.reaction",
        serde_json::json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": target, "key": "🔁"}}),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let done = hs
            .timeline(ROOM)
            .iter()
            .any(|e| e["sender"] == OSCAR && e["content"]["body"] == "done");
        if done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no final reply; log:\n{}",
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let prompts = hs
        .timeline(ROOM)
        .iter()
        .filter(|e| {
            e["sender"] == OSCAR
                && e["content"]["body"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("Approval needed")
        })
        .count();
    assert_eq!(
        prompts, 1,
        "the second write_file was covered by the session grant"
    );

    // Live activity: one m.notice, kept current with m.replace edits, each
    // call with its path (never the file's content).
    let timeline = hs.timeline(ROOM);
    let activity: Vec<&serde_json::Value> = timeline
        .iter()
        .filter(|e| {
            e["sender"] == OSCAR
                && e["content"]["msgtype"] == "m.notice"
                && e["content"]["m.relates_to"]["rel_type"] != "m.replace"
                && e["content"]["body"]
                    .as_str()
                    .unwrap_or("")
                    .contains("write_file")
        })
        .collect();
    assert_eq!(activity.len(), 1, "one activity message: {timeline:?}");
    let id = activity[0]["event_id"].as_str().unwrap();
    let last = timeline
        .iter()
        .rev()
        .find(|e| {
            e["content"]["m.relates_to"]["rel_type"] == "m.replace"
                && e["content"]["m.relates_to"]["event_id"] == id
        })
        .expect("edited as the turn ran");
    let body = last["content"]["m.new_content"]["body"].as_str().unwrap();
    assert_eq!(body.matches("✏️ write_file: \"").count(), 2, "{body}");
    assert!(body.contains("✏️ write_file: \"a.txt\" ✓"), "{body}");
    assert!(body.contains("✏️ write_file: \"b.txt\" ✓"), "{body}");
    assert!(
        !body.contains("content"),
        "the path, not the arguments: {body}"
    );
    assert_eq!(std::fs::read_to_string(gw.1.join("ws/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(gw.1.join("ws/b.txt")).unwrap(), "b");
}

#[test]
fn skill_proposals_are_listed_accepted_and_rejected_from_the_room() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start(&hs, "proposals");
    assert_eq!(ask(&hs, &gw, "!proposals"), "No skill proposals waiting.");

    // Two proposals, as the background reviewer would write them.
    let dir = gw.1.join("home/skills/.proposals");
    std::fs::create_dir_all(&dir).unwrap();
    for (id, name) in [("p-one", "deploy-web"), ("p-two", "rotate-logs")] {
        let proposal = serde_json::json!({
            "id": id, "kind": "Create", "name": name,
            "description": "Deploy the web app with the ship script.",
            "body": "# Deploy\n\n## When to Use\n- Deploying the web app.\n\n## Procedure\n1. Run `./ship.sh`.\n2. Check the health URL.\n",
            "diff": "", "scores": {"reusability": 4, "generality": 3, "verifiability": 4, "novelty": 3},
            "rationale": "repeated procedure", "created_at": "2026-11-22T20:00:00Z"
        });
        std::fs::write(dir.join(format!("{id}.json")), proposal.to_string()).unwrap();
    }
    // A few waiting: each comes with its choices, then a line about them.
    let first = ask(&hs, &gw, "!proposals");
    assert!(first.starts_with("📚 new skill waiting: "), "{first}");
    let deadline = Instant::now() + Duration::from_secs(30);
    let bodies = || -> Vec<String> {
        hs.timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
            .collect()
    };
    while !bodies()
        .iter()
        .any(|b| b.starts_with("2 skill proposal(s) waiting"))
    {
        assert!(Instant::now() < deadline, "{:?}", bodies());
        std::thread::sleep(Duration::from_millis(100));
    }
    for (id, name) in [("p-one", "deploy-web"), ("p-two", "rotate-logs")] {
        assert!(
            bodies()
                .iter()
                .any(|b| b.starts_with(&format!(
                    "📚 new skill waiting: {name} ({id}): Deploy the web app"
                )) && b.ends_with(&format!("(or type !accept {id} / !reject {id})"))),
            "{:?}",
            bodies()
        );
    }

    let accepted = ask(&hs, &gw, "!accept p-one");
    assert!(accepted.starts_with("Accepted `p-one`"), "{accepted}");
    assert!(gw.1.join("home/skills/deploy-web/SKILL.md").exists());

    assert_eq!(ask(&hs, &gw, "!reject p-two"), "Rejected `p-two`.");
    assert_eq!(ask(&hs, &gw, "!proposals"), "No skill proposals waiting.");
    assert!(ask(&hs, &gw, "!accept p-nope").contains("could not accept"));
    assert!(ask(&hs, &gw, "!help").contains("!proposals"));
}

/// Calls `clarify` once, then answers with what the user chose.
fn clarify_model() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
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
                // Only this turn counts: a tool result after the last user message.
                let tool_result = body["messages"]
                    .as_array()
                    .and_then(|m| m.last().filter(|x| x["role"] == "tool").cloned());
                let delta = match tool_result {
                    None => serde_json::json!({"tool_calls":[{"index":0,"id":"q1","function":{
                        "name":"clarify","arguments":"{\"questions\":[{\"question\":\"Deploy where?\",\"choices\":[\"staging\",\"production\"]}]}"}}]}),
                    Some(t) => {
                        let v: serde_json::Value =
                            serde_json::from_str(t["content"].as_str().unwrap_or("{}"))
                                .unwrap_or_default();
                        serde_json::json!({"content": format!(
                            "answer: {} ({})",
                            v["responses"][0]["user_response"].as_str().unwrap_or("-"),
                            v["outcome"].as_str().unwrap_or("-")
                        )})
                    }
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

fn start_with(hs: &FakeHomeserver, tag: &str, model_url: String) -> Gateway {
    start_env(hs, tag, model_url, &[])
}

fn start_env(hs: &FakeHomeserver, tag: &str, model_url: String, extra: &[(&str, &str)]) -> Gateway {
    let dir = oscar_testkit::TempDir::new(&format!("matrix-cmd-{tag}"));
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
        .envs(extra.iter().copied())
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    Gateway(child, dir)
}

fn wait_for(
    hs: &FakeHomeserver,
    gw: &Gateway,
    what: &str,
    pred: impl Fn(&serde_json::Value) -> bool,
) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(e) = hs.timeline(ROOM).into_iter().find(|e| pred(e)) {
            return e;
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
fn clarify_asks_in_the_room_and_a_pill_or_a_reply_answers() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start_with(&hs, "clarify", clarify_model());

    // Answered with a number pill.
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "deploy it"}),
    );
    let question = wait_for(&hs, &gw, "question", |e| {
        e["sender"] == OSCAR
            && e["content"]["body"]
                .as_str()
                .unwrap_or("")
                .contains("Deploy where?")
    });
    let body = question["content"]["body"].as_str().unwrap();
    assert!(
        body.contains("1️⃣ staging") && body.contains("2️⃣ production"),
        "{body}"
    );
    let target = question["event_id"].as_str().unwrap().to_string();
    std::thread::sleep(Duration::from_millis(400));
    hs.inject(
        ROOM,
        YURI,
        "m.reaction",
        serde_json::json!({"m.relates_to": {"rel_type": "m.annotation", "event_id": target, "key": "2️⃣"}}),
    );
    wait_for(&hs, &gw, "answer reply", |e| {
        e["sender"] == OSCAR && e["content"]["body"] == "answer: production (submitted)"
    });

    // Answered with a typed reply, which does not start a new turn.
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "again"}),
    );
    let before = hs.timeline(ROOM).len();
    wait_for(&hs, &gw, "second question", |e| {
        e["sender"] == OSCAR
            && e["content"]["body"]
                .as_str()
                .unwrap_or("")
                .contains("Deploy where?")
            && e["event_id"] != target.as_str()
    });
    std::thread::sleep(Duration::from_millis(400));
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "the test box"}),
    );
    wait_for(&hs, &gw, "typed answer reply", |e| {
        e["sender"] == OSCAR && e["content"]["body"] == "answer: the test box (submitted)"
    });
    std::thread::sleep(Duration::from_millis(800));
    let replies_after: Vec<String> = hs.timeline(ROOM)[before..]
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
        .collect();
    assert!(
        !replies_after
            .iter()
            .any(|r| r.contains("the test box") && r.contains("Deploy where?")),
        "the reply was not treated as a new message: {replies_after:?}"
    );
    assert_eq!(
        replies_after
            .iter()
            .filter(|r| r.contains("Deploy where?"))
            .count(),
        1,
        "{replies_after:?}"
    );
}

#[test]
fn a_turn_marks_the_message_working_then_done() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start(&hs, "marks");
    assert_eq!(ask(&hs, &gw, "hello"), "echo: hello");
    let asked = hs
        .timeline(ROOM)
        .into_iter()
        .find(|e| e["sender"] == YURI && e["content"]["body"] == "hello")
        .unwrap();
    let target = asked["event_id"].as_str().unwrap().to_string();
    let deadline = Instant::now() + Duration::from_secs(10);
    let keys = loop {
        let keys: Vec<String> = hs
            .timeline(ROOM)
            .iter()
            .filter(|e| {
                e["type"] == "m.reaction"
                    && e["sender"] == OSCAR
                    && e["content"]["m.relates_to"]["event_id"] == target.as_str()
            })
            .filter_map(|e| {
                e["content"]["m.relates_to"]["key"]
                    .as_str()
                    .map(String::from)
            })
            .collect();
        if keys.contains(&"✅".to_string()) || Instant::now() > deadline {
            break keys;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        keys.contains(&"👀".to_string()),
        "👀 while working: {keys:?}"
    );
    assert!(keys.contains(&"✅".to_string()), "✅ when done: {keys:?}");
}

/// Makes the given tool calls one per request, then answers "done".
fn scripted_model(calls: Vec<(&'static str, serde_json::Value)>) -> String {
    talking_model(
        calls
            .into_iter()
            .map(|(name, args)| (None, name, args))
            .collect(),
    )
}

/// Like [`scripted_model`], each call optionally with text written before
/// it (the model saying what it is about to do).
fn talking_model(calls: Vec<(Option<&'static str>, &'static str, serde_json::Value)>) -> String {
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
                    Some((said, name, args)) => {
                        let mut delta = serde_json::json!({"tool_calls":[{"index":0,
                            "id": format!("c{done}"),
                            "function":{"name": name, "arguments": args.to_string()}}]});
                        if let Some(text) = said {
                            delta["content"] = (*text).into();
                        }
                        delta
                    }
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

#[test]
fn auto_mode_runs_what_is_not_dangerous_and_asks_for_the_rest() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let model = scripted_model(vec![
        (
            "write_file",
            serde_json::json!({"path": "a.txt", "content": "a"}),
        ),
        (
            "write_file",
            serde_json::json!({"path": "b.txt", "content": "b"}),
        ),
        (
            "bash",
            serde_json::json!({"command": "git reset --hard HEAD~3"}),
        ),
    ]);
    let gw = start_env(&hs, "auto", model, &[("OSCAR_APPROVE", "auto")]);
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "tidy up"}),
    );

    let prompt = wait_for(&hs, &gw, "approval prompt", |e| {
        e["sender"] == OSCAR
            && e["content"]["body"]
                .as_str()
                .unwrap_or("")
                .starts_with("Approval needed")
    });
    let body = prompt["content"]["body"].as_str().unwrap();
    assert!(
        body.starts_with("Approval needed for bash") && body.contains("git reset --hard"),
        "only the dangerous command asks: {body}"
    );
    // Dangerous: it can be allowed for the session, the prompt says what
    // that covers (its kind of danger) and for how long, and never offers
    // always.
    assert!(
        body.contains(
            "🔁 allow git reset --hard discards uncommitted work for the rest of the session\n"
        ),
        "{body}"
    );
    assert!(!body.contains("📌"), "{body}");
    assert!(
        body.contains(
            "⏳ 5 min to answer, then I go on without it, and you can still answer later."
        ),
        "{body}"
    );
    assert!(
        body.contains("discards uncommitted work"),
        "the reason: {body}"
    );
    assert_eq!(std::fs::read_to_string(gw.1.join("ws/a.txt")).unwrap(), "a");
    assert_eq!(std::fs::read_to_string(gw.1.join("ws/b.txt")).unwrap(), "b");

    hs.inject(
        ROOM,
        YURI,
        "m.reaction",
        serde_json::json!({"m.relates_to": {"rel_type": "m.annotation",
            "event_id": prompt["event_id"], "key": "❌"}}),
    );
    wait_for(&hs, &gw, "final reply", |e| {
        e["sender"] == OSCAR && e["content"]["body"] == "done"
    });
    let prompts = hs
        .timeline(ROOM)
        .iter()
        .filter(|e| {
            e["sender"] == OSCAR
                && e["content"]["body"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("Approval needed")
        })
        .count();
    assert_eq!(prompts, 1);

    let audit =
        std::fs::read_to_string(gw.1.join("home/audit/approvals.jsonl")).expect("audit log");
    let lines: Vec<serde_json::Value> = audit
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{audit}");
    assert!(
        lines
            .iter()
            .all(|l| l["event"] == "auto_approved" && l["tool"] == "write_file")
    );
}

#[test]
fn the_session_option_says_it_covers_one_exact_command() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let model = scripted_model(vec![(
        "bash",
        serde_json::json!({"command": "touch made.txt"}),
    )]);
    let gw = start_with(&hs, "scope", model);
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "make a file"}),
    );
    let prompt = wait_for(&hs, &gw, "approval prompt", |e| {
        e["sender"] == OSCAR
            && e["content"]["body"]
                .as_str()
                .unwrap_or("")
                .starts_with("Approval needed for bash")
    });
    let body = prompt["content"]["body"].as_str().unwrap();
    assert!(
        body.contains("🔁 allow this exact command for the rest of the session"),
        "{body}"
    );
}

#[test]
fn text_before_a_call_is_followed_by_the_calls_it_introduces() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let model = talking_model(vec![
        (
            Some("Let me look at the workspace:"),
            "bash",
            serde_json::json!({"command": "echo hello"}),
        ),
        (None, "bash", serde_json::json!({"command": "ls\npwd"})),
        (
            Some("And the notes:"),
            "read_file",
            serde_json::json!({"path": "notes.txt"}),
        ),
    ]);
    let gw = start_env(
        &hs,
        "activity",
        model,
        &[("OSCAR_APPROVE", "auto"), ("OSCAR_CLEANUP_PROGRESS", "on")],
    );
    std::fs::write(gw.1.join("ws/notes.txt"), "milk").unwrap();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "look around"}),
    );
    wait_for(&hs, &gw, "final reply", |e| {
        e["sender"] == OSCAR && e["content"]["body"] == "done"
    });

    // Oscar's messages in order (edits apart), each as last edited.
    let timeline = hs.timeline(ROOM);
    let ours = |e: &&serde_json::Value| e["sender"] == OSCAR && e["type"] == "m.room.message";
    let shown: Vec<(String, serde_json::Value)> = timeline
        .iter()
        .filter(ours)
        .filter(|e| e["content"]["m.relates_to"]["rel_type"] != "m.replace")
        .map(|e| {
            let id = e["event_id"].as_str().unwrap().to_string();
            let last = timeline
                .iter()
                .rev()
                .filter(ours)
                .find(|r| {
                    r["content"]["m.relates_to"]["event_id"] == id.as_str()
                        && r["content"]["m.relates_to"]["rel_type"] == "m.replace"
                })
                .map(|r| r["content"]["m.new_content"].clone())
                .unwrap_or_else(|| e["content"].clone());
            (id, last)
        })
        .collect();
    let bodies: Vec<&str> = shown
        .iter()
        .map(|(_, c)| c["body"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(bodies.len(), 5, "{bodies:#?}");
    assert_eq!(bodies[0], "Let me look at the workspace:");
    assert!(
        bodies[1].starts_with("💻 bash\n`echo hello` ✓ ") && bodies[1].contains("\n`ls ...` ✓ "),
        "both commands under the text, one header: {bodies:#?}"
    );
    assert_eq!(bodies[2], "And the notes:");
    assert!(
        bodies[3].starts_with("📖 read_file: \"notes.txt\" ✓ "),
        "{bodies:#?}"
    );
    assert_eq!(bodies[4], "done");
    let html = shown[1].1["formatted_body"].as_str().unwrap_or("");
    assert!(html.contains("<code>echo hello</code>"), "{html}");

    // Cleaned up after the reply: both activity messages, not the text.
    let deadline = Instant::now() + Duration::from_secs(30);
    let cleaned = || {
        let redacted = hs.redacted(ROOM);
        redacted.contains(&shown[1].0) && redacted.contains(&shown[3].0)
    };
    while !cleaned() {
        assert!(
            Instant::now() < deadline,
            "activity not cleaned up: {:?}; log:\n{}",
            hs.redacted(ROOM),
            std::fs::read_to_string(gw.1.join("serve.log")).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    for kept in [&shown[0].0, &shown[2].0, &shown[4].0] {
        assert!(!hs.redacted(ROOM).contains(kept), "{kept} kept");
    }
}

/// Schedules a job on "schedule it" (and runs it), answers a job's turn
/// with "job says hi", and echoes the whole user message otherwise.
fn jobs_model() -> String {
    chat_support::scripted(|body| {
        let user = chat_support::last_user(body);
        let tools: Vec<String> = body["messages"]
            .as_array()
            .map(|m| {
                m.iter()
                    .filter(|x| x["role"] == "tool")
                    .map(|x| x["content"].as_str().unwrap_or("").to_string())
                    .collect()
            })
            .unwrap_or_default();
        let call = |id: &str, args: serde_json::Value| {
            serde_json::json!({"tool_calls": [{"index": 0, "id": id, "function": {
                "name": "cronjob", "arguments": args.to_string()}}]})
        };
        if user.starts_with("[Scheduled job") {
            return serde_json::json!({"content": "job says hi"});
        }
        if user.contains("schedule it") {
            return match tools.len() {
                0 => call(
                    "c1",
                    serde_json::json!({"action": "create", "name": "Greeter",
                                       "schedule": "every 2h", "prompt": "Say hi."}),
                ),
                1 => {
                    let created: serde_json::Value =
                        serde_json::from_str(&tools[0]).unwrap_or_default();
                    let id = created["created"]["id"].as_str().unwrap_or("none");
                    call("c2", serde_json::json!({"action": "run", "job_id": id}))
                }
                _ => serde_json::json!({"content": "scheduled"}),
            };
        }
        serde_json::json!({"content": format!("echo: {user}")})
    })
}

/// "Reply in thread" under a job's result (the room becomes
/// `<room>/<result>`, the reply points at the result): the result goes
/// with it, as with a plain reply.
#[test]
fn a_reply_in_the_thread_under_a_result_carries_it() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = oscar_testkit::TempDir::new("matrix-cmd-job-thread");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", jobs_model())
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        .env("OSCAR_APPROVE", "auto")
        .args(["gateway", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            std::fs::File::create(dir.join("serve.log")).unwrap(),
        ))
        .spawn()
        .unwrap();
    let gw = Gateway(child, dir);
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "schedule it"}),
    );
    let result = wait_for(&hs, &gw, "the job's result", |e| {
        e["sender"] == OSCAR
            && e["content"]["body"]
                .as_str()
                .is_some_and(|b| b.contains("job says hi"))
    });
    let root = result["event_id"].as_str().unwrap().to_string();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "why so?", "m.relates_to": {
            "rel_type": "m.thread", "event_id": root, "is_falling_back": true,
            "m.in_reply_to": {"event_id": root}}}),
    );
    let answer = wait_for(&hs, &gw, "the answer in the thread", |e| {
        e["sender"] == OSCAR
            && e["content"]["m.relates_to"]["event_id"] == root.as_str()
            && e["content"]["body"]
                .as_str()
                .is_some_and(|b| b.contains("why so?"))
    });
    let body = answer["content"]["body"].as_str().unwrap();
    assert!(
        body.contains("replying to the result of the scheduled job")
            && body.contains("job says hi"),
        "{body}"
    );
}

/// A reply to one of Oscar's answers (a client sends only the event id, no
/// quote): the model gets that answer quoted before the reply.
#[test]
fn a_reply_to_an_answer_carries_that_answer_to_the_model() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let gw = start(&hs, "reply-quote");
    assert_eq!(ask(&hs, &gw, "hello"), "echo: hello");
    let answer = wait_for(&hs, &gw, "the answer", |e| {
        e["sender"] == OSCAR && e["content"]["body"] == "echo: hello"
    });
    let id = answer["event_id"].as_str().unwrap().to_string();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": "and then?",
                           "m.relates_to": {"m.in_reply_to": {"event_id": id}}}),
    );
    let reply = wait_for(&hs, &gw, "the answer to the reply", |e| {
        e["sender"] == OSCAR
            && e["content"]["body"]
                .as_str()
                .is_some_and(|b| b.contains("and then?"))
    });
    let body = reply["content"]["body"].as_str().unwrap();
    assert!(
        body.contains("[The user is replying to your earlier message, quoted")
            && body.contains("> echo: hello")
            && body.ends_with("and then?"),
        "{body}"
    );
}

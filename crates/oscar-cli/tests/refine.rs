//! `/refine` in the line chat and `!refine` in a chat gateway: the memory
//! and skill reviews run now, on the current conversation, whatever the
//! cadence (and with automatic reviews off), and say what they did.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

use fake_homeserver::FakeHomeserver;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Chats with "ok"; as the memory reviewer saves one fact; as the skill
/// reviewer proposes a skill.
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
                let messages = body["messages"].as_array().cloned().unwrap_or_default();
                let system = messages
                    .first()
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("")
                    .to_string();
                let tool_done = messages.iter().any(|m| m["role"] == "tool");
                let delta = if system.contains("belongs in Oscar's long-term memory") {
                    if tool_done {
                        serde_json::json!({"content": "Saved."})
                    } else {
                        serde_json::json!({"tool_calls": [{"index": 0, "id": "m1", "type": "function",
                            "function": {"name": "memory", "arguments":
                                "{\"action\":\"add\",\"scope\":\"user\",\"text\":\"Deploys on Fridays are banned.\"}"}}]})
                    }
                } else if system.contains("decide whether a reusable skill should be captured") {
                    let review = serde_json::json!({
                        "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
                        "skill": {
                            "name": "friday-freeze",
                            "description": "Check the deploy calendar before shipping.",
                            "body": "# Friday freeze\n\n## When to Use\n\n- before any deploy\n"
                        },
                        "rationale": "a rule that will come up again"
                    });
                    serde_json::json!({"content": review.to_string()})
                } else {
                    serde_json::json!({"content": "ok"})
                };
                let out = format!(
                    "data: {}\n\ndata: [DONE]\n\n",
                    serde_json::json!({"choices": [{"delta": delta}]})
                );
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    url
}

fn fresh(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("refine-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

fn base(dir: &std::path::Path, url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        // Automatic reviews off: /refine is an explicit request.
        .env("OSCAR_REVIEW", "0");
    cmd
}

#[test]
fn refine_in_the_line_chat_runs_both_reviews_now() {
    let dir = fresh("line");
    let url = model();
    let mut child = base(&dir, &url)
        // Proposals (writing at once is the default; see below).
        .env("OSCAR_SKILL_REVIEW_APPLY", "propose")
        .args(["--line", "chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "we never deploy on Fridays").unwrap();
        writeln!(stdin, "/refine").unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("Refined this conversation."), "{stdout}");
    assert!(
        stdout.contains("added to USER.md: Deploys on Fridays are banned."),
        "{stdout}"
    );
    assert!(
        stdout.contains("Skills: proposed a new skill `friday-freeze`"),
        "{stdout}"
    );
    assert!(stdout.contains("/accept p"), "{stdout}");
    let user = std::fs::read_to_string(dir.join("home/USER.md")).unwrap();
    assert!(user.contains("Deploys on Fridays are banned."));
    assert!(!dir.join("home/skills/friday-freeze").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn by_default_refine_writes_the_skill_into_the_ledger() {
    let dir = fresh("direct");
    let url = model();
    let mut child = base(&dir, &url)
        .args(["--line", "chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        writeln!(stdin, "we never deploy on Fridays").unwrap();
        writeln!(stdin, "/refine").unwrap();
    }
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Skills: created `friday-freeze`"),
        "{stdout}"
    );
    assert!(
        stdout.contains("`oscar skills rollback friday-freeze` undoes it"),
        "{stdout}"
    );
    assert!(!stdout.contains("/accept p"), "{stdout}");
    let skill = dir.join("home/skills/friday-freeze/SKILL.md");
    assert!(skill.is_file());
    let oscar = |args: &[&str]| {
        let out = base(&dir, &url).args(args).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
        )
    };
    let (ok, history) = oscar(&["skills", "history", "friday-freeze"]);
    assert!(
        ok && history.contains("create") && history.contains("review"),
        "{history}"
    );
    let (ok, said) = oscar(&["skills", "rollback", "friday-freeze"]);
    assert!(ok, "{said}");
    assert!(!skill.exists(), "rolled back to the archive");
    let _ = std::fs::remove_dir_all(&dir);
}

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

fn reply(hs: &FakeHomeserver, text: &str, log: &std::path::Path) -> String {
    let count = || {
        hs.timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter_map(|e| e["content"]["body"].as_str().map(str::to_string))
            .collect::<Vec<_>>()
    };
    let before = count().len();
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        serde_json::json!({"msgtype": "m.text", "body": text}),
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let replies = count();
        // The reviews may also post their own notices; the command's reply
        // is the one that starts with its heading.
        if let Some(found) = replies[before.min(replies.len())..]
            .iter()
            .find(|r| !r.starts_with('🧠') && !r.starts_with('📚'))
        {
            return found.clone();
        }
        assert!(
            Instant::now() < deadline,
            "no reply to {text:?}; log:\n{}",
            std::fs::read_to_string(log).unwrap_or_default()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn refine_in_a_chat_gateway_reports_what_it_kept() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh("gateway");
    let token = hs.login(OSCAR, "OSCARDEV");
    let log = dir.join("serve.log");
    let mut child = base(&dir, &model())
        .env("OSCAR_SKILL_REVIEW_APPLY", "propose")
        .env("MATRIX_HOMESERVER", &hs.url)
        .env("MATRIX_ACCESS_TOKEN", token)
        .env("MATRIX_ALLOWED_USERS", YURI)
        .args(["matrix", "serve"])
        .stdout(Stdio::null())
        .stderr(Stdio::from(std::fs::File::create(&log).unwrap()))
        .spawn()
        .unwrap();
    assert_eq!(reply(&hs, "we never deploy on Fridays", &log), "ok");
    let text = reply(&hs, "!refine", &log);
    let _ = child.kill();
    let _ = child.wait();
    assert!(text.starts_with("Refined this conversation."), "{text}");
    assert!(
        text.contains("added to USER.md: Deploys on Fridays are banned."),
        "{text}"
    );
    assert!(
        text.contains("!accept p"),
        "commands as the room types them: {text}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

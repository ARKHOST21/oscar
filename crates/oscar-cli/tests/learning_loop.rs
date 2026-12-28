//! The learning loop after chat turns, through the real binary: the memory
//! review fires on the 10th user turn, uses only the memory tool, sees the
//! conversation without recalled-memory blocks, and finishes before exit.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

type Log = Arc<Mutex<Vec<serde_json::Value>>>;

/// A model that chats ("ok"), and when asked to review memory, saves one
/// fact with the memory tool and then stops.
fn model() -> (String, Log) {
    serve(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let system = messages
            .first()
            .and_then(|m| m["content"].as_str())
            .unwrap_or("")
            .to_string();
        let reviewing = system.contains("belongs in Oscar's long-term memory");
        let tool_done = messages.iter().any(|m| m["role"] == "tool");
        if reviewing && !tool_done {
            serde_json::json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
                "function": {"name": "memory", "arguments":
                    "{\"action\":\"add\",\"scope\":\"user\",\"text\":\"Prefers short answers.\"}"}}]})
        } else if reviewing {
            serde_json::json!({"content": "Saved."})
        } else {
            serde_json::json!({"content": "ok"})
        }
    })
}

/// A model server: `script` maps each request body to the delta streamed
/// back; every body is kept.
fn serve(script: fn(&serde_json::Value) -> serde_json::Value) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let seen = log.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 8192];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= pos + 4 + len {
                        break;
                    }
                }
            }
            let start = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(0);
            let body: serde_json::Value =
                serde_json::from_slice(&buf[start..]).unwrap_or(serde_json::Value::Null);
            seen.lock().unwrap().push(body.clone());
            let delta = script(&body);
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
        }
    });
    (url, log)
}

fn chat(dir: &std::path::Path, url: &str, lines: &[String], review: bool) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .args([
            "--workspace",
            dir.join("ws").to_str().unwrap(),
            "--line",
            "chat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if !review {
        cmd.env("OSCAR_REVIEW", "0");
    }
    let mut child = cmd.spawn().unwrap();
    {
        let stdin = child.stdin.as_mut().unwrap();
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    drop(child.stdin.take());
    child.wait_with_output().unwrap()
}

fn setup(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("learning-{tag}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    dir
}

#[test]
fn the_memory_review_runs_on_the_tenth_turn_and_saves_before_exit() {
    let dir = setup("memory");
    let (url, log) = model();
    let nine: Vec<String> = (1..=9)
        .map(|i| format!("message {i}: I like short answers"))
        .collect();
    let out = chat(&dir, &url, &nine, true);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        !dir.join("home/USER.md").exists(),
        "nine turns: no review yet"
    );

    // The same session continues; the 10th turn is due.
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let session = stderr
        .split_whitespace()
        .find(|w| w.starts_with("s-"))
        .map(|w| w.trim_end_matches(['.', '`', ':']).to_string())
        .unwrap_or_default();
    assert!(
        !session.is_empty(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .args([
            "--workspace",
            dir.join("ws").to_str().unwrap(),
            "--line",
            "chat",
            "--session",
            &session,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.as_mut().unwrap(), "message 10").unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let user = std::fs::read_to_string(dir.join("home/USER.md")).unwrap_or_default();
    assert!(
        user.contains("Prefers short answers."),
        "memory not saved: {user:?}"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("memory updated"),
        "the chat says so: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    // The review request carried only the memory tool.
    let reviews: Vec<serde_json::Value> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|b| {
            b["messages"][0]["content"]
                .as_str()
                .is_some_and(|s| s.contains("long-term memory"))
        })
        .cloned()
        .collect();
    assert!(!reviews.is_empty());
    let tools: Vec<&str> = reviews[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|t| t["function"]["name"].as_str())
        .collect();
    assert_eq!(tools, vec!["memory"]);
}

#[test]
fn oscar_review_off_means_no_review() {
    let dir = setup("off");
    let (url, log) = model();
    let ten: Vec<String> = (1..=10).map(|i| format!("message {i}")).collect();
    let out = chat(&dir, &url, &ten, false);
    assert!(out.status.success());
    assert!(!dir.join("home/USER.md").exists());
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .all(|b| !b.to_string().contains("long-term memory"))
    );
}

const SKILL_REVIEW: &str = "decide whether a reusable skill should be captured";

fn system_of(body: &serde_json::Value) -> String {
    body["messages"][0]["content"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

/// Reads two notes per message, then says "ok"; as the skill reviewer,
/// captures how notes are read.
fn note_reader(body: &serde_json::Value) -> serde_json::Value {
    if system_of(body).contains(SKILL_REVIEW) {
        let review = serde_json::json!({
            "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
            "skill": {
                "name": "note-reading",
                "description": "Read the notes one by one.",
                "body": "# Notes\n\n## When to Use\n\n- the user asks about the notes\n"
            },
            "rationale": "comes up every week"
        });
        return serde_json::json!({"content": review.to_string()});
    }
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let since_user = messages
        .iter()
        .rev()
        .take_while(|m| m["role"] != "user")
        .filter(|m| m["role"] == "tool")
        .count();
    if since_user < 2 {
        let n = since_user + 1;
        return serde_json::json!({"tool_calls": [{"index": 0, "id": format!("r{n}"),
            "type": "function", "function": {"name": "read_file",
            "arguments": format!("{{\"path\":\"note{n}.txt\"}}")}}]});
    }
    serde_json::json!({"content": "ok"})
}

/// One message to the line chat with `env` set; its stderr and every
/// request the model got.
fn read_notes(tag: &str, env: &[(&str, &str)]) -> (oscar_testkit::TempDir, String, Log) {
    read_notes_with(tag, env, note_reader)
}

/// [`read_notes`] with another model.
fn read_notes_with(
    tag: &str,
    env: &[(&str, &str)],
    model: fn(&serde_json::Value) -> serde_json::Value,
) -> (oscar_testkit::TempDir, String, Log) {
    let dir = setup(tag);
    for n in 1..=2 {
        std::fs::write(dir.join("ws").join(format!("note{n}.txt")), "a note\n").unwrap();
    }
    let (url, log) = serve(model);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &*dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", &url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW_MEMORY_EVERY", "0")
        .args([
            "--workspace",
            dir.join("ws").to_str().unwrap(),
            "--line",
            "chat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (key, value) in env {
        cmd.env(key, value);
    }
    let mut child = cmd.spawn().unwrap();
    writeln!(child.stdin.as_mut().unwrap(), "read my notes").unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (dir, String::from_utf8_lossy(&out.stderr).to_string(), log)
}

fn skill_reviews(log: &Log) -> usize {
    log.lock()
        .unwrap()
        .iter()
        .filter(|b| system_of(b).contains(SKILL_REVIEW))
        .count()
}

#[test]
fn the_skill_review_runs_at_the_end_of_the_turn_after_n_tool_steps() {
    // Two tool steps, interval 2: reviewed once, the skill written at once
    // and the chat told; the conversation itself never carries a word
    // about skills.
    let (dir, stderr, log) = read_notes("skills-due", &[("OSCAR_CREATION_NUDGE_INTERVAL", "2")]);
    assert_eq!(skill_reviews(&log), 1, "{stderr}");
    assert!(dir.join("home/skills/note-reading/SKILL.md").is_file());
    assert!(
        stderr.contains("created the skill note-reading"),
        "{stderr}"
    );
    for body in log.lock().unwrap().iter() {
        if system_of(body).contains(SKILL_REVIEW) {
            continue;
        }
        for message in body["messages"].as_array().unwrap().iter().skip(1) {
            let text = message["content"].to_string();
            assert!(
                !text.contains("skill_manage") && !text.contains("reusable skill"),
                "nothing about skills in the conversation: {text}"
            );
        }
    }

    // 0: never.
    let (dir, _, log) = read_notes("skills-off", &[("OSCAR_CREATION_NUDGE_INTERVAL", "0")]);
    assert_eq!(skill_reviews(&log), 0);
    assert!(!dir.join("home/skills/note-reading").exists());

    // Not due yet: two steps of three.
    let (_, _, log) = read_notes("skills-early", &[("OSCAR_CREATION_NUDGE_INTERVAL", "3")]);
    assert_eq!(skill_reviews(&log), 0);

    // The older name still works; the new one wins when both are set.
    let (_, _, log) = read_notes("skills-old-name", &[("OSCAR_REVIEW_SKILL_AFTER", "2")]);
    assert_eq!(skill_reviews(&log), 1);
    let (_, _, log) = read_notes(
        "skills-both",
        &[
            ("OSCAR_CREATION_NUDGE_INTERVAL", "0"),
            ("OSCAR_REVIEW_SKILL_AFTER", "2"),
        ],
    );
    assert_eq!(skill_reviews(&log), 0);

    // Skills off for the line chat: no review.
    let (_, _, log) = read_notes(
        "skills-not-offered",
        &[
            ("OSCAR_CREATION_NUDGE_INTERVAL", "2"),
            ("OSCAR_TOOLS_CLI", "-skills"),
        ],
    );
    assert_eq!(skill_reviews(&log), 0);
}

#[test]
fn a_skill_review_that_fails_is_in_the_log() {
    let (dir, stderr, log) = read_notes_with(
        "skills-failed",
        &[("OSCAR_CREATION_NUDGE_INTERVAL", "2")],
        |body| {
            if system_of(body).contains(SKILL_REVIEW) {
                return serde_json::json!({"content": "I would rather not."});
            }
            note_reader(body)
        },
    );
    // Asked twice, and then said in the log; one that worked says nothing.
    assert_eq!(skill_reviews(&log), 2, "{stderr}");
    assert!(stderr.contains("the skill review failed: "), "{stderr}");
    assert!(!dir.join("home/skills/note-reading").exists());
    let (_, stderr, _) = read_notes("skills-worked", &[("OSCAR_CREATION_NUDGE_INTERVAL", "2")]);
    assert!(!stderr.contains("review failed"), "{stderr}");
}

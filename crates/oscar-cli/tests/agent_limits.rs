//! The loop's limits through the real binary: the turn budget and its
//! wrap-up, the configured output cap, `doctor`'s report, and `!compress`
//! in a chat gateway. Scripted model servers; nothing leaves the machine.

#[path = "../../oscar-telegram/tests/fake_bot_api/mod.rs"]
mod fake_bot_api;

mod chat_support;

use chat_support::{fresh_dir, run, scripted, spawn};
use fake_bot_api::FakeBotApi;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Calls `read_file` until it is told to stop calling tools (the wrap-up
/// asks for `tool_choice: none`), then says where it got to. Every request
/// must carry the configured output cap.
fn tireless(body: &Value) -> Value {
    assert_eq!(body["max_tokens"], 5000, "the configured cap: {body}");
    if body["tool_choice"] == "none" {
        let note = body["messages"]
            .as_array()
            .and_then(|m| m.last())
            .and_then(|m| m["content"].as_str())
            .unwrap_or("");
        assert!(note.contains("Do not call any tools"), "{note}");
        return json!({"content": "I read the file three times; say continue for more."});
    }
    json!({"tool_calls": [{"index": 0, "id": format!("c{}", body["messages"].as_array().map_or(0, |m| m.len())),
        "function": {"name": "read_file", "arguments": "{\"path\":\"a.txt\"}"}}]})
}

#[test]
fn a_run_at_its_budget_ends_with_a_summary_and_succeeds() {
    let model = scripted(tireless);
    let dir = fresh_dir("budget");
    std::fs::write(dir.join("ws").join("a.txt"), "hello\n").unwrap();
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", model),
            ("OSCAR_MAX_OUTPUT_TOKENS", "5000".into()),
        ],
        &[
            "--max-turns",
            "3",
            "run",
            "keep reading",
            "--json",
            "--approve",
            "auto",
        ],
    );
    assert!(ok, "stderr: {stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert_eq!(v["turns"], 3);
    assert!(
        v["text"].as_str().unwrap().contains("say continue"),
        "{}",
        v["text"]
    );
    assert!(stderr.contains("stopped after 3 steps"), "{stderr}");
}

#[test]
fn doctor_reports_the_loop_settings_and_what_it_ignores() {
    let dir = fresh_dir("doctor-limits");
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", "http://127.0.0.1:9".into()),
            ("OSCAR_MAX_TURNS", "200".into()),
            ("OSCAR_CONTEXT_WINDOW", "64000".into()),
            ("OSCAR_COMPRESSION_THRESHOLD", "60%".into()),
            ("OSCAR_REASONING_EFFORT", "high".into()),
            ("OSCAR_PROMPT_CACHING", "off".into()),
            ("OSCAR_HELPER_MAX_TURNS", "lots".into()),
        ],
        &["doctor"],
    );
    assert!(ok, "stderr: {stderr}");
    let line = |label: &str| {
        stdout
            .lines()
            .find(|l| l.starts_with(label))
            .unwrap_or_else(|| panic!("no {label} line in:\n{stdout}"))
            .to_string()
    };
    assert!(line("turns").contains("200 model calls per turn (configured)"));
    assert!(
        line("turns").contains("helpers 250"),
        "a bad value falls back"
    );
    assert!(line("window").contains("64000 tokens (configured)"));
    assert!(line("window").contains("compresses at 60%"));
    assert!(line("caching").contains("off"));
    // A custom OpenAI-compatible endpoint has no reasoning setting Oscar knows.
    assert!(
        line("reasoning").contains("high — ignored"),
        "{}",
        line("reasoning")
    );
    assert!(stdout.contains("helper_max_turns `lots`"), "{stdout}");
}

const TOKEN: &str = "424242:fake-telegram-token-compress";
const YURI: i64 = 5;

/// Echoes, writes a summary when asked for one, and says whether it has
/// been given a summary.
fn summarising(body: &Value) -> Value {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let system = messages
        .first()
        .and_then(|m| m["content"].as_str())
        .unwrap_or("");
    if system.starts_with("You condense") {
        let prompt = messages[1]["content"].as_str().unwrap_or("");
        assert!(
            prompt.contains("the release names"),
            "the focus reaches the summariser"
        );
        return json!({"content": "- the user counted from one to six"});
    }
    let last = chat_support::last_user(body);
    if last.contains("what do you remember") {
        let seen = messages.iter().any(|m| {
            m["content"]
                .as_str()
                .is_some_and(|c| c.contains("counted from one to six"))
        });
        return json!({"content": format!("summary seen: {seen}")});
    }
    json!({"content": format!("echo: {last}")})
}

#[test]
fn compress_in_a_chat_summarises_and_the_summary_carries_on() {
    let api = FakeBotApi::start(TOKEN);
    let model = scripted(summarising);
    let dir = fresh_dir("tg-compress");
    let gw = spawn(
        &dir,
        &model,
        &[
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_string()),
            ("TELEGRAM_API_URL", api.url.clone()),
            ("TELEGRAM_ALLOWED_USERS", YURI.to_string()),
            ("TELEGRAM_POLL_TIMEOUT", "1".to_string()),
        ],
        &["telegram", "serve"],
    );
    let ask = |text: &str| -> String {
        let replies = |api: &FakeBotApi| {
            api.sent_to(YURI)
                .into_iter()
                .filter(|s| !s.silent)
                .collect::<Vec<_>>()
        };
        let before = replies(&api).len();
        api.push_text(YURI, YURI, text);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let now = replies(&api);
            if now.len() > before {
                return now[before].text.clone();
            }
            assert!(
                Instant::now() < deadline,
                "no reply to {text:?}; log:\n{}",
                gw.log()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    // Messages long enough that a summary is shorter than they are (a
    // summary that is not is left unapplied: see oscar-core's limits tests).
    for word in ["one", "two", "three", "four", "five", "six"] {
        let text = format!(
            "{word} {}",
            "and some more words to make it long ".repeat(12)
        );
        assert_eq!(ask(&text), format!("echo: {}", text.trim()));
    }
    let reply = ask("/compress keep the release names");
    assert!(reply.contains("Compressed the conversation"), "{reply}");
    assert!(
        reply.contains("earlier messages are now a summary"),
        "{reply}"
    );
    // The next message (a new agent, loaded from the store) sees the summary.
    assert_eq!(ask("what do you remember?"), "summary seen: true");
}

/// Reads a new part of `a.txt` each time (so no call repeats) until it has
/// made 160 calls, then answers.
fn persistent(body: &Value) -> Value {
    let calls = body["messages"]
        .as_array()
        .map_or(0, |m| m.iter().filter(|m| m["role"] == "tool").count());
    if calls >= 160 {
        return json!({"content": "read it 160 times"});
    }
    json!({"tool_calls": [{"index": 0, "id": format!("c{calls}"),
        "function": {"name": "read_file",
            "arguments": json!({"path": "a.txt", "offset": calls + 1}).to_string()}}]})
}

#[test]
fn max_turns_zero_is_no_limit() {
    let model = scripted(persistent);
    let dir = fresh_dir("no-limit");
    std::fs::write(dir.join("ws").join("a.txt"), "line\n".repeat(200)).unwrap();
    let (ok, stdout, stderr) = run(
        &dir,
        &[("OPENAI_BASE_URL", model), ("OSCAR_MAX_TURNS", "0".into())],
        &["run", "keep reading", "--json"],
    );
    assert!(ok, "stderr: {stderr}");
    let v: Value = serde_json::from_str(stdout.trim()).expect(&stdout);
    assert_eq!(v["turns"], 161, "past the 150 of runs nobody watches");
    assert_eq!(v["text"], "read it 160 times");
    assert!(!stderr.contains("steps used"), "no wrap-up: {stderr}");
}

#[test]
fn doctor_reports_the_new_defaults() {
    let dir = fresh_dir("doctor-defaults");
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            (
                "OPENAI_BASE_URL",
                "https://models.example.invalid/v1".into(),
            ),
            ("OSCAR_REQUEST_TIMEOUT", "45".into()),
        ],
        &["doctor"],
    );
    assert!(ok, "stderr: {stderr}");
    let line = |label: &str| {
        stdout
            .lines()
            .find(|l| l.starts_with(label))
            .unwrap_or_else(|| panic!("no {label} line in:\n{stdout}"))
            .to_string()
    };
    assert!(
        line("turns").contains("no limit on model calls per turn (default)"),
        "{}",
        line("turns")
    );
    assert!(line("turns").contains("unattended runs 150"));
    assert!(line("turns").contains("helpers 250"));
    assert!(
        line("loop").contains("up to 8 read-only calls at once")
            && line("loop").contains("watchdog 600s")
            && line("loop").contains("5 automatic recoveries"),
        "{}",
        line("loop")
    );
    assert!(
        line("timeouts").contains("within 45s") && line("timeouts").contains("after 180s"),
        "{}",
        line("timeouts")
    );
    assert!(line("approve").contains("auto"), "{}", line("approve"));
}

/// A model server that answers each connection with `reply(n)` (n counts
/// from 1); `None` keeps the connection open and silent.
fn raw_server(reply: fn(usize) -> Option<String>) -> String {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let count = count.clone();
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
                let n = count.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                match reply(n) {
                    Some(out) => {
                        let _ = stream.write_all(out.as_bytes());
                    }
                    None => std::thread::sleep(Duration::from_secs(30)),
                }
            });
        }
    });
    url
}

fn sse(text: &str) -> String {
    let body = format!(
        "data: {}\n\ndata: [DONE]\n\n",
        json!({"choices": [{"delta": {"content": text}}]})
    );
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[test]
fn a_silent_provider_times_out_instead_of_hanging() {
    let url = raw_server(|_| None);
    let dir = fresh_dir("silent");
    let started = Instant::now();
    let (ok, _, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", url),
            ("OSCAR_REQUEST_TIMEOUT", "5".into()),
            ("OSCAR_PROVIDER_RETRIES", "0".into()),
            ("OSCAR_AUTO_RECOVERY_CYCLES", "0".into()),
        ],
        &["run", "hello"],
    );
    assert!(!ok);
    assert!(stderr.contains("request_timeout"), "{stderr}");
    assert!(
        started.elapsed() < Duration::from_secs(25),
        "{:?}",
        started.elapsed()
    );
}

#[test]
fn a_failure_that_may_pass_is_retried_automatically_with_a_notice() {
    let url = raw_server(|n| {
        Some(if n == 1 {
            let body = r#"{"error":"overloaded"}"#;
            format!(
                "HTTP/1.1 503 Busy\r\nRetry-After: 1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
        } else {
            sse("back after a short wait")
        })
    });
    let dir = fresh_dir("recover");
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", url),
            ("OSCAR_PROVIDER_RETRIES", "0".into()),
        ],
        &["run", "hello"],
    );
    assert!(ok, "{stderr}");
    assert!(stdout.contains("back after a short wait"), "{stdout}");
    assert!(
        stderr.contains("failed (HTTP 503); retrying automatically in 1s (attempt 1 of 5)"),
        "{stderr}"
    );
}

fn too_long(n: usize) -> Option<String> {
    if n == 1 {
        let body = r#"{"error":{"message":"This model's maximum context length is 5000 tokens. However, you requested more."}}"#;
        return Some(format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        ));
    }
    Some(sse("ok"))
}

#[test]
fn a_window_learned_from_a_too_long_answer_is_kept_for_the_next_run() {
    let model = raw_server(too_long);
    let dir = fresh_dir("learned-window");
    let env = [("OPENAI_BASE_URL", model.clone())];
    let _ = run(&dir, &env, &["run", "hello", "--json"]);
    let kept = std::fs::read_to_string(dir.join("home/cache/context-windows.json"))
        .expect("the learned window is kept");
    assert!(kept.contains("5000") && kept.contains("fake"), "{kept}");
    // The next agent (a gateway builds one per message) starts from it.
    let (ok, stdout, stderr) = run(&dir, &env, &["doctor"]);
    assert!(ok, "stderr: {stderr}");
    let window = stdout
        .lines()
        .find(|l| l.starts_with("window"))
        .unwrap_or_default();
    assert!(
        window.contains("5000 tokens") && window.contains("learned from the provider"),
        "{window}"
    );
}

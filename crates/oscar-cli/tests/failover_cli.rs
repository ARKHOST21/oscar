//! Fallback providers, key pools and retries from the CLI: `oscar run`
//! against local fake providers and what `oscar doctor` reports. A cleared
//! environment, never a real key.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const KEY_ONE: &str = "sk-or-v1-POOLKEYONE000000000000001";
const KEY_TWO: &str = "sk-or-v1-POOLKEYTWO000000000000002";
const FALLBACK_KEY: &str = "sk-ant-api03-FALLBACKKEY00000000000";

type Handler = dyn Fn(&str, &HashMap<String, String>) -> (u16, &'static str, String) + Send + Sync;

/// A fake provider: `handler(path, headers)` answers each request; every
/// request's path and authorization header are recorded.
/// (path, authorization) of every request.
type Seen = Arc<Mutex<Vec<(String, String)>>>;

fn fake(handler: Arc<Handler>) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let end = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(p);
                }
            };
            let Some(end) = end else { continue };
            let head = String::from_utf8_lossy(&buf[..end]).to_string();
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
            while buf.len() < end + 4 + len {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let auth = headers
                .get("authorization")
                .or_else(|| headers.get("x-api-key"))
                .cloned()
                .unwrap_or_default();
            log.lock().unwrap().push((path.clone(), auth));
            let (status, kind, body) = handler(&path, &headers);
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, seen)
}

fn chat(text: &str) -> (u16, &'static str, String) {
    (
        200,
        "text/event-stream",
        format!(
            "data: {}\n\ndata: [DONE]\n\n",
            serde_json::json!({"choices":[{"delta":{"content": text}}]})
        ),
    )
}

fn anthropic(text: &str) -> (u16, &'static str, String) {
    let events = [
        serde_json::json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text": text}}),
        serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
    ];
    (
        200,
        "text/event-stream",
        events.iter().map(|e| format!("data: {e}\n\n")).collect(),
    )
}

struct Env {
    root: oscar_testkit::TempDir,
    home: PathBuf,
    ws: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("fo-{tag}"));
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(root.join("user")).unwrap();
        let home = root.join("home");
        std::fs::create_dir_all(&home).unwrap();
        Self { root, home, ws }
    }

    fn oscar(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
        cmd.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.root.join("user"))
            .env("OSCAR_HOME", &self.home)
            .env("OSCAR_REVIEW", "0")
            .env("OSCAR_BUNDLED_SKILLS", self.root.join("no-bundled"))
            .arg("--workspace")
            .arg(&self.ws)
            .stdin(Stdio::null());
        cmd
    }

    fn setup(&self, primary: &str) {
        std::fs::write(
            self.home.join("config.toml"),
            format!(
                "provider = \"openrouter\"\nmodel = \"z-ai/glm-5.3\"\nbase_url = \"{primary}\"\n\
                 fallback = \"anthropic:claude-sonnet-5\"\nprovider_retries = \"0\"\n"
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        let creds = self.home.join("credentials.env");
        std::fs::write(
            &creds,
            format!(
                "OPENROUTER_API_KEY={KEY_ONE}\nOPENROUTER_API_KEY_2={KEY_TWO}\n\
                 ANTHROPIC_API_KEY={FALLBACK_KEY}\n"
            ),
        )
        .unwrap();
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn no_keys(all: &str) {
    for key in [KEY_ONE, KEY_TWO, FALLBACK_KEY] {
        assert!(!all.contains(key), "a key was printed: {all}");
    }
}

#[test]
fn a_failing_primary_is_answered_by_the_fallback_and_the_user_is_told_once() {
    let env = Env::new("down");
    let (primary, primary_seen) = fake(Arc::new(|_, _| (503, "text/plain", "down".into())));
    let (fallback, fallback_seen) = fake(Arc::new(|_, _| anthropic("answer from the fallback")));
    env.setup(&primary);
    let out = env
        .oscar()
        .env("ANTHROPIC_BASE_URL", &fallback)
        .args(["run", "hello"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("answer from the fallback"), "{all}");
    assert_eq!(
        all.matches("answering with fallback anthropic · claude-sonnet-5")
            .count(),
        1,
        "{all}"
    );
    assert!(
        all.contains("openrouter · z-ai/glm-5.3 failed (HTTP 503)"),
        "{all}"
    );
    no_keys(&all);
    // 503 is not the key's fault: one try on the primary, no rotation.
    assert_eq!(primary_seen.lock().unwrap().len(), 1);
    let fallback_seen = fallback_seen.lock().unwrap().clone();
    assert_eq!(fallback_seen.len(), 1);
    assert!(fallback_seen[0].0.ends_with("/v1/messages"));
    assert_eq!(
        fallback_seen[0].1, FALLBACK_KEY,
        "the fallback uses its own key"
    );
}

#[test]
fn a_rate_limited_key_rotates_and_doctor_reports_the_pool_and_chain() {
    let env = Env::new("pool");
    let (primary, seen) = fake(Arc::new(|path, headers| {
        if path.ends_with("/models") {
            return (200, "application/json", r#"{"data":[]}"#.into());
        }
        match headers.get("authorization").map(String::as_str) {
            Some(auth) if auth.ends_with(KEY_ONE) => (
                429,
                "application/json",
                r#"{"error":"rate limited"}"#.into(),
            ),
            _ => chat("answer from key two"),
        }
    }));
    let (fallback, fallback_seen) = fake(Arc::new(|_, _| anthropic("fallback")));
    env.setup(&primary);
    let out = env
        .oscar()
        .env("ANTHROPIC_BASE_URL", &fallback)
        .args(["run", "hello"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("answer from key two"), "{all}");
    assert!(
        !all.contains("[provider]"),
        "rotation is not a fallback: {all}"
    );
    no_keys(&all);
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(fallback_seen.lock().unwrap().is_empty());

    let state = std::fs::read_to_string(env.home.join("auth/key-pool.json")).unwrap();
    assert!(
        !state.contains(KEY_ONE) && !state.contains("POOLKEY"),
        "{state}"
    );

    let out = env
        .oscar()
        .env("ANTHROPIC_BASE_URL", &fallback)
        .arg("doctor")
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    no_keys(&all);
    assert!(
        all.contains("2 keys for openrouter, 1 cooling down"),
        "{all}"
    );
    assert!(
        all.contains("#1 OPENROUTER_API_KEY, cooling down") && all.contains("rate limited"),
        "{all}"
    );
    assert!(all.contains("#2 OPENROUTER_API_KEY_2"), "{all}");
    assert!(all.contains("retries     0 after a rate limit"), "{all}");
    assert!(
        all.contains("fallback    1. anthropic · claude-sonnet-5 (key from"),
        "{all}"
    );

    // A broken entry is shown with the reason, not silently dropped.
    std::fs::write(
        env.home.join("config.toml"),
        format!(
            "provider = \"openrouter\"\nmodel = \"z-ai/glm-5.3\"\nbase_url = \"{primary}\"\n\
             fallback = \"nosuch:model, deepseek:deepseek-v4-pro\"\n"
        ),
    )
    .unwrap();
    let out = env.oscar().arg("doctor").output().unwrap();
    let all = text(&out);
    assert!(
        all.contains("1. nosuch:model — skipped: unknown provider"),
        "{all}"
    );
    assert!(
        all.contains("2. deepseek:deepseek-v4-pro — skipped: DEEPSEEK_API_KEY is not set"),
        "{all}"
    );
    assert!(all.contains("retries     3 after a rate limit"), "{all}");
}

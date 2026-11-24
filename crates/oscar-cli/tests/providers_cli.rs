//! First-class providers from the CLI: config.toml + credentials.env, setup,
//! `oscar model`, doctor, and routing — against a local mock server, with a
//! cleared environment and never a real key.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const KEY: &str = "sk-or-v1-TESTKEYTESTKEYTESTKEY0123";

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
    body: serde_json::Value,
}

/// Mock provider: `/models`, chat completions, the Responses API and
/// Anthropic messages.
fn mock_provider(models: serde_json::Value) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let found = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(p);
                }
            };
            let Some(end) = found else { continue };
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
            let body = serde_json::from_slice(&buf[end + 4..]).unwrap_or_default();
            log.lock().unwrap().push(Seen {
                path: path.clone(),
                headers,
                body,
            });
            let (kind, payload) = if path.ends_with("/models") {
                ("application/json", models.to_string())
            } else if path.ends_with("/messages") {
                let events = [
                    serde_json::json!({"type":"message_start","message":{"usage":{"input_tokens":1}}}),
                    serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"anthropic route"}}),
                    serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
                ];
                (
                    "text/event-stream",
                    events.iter().map(|e| format!("data: {e}\n\n")).collect(),
                )
            } else if path.ends_with("/responses") {
                let events = [
                    serde_json::json!({"type":"response.output_text.delta","output_index":0,"item_id":"m","delta":"responses route"}),
                    serde_json::json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}),
                ];
                (
                    "text/event-stream",
                    events.iter().map(|e| format!("data: {e}\n\n")).collect(),
                )
            } else {
                (
                    "text/event-stream",
                    format!(
                        "data: {}\n\ndata: [DONE]\n\n",
                        serde_json::json!({"choices":[{"delta":{"content":"chat route"}}]})
                    ),
                )
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, seen)
}

fn models() -> serde_json::Value {
    serde_json::json!({"data": [
        {"id": "z-ai/glm-5.3", "supported_parameters": ["tools"]},
        {"id": "deepseek-v4.1-flash"},
        {"id": "glm-5.3"},
        {"id": "minimax-m3"},
        {"id": "gpt-5.6-luna"}
    ]})
}

struct Env {
    root: oscar_testkit::TempDir,
    home: PathBuf,
    ws: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("prov-{tag}"));
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(root.join("user")).unwrap();
        Self {
            home: root.join("home"),
            ws,
            root,
        }
    }

    /// The binary with a cleared environment: no provider variables leak in.
    fn oscar(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
        cmd.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.root.join("user"))
            .env("OSCAR_HOME", &self.home)
            .env("OSCAR_REVIEW", "0")
            .arg("--workspace")
            .arg(&self.ws)
            .stdin(Stdio::null());
        cmd
    }

    fn write_config(&self, text: &str) {
        std::fs::create_dir_all(&self.home).unwrap();
        std::fs::write(self.home.join("config.toml"), text).unwrap();
    }

    fn write_key(&self, name: &str, value: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&self.home).unwrap();
        let path = self.home.join("credentials.env");
        std::fs::write(&path, format!("{name}={value}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn nothing_is_configured_by_default_and_openai_is_not_assumed() {
    let env = Env::new("default");
    let out = env.oscar().args(["run", "hello"]).output().unwrap();
    assert!(!out.status.success());
    let all = text(&out);
    assert!(all.contains("no provider configured"), "{all}");
    assert!(all.contains("oscar setup"), "{all}");
    assert!(all.contains("OPENCODE_GO_API_KEY"), "{all}");
    assert!(!all.contains("gpt-4.1"), "{all}");

    // Bare `oscar` without a terminal: the same precise error, no prompt.
    let out = env.oscar().output().unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("no provider configured"),
        "{}",
        text(&out)
    );
}

#[test]
fn scripted_setup_verifies_then_writes_config_and_a_0600_key() {
    let env = Env::new("setup");
    let (url, seen) = mock_provider(models());
    let mut child = env
        .oscar()
        .args([
            "--provider",
            "openrouter",
            "--model",
            "z-ai/glm-5.3",
            "--base-url",
            &url,
        ])
        .args(["setup", "--key-stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{KEY}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(!all.contains(KEY), "key printed: {all}");

    let config = std::fs::read_to_string(env.home.join("config.toml")).unwrap();
    assert!(config.contains(r#"provider  = "openrouter""#), "{config}");
    assert!(config.contains(r#"model     = "z-ai/glm-5.3""#), "{config}");
    assert!(config.contains(&url), "{config}");
    assert!(!config.contains(KEY), "key in config.toml");
    let creds = env.home.join("credentials.env");
    assert_eq!(mode(&creds), 0o600);
    assert!(
        std::fs::read_to_string(&creds)
            .unwrap()
            .contains(&format!("OPENROUTER_API_KEY={KEY}"))
    );

    // The verification request went to chat completions with the key.
    let requests = seen.lock().unwrap().clone();
    let verify = requests
        .iter()
        .find(|r| r.path.ends_with("/chat/completions"))
        .expect("verification request");
    assert_eq!(verify.headers["authorization"], format!("Bearer {KEY}"));
    assert_eq!(verify.body["model"], "z-ai/glm-5.3");

    // `oscar model` reports sources, never the key.
    let out = env.oscar().arg("model").output().unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("openrouter (file"), "{all}");
    assert!(all.contains("z-ai/glm-5.3 (file"), "{all}");
    assert!(all.contains("OPENROUTER_API_KEY configured (file"), "{all}");
    assert!(all.contains("mode 600"), "{all}");
    assert!(!all.contains(KEY), "key printed: {all}");
}

#[test]
fn setup_refuses_to_write_when_verification_fails() {
    let env = Env::new("setup-fail");
    let mut child = env
        .oscar()
        .args(["--provider", "openrouter", "--model", "z-ai/glm-5.3"])
        .args([
            "--base-url",
            "http://127.0.0.1:9/api/v1",
            "setup",
            "--key-stdin",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{KEY}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(!out.status.success());
    assert!(text(&out).contains("nothing was written"), "{}", text(&out));
    assert!(!env.home.join("config.toml").exists());
    assert!(!env.home.join("credentials.env").exists());
}

#[test]
fn flag_beats_env_beats_file_and_the_key_never_shows() {
    let env = Env::new("precedence");
    env.write_config("provider = \"opencode-go\"\nmodel = \"deepseek-v4.1-flash\"\n");
    env.write_key("OPENCODE_GO_API_KEY", KEY);

    let out = env.oscar().arg("model").output().unwrap();
    let all = text(&out);
    assert!(all.contains("deepseek-v4.1-flash (file"), "{all}");
    assert!(
        all.contains("https://opencode.ai/zen/go/v1 (built-in default)"),
        "{all}"
    );
    assert!(all.contains("chat-completions"), "{all}");

    let out = env
        .oscar()
        .env("OSCAR_MODEL", "glm-5.3")
        .env("OPENCODE_GO_BASE_URL", "http://proxy.example/v1")
        .arg("model")
        .output()
        .unwrap();
    let all = text(&out);
    assert!(all.contains("glm-5.3 (env OSCAR_MODEL)"), "{all}");
    assert!(
        all.contains("http://proxy.example/v1 (env OPENCODE_GO_BASE_URL)"),
        "{all}"
    );

    let out = env
        .oscar()
        .env("OSCAR_MODEL", "glm-5.3")
        .args(["--model", "opencode-go/minimax-m3", "model"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(all.contains("minimax-m3 (flag --model)"), "{all}");
    assert!(all.contains("anthropic-messages"), "{all}");

    let out = env
        .oscar()
        .env("OPENCODE_GO_API_KEY", "env-key-value-1234567890")
        .arg("doctor")
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(
        all.contains("OPENCODE_GO_API_KEY configured (env OPENCODE_GO_API_KEY)"),
        "{all}"
    );
    assert!(all.contains("approve     auto (built-in default)"), "{all}");
    assert!(
        !all.contains(KEY) && !all.contains("env-key-value"),
        "key printed: {all}"
    );
}

#[test]
fn a_missing_key_names_the_variable_and_the_file() {
    let env = Env::new("missing-key");
    env.write_config("provider = \"opencode-go\"\nmodel = \"deepseek-v4.1-flash\"\n");
    let out = env.oscar().args(["run", "hello"]).output().unwrap();
    assert!(!out.status.success());
    let all = text(&out);
    assert!(all.contains("OPENCODE_GO_API_KEY is not set"), "{all}");
    assert!(
        all.contains(&env.home.join("credentials.env").display().to_string()),
        "{all}"
    );
}

#[test]
fn config_drives_runs_through_chat_and_anthropic_routes_and_env_overrides_file() {
    let env = Env::new("routes");
    let (url_a, seen_a) = mock_provider(models());
    let (url_b, seen_b) = mock_provider(models());
    env.write_config(&format!(
        "provider = \"opencode-go\"\nmodel = \"opencode-go/glm-5.3\"\nbase_url = \"{url_a}/v1\"\n"
    ));
    env.write_key("OPENCODE_GO_API_KEY", KEY);

    let out = env.oscar().args(["run", "hi", "--json"]).output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["text"], "chat route");
    let req = seen_a.lock().unwrap().last().unwrap().clone();
    assert_eq!(req.path, "/v1/chat/completions");
    assert_eq!(req.body["model"], "glm-5.3");
    assert_eq!(req.headers["authorization"], format!("Bearer {KEY}"));

    // An Anthropic-routed OpenCode model goes to /v1/messages with x-api-key.
    let out = env
        .oscar()
        .args(["--model", "minimax-m3", "run", "hi", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["text"], "anthropic route");
    let req = seen_a.lock().unwrap().last().unwrap().clone();
    assert_eq!(req.path, "/v1/messages");
    assert_eq!(req.headers["x-api-key"], KEY);

    // A Responses-routed OpenCode model goes to /v1/responses, same base.
    let out = env
        .oscar()
        .args(["--model", "gpt-5.6-luna", "run", "hi", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["text"], "responses route");
    let req = seen_a.lock().unwrap().last().unwrap().clone();
    assert_eq!(req.path, "/v1/responses");
    assert_eq!(req.headers["authorization"], format!("Bearer {KEY}"));
    assert!(req.headers.contains_key("x-opencode-session"));
    assert_eq!(req.body["model"], "gpt-5.6-luna");
    assert_eq!(req.body["store"], false);

    // The environment overrides the file's base URL.
    let out = env
        .oscar()
        .env("OPENCODE_GO_BASE_URL", format!("{url_b}/v1"))
        .args(["run", "hi", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        seen_b.lock().unwrap().last().unwrap().path,
        "/v1/chat/completions"
    );
}

#[test]
fn model_set_validates_persists_and_accepts_responses_models() {
    let env = Env::new("model-set");
    let mut listed = models();
    listed["data"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!(
            {"id": "text-only-1", "supported_parameters": ["temperature"]}
        ));
    let (url, _) = mock_provider(listed);
    env.write_config(&format!(
        "provider = \"opencode-go\"\nmodel = \"deepseek-v4.1-flash\"\nbase_url = \"{url}/v1\"\n"
    ));
    env.write_key("OPENCODE_GO_API_KEY", KEY);

    // A model the catalogue says takes no tools is refused.
    let out = env
        .oscar()
        .args(["model", "set", "text-only-1"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("does not accept tool calls"),
        "{}",
        text(&out)
    );
    let config = std::fs::read_to_string(env.home.join("config.toml")).unwrap();
    assert!(
        config.contains("deepseek-v4.1-flash"),
        "config changed on refusal"
    );

    // A Responses-routed model is accepted and says which API it uses.
    let out = env
        .oscar()
        .args(["model", "set", "gpt-5.6-luna"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("gpt-5.6-luna (responses)"),
        "{}",
        text(&out)
    );
    let config = std::fs::read_to_string(env.home.join("config.toml")).unwrap();
    assert!(config.contains("gpt-5.6-luna"), "{config}");
    let out = env.oscar().arg("model").output().unwrap();
    assert!(text(&out).contains("api       responses"), "{}", text(&out));

    let out = env
        .oscar()
        .args(["model", "set", "opencode-go/glm-5.3"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let out = env.oscar().arg("model").output().unwrap();
    assert!(text(&out).contains("glm-5.3 (file"), "{}", text(&out));

    // Switching provider drops the old provider's base URL.
    let out = env
        .oscar()
        .args(["--provider", "openrouter", "model", "set", "z-ai/glm-5.3"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let config = std::fs::read_to_string(env.home.join("config.toml")).unwrap();
    assert!(config.contains(r#"provider = "openrouter""#), "{config}");
    assert!(config.contains(r#"base_url = """#), "{config}");
    assert!(
        text(&out).contains("OPENROUTER_API_KEY is not set"),
        "{}",
        text(&out)
    );
}

#[test]
fn model_list_is_live_with_marks_and_falls_back_to_static() {
    let env = Env::new("model-list");
    let (url, _) = mock_provider(models());
    env.write_config(&format!(
        "provider = \"opencode-go\"\nmodel = \"deepseek-v4.1-flash\"\nbase_url = \"{url}/v1\"\n"
    ));
    env.write_key("OPENCODE_GO_API_KEY", KEY);
    let out = env.oscar().args(["model", "list"]).output().unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("opencode-go models (live)"), "{all}");
    assert!(
        all.contains("minimax-m3") && all.contains("anthropic-messages"),
        "{all}"
    );
    let luna = all
        .lines()
        .find(|l| l.contains("gpt-5.6-luna"))
        .unwrap_or_default();
    assert!(
        luna.trim_end().ends_with("responses") && !luna.contains("cannot be used"),
        "{all}"
    );
    assert!(all.contains("(current)"), "{all}");

    // Unreachable endpoint and no cache: static seeds, with the reason.
    let out = env
        .oscar()
        .env("OPENCODE_GO_BASE_URL", "http://127.0.0.1:9/v1")
        .args(["model", "list", "--refresh"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(
        all.contains("opencode-go models (static fallback)"),
        "{all}"
    );
    assert!(all.contains("unavailable"), "{all}");
    assert!(all.contains("deepseek-v4.1-flash"), "{all}");
}

#[test]
fn doctor_probe_checks_connectivity_with_the_key() {
    let env = Env::new("probe");
    let (url, seen) = mock_provider(models());
    env.write_config(&format!(
        "provider = \"openrouter\"\nmodel = \"z-ai/glm-5.3\"\nbase_url = \"{url}\"\n"
    ));
    env.write_key("OPENROUTER_API_KEY", KEY);
    let out = env.oscar().args(["doctor", "--probe"]).output().unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("/models: ok, 5 model(s)"), "{all}");
    assert!(!all.contains(KEY), "{all}");
    assert_eq!(
        seen.lock().unwrap()[0].headers["authorization"],
        format!("Bearer {KEY}")
    );

    let out = env
        .oscar()
        .env("OPENROUTER_BASE_URL", "http://127.0.0.1:9")
        .args(["doctor", "--probe"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out).contains("FAILED"), "{}", text(&out));
}

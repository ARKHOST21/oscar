//! Models from the CLI: named custom providers, aliases, auto-detection,
//! `/model` in the line chat, `/fast`, `/reasoning … save`, per-model
//! tables, side-task models, key pools (`oscar auth keys`) and `oscar
//! usage` — against local fake servers, with a cleared environment, a
//! HOME and OSCAR_HOME of each test's own, and never a real key.

mod chat_support;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

const KEY: &str = "sk-or-v1-MODELSTESTKEY0123456789";

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
    body: serde_json::Value,
}

/// A provider: chat completions (echoing the model it was asked for, with
/// rate-limit headers), Anthropic messages, `/models`, and OpenRouter's
/// `/credits` and `/key`.
fn fake_provider() -> (String, Arc<Mutex<Vec<Seen>>>) {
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
            let body: serde_json::Value =
                serde_json::from_slice(&buf[end + 4..]).unwrap_or_default();
            log.lock().unwrap().push(Seen {
                path: path.clone(),
                headers,
                body: body.clone(),
            });
            let mut extra = String::new();
            let (kind, payload) = if path.ends_with("/models") {
                (
                    "application/json",
                    serde_json::json!({"data": [
                        {"id": "z-ai/glm-5.3"}, {"id": "glm-5.3"}, {"id": "qwen3"}
                    ]})
                    .to_string(),
                )
            } else if path.ends_with("/credits") {
                (
                    "application/json",
                    serde_json::json!({"data": {"total_credits": 10.0, "total_usage": 2.5}})
                        .to_string(),
                )
            } else if path.ends_with("/key") {
                (
                    "application/json",
                    serde_json::json!({"data": {"limit": 5.0, "limit_remaining": 4.0,
                        "limit_reset": "monthly", "usage": 1.0}})
                    .to_string(),
                )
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
            } else {
                extra =
                    "x-ratelimit-limit-requests: 500\r\nx-ratelimit-remaining-requests: 499\r\n"
                        .into();
                let model = body["model"].as_str().unwrap_or("?").to_string();
                (
                    "text/event-stream",
                    format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        serde_json::json!({"choices":[{"delta":{"content": format!("chat route via {model}")}}]}),
                        serde_json::json!({"choices":[{"delta":{},"finish_reason":"stop"}],
                            "usage":{"prompt_tokens":10,"completion_tokens":3}})
                    ),
                )
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n{extra}Connection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, seen)
}

struct Env {
    root: oscar_testkit::TempDir,
    home: PathBuf,
    ws: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("models-{tag}"));
        let ws = root.join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(root.join("user")).unwrap();
        Self {
            home: root.join("home"),
            ws,
            root,
        }
    }

    fn oscar(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
        cmd.env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", self.root.join("user"))
            .env("OSCAR_HOME", &self.home)
            .env("OSCAR_REVIEW", "0")
            .env("OSCAR_SESSION_TITLES", "off")
            .arg("--workspace")
            .arg(&self.ws)
            .stdin(Stdio::null());
        cmd
    }

    fn write_config(&self, text: &str) {
        std::fs::create_dir_all(&self.home).unwrap();
        std::fs::write(self.home.join("config.toml"), text).unwrap();
    }

    fn write_keys(&self, lines: &[(&str, &str)]) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::create_dir_all(&self.home).unwrap();
        let path = self.home.join("credentials.env");
        let text: String = lines.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }

    fn credentials(&self) -> String {
        std::fs::read_to_string(self.home.join("credentials.env")).unwrap_or_default()
    }

    /// `oscar` with `input` on stdin.
    fn with_stdin(&self, args: &[&str], input: &str) -> Output {
        let mut child = self
            .oscar()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn custom_config(url: &str) -> String {
    format!(
        r#"provider = "mylab"
model = "qwen3"

[model_aliases]
claudeish = "proxy:claude-sonnet-5"

[providers.mylab]
api = "openai"
base_url = "{url}/v1"
key_env = "MYLAB_KEY"
extra_headers = {{ "X-Team" = "research" }}
extra_body = {{ top_k = 20 }}
context_length = 65536
models = ["qwen3", "qwen3-32b"]

[providers.proxy]
api = "anthropic"
base_url = "{url}/anthropic"
key_cmd = ["echo", "proxy-key-from-cmd"]
"#
    )
}

#[test]
fn custom_providers_answer_with_their_own_key_headers_and_api() {
    let env = Env::new("custom");
    let (url, seen) = fake_provider();
    env.write_config(&custom_config(&url));
    env.write_keys(&[("MYLAB_KEY", "mylab-secret-key-123")]);

    let out = env.oscar().args(["run", "hello"]).output().unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("chat route via qwen3"), "{all}");
    {
        let seen = seen.lock().unwrap();
        let chat = seen
            .iter()
            .find(|s| s.path == "/v1/chat/completions")
            .unwrap();
        assert_eq!(chat.headers["authorization"], "Bearer mylab-secret-key-123");
        assert_eq!(chat.headers["x-team"], "research");
        assert_eq!(chat.body["top_k"], 20);
    }

    // The other provider through an alias: Anthropic messages, the key
    // from key_cmd.
    let out = env
        .oscar()
        .args(["run", "-m", "claudeish", "hello"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("anthropic route"), "{all}");
    {
        let seen = seen.lock().unwrap();
        let msg = seen
            .iter()
            .find(|s| s.path.ends_with("/v1/messages"))
            .unwrap();
        assert_eq!(msg.headers["x-api-key"], "proxy-key-from-cmd");
        assert_eq!(msg.body["model"], "claude-sonnet-5");
    }

    // Doctor names them, never their keys; the window comes from the table.
    let out = env.oscar().arg("doctor").output().unwrap();
    let all = text(&out);
    assert!(all.contains("mylab — chat-completions at"), "{all}");
    assert!(all.contains("proxy — anthropic-messages at"), "{all}");
    assert!(all.contains("key from key_cmd"), "{all}");
    assert!(all.contains("claudeish → proxy:claude-sonnet-5"), "{all}");
    assert!(
        all.contains("65536 tokens ([providers.mylab] context_length)"),
        "{all}"
    );
    assert!(!all.contains("mylab-secret-key-123"), "{all}");
    assert!(!all.contains("proxy-key-from-cmd"), "{all}");

    // A missing key says which variable.
    env.write_keys(&[]);
    let out = env.oscar().args(["run", "hello"]).output().unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("MYLAB_KEY is not set"),
        "{}",
        text(&out)
    );
}

#[test]
fn aliases_are_managed_and_work_in_fallbacks() {
    let env = Env::new("aliases");
    let (url, _seen) = fake_provider();
    env.write_config(&custom_config(&url));
    env.write_keys(&[("MYLAB_KEY", "mylab-secret-key-123")]);

    let out = env
        .oscar()
        .args(["model", "alias", "add", "big", "mylab:qwen3-32b"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let out = env
        .oscar()
        .args(["model", "alias", "list"])
        .output()
        .unwrap();
    assert!(text(&out).contains("big"), "{}", text(&out));
    assert!(text(&out).contains("mylab:qwen3-32b"), "{}", text(&out));
    // Not a provider's name, and the target must name a provider.
    let out = env
        .oscar()
        .args(["model", "alias", "add", "openrouter", "mylab:x"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let out = env
        .oscar()
        .args(["model", "alias", "add", "loose", "just-a-model"])
        .output()
        .unwrap();
    assert!(!out.status.success());

    let out = env
        .oscar()
        .args(["run", "-m", "big", "hi"])
        .output()
        .unwrap();
    assert!(
        text(&out).contains("chat route via qwen3-32b"),
        "{}",
        text(&out)
    );

    // An alias in the fallback list resolves like the primary; `oscar
    // config set` knows the aliases, and still refuses unknown providers.
    let out = env
        .oscar()
        .args(["config", "set", "fallback", "big, nope:x"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("unknown provider `nope`"),
        "{}",
        text(&out)
    );
    let out = env
        .oscar()
        .args(["config", "set", "fallback", "big, claudeish"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let out = env.oscar().arg("doctor").output().unwrap();
    let all = text(&out);
    assert!(all.contains("1. mylab · qwen3-32b"), "{all}");
    assert!(all.contains("2. proxy · claude-sonnet-5"), "{all}");

    let out = env
        .oscar()
        .args(["model", "alias", "remove", "big"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let config = std::fs::read_to_string(env.home.join("config.toml")).unwrap();
    assert!(!config.contains("big ="), "{config}");
    assert!(config.contains("[providers.mylab]"), "{config}");
}

#[test]
fn a_provider_is_auto_detected_from_the_keys_present() {
    let env = Env::new("auto");
    let (url, _seen) = fake_provider();
    let run = |args: &[&str]| {
        env.oscar()
            .env("OPENROUTER_API_KEY", KEY)
            .env("OPENROUTER_BASE_URL", format!("{url}/api/v1"))
            .args(args)
            .output()
            .unwrap()
    };
    let out = run(&["doctor"]);
    let all = text(&out);
    assert!(
        all.contains("openrouter (from auto-detected: OPENROUTER_API_KEY is set)"),
        "{all}"
    );
    assert!(
        all.contains("the auto-detected provider's suggested model"),
        "{all}"
    );
    assert!(!all.contains(KEY), "{all}");
    let out = run(&["run", "hello"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("chat route via"), "{}", text(&out));

    // A key in credentials.env counts too; `provider = "auto"` asks for it.
    env.write_config("provider = \"auto\"\n");
    env.write_keys(&[("DEEPSEEK_API_KEY", "ds-test-key")]);
    let out = env.oscar().arg("doctor").output().unwrap();
    assert!(
        text(&out)
            .contains("deepseek (from auto-detected: DEEPSEEK_API_KEY is in credentials.env)"),
        "{}",
        text(&out)
    );
}

#[test]
fn the_line_chat_switches_models_fast_and_reasoning() {
    let env = Env::new("line");
    let (url, seen) = fake_provider();
    env.write_config(&custom_config(&url));
    env.write_keys(&[("MYLAB_KEY", "mylab-secret-key-123")]);
    let script = "/model\n\
                  /model 3 --reasoning high\n\
                  first\n\
                  /model claudeish\n\
                  second\n\
                  /fast on\n\
                  /reasoning max save\n\
                  /model reset\n\
                  third\n\
                  /usage\n";
    let out = env.with_stdin(&["--line", "chat"], script);
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    // The numbered list: the current model first, then the alias and the
    // custom provider's models.
    assert!(all.contains("1. mylab:qwen3 — current"), "{all}");
    assert!(
        all.contains("claudeish — alias for proxy:claude-sonnet-5"),
        "{all}"
    );
    assert!(all.contains("now using mylab:qwen3-32b"), "{all}");
    assert!(all.contains("reasoning high"), "{all}");
    assert!(
        all.contains("this conversation only; --global saves it"),
        "{all}"
    );
    assert!(all.contains("chat route via qwen3-32b"), "{all}");
    assert!(all.contains("now using proxy:claude-sonnet-5"), "{all}");
    assert!(all.contains("anthropic route"), "{all}");
    assert!(all.contains("/fast not turned on"), "{all}");
    assert!(all.contains("saved as reasoning_effort"), "{all}");
    assert!(
        all.contains("back to the configured model: mylab:qwen3"),
        "{all}"
    );
    assert!(all.contains("chat route via qwen3"), "{all}");
    assert!(all.contains("Context: about"), "{all}");
    assert!(all.contains("Rate limits (mylab"), "{all}");
    let config = std::fs::read_to_string(env.home.join("config.toml")).unwrap();
    assert!(config.contains("reasoning_effort = \"max\""), "{config}");
    // Without --global the configured model did not change (its line is
    // kept as written: writes keep the file's own layout).
    assert!(config.contains("model = \"qwen3\"\n"), "{config}");
    let seen = seen.lock().unwrap();
    assert!(seen.iter().any(|s| s.path.ends_with("/v1/messages")));
}

#[test]
fn a_global_switch_is_written_to_the_config() {
    let env = Env::new("global");
    let (url, _seen) = fake_provider();
    env.write_config(&custom_config(&url));
    env.write_keys(&[("MYLAB_KEY", "mylab-secret-key-123")]);
    let out = env.with_stdin(
        &["--line", "chat"],
        "/model mylab:qwen3-32b --global --reasoning low\n",
    );
    assert!(out.status.success(), "{}", text(&out));
    let config = std::fs::read_to_string(env.home.join("config.toml")).unwrap();
    assert!(config.contains("model = \"qwen3-32b\"\n"), "{config}");
    assert!(config.contains("reasoning_effort = \"low\""), "{config}");
    assert!(config.contains("[providers.proxy]"), "{config}");
}

#[test]
fn per_model_tables_and_side_models_show_in_doctor() {
    let env = Env::new("permodel");
    let (url, _seen) = fake_provider();
    // Top-level keys first, then the tables.
    let config = custom_config(&url).replacen(
        "model = \"qwen3\"\n",
        "model = \"qwen3\"\ntitle_model = \"proxy:claude-haiku-4-5\"\naux_model = \"mylab:qwen3\"\n\
         fast_mode = \"on\"\npool_strategy = \"round_robin\"\n\n\
         [models.\"mylab:qwen3\"]\ncontext_window = 333000\nreasoning_effort = \"max\"\n",
        1,
    );
    env.write_config(&config);
    env.write_keys(&[
        ("MYLAB_KEY", "mylab-secret-key-1"),
        ("MYLAB_KEY_2", "mylab-secret-key-2"),
    ]);
    let out = env.oscar().arg("doctor").output().unwrap();
    let all = text(&out);
    assert!(
        all.contains("333000 tokens ([models.\"mylab:qwen3\"])"),
        "{all}"
    );
    assert!(all.contains("max — "), "{all}");
    assert!(all.contains("fast_mode is on but not used"), "{all}");
    assert!(all.contains("2 keys for mylab, 0 cooling down"), "{all}");
    assert!(all.contains("pool_strategy round_robin"), "{all}");
    assert!(all.contains("title_model proxy:claude-haiku-4-5"), "{all}");
    assert!(
        all.contains("compression_model mylab:qwen3 (from aux_model)"),
        "{all}"
    );
    assert!(!all.contains("mylab-secret-key"), "{all}");
}

#[test]
fn key_pools_are_managed_without_showing_keys() {
    let env = Env::new("keys");
    let add =
        |key: &str| env.with_stdin(&["auth", "keys", "add", "openrouter"], &format!("{key}\n"));
    let out = add("sk-or-v1-firstkeyAAAA1111");
    assert!(out.status.success(), "{}", text(&out));
    assert!(
        text(&out).contains("as OPENROUTER_API_KEY "),
        "{}",
        text(&out)
    );
    let out = add("sk-or-v1-secondkeyBBBB2222");
    assert!(
        text(&out).contains("as OPENROUTER_API_KEY_2"),
        "{}",
        text(&out)
    );
    let out = add("sk-or-v1-secondkeyBBBB2222");
    assert!(!out.status.success(), "a key is saved once");

    let list = |env: &Env| {
        let out = env
            .oscar()
            .args(["auth", "keys", "list", "openrouter"])
            .output()
            .unwrap();
        text(&out)
    };
    let shown = list(&env);
    assert!(shown.contains("#1 OPENROUTER_API_KEY "), "{shown}");
    assert!(shown.contains("#2 OPENROUTER_API_KEY_2"), "{shown}");
    assert!(
        !shown.contains("firstkey") && !shown.contains("secondkey"),
        "{shown}"
    );

    // The second key first.
    let out = env
        .oscar()
        .args(["auth", "keys", "priority", "openrouter", "2", "1"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let creds = env.credentials();
    assert!(
        creds.contains("OPENROUTER_API_KEY=sk-or-v1-secondkeyBBBB2222"),
        "{creds}"
    );
    assert!(
        creds.contains("OPENROUTER_API_KEY_2=sk-or-v1-firstkeyAAAA1111"),
        "{creds}"
    );

    let out = env
        .oscar()
        .args(["auth", "keys", "reset", "openrouter"])
        .output()
        .unwrap();
    assert!(text(&out).contains("back in service"), "{}", text(&out));

    let out = env
        .oscar()
        .args(["auth", "keys", "remove", "openrouter", "1"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let creds = env.credentials();
    assert!(
        creds.contains("OPENROUTER_API_KEY=sk-or-v1-firstkeyAAAA1111"),
        "{creds}"
    );
    assert!(!creds.contains("secondkey"), "{creds}");
    assert!(!creds.contains("OPENROUTER_API_KEY_2"), "{creds}");
    let out = env
        .oscar()
        .args(["auth", "keys", "remove", "openrouter", "5"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    // A sign-in provider has no key pool.
    let out = env
        .oscar()
        .args(["auth", "keys", "list", "chatgpt"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out).contains("signs in"), "{}", text(&out));
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(env.home.join("credentials.env"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);
}

#[test]
fn usage_reports_the_session_and_the_account() {
    let env = Env::new("usage");
    let (url, _seen) = fake_provider();
    let oscar = || {
        let mut cmd = env.oscar();
        cmd.env("OPENROUTER_API_KEY", KEY)
            .env("OPENROUTER_BASE_URL", format!("{url}/api/v1"))
            .env("OSCAR_PROVIDER", "openrouter")
            .env("OSCAR_MODEL", "z-ai/glm-5.3");
        cmd
    };
    let out = oscar().args(["usage"]).output().unwrap();
    assert!(text(&out).contains("No sessions yet"), "{}", text(&out));
    let out = oscar().args(["run", "hello"]).output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let out = oscar().args(["usage"]).output().unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("Session "), "{all}");
    assert!(all.contains("Context: about"), "{all}");
    assert!(all.contains("Tokens: 10 in"), "{all}");
    assert!(all.contains("OpenRouter credits: $7.50 left"), "{all}");
    assert!(
        all.contains("This key: $4.00 of $5.00 left, resets monthly"),
        "{all}"
    );
    assert!(all.contains("requests: 499 of 500 left"), "{all}");
    assert!(!all.contains(KEY), "{all}");
    let out = oscar().args(["usage", "--offline"]).output().unwrap();
    assert!(
        text(&out).contains("not asked (--offline)"),
        "{}",
        text(&out)
    );

    // A provider with nothing to tell: unknown, not guessed.
    let (echo, _) = fake_provider();
    let out = env
        .oscar()
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", format!("{echo}/v1"))
        .env("OSCAR_MODEL", "m")
        .args(["usage", "--offline"])
        .output()
        .unwrap();
    assert!(text(&out).contains("unknown"), "{}", text(&out));
}

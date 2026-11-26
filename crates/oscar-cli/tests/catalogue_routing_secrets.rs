//! The models.dev catalogue (prices, windows, output limits), OpenRouter
//! provider routing and API keys from secret managers, end to end: local
//! fake servers for the provider and models.dev, fake `op`/`bw` scripts,
//! a cleared environment, never a real key or network.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    headers: HashMap<String, String>,
    body: serde_json::Value,
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// A local server: chat completions answer "ok" with usage; any path
/// ending in `api.json` serves `catalogue`.
fn server(catalogue: Option<serde_json::Value>) -> (String, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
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
            seen.lock().unwrap().push(Seen {
                path: path.clone(),
                headers,
                body,
            });
            let (kind, payload) = match &catalogue {
                Some(document) if path.ends_with("api.json") => {
                    ("application/json", document.to_string())
                }
                _ => (
                    "text/event-stream",
                    format!(
                        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
                        serde_json::json!({"choices":[{"delta":{"content":"ok"}}]}),
                        serde_json::json!({"choices":[],"usage":{"prompt_tokens":1000,"completion_tokens":500}})
                    ),
                ),
            };
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, log)
}

struct Env {
    root: oscar_testkit::TempDir,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("crs-{tag}"));
        std::fs::create_dir_all(root.join("ws")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        Self { root }
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn script(&self, name: &str, body: &str) -> PathBuf {
        let path = self.root.join("bin").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        oscar_testkit::write_executable(&path, format!("#!/bin/sh\n{body}"));
        path
    }

    fn oscar(&self, env: &[(&str, &str)], args: &[&str]) -> (bool, String, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("OSCAR_HOME", self.home())
            .env("OSCAR_WORKSPACE", self.root.join("ws"))
            .env("OSCAR_REVIEW", "0");
        for (k, v) in env {
            command.env(k, v);
        }
        let out = command.args(args).output().unwrap();
        (
            out.status.success(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    }
}

#[test]
fn openrouter_routing_is_sent_and_shown_in_doctor() {
    let env = Env::new("routing");
    let (url, seen) = server(None);
    env.write(
        "home/config.toml",
        "provider = \"openrouter\"\nmodel = \"anthropic/claude-sonnet-4.5\"\n\
         openrouter_sort = \"price\"\nopenrouter_only = [\"anthropic\", \"google\"]\n\
         openrouter_data_collection = \"deny\"\nopenrouter_allow_fallbacks = \"off\"\n",
    );
    let vars = [
        ("OPENROUTER_API_KEY", "sk-or-test-routing"),
        ("OPENROUTER_BASE_URL", url.as_str()),
    ];
    let (ok, _, err) = env.oscar(&vars, &["run", "hi"]);
    assert!(ok, "{err}");
    let body = seen
        .lock()
        .unwrap()
        .iter()
        .find(|s| s.path.ends_with("/chat/completions"))
        .map(|s| s.body.clone())
        .unwrap();
    assert_eq!(
        body["provider"],
        serde_json::json!({
            "sort": "price",
            "only": ["anthropic", "google"],
            "data_collection": "deny",
            "allow_fallbacks": false
        })
    );
    let (ok, out, err) = env.oscar(&vars, &["doctor"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("routing     OpenRouter: sorted by price; only anthropic, google"),
        "{out}"
    );

    // Another provider: routing is not sent, and doctor says why.
    let (url, seen) = server(None);
    let other = [
        ("OSCAR_PROVIDER", "openai-compatible"),
        ("OPENAI_API_KEY", "test"),
        ("OPENAI_BASE_URL", url.as_str()),
        ("OSCAR_MODEL", "fake"),
    ];
    let (ok, _, err) = env.oscar(&other, &["run", "hi"]);
    assert!(ok, "{err}");
    assert!(seen.lock().unwrap()[0].body.get("provider").is_none());
    let (_, out, _) = env.oscar(&other, &["doctor"]);
    assert!(out.contains("not sent: only OpenRouter"), "{out}");
}

fn catalogue() -> serde_json::Value {
    serde_json::json!({
        "openai": {"models": {
            "gpt-catalogue-test": {
                "cost": {"input": 2, "output": 8, "cache_read": 0.5},
                "limit": {"context": 123456, "output": 23456}
            }
        }}
    })
}

#[test]
fn the_catalogue_feeds_limits_prices_and_costs() {
    let env = Env::new("catalogue");
    let (catalogue_url, catalogue_seen) = server(Some(catalogue()));
    let (provider_url, _) = server(None);
    let dev_url = format!("{catalogue_url}/api.json");
    let vars = [
        ("OSCAR_PROVIDER", "openai-compatible"),
        ("OPENAI_API_KEY", "test"),
        ("OPENAI_BASE_URL", provider_url.as_str()),
        ("OSCAR_MODEL", "gpt-catalogue-test"),
        ("OSCAR_MODELS_DEV_URL", dev_url.as_str()),
    ];
    // Before it is fetched: defaults, and no price.
    let (ok, out, err) = env.oscar(&vars, &["doctor"]);
    assert!(ok, "{err}");
    assert!(out.contains("not fetched"), "{out}");
    assert!(out.contains("prices      unknown for this model"), "{out}");
    let (ok, out, _) = env.oscar(&vars, &["run", "--json", "hi"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["cost_usd"].is_null(), "unknown, not free: {v}");
    // A local provider never fetches on its own.
    assert!(catalogue_seen.lock().unwrap().is_empty());

    let (ok, out, err) = env.oscar(&vars, &["model", "catalogue", "--refresh"]);
    assert!(ok, "{err}");
    assert!(out.contains("1 models from 1 providers"), "{out}");
    assert!(
        out.contains("window      123456 tokens (models.dev: openai)"),
        "{out}"
    );
    assert!(
        catalogue_seen.lock().unwrap()[0]
            .headers
            .get("user-agent")
            .is_some_and(|ua| ua.starts_with("Oscar-Agent/"))
    );
    assert!(env.home().join("cache/models-dev.json").is_file());

    let (ok, out, err) = env.oscar(&vars, &["doctor"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("23456 tokens per reply (models.dev: openai)"),
        "{out}"
    );
    assert!(out.contains("123456 tokens (models.dev: openai)"), "{out}");
    assert!(
        out.contains("prices      $2 in · $8 out · $0.50 cached · $2 cache write per million tokens (models.dev: openai)"),
        "{out}"
    );
    let (ok, out, _) = env.oscar(&vars, &["run", "--json", "hi"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let cost = v["cost_usd"].as_f64().unwrap();
    assert!(
        (cost - (1000.0 * 2.0 + 500.0 * 8.0) / 1e6).abs() < 1e-9,
        "{v}"
    );

    // Off: built-in tables only.
    env.write("home/config.toml", "models_dev = \"off\"\n");
    let (_, out, _) = env.oscar(&vars, &["doctor"]);
    assert!(out.contains("catalogue   off (models_dev = off)"), "{out}");
    assert!(!out.contains("(models.dev"), "{out}");
}

const FAKE_OP: &str = r#"
[ "$1" = "read" ] && [ "$2" = "op://Private/OpenAI/credential" ] && { printf 'sk-from-1password\n'; exit 0; }
echo "[ERROR] no such item op://Private/Secret-Name" >&2; exit 1
"#;

const FAKE_BW: &str = r#"
[ "$1" = "get" ] && [ "$2" = "password" ] && [ "$3" = "openai" ] && { printf 'sk-from-bitwarden'; exit 0; }
[ "$1" = "get" ] && [ "$2" = "item" ] && [ "$3" = "openai" ] && {
  echo '{"id":"x","fields":[{"name":"api key","value":"sk-from-bw-field"}]}'; exit 0; }
exit 1
"#;

fn bearer(seen: &Log) -> String {
    seen.lock()
        .unwrap()
        .last()
        .and_then(|s| s.headers.get("authorization").cloned())
        .unwrap_or_default()
}

#[test]
fn api_keys_come_from_secret_managers_and_stay_in_memory() {
    let env = Env::new("secrets");
    let op = env.script("op", FAKE_OP);
    let bw = env.script("bw", FAKE_BW);
    let key_cmd = env.script("key-helper", "printf 'sk-from-command\\n'");
    let (url, seen) = server(None);
    let base = [
        ("OSCAR_PROVIDER", "openai-compatible"),
        ("OPENAI_BASE_URL", url.as_str()),
        ("OSCAR_MODEL", "fake"),
    ];
    let creds = |value: &str| {
        env.write(
            "home/credentials.env",
            &format!(
                "OPENAI_API_KEY={value}\nOSCAR_VAULT_OP={}\nOSCAR_VAULT_BW={}\n",
                op.display(),
                bw.display()
            ),
        );
    };

    for (value, expected) in [
        (
            format!("cmd:{} --flag", key_cmd.display()),
            "sk-from-command",
        ),
        (
            "op://Private/OpenAI/credential".to_string(),
            "sk-from-1password",
        ),
        ("bw://openai/password".to_string(), "sk-from-bitwarden"),
        ("bw://openai/api key".to_string(), "sk-from-bw-field"),
    ] {
        creds(&value);
        let (ok, _, err) = env.oscar(&base, &["run", "hi"]);
        assert!(ok, "{value}: {err}");
        assert_eq!(bearer(&seen), format!("Bearer {expected}"));
        assert!(!err.contains(expected), "never logged");
        // The file keeps the reference.
        let file = std::fs::read_to_string(env.home().join("credentials.env")).unwrap();
        assert!(file.contains(&value) && !file.contains(expected));
    }
    let (ok, out, _) = env.oscar(&base, &["doctor"]);
    assert!(ok);
    assert!(
        out.contains("secrets     read from secret managers: OPENAI_API_KEY (Bitwarden)"),
        "{out}"
    );
    assert!(!out.contains("sk-from"), "{out}");

    // A reference in the environment works the same way.
    std::fs::remove_file(env.home().join("credentials.env")).unwrap();
    let key = format!("cmd:{}", key_cmd.display());
    let mut vars = base.to_vec();
    vars.push(("OPENAI_API_KEY", key.as_str()));
    let (ok, _, err) = env.oscar(&vars, &["run", "hi"]);
    assert!(ok, "{err}");
    assert_eq!(bearer(&seen), "Bearer sk-from-command");

    // A reference that fails leaves the variable unset; doctor names the
    // variable and the kind of failure, never the reference or output.
    creds("op://Private/Secret-Name/credential");
    let (ok, _, err) = env.oscar(&base, &["run", "hi"]);
    assert!(!ok);
    // The error names the variable, the manager and the reason in Oscar's
    // words ("no such item"), never the reference or the program's output.
    assert!(
        err.contains("OPENAI_API_KEY in") && err.contains("refers to 1Password"),
        "{err}"
    );
    assert!(
        !err.contains("Secret-Name") && !err.contains("op://"),
        "{err}"
    );
    let (_, out, _) = env.oscar(&base, &["doctor"]);
    assert!(
        out.contains(
            "NOT READ (left unset): OPENAI_API_KEY: 1Password: the program failed (exit status 1)"
        ),
        "{out}"
    );
    assert!(!out.contains("Secret-Name"), "{out}");
}

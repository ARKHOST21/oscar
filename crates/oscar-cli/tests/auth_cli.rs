//! `oscar auth`, setup and runs for the new providers, against a local fake
//! (portal, inference, Bedrock) with a cleared environment.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct Seen {
    target: String,
    headers: HashMap<String, String>,
    body: String,
}

impl Seen {
    fn path(&self) -> &str {
        self.target.split('?').next().unwrap_or("")
    }
}

type Handler = dyn Fn(&Seen) -> (u16, &'static str, String) + Send + Sync;

fn serve(handler: Box<Handler>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let log = Arc::new(Mutex::new(Vec::new()));
    let seen = log.clone();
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
            let target = lines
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
            let request = Seen {
                target,
                headers,
                body: String::from_utf8_lossy(&buf[end + 4..]).to_string(),
            };
            seen.lock().unwrap().push(request.clone());
            let (status, kind, body) = handler(&request);
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, log)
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

fn json(status: u16, value: serde_json::Value) -> (u16, &'static str, String) {
    (status, "application/json", value.to_string())
}

struct Env {
    root: oscar_testkit::TempDir,
    home: PathBuf,
    ws: PathBuf,
}

impl Env {
    fn new(tag: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("auth-{tag}"));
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
            .arg("--workspace")
            .arg(&self.ws)
            .stdin(Stdio::null());
        cmd
    }

    fn write_config(&self, text: &str) {
        std::fs::create_dir_all(&self.home).unwrap();
        std::fs::write(self.home.join("config.toml"), text).unwrap();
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
fn qwen_sign_in_run_refresh_doctor_and_logout() {
    let env = Env::new("qwen");
    let (url, seen) = serve(Box::new(move |req| match req.path() {
        "/qwen/token" => json(
            200,
            serde_json::json!({"access_token": "qwen-access-SECRET2",
            "refresh_token": "qwen-refresh-SECRET2", "expires_in": 3600}),
        ),
        "/chat/completions" => match req.headers.get("authorization").map(String::as_str) {
            Some("Bearer qwen-access-SECRET1") => chat("first token"),
            Some("Bearer qwen-access-SECRET2") => chat("renewed token"),
            _ => json(401, serde_json::json!({"error": "bad token"})),
        },
        _ => json(404, serde_json::json!({})),
    }));
    let oscar = || {
        let mut cmd = env.oscar();
        cmd.env("QWEN_BASE_URL", &url);
        cmd
    };
    let secret = |all: &str| all.contains("SECRET");
    let line_says = |all: &str, what: &str| {
        all.lines()
            .any(|l| l.trim_start().starts_with("qwen-oauth ") && l.contains(what))
    };

    let out = oscar().args(["auth", "status"]).output().unwrap();
    let all = text(&out);
    assert!(line_says(&all, "not signed in"), "{all}");

    // The Qwen Code CLI's login, copied (that file is never changed).
    let creds = env.root.join("user").join(".qwen").join("oauth_creds.json");
    std::fs::create_dir_all(creds.parent().unwrap()).unwrap();
    let original = serde_json::json!({"access_token": "qwen-access-SECRET1",
        "refresh_token": "qwen-refresh-SECRET1", "token_type": "Bearer",
        "expiry_date": (chrono_now() + 3600) * 1000})
    .to_string();
    std::fs::write(&creds, &original).unwrap();
    let out = oscar()
        .args([
            "auth",
            "login",
            "qwen-oauth",
            "--no-browser",
            "--timeout",
            "30",
        ])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(out.status.success(), "{all}");
    assert!(all.contains("signed in to qwen-oauth"), "{all}");
    assert!(!secret(&all), "token printed: {all}");
    assert_eq!(std::fs::read_to_string(&creds).unwrap(), original);
    let file = env.home.join("auth").join("qwen-oauth.json");
    assert_eq!(mode(&file), 0o600);
    assert_eq!(mode(&env.home.join("auth")), 0o700);

    let out = oscar().args(["auth", "status"]).output().unwrap();
    let all = text(&out);
    assert!(
        line_says(&all, "signed in") && !line_says(&all, "not signed in"),
        "{all}"
    );

    env.write_config("provider = \"qwen-oauth\"\nmodel = \"qwen-model\"\n");
    let out = oscar().args(["run", "hi", "--json"]).output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["text"], "first token");

    let out = oscar().arg("doctor").output().unwrap();
    let all = text(&out);
    assert!(all.contains("sign-in     signed in"), "{all}");
    assert!(
        all.contains("qwen-oauth signed in") && all.contains("openai-codex not signed in"),
        "{all}"
    );
    assert!(!secret(&all), "{all}");

    // Expired on disk: doctor says so, and the next run renews it first.
    let mut record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    record["expires_at"] = serde_json::json!(1);
    record["token_url"] = serde_json::json!(format!("{url}/qwen/token"));
    std::fs::write(&file, record.to_string()).unwrap();
    let out = oscar().arg("doctor").output().unwrap();
    assert!(
        text(&out).contains("expired (renews on the next request)"),
        "{}",
        text(&out)
    );
    let out = oscar().args(["run", "hi", "--json"]).output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["text"], "renewed token");
    assert!(!secret(&text(&out)));
    let refresh = seen
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path() == "/qwen/token")
        .cloned()
        .expect("a refresh");
    assert!(
        refresh.body.contains("refresh_token=qwen-refresh-SECRET1"),
        "{}",
        refresh.body
    );
    assert_eq!(std::fs::read_to_string(&creds).unwrap(), original);

    let out = oscar()
        .args(["auth", "logout", "qwen-oauth"])
        .output()
        .unwrap();
    assert!(
        text(&out).contains("signed out of qwen-oauth"),
        "{}",
        text(&out)
    );
    assert!(!file.exists());
    std::fs::remove_file(&creds).unwrap();
    let out = oscar().args(["run", "hi"]).output().unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("qwen-oauth is not signed in"),
        "{}",
        text(&out)
    );
}

fn chrono_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[test]
fn key_providers_and_claude_subscription_sign_in_are_refused() {
    let env = Env::new("refuse");
    let out = env
        .oscar()
        .args(["auth", "login", "anthropic"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out).contains("takes an API key"), "{}", text(&out));
    for alias in ["claude-oauth", "claude-max", "claude-pro"] {
        let out = env.oscar().args(["auth", "login", alias]).output().unwrap();
        assert!(text(&out).contains("unknown provider"), "{}", text(&out));
        let out = env
            .oscar()
            .args(["--provider", alias, "model"])
            .output()
            .unwrap();
        assert!(text(&out).contains("unknown provider"), "{}", text(&out));
    }
    // Claude Code is used through the user's own program: Oscar never
    // signs in to Claude itself.
    let out = env
        .oscar()
        .args(["auth", "login", "claude-code"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let said = text(&out);
    assert!(
        said.contains("Claude Code's own sign-in") && said.contains("/login"),
        "{said}"
    );
    let out = env
        .oscar()
        .args([
            "--provider",
            "openai-codex",
            "--model",
            "gpt-6-sol",
            "setup",
        ])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).contains("run `oscar auth login openai-codex`"),
        "{}",
        text(&out)
    );
}

#[test]
fn scripted_setup_and_model_list_for_a_new_key_provider() {
    let env = Env::new("deepseek");
    let (url, seen) = serve(Box::new(|req| match req.path() {
        "/models" => json(
            200,
            serde_json::json!({"data": [{"id": "deepseek-flash"}, {"id": "deepseek-v4-pro"}]}),
        ),
        _ => chat("ok"),
    }));
    let key = "sk-deepseek-TESTKEYTESTKEY01";
    let mut child = env
        .oscar()
        .args([
            "--provider",
            "deepseek",
            "--model",
            "deepseek-flash",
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
        .write_all(format!("{key}\n").as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert!(!text(&out).contains(key));
    let creds = std::fs::read_to_string(env.home.join("credentials.env")).unwrap();
    assert!(creds.contains(&format!("DEEPSEEK_API_KEY={key}")));
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|r| r.path() == "/chat/completions"
                && r.headers["authorization"] == format!("Bearer {key}"))
    );
    let out = env
        .oscar()
        .args(["model", "list", "--refresh"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(
        all.contains("deepseek models (live)") && all.contains("deepseek-v4-pro"),
        "{all}"
    );
}

#[test]
fn alternate_key_variables_kimi_code_keys_and_local_servers() {
    let env = Env::new("misc");
    let out = env
        .oscar()
        .env("GEMINI_API_KEY", "gem-key-123456789")
        .args([
            "--provider",
            "gemini",
            "--model",
            "gemini-3.6-flash",
            "model",
        ])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(
        all.contains("GEMINI_API_KEY configured (env GEMINI_API_KEY)"),
        "{all}"
    );
    assert!(
        all.contains("generativelanguage.googleapis.com/v1beta/openai"),
        "{all}"
    );

    let out = env
        .oscar()
        .env("KIMI_API_KEY", "sk-kimi-abcdefghijklmnop")
        .args(["--provider", "kimi", "--model", "kimi-k3", "model"])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(
        all.contains("https://api.kimi.com/coding (from the Kimi Code key"),
        "{all}"
    );
    assert!(all.contains("api       anthropic-messages"), "{all}");

    let (url, seen) = serve(Box::new(|_| chat("local answer")));
    let out = env
        .oscar()
        .args([
            "--provider",
            "ollama",
            "--model",
            "llama3",
            "--base-url",
            &url,
        ])
        .args(["run", "hi", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["text"], "local answer");
    assert!(
        !seen.lock().unwrap()[0]
            .headers
            .contains_key("authorization")
    );

    let out = env
        .oscar()
        .args(["--provider", "custom", "--model", "x", "run", "hi"])
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(text(&out).contains("CUSTOM_BASE_URL"), "{}", text(&out));
}

#[test]
fn bedrock_runs_with_aws_credentials_from_the_environment() {
    let env = Env::new("bedrock");
    let (url, seen) = serve(Box::new(|_| {
        json(
            200,
            serde_json::json!({"output": {"message": {"role": "assistant",
                "content": [{"text": "from bedrock"}]}}, "stopReason": "end_turn",
                "usage": {"inputTokens": 1, "outputTokens": 1}}),
        )
    }));
    let out = env
        .oscar()
        .env("AWS_ACCESS_KEY_ID", "AKIDCLITEST")
        .env("AWS_SECRET_ACCESS_KEY", "cli-secret-value")
        .env("AWS_REGION", "eu-central-1")
        .env("BEDROCK_BASE_URL", &url)
        .args(["--provider", "bedrock", "--model", "amazon.nova-pro-v1:0"])
        .args(["run", "hi", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["text"], "from bedrock");
    let req = seen.lock().unwrap()[0].clone();
    assert_eq!(req.target, "/model/amazon.nova-pro-v1%3A0/converse");
    assert!(req.headers["authorization"].contains("/eu-central-1/bedrock/aws4_request"));
    assert!(!text(&out).contains("cli-secret-value"));

    let out = env
        .oscar()
        .env("AWS_REGION", "eu-central-1")
        .args([
            "--provider",
            "bedrock",
            "--model",
            "amazon.nova-pro-v1:0",
            "model",
        ])
        .output()
        .unwrap();
    let all = text(&out);
    assert!(
        all.contains("bedrock-runtime.eu-central-1.amazonaws.com (from AWS region eu-central-1)"),
        "{all}"
    );
    assert!(all.contains("no AWS credentials"), "{all}");
}

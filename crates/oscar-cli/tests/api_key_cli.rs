//! `oscar api serve` with no key of its own makes one on its first start
//! (credentials.env, mode 600, not printed where it could reach a log), and
//! refuses what a web page could send: a rebound Host, a foreign Origin, a
//! body that is not declared JSON. `--no-key` serves without one, and only
//! when none is configured. Local fakes only; ephemeral ports only.

use std::io::{BufRead, BufReader};
use std::os::unix::fs::PermissionsExt;
use std::process::{Child, Command, Stdio};
use std::time::Duration;

struct Server {
    child: Child,
    url: String,
    stderr: Vec<String>,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn command(root: &std::path::Path, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("OSCAR_HOME", root.join("home"))
        .env("OPENAI_API_KEY", "sk-model-key-not-for-clients")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9")
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_APPROVE", "never")
        .args(["--workspace", root.join("ws").to_str().unwrap()])
        .args(["api", "serve", "--listen", "127.0.0.1:0"])
        .args(args);
    cmd
}

fn start(root: &std::path::Path, args: &[&str]) -> Server {
    let mut child = command(root, args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut seen = Vec::new();
        let mut tx = Some(tx);
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            seen.push(line.clone());
            if let Some(rest) = line.split("Oscar API on ").nth(1)
                && let Some(tx) = tx.take()
            {
                let url = rest.split_whitespace().next().unwrap_or("").to_string();
                let _ = tx.send((url, seen.clone()));
            }
        }
    });
    let (url, stderr) = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the server did not start");
    Server {
        child,
        url: url.trim_end_matches('/').to_string(),
        stderr,
    }
}

fn key_in(root: &std::path::Path) -> Option<String> {
    std::fs::read_to_string(root.join("home/credentials.env"))
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("OSCAR_API_SERVER_KEY="))
        .map(|k| k.trim().trim_matches('"').to_string())
}

#[tokio::test]
async fn a_first_start_makes_a_key_and_web_pages_are_refused() {
    let root = oscar_testkit::TempDir::new("api-key-first");
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let server = start(&root, &[]);
    let key = key_in(&root).expect("a key was saved");
    assert!(key.len() >= 32, "{key}");
    let shown = server.stderr.join("\n");
    assert!(shown.contains("Made a key for the API"), "{shown}");
    assert!(!shown.contains(&key), "the key reached a log: {shown}");
    let mode = std::fs::metadata(root.join("home/credentials.env"))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    let c = reqwest::Client::new();
    let models = format!("{}/models", server.url);
    assert_eq!(c.get(&models).send().await.unwrap().status(), 401);
    let ok = c.get(&models).bearer_auth(&key).send().await.unwrap();
    assert_eq!(ok.status(), 200);

    let chat = format!("{}/chat/completions", server.url);
    let body = r#"{"model":"fake","messages":[{"role":"user","content":"hi"}]}"#;
    // A form or text/plain POST (no preflight in a browser).
    let plain = c
        .post(&chat)
        .bearer_auth(&key)
        .header("content-type", "text/plain")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 415);
    // A page from elsewhere.
    let foreign = c
        .post(&chat)
        .bearer_auth(&key)
        .header("origin", "https://evil.example")
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(foreign.status(), 403);
    // A name rebound to 127.0.0.1.
    let rebound = c
        .get(&models)
        .bearer_auth(&key)
        .header("host", "evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), 403);
    drop(server);

    // The next start keeps it and says nothing about a new one.
    let again = start(&root, &[]);
    assert_eq!(key_in(&root).as_deref(), Some(key.as_str()));
    assert!(!again.stderr.join("\n").contains("Made a key"));
    drop(again);

    // --no-key while one is configured: refused.
    let out = command(&root, &["--no-key"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("--no-key, but OSCAR_API_SERVER_KEY is set"),
        "{err}"
    );
    assert!(!err.contains(&key));
}

#[tokio::test]
async fn no_key_serves_without_one_and_still_refuses_web_pages() {
    let root = oscar_testkit::TempDir::new("api-key-none");
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    let server = start(&root, &["--no-key"]);
    assert!(key_in(&root).is_none());
    let c = reqwest::Client::new();
    let models = format!("{}/models", server.url);
    assert_eq!(c.get(&models).send().await.unwrap().status(), 200);
    let rebound = c
        .get(format!("{}/sessions", server.url))
        .header("host", "attacker.example:8642")
        .send()
        .await
        .unwrap();
    assert_eq!(rebound.status(), 403);
    let plain = c
        .post(format!("{}/runs", server.url))
        .header("content-type", "text/plain")
        .body(r#"{"input":"hi"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(plain.status(), 415);
}

//! `oscar api serve` through the real binary: the agent runs its tools
//! behind the OpenAI-compatible API, approvals follow the approve mode with
//! nobody to ask, sessions continue, the key is enforced, and listening
//! beyond loopback is refused without a key and --public. Local fakes only;
//! ephemeral ports only.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

type Bodies = Arc<Mutex<Vec<Value>>>;

/// The model: with no tool result yet, run `command` with bash; after one,
/// say the tool's output back.
fn provider(command: &'static str) -> (String, Bodies) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Bodies = Arc::default();
    let seen = bodies.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 16384];
            let body = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break Value::Null;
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
                        break serde_json::from_slice(&buf[pos + 4..]).unwrap_or(Value::Null);
                    }
                }
            };
            seen.lock().unwrap().push(body.clone());
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let delta = match messages.last() {
                Some(last) if last["role"] == "tool" => {
                    json!({"content": format!("tool said: {}", last["content"].as_str().unwrap_or(""))})
                }
                _ => json!({"tool_calls": [{"index": 0, "id": format!("c{}", messages.len()),
                    "function": {"name": "bash", "arguments": json!({"command": command}).to_string()}}]}),
            };
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 data: {}\n\ndata: [DONE]\n\n",
                json!({"choices": [{"delta": delta}]})
            );
            let _ = stream.write_all(out.as_bytes());
        }
    });
    (url, bodies)
}

struct Server {
    child: Child,
    url: String,
    root: oscar_testkit::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn root(tag: &str) -> oscar_testkit::TempDir {
    let root = oscar_testkit::TempDir::new(&format!("api-cli-{tag}"));
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    root
}

fn command(root: &std::path::Path, model_url: &str, approve: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("OSCAR_HOME", root.join("home"))
        .env("OPENAI_API_KEY", "sk-model-key-not-for-clients")
        .env("OPENAI_BASE_URL", model_url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .env("OSCAR_APPROVE", approve)
        .args(["--workspace", root.join("ws").to_str().unwrap()])
        .args(["api", "serve"])
        .args(args);
    cmd
}

/// Start the server on an ephemeral port and wait for its address.
fn start(root: oscar_testkit::TempDir, model_url: &str, approve: &str) -> Server {
    // A server with no key of its own makes one on its first start; these
    // tests ask for none (`--no-key`) unless they configure one.
    let keyed = std::fs::read_to_string(root.join("home/credentials.env"))
        .is_ok_and(|t| t.contains("OSCAR_API_SERVER_KEY"));
    let mut args = vec!["--listen", "127.0.0.1:0"];
    if !keyed {
        args.push("--no-key");
    }
    let mut child = command(&root, model_url, approve, &args)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut tx = Some(tx);
        for line in BufReader::new(stderr).lines() {
            let Ok(line) = line else { break };
            if let Some(rest) = line.split("Oscar API on ").nth(1)
                && let Some(tx) = tx.take()
            {
                let url = rest.split_whitespace().next().unwrap_or("").to_string();
                let _ = tx.send(url);
            }
        }
    });
    let url = rx
        .recv_timeout(std::time::Duration::from_secs(30))
        .expect("the server did not start");
    Server {
        child,
        url: url.trim_end_matches('/').to_string(),
        root,
    }
}

fn ask(text: &str) -> Value {
    json!({"model": "fake", "messages": [{"role": "user", "content": text}]})
}

#[tokio::test]
async fn auto_runs_what_is_not_dangerous_and_refuses_what_is() {
    let (model, _) = provider("mkdir made-by-api");
    let server = start(root("auto"), &model, "auto");
    let reply: Value = reqwest::Client::new()
        .post(format!("{}/chat/completions", server.url))
        .json(&ask("make the folder"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply["object"], "chat.completion");
    assert!(server.root.join("ws/made-by-api").is_dir(), "{reply}");
    let audit = std::fs::read_to_string(server.root.join("home/audit/approvals.jsonl")).unwrap();
    assert!(audit.contains("mkdir made-by-api"), "{audit}");

    // A dangerous command is refused even in auto: nobody is there.
    std::fs::create_dir_all(server.root.join("ws/keep/inner")).unwrap();
    let (model, _) = provider("rm -r keep");
    let server2 = start(root("danger"), &model, "auto");
    std::fs::create_dir_all(server2.root.join("ws/keep/inner")).unwrap();
    let reply: Value = reqwest::Client::new()
        .post(format!("{}/chat/completions", server2.url))
        .json(&ask("clean up"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let text = reply["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(text.contains("dangerous"), "{text}");
    assert!(server2.root.join("ws/keep/inner").is_dir());
}

#[tokio::test]
async fn unattended_approve_decides_for_the_server_whatever_approve_says() {
    // `approve = ask` is for the chats; with nobody to ask, the unattended
    // policy applies.
    let (model, _) = provider("mkdir made-unattended");
    let dir = root("unattended");
    std::fs::write(
        dir.join("home/config.toml"),
        "unattended_approve = \"auto\"\n",
    )
    .unwrap();
    let server = start(dir, &model, "ask");
    let reply: Value = reqwest::Client::new()
        .post(format!("{}/chat/completions", server.url))
        .json(&ask("make the folder"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(server.root.join("ws/made-unattended").is_dir(), "{reply}");

    // And `never` refuses even when approve = auto.
    let (model, _) = provider("mkdir not-made");
    let dir = root("unattended-never");
    std::fs::write(
        dir.join("home/config.toml"),
        "unattended_approve = \"never\"\n",
    )
    .unwrap();
    let server = start(dir, &model, "auto");
    let reply: Value = reqwest::Client::new()
        .post(format!("{}/chat/completions", server.url))
        .json(&ask("make the folder"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let text = reply["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(text.contains("no one to ask"), "{text}");
    assert!(!server.root.join("ws/not-made").exists());
}

#[tokio::test]
async fn ask_mode_refuses_what_needs_approval_and_sessions_continue() {
    let (model, bodies) = provider("mkdir not-made");
    let server = start(root("ask"), &model, "ask");
    let client = reqwest::Client::new();
    let response = client
        .post(format!("{}/chat/completions", server.url))
        .json(&ask("first question"))
        .send()
        .await
        .unwrap();
    let session = response.headers()["x-oscar-session"]
        .to_str()
        .unwrap()
        .to_string();
    let reply: Value = response.json().await.unwrap();
    let text = reply["choices"][0]["message"]["content"].as_str().unwrap();
    assert!(text.contains("no one to ask"), "{text}");
    assert!(!server.root.join("ws/not-made").exists());

    // Continue the session: the model sees the first exchange.
    let reply: Value = client
        .post(format!("{}/chat/completions", server.url))
        .header("X-Oscar-Session", &session)
        .json(&ask("second question"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reply["oscar"]["session"], session.as_str());
    let last = bodies.lock().unwrap().last().cloned().unwrap();
    let said: Vec<String> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["content"].as_str().map(String::from))
        .collect();
    assert!(said.iter().any(|m| m == "first question"), "{said:?}");
    assert!(said.iter().any(|m| m == "second question"), "{said:?}");

    // Streaming: text only, with the session header.
    let response = client
        .post(format!("{}/chat/completions", server.url))
        .header("X-Oscar-Session", &session)
        .json(&json!({"stream": true, "messages": [{"role": "user", "content": "third"}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["x-oscar-session"], session.as_str());
    let text = response.text().await.unwrap();
    assert!(text.contains("tool said:"), "{text}");
    assert!(text.contains(": tool bash refused"), "{text}");
    assert!(text.trim_end().ends_with("data: [DONE]"), "{text}");
    assert!(!text.contains("sk-model-key"), "{text}");
}

#[tokio::test]
async fn the_key_from_credentials_is_required() {
    let dir = root("key");
    std::fs::write(
        dir.join("home/credentials.env"),
        "OSCAR_API_SERVER_KEY=api-key-0123456789abcdef\n",
    )
    .unwrap();
    let (model, _) = provider("pwd");
    let server = start(dir, &model, "never");
    let client = reqwest::Client::new();
    let refused = client
        .get(format!("{}/models", server.url))
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 401);
    let models: Value = client
        .get(format!("{}/models", server.url))
        .bearer_auth("api-key-0123456789abcdef")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(models["data"][0]["id"], "fake");
}

#[test]
fn listening_beyond_loopback_needs_a_key_and_public() {
    let dir = root("public");
    let out = command(
        &dir,
        "http://127.0.0.1:9",
        "never",
        &["--listen", "0.0.0.0:0"],
    )
    .output()
    .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("without OSCAR_API_SERVER_KEY"), "{err}");

    let out = command(
        &dir,
        "http://127.0.0.1:9",
        "never",
        &["--listen", "0.0.0.0:0"],
    )
    .env("OSCAR_API_SERVER_KEY", "api-key-0123456789abcdef")
    .output()
    .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--public"), "{err}");
    assert!(!err.contains("api-key-0123456789abcdef"), "{err}");
}

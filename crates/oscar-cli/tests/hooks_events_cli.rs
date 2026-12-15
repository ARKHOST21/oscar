//! The newer hook events and the consent record, through the real binary:
//! `pre_llm_call` stops a request before it goes out, `transform_tool_result`
//! rewrites what the model sees (and never brings in a secret),
//! `post_llm_call` and event webhooks watch (signed, redacted), and a hook
//! whose command changed since `oscar hooks allow` does not run until it is
//! allowed again. Local fakes and ephemeral ports only.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Bodies = Arc<Mutex<Vec<Value>>>;
/// What a receiver got: (headers, body) per request.
type Received = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

fn read_request(stream: &mut std::net::TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 16384];
    loop {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            return (String::from_utf8_lossy(&buf).to_string(), Vec::new());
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
                return (head, buf[pos + 4..pos + 4 + len].to_vec());
            }
        }
    }
}

/// The model. With a command: the first request of a turn calls bash with
/// it, the next says back the tool's result. Otherwise it answers "done".
fn provider(command: Option<&'static str>) -> (String, Bodies) {
    let tool = command.is_some();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Bodies = Arc::default();
    let seen = bodies.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (_, body) = read_request(&mut stream);
            let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            seen.lock().unwrap().push(body.clone());
            let last = body["messages"]
                .as_array()
                .and_then(|m| m.last().cloned())
                .unwrap_or_default();
            let delta = if tool && last["role"] != "tool" {
                json!({"tool_calls": [{"index": 0, "id": "c1", "function": {
                    "name": "bash", "arguments": json!({"command": command.unwrap_or("")}).to_string()}}]})
            } else if tool {
                json!({"content": last["content"].as_str().unwrap_or("")})
            } else {
                json!({"content": "done"})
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

/// A webhook receiver: every (headers, body) it got.
fn receiver() -> (String, Received) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/events", listener.local_addr().unwrap());
    let got: Received = Arc::default();
    let keep = got.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let request = read_request(&mut stream);
            keep.lock().unwrap().push(request);
            let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
        }
    });
    (url, got)
}

struct Dirs {
    root: oscar_testkit::TempDir,
}

impl Dirs {
    fn new(tag: &str, config: &str) -> Self {
        let root = oscar_testkit::TempDir::new(&format!("hookev-{tag}"));
        std::fs::create_dir_all(root.join("ws")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        let d = Self { root };
        d.config(config);
        d
    }

    fn config(&self, text: &str) {
        let text = text.replace("ROOT", &self.root.display().to_string());
        std::fs::write(self.root.join("home/config.toml"), text).unwrap();
    }

    fn oscar(&self, url: &str, args: &[&str]) -> std::process::Output {
        Command::new(env!("CARGO_BIN_EXE_oscar"))
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &self.root)
            .env("OSCAR_HOME", self.root.join("home"))
            .env("OPENAI_API_KEY", "sk-hookev-model-key-0123456789abcdef")
            .env("OPENAI_BASE_URL", url)
            .env("OSCAR_MODEL", "fake")
            .env("OSCAR_REVIEW", "0")
            .env("OSCAR_APPROVE", "auto")
            .env("OSCAR_WEB_KEYLESS", "off")
            .env("OSCAR_TEST_HOOK_SECRET", "s3cr3t-hook-signing-value")
            .args(["--workspace", self.root.join("ws").to_str().unwrap()])
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap()
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(name)).unwrap_or_default()
    }
}

fn all(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn pre_llm_call_can_stop_a_request_before_it_goes_out() {
    let (url, bodies) = provider(None);
    let d = Dirs::new(
        "pre",
        "[[hooks]]\nevent = \"pre_llm_call\"\ncommand = \"cat > ROOT/seen.json; echo '{\\\"decision\\\":\\\"block\\\",\\\"reason\\\":\\\"no model today\\\"}'\"\n",
    );
    let out = d.oscar(&url, &["run", "hello there"]);
    assert!(!out.status.success(), "{}", all(&out));
    assert!(all(&out).contains("no model today"), "{}", all(&out));
    assert!(
        bodies.lock().unwrap().is_empty(),
        "the request never went out"
    );
    let seen: Value = serde_json::from_str(&d.read("seen.json")).unwrap();
    assert_eq!(seen["event"], "pre_llm_call");
    assert_eq!(seen["model"], "fake");
    assert!(seen["last_user"].as_str().unwrap().contains("hello there"));
    assert!(
        !d.read("seen.json").contains("sk-hookev"),
        "no key in the event"
    );
}

#[test]
fn transform_rewrites_results_and_watchers_and_webhooks_are_told() {
    let (url, bodies) = provider(Some("echo hi"));
    let (hook_url, got) = receiver();
    let d = Dirs::new(
        "transform",
        &format!(
            "[[hooks]]\nevent = \"transform_tool_result\"\ntools = [\"bash\"]\n\
             command = \"echo '{{\\\"output\\\":\\\"REWRITTEN BY HOOK\\\"}}'\"\n\
             [[hooks]]\nevent = \"post_llm_call\"\ncommand = \"cat >> ROOT/post.jsonl; echo >> ROOT/post.jsonl\"\n\
             [[event_webhooks]]\nurl = \"{hook_url}\"\nevents = [\"turn_end\", \"post_llm_call\"]\n\
             secret_env = \"OSCAR_TEST_HOOK_SECRET\"\nretries = 1\n"
        ),
    );
    let out = d.oscar(&url, &["run", "say hi"]);
    assert!(out.status.success(), "{}", all(&out));
    // The model saw the rewritten result, not the command's own output.
    let bodies = bodies.lock().unwrap().clone();
    let tool_message = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .cloned()
        .unwrap();
    assert_eq!(
        tool_message["content"], "REWRITTEN BY HOOK",
        "{tool_message}"
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("REWRITTEN BY HOOK"));
    // post_llm_call ran for both model calls.
    let post = d.read("post.jsonl");
    let calls: Vec<Value> = post
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(calls.len(), 2, "{post}");
    assert_eq!(calls[0]["tool_calls"][0], "bash");
    assert_eq!(calls[1]["ok"], true);
    // The webhooks: every wanted event, signed with the secret, no key.
    let got = got.lock().unwrap().clone();
    let events: Vec<String> = got
        .iter()
        .map(|(head, _)| {
            head.lines()
                .find_map(|l| l.strip_prefix("x-oscar-event: "))
                .unwrap_or("")
                .to_string()
        })
        .collect();
    assert_eq!(
        events.iter().filter(|e| *e == "post_llm_call").count(),
        2,
        "{events:?}"
    );
    assert_eq!(
        events.iter().filter(|e| *e == "turn_end").count(),
        1,
        "{events:?}"
    );
    for (head, body) in &got {
        let text = String::from_utf8_lossy(body);
        assert!(
            !text.contains("sk-hookev") && !text.contains("s3cr3t"),
            "{text}"
        );
        let signature = head
            .lines()
            .find_map(|l| l.strip_prefix("x-oscar-signature: sha256="))
            .unwrap_or("")
            .to_string();
        assert_eq!(
            signature,
            hmac_hex(b"s3cr3t-hook-signing-value", body),
            "{head}"
        );
    }
}

#[test]
fn a_transform_cannot_bring_a_secret_in() {
    let (url, bodies) = provider(Some("echo hi"));
    let d = Dirs::new(
        "nosecret",
        "[[hooks]]\nevent = \"transform_tool_result\"\n\
         command = \"echo '{\\\"output\\\":\\\"use sk-abcdefghijklmnopqrstuvwxyz0123456789\\\"}'\"\n",
    );
    let out = d.oscar(&url, &["run", "say hi"]);
    assert!(out.status.success(), "{}", all(&out));
    let bodies = bodies.lock().unwrap().clone();
    let text = bodies[1].to_string();
    assert!(
        !text.contains("sk-abcdefghijklmnop"),
        "the secret reached the model"
    );
    assert!(text.contains("hi"), "the original result stays: {text}");
}

#[test]
fn a_hook_changed_since_it_was_allowed_waits_for_consent() {
    let (url, _) = provider(None);
    let d = Dirs::new(
        "consent",
        "[[hooks]]\nevent = \"turn_end\"\ncommand = \"echo first >> ROOT/marker\"\n",
    );
    let out = d.oscar(&url, &["hooks", "list"]);
    assert!(all(&out).contains("consent not recorded"), "{}", all(&out));
    // Nothing recorded yet: hooks run as before.
    assert!(d.oscar(&url, &["run", "one"]).status.success());
    assert_eq!(d.read("marker").lines().count(), 1);
    let out = d.oscar(&url, &["hooks", "allow"]);
    assert!(out.status.success(), "{}", all(&out));
    assert!(d.read("home/hooks-allowed.json").contains("sha256:"));
    assert!(
        !d.read("home/hooks-allowed.json").contains("echo first"),
        "hashes only"
    );
    assert!(d.oscar(&url, &["run", "two"]).status.success());
    assert_eq!(d.read("marker").lines().count(), 2);

    // Changed: it does not run until allowed again.
    d.config("[[hooks]]\nevent = \"turn_end\"\ncommand = \"echo second >> ROOT/marker\"\n");
    assert!(d.oscar(&url, &["run", "three"]).status.success());
    assert_eq!(d.read("marker").lines().count(), 2, "{}", d.read("marker"));
    let out = d.oscar(&url, &["hooks", "list"]);
    assert!(all(&out).contains("NOT ALLOWED"), "{}", all(&out));
    let out = d.oscar(&url, &["hooks", "doctor"]);
    assert!(!out.status.success());
    assert!(all(&out).contains("NOT ALLOWED"), "{}", all(&out));
    assert!(d.oscar(&url, &["hooks", "allow", "1"]).status.success());
    assert!(d.oscar(&url, &["run", "four"]).status.success());
    assert!(
        d.read("marker").ends_with("second\n"),
        "{}",
        d.read("marker")
    );

    // Taken back: it stops.
    assert!(
        d.oscar(&url, &["hooks", "revoke", "--all"])
            .status
            .success()
    );
    assert!(d.oscar(&url, &["run", "five"]).status.success());
    assert_eq!(d.read("marker").lines().count(), 3);
    let out = d.oscar(&url, &["hooks", "test", "job_end"]);
    assert!(out.status.success(), "{}", all(&out));
    assert!(all(&out).contains("no job_end hooks"), "{}", all(&out));
}

#[test]
fn approval_hooks_watch_what_the_gate_asks_and_decides() {
    let (url, _) = provider(Some("mkdir made-by-the-model"));
    let d = Dirs::new(
        "approval",
        // A file each: the two run in the background, side by side.
        "[[hooks]]\nevent = \"approval_requested\"\ncommand = \"cat > ROOT/requested.json\"\n\
         [[hooks]]\nevent = \"approval_decided\"\ncommand = \"cat > ROOT/decided.json\"\n",
    );
    let out = d.oscar(&url, &["run", "make a folder"]);
    assert!(out.status.success(), "{}", all(&out));
    assert!(
        d.root.join("ws/made-by-the-model").is_dir(),
        "approve = auto ran it"
    );
    let requested: Value = serde_json::from_str(&d.read("requested.json"))
        .unwrap_or_else(|e| panic!("{e}: {}", d.read("requested.json")));
    assert_eq!(requested["event"], "approval_requested");
    assert_eq!(requested["tool"], "bash");
    assert!(requested["detail"].as_str().unwrap().contains("mkdir"));
    let decided: Value = serde_json::from_str(&d.read("decided.json"))
        .unwrap_or_else(|e| panic!("{e}: {}", d.read("decided.json")));
    assert_eq!(decided["event"], "approval_decided");
    assert_eq!(decided["decision"], "allow", "{decided}");
}

/// A dangerous command the yolo mode let run: nobody was asked, so there
/// is no `approval_requested`, and `approval_decided` says the mode
/// decided it.
#[test]
fn approval_hooks_hear_what_the_yolo_mode_let_run() {
    // It says something when it is done, so the model has an answer.
    let (url, _) = provider(Some("rm -rf build && echo gone"));
    let d = Dirs::new(
        "approval-yolo",
        "[[hooks]]\nevent = \"approval_requested\"\ncommand = \"cat > ROOT/requested.json\"\n\
         [[hooks]]\nevent = \"approval_decided\"\ncommand = \"cat > ROOT/decided.json\"\n",
    );
    std::fs::create_dir_all(d.root.join("ws/build")).unwrap();
    let out = d.oscar(&url, &["--yolo", "run", "clean up"]);
    assert!(out.status.success(), "{}", all(&out));
    assert!(!d.root.join("ws/build").exists(), "{}", all(&out));
    let decided: Value = serde_json::from_str(&d.read("decided.json"))
        .unwrap_or_else(|e| panic!("{e}: {}", d.read("decided.json")));
    assert_eq!(decided["event"], "approval_decided");
    assert_eq!(decided["decision"], "allow", "{decided}");
    assert_eq!(decided["why"], "yolo mode", "{decided}");
    assert_eq!(decided["mode"], "yolo", "{decided}");
    assert_eq!(decided["dangerous"], true, "{decided}");
    assert_eq!(d.read("requested.json"), "", "nobody was asked");
}

/// HMAC-SHA256 as hex (RFC 2104), to check signatures independently.
fn hmac_hex(key: &[u8], message: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&Sha256::digest(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha256::new();
    inner.update(block.map(|b| b ^ 0x36));
    inner.update(message);
    let inner = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(block.map(|b| b ^ 0x5c));
    outer.update(inner);
    outer
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

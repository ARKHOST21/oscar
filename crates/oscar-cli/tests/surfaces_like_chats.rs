//! The surfaces nobody types a chat command into (the HTTP API, an editor
//! over ACP, a scheduled job) run a model as the chats do, through the real
//! binary.
//!
//! Compression: at the same share of the model's window as the chats (the
//! fake model has the default window, 128,000 tokens, so 96,000), not at a
//! fixed 6,000 tokens; `context_window`, `compression_threshold` and
//! `compression = "off"` hold there too; and a compaction is stored with
//! the session, so the next turn does not summarise again.
//!
//! What every request carries: the configured output cap and reasoning
//! effort, a job's own reasoning over them, and a setting that cannot be
//! used said once.
//!
//! A model of another provider (named by an API client, picked in an
//! editor, switched to in a chat): the turn is built from that provider's
//! settings, down to its helpers, while a side task's or helper's model
//! named without a provider stays on the main one.
//!
//! Claude Code is never used behind the API, as a side task's model, a
//! helper's or a fallback either. Local fake models; ephemeral ports only.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Bodies = Arc<Mutex<Vec<Value>>>;

/// How the summariser's instructions start (`oscar_core::compress`).
const SUMMARISER: &str = "You condense the earlier part of a conversation";
/// How the message that stands in for the summarised part starts.
const SUMMARY_PREFIX: &str = "[Summary of the earlier conversation]";
/// What the fake model writes as a summary.
const SUMMARY: &str = "the summary the fake model wrote";

fn is_summary_request(body: &Value) -> bool {
    texts(body).iter().any(|t| t.contains(SUMMARISER))
}

/// The text of every message of a request (of a message sent in parts,
/// with a picture, its text parts).
fn texts(body: &Value) -> Vec<String> {
    let text = |m: &Value| match &m["content"] {
        Value::String(text) => Some(text.clone()),
        Value::Array(parts) => Some(
            parts
                .iter()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join("\n"),
        ),
        _ => None,
    };
    body["messages"]
        .as_array()
        .map(|messages| messages.iter().filter_map(text).collect())
        .unwrap_or_default()
}

/// A model server that keeps every request: one that asks for a summary
/// gets [`SUMMARY`], any other what `script` says (a `refuse` in it is
/// answered as an HTTP 400 with that message).
fn model(script: fn(&Value) -> Value) -> (String, Bodies) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let bodies: Bodies = Arc::default();
    let seen = bodies.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                let start = loop {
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
                            break p + 4;
                        }
                    }
                };
                let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_default();
                let delta = if is_summary_request(&body) {
                    json!({"content": SUMMARY})
                } else {
                    script(&body)
                };
                seen.lock().unwrap().push(body);
                let (status, kind, out) = match delta["refuse"].as_str() {
                    Some(why) => (
                        "400 Bad Request",
                        "application/json",
                        json!({"error": {"message": why}}).to_string(),
                    ),
                    None => (
                        "200 OK",
                        "text/event-stream",
                        format!(
                            "data: {}\n\ndata: [DONE]\n\n",
                            json!({"choices": [{"delta": delta}]})
                        ),
                    ),
                };
                let _ = stream.write_all(
                    format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{out}",
                        out.len()
                    )
                    .as_bytes(),
                );
            });
        }
    });
    (url, bodies)
}

/// A model that answers every message with a short "noted".
fn noting() -> (String, Bodies) {
    model(|_| json!({"content": "noted"}))
}

/// The requests that asked for a summary, and the others (the turns).
fn split(bodies: &Bodies) -> (Vec<Value>, Vec<Value>) {
    bodies
        .lock()
        .unwrap()
        .iter()
        .cloned()
        .partition(is_summary_request)
}

/// A message of about `tokens` tokens that no other message equals.
fn message(tag: &str, tokens: usize) -> String {
    let mut text = format!("[{tag}] ");
    while text.len() < tokens * 4 {
        text.push_str("the quick brown fox jumps over the lazy dog; ");
    }
    text
}

/// `count` earlier messages (user and assistant in turn, ending on the
/// assistant) of about `tokens` tokens each, as an API client sends them.
fn earlier(count: usize, tokens: usize) -> Vec<Value> {
    (0..count)
        .map(|i| {
            let role = if i % 2 == 0 { "user" } else { "assistant" };
            json!({"role": role, "content": message(&format!("earlier {i}"), tokens)})
        })
        .collect()
}

struct Server {
    child: Child,
    url: String,
    /// What the server wrote to its standard error, line by line.
    log: Arc<Mutex<Vec<String>>>,
    _root: oscar_testkit::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn oscar(root: &Path, model_url: &str) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("OSCAR_HOME", root.join("home"))
        .env("OSCAR_WORKSPACE", root.join("ws"))
        .env("OPENAI_API_KEY", "sk-model-key-not-for-clients")
        .env("OPENAI_BASE_URL", model_url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off");
    cmd
}

/// A home with `config` as its config.toml, and a workspace.
fn root(tag: &str, config: &str) -> oscar_testkit::TempDir {
    let root = oscar_testkit::TempDir::new(&format!("surfaces-{tag}"));
    std::fs::create_dir_all(root.join("ws")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    if !config.is_empty() {
        std::fs::write(root.join("home/config.toml"), config).unwrap();
    }
    root
}

/// `oscar api serve` on an ephemeral port, without a key.
fn serve(root: oscar_testkit::TempDir, model_url: &str) -> Server {
    serve_with(root, model_url, &[])
}

/// [`serve`] with more of an environment.
fn serve_with(root: oscar_testkit::TempDir, model_url: &str, env: &[(&str, &str)]) -> Server {
    let mut child = oscar(&root, model_url)
        .envs(env.iter().copied())
        .args(["api", "serve", "--listen", "127.0.0.1:0", "--no-key"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let stderr = child.stderr.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let lines = log.clone();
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
            lines.lock().unwrap().push(line);
        }
    });
    let url = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("the server did not start");
    Server {
        child,
        url: url.trim_end_matches('/').to_string(),
        log,
        _root: root,
    }
}

/// One chat completion; `session` continues that session. The reply's
/// session id.
async fn complete(server: &Server, session: Option<&str>, messages: Vec<Value>) -> String {
    let body = json!({"model": "fake", "messages": messages});
    let (id, text) = post(server, session, body).await;
    assert_eq!(text, "noted");
    id
}

/// One chat completion with `body` as the client sends it: the reply's
/// session id and text.
async fn post(server: &Server, session: Option<&str>, body: Value) -> (String, String) {
    let mut request = reqwest::Client::new()
        .post(format!("{}/chat/completions", server.url))
        .json(&body);
    if let Some(session) = session {
        request = request.header("X-Oscar-Session", session);
    }
    let response = request.send().await.unwrap();
    let status = response.status();
    let id = response
        .headers()
        .get("x-oscar-session")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let reply: Value = response.json().await.unwrap();
    assert!(status.is_success(), "{reply}");
    let text = reply["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    (id, text)
}

fn user(text: &str) -> Value {
    json!({"role": "user", "content": text})
}

/// Every one of `sent` is in `body` word for word.
fn assert_whole(body: &Value, sent: &[String]) {
    let said = texts(body);
    for (i, text) in sent.iter().enumerate() {
        assert!(
            said.iter().any(|t| t == text),
            "message {i} ({}…) did not reach the model as it was sent",
            &text[..text.len().min(24)]
        );
    }
    assert!(
        !said.iter().any(|t| t.starts_with(SUMMARY_PREFIX)),
        "nothing was summarised"
    );
}

fn contents(messages: &[Value]) -> Vec<String> {
    messages
        .iter()
        .map(|m| m["content"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn the_api_keeps_a_ten_thousand_token_conversation_whole() {
    let (model_url, bodies) = noting();
    let server = serve(root("api-whole", ""), &model_url);

    // What the client remembers of the conversation (about 6,000 tokens),
    // then a second turn in the same session: about 10,000 tokens in all,
    // a tenth of what triggers compression on this model.
    let mut messages = earlier(12, 500);
    messages.push(user(&message("first question", 400)));
    let mut sent = contents(&messages);
    let session = complete(&server, None, messages).await;
    let second = message("second question", 3_600);
    complete(&server, Some(&session), vec![user(&second)]).await;
    sent.push("noted".into());
    sent.push(second);

    let (summaries, turns) = split(&bodies);
    assert!(summaries.is_empty(), "no summary was asked for");
    assert_eq!(turns.len(), 2);
    assert_whole(&turns[0], &sent[..13]);
    assert_whole(&turns[1], &sent);
}

/// The window and share this configuration compresses at: 40,000 tokens
/// (the default for the fake model would be 96,000).
const AT_FORTY_THOUSAND: &str = "context_window = \"80000\"\ncompression_threshold = \"50%\"\n";
/// And the model that writes the summaries.
const SUMMARIES_BY: &str = "compression_model = \"summariser\"\n";

#[tokio::test]
async fn the_api_compresses_at_the_configured_share_of_the_configured_window_once() {
    let (model_url, bodies) = noting();
    let config = format!("{AT_FORTY_THOUSAND}{SUMMARIES_BY}");
    let server = serve(root("api-configured", &config), &model_url);

    // About 16,000 tokens: under the configured 40,000, so kept whole.
    let mut messages = earlier(16, 1_000);
    messages.push(user("and so?"));
    let small = contents(&messages);
    complete(&server, None, messages).await;
    let (summaries, turns) = split(&bodies);
    assert!(summaries.is_empty(), "16,000 tokens are under the trigger");
    assert_whole(&turns[0], &small);

    // About 45,000 tokens: over it (and far under the default 96,000).
    let mut messages = earlier(30, 1_500);
    messages.push(user("and so?"));
    let sent = contents(&messages);
    let session = complete(&server, None, messages).await;
    let (summaries, turns) = split(&bodies);
    assert!(!summaries.is_empty(), "45,000 tokens are over the trigger");
    let asked = summaries.len();
    for summary in &summaries {
        assert_eq!(
            summary["model"], "summariser",
            "compression_model writes it"
        );
    }
    assert_eq!(turns[1]["model"], "fake");
    let said = texts(&turns[1]);
    // The first exchange and the recent messages stay; the middle is the
    // summary.
    assert!(said.contains(&sent[0]) && said.contains(&sent[1]));
    assert!(said.contains(&sent[29]) && said.contains(&sent[30]));
    assert!(!said.contains(&sent[10]), "the middle was replaced");
    let summary = said
        .iter()
        .find(|t| t.starts_with(SUMMARY_PREFIX))
        .expect("the summary stands in for the middle");
    assert!(summary.contains(SUMMARY), "{summary}");

    // The compaction is stored with the session: the next turn starts from
    // the summary and asks for no other.
    complete(&server, Some(&session), vec![user("go on")]).await;
    let (summaries, turns) = split(&bodies);
    assert_eq!(
        summaries.len(),
        asked,
        "the same history is not summarised again"
    );
    let said = texts(&turns[2]);
    assert!(said.iter().any(|t| t.starts_with(SUMMARY_PREFIX)));
    assert!(said.contains(&sent[0]) && said.contains(&sent[30]));
    assert!(!said.contains(&sent[10]));
    assert_eq!(said.last().map(String::as_str), Some("go on"));
}

#[tokio::test]
async fn compression_turned_off_stays_off_on_the_api() {
    let (model_url, bodies) = noting();
    let config = format!("{AT_FORTY_THOUSAND}compression = \"off\"\n");
    let server = serve(root("api-off", &config), &model_url);

    let mut messages = earlier(30, 1_500);
    messages.push(user("and so?"));
    let sent = contents(&messages);
    complete(&server, None, messages).await;
    let (summaries, turns) = split(&bodies);
    assert!(summaries.is_empty(), "compression is off");
    assert_eq!(turns.len(), 1);
    assert_whole(&turns[0], &sent);
}

/// What a provider answers when a conversation does not fit its window.
const TOO_LONG: &str = "This model's maximum context length is 30000 tokens. However, your \
    messages resulted in more tokens. Please reduce the length of the messages.";

/// Refuses a conversation of more than about 30,000 tokens as too long.
fn small_window() -> (String, Bodies) {
    model(|body| {
        let size: usize = texts(body).iter().map(String::len).sum();
        if size > 120_000 {
            json!({"refuse": TOO_LONG})
        } else {
            json!({"content": "noted"})
        }
    })
}

#[tokio::test]
async fn a_window_the_provider_corrects_is_kept_for_later_api_turns() {
    let (model_url, bodies) = small_window();
    let home = root("api-learned", "");
    let learned = home.join("home/cache/context-windows.json");
    let server = serve(home, &model_url);

    // About 45,000 tokens: under the 96,000 Oscar assumes for this model,
    // over what the provider takes. It says so; the conversation is
    // compressed and sent again, and the window it named is kept.
    let mut messages = earlier(30, 1_500);
    messages.push(user("and so?"));
    complete(&server, None, messages).await;
    let (summaries, turns) = split(&bodies);
    assert!(!summaries.is_empty(), "compressed after the refusal");
    assert_eq!(turns.len(), 2, "refused once, then answered");
    let kept: Value = serde_json::from_str(&std::fs::read_to_string(&learned).unwrap()).unwrap();
    let windows: Vec<u64> = kept
        .as_object()
        .unwrap()
        .values()
        .filter_map(|entry| entry["tokens"].as_u64())
        .collect();
    assert_eq!(windows, [30_000], "{kept}");

    // A later conversation of about 21,000 tokens fits what the provider
    // takes, and is over the share of the learned window: it is compressed
    // before it is sent, with no refusal first.
    let asked = summaries.len();
    let mut messages = earlier(14, 1_500);
    messages.push(user("and now?"));
    complete(&server, None, messages).await;
    let (summaries, turns) = split(&bodies);
    assert!(summaries.len() > asked, "compressed at the learned window");
    assert_eq!(turns.len(), 3, "not refused again");
    assert!(
        texts(&turns[2])
            .iter()
            .any(|t| t.starts_with(SUMMARY_PREFIX))
    );
}

struct Editor {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Editor {
    /// `oscar acp` in `root`; its standard error goes to `root/acp.err`.
    fn start(root: &Path, model_url: &str, env: &[(&str, &str)]) -> Self {
        let errors = std::fs::File::create(root.join("acp.err")).unwrap();
        let mut child = oscar(root, model_url)
            .env_remove("OSCAR_WORKSPACE")
            .envs(env.iter().copied())
            .current_dir(root)
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(errors))
            .spawn()
            .unwrap();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            stdin,
            lines,
            next: 0,
        }
    }

    /// Send a request and wait for its response.
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(
            stdin,
            "{}",
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})
        )
        .unwrap();
        stdin.flush().unwrap();
        loop {
            let line = match self.lines.recv_timeout(Duration::from_secs(30)) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => panic!("oscar acp said nothing"),
                Err(RecvTimeoutError::Disconnected) => panic!("oscar acp closed its output"),
            };
            let m: Value = serde_json::from_str(&line).unwrap();
            if m["id"] == id && m.get("method").is_none() {
                return m;
            }
        }
    }

    /// The handshake and a new session in `project`: its id.
    fn open(&mut self, project: &Path) -> String {
        let init = self.call(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {}}),
        );
        assert_eq!(init["result"]["protocolVersion"], 1, "{init}");
        let created = self.call(
            "session/new",
            json!({"cwd": project.display().to_string(), "mcpServers": []}),
        );
        created["result"]["sessionId"].as_str().unwrap().to_string()
    }

    /// One prompt, to its end.
    fn prompt(&mut self, session: &str, text: &str) {
        let ended = self.call(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
        );
        assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
    }
}

#[test]
fn an_editor_conversation_is_not_summarised_at_six_thousand_tokens() {
    let (model_url, bodies) = noting();
    let root = root("acp", "");
    let home = root.canonicalize().unwrap();
    std::fs::create_dir_all(home.join("project")).unwrap();
    let mut editor = Editor::start(&home, &model_url, &[]);
    let session = editor.open(&home.join("project"));

    // Eight prompts of about 1,200 tokens: about 10,000 tokens.
    let mut sent = Vec::new();
    for i in 0..8 {
        let text = message(&format!("prompt {i}"), 1_200);
        editor.prompt(&session, &text);
        sent.push(text);
    }

    let (summaries, turns) = split(&bodies);
    assert!(summaries.is_empty(), "no summary was asked for");
    assert_eq!(turns.len(), 8);
    assert_whole(&turns[7], &sent);
}

/// Run `oscar <args>` to its end: (success, stdout, stderr).
fn cli(
    root: &Path,
    model_url: &str,
    env: &[(&str, &str)],
    args: &[&str],
) -> (bool, String, String) {
    let out = oscar(root, model_url)
        .envs(env.iter().copied())
        .args(args)
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// Add a job (`oscar cron add "every 1h" <args>`) and run it here,
/// unattended as in the gateway: what the run printed (stdout, stderr).
fn job(root: &Path, model_url: &str, env: &[(&str, &str)], args: &[&str]) -> (String, String) {
    let mut add = vec!["cron", "add", "every 1h"];
    add.extend(args);
    let (ok, out, err) = cli(root, model_url, env, &add);
    assert!(ok, "{err}");
    let id = out
        .split_whitespace()
        .find(|w| w.starts_with('j') && w.len() == 7)
        .unwrap()
        .to_string();
    let (ok, out, err) = cli(root, model_url, env, &["cron", "run", &id, "--here"]);
    assert!(ok, "{err}");
    (out, err)
}

/// How many files the job's model reads before it answers.
const FILES: usize = 9;

/// Reads `notes-1.txt` … `notes-9.txt` one call at a time (the next after
/// each result), then answers.
fn reading() -> (String, Bodies) {
    model(|body| {
        let read = body["messages"]
            .as_array()
            .map(|m| m.iter().filter(|x| x["role"] == "tool").count())
            .unwrap_or(0);
        if read < FILES {
            json!({"tool_calls": [{"index": 0, "id": format!("r{read}"), "function": {
                "name": "read_file",
                "arguments": json!({"path": format!("notes-{}.txt", read + 1)}).to_string()}}]})
        } else {
            json!({"content": "all read"})
        }
    })
}

#[test]
fn a_scheduled_job_keeps_what_it_read_under_the_window() {
    let (model_url, bodies) = reading();
    let root = root("cron", "");
    // Nine files of about 1,100 tokens: about 10,000 tokens of results.
    let lines: Vec<String> = (1..=FILES)
        .map(|i| format!("line of notes file {i}: {}", "lorem ipsum dolor ".repeat(3)))
        .collect();
    for (i, line) in lines.iter().enumerate() {
        let text = format!("{line}\n").repeat(60);
        std::fs::write(root.join(format!("ws/notes-{}.txt", i + 1)), text).unwrap();
    }
    let (out, err) = job(&root, &model_url, &[], &["Read the notes"]);
    assert!(out.contains("all read"), "{out}\n{err}");

    let (summaries, turns) = split(&bodies);
    assert!(summaries.is_empty(), "no summary was asked for");
    assert_eq!(turns.len(), FILES + 1);
    // The last request still carries every file as it was read.
    let last = turns.last().unwrap();
    let results: Vec<String> = last["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["role"] == "tool")
        .filter_map(|m| m["content"].as_str().map(String::from))
        .collect();
    assert_eq!(results.len(), FILES);
    for (result, line) in results.iter().zip(&lines) {
        assert_eq!(result.matches(line.as_str()).count(), 60, "{result}");
    }
}

/// An output cap and a reasoning level for every model.
const LIMITS: &str = "max_output_tokens = \"3000\"\nreasoning_effort = \"high\"\n";
/// The served model on OpenRouter's wire, which carries a reasoning level
/// for any model (`reasoning: {effort}`); a plain OpenAI-compatible
/// endpoint is sent none. With [`second_provider`] as the environment.
const ON_OPENROUTER: &str = "provider = \"openrouter\"\n";

/// The environment that reaches the second provider at `url`.
fn second_provider(url: &str) -> [(&'static str, String); 2] {
    [
        ("OPENROUTER_API_KEY", "sk-second-provider-key".to_string()),
        ("OPENROUTER_BASE_URL", format!("{url}/api/v1")),
    ]
}

/// [`second_provider`] as an environment for a command.
fn vars<'a>(env: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
    env.iter().map(|(k, v)| (*k, v.as_str())).collect()
}

/// The reasoning level a request asks for on OpenRouter's wire.
fn effort(body: &Value) -> &Value {
    &body["reasoning"]["effort"]
}

#[tokio::test]
async fn the_configured_output_cap_and_reasoning_reach_the_model_on_the_api() {
    // Nothing configured: the default cap, no level asked for.
    let (model_url, bodies) = noting();
    let env = second_provider(&model_url);
    let server = serve_with(root("api-defaults", ON_OPENROUTER), &model_url, &vars(&env));
    complete(&server, None, vec![user("hello")]).await;
    let sent = bodies.lock().unwrap()[0].clone();
    assert_eq!(sent["max_tokens"], 16_384, "{sent}");
    assert!(sent.get("reasoning").is_none(), "{sent}");

    let (model_url, bodies) = noting();
    let env = second_provider(&model_url);
    let config = format!("{ON_OPENROUTER}{LIMITS}");
    let server = serve_with(root("api-limits", &config), &model_url, &vars(&env));
    complete(&server, None, vec![user("hello")]).await;
    let sent = bodies.lock().unwrap()[0].clone();
    assert_eq!(sent["max_tokens"], 3_000, "{sent}");
    assert_eq!(*effort(&sent), "high", "{sent}");

    // The API takes the model, the messages and `stream` from a request,
    // and nothing else: a client's own cap, level or temperature is for
    // the one reply it would get from a plain model, not for the model
    // calls of an agent's turn (a cap of 50 would cut every tool call off).
    let body = json!({
        "model": "fake",
        "messages": [user("hello again")],
        "max_tokens": 50,
        "max_completion_tokens": 60,
        "reasoning_effort": "low",
        "reasoning": {"effort": "low"},
        "temperature": 1.5,
    });
    let (_, text) = post(&server, None, body).await;
    assert_eq!(text, "noted");
    let sent = bodies.lock().unwrap()[1].clone();
    assert_eq!(sent["max_tokens"], 3_000, "{sent}");
    assert_eq!(*effort(&sent), "high", "{sent}");
    assert!(sent.get("max_completion_tokens").is_none(), "{sent}");
    assert!(sent.get("reasoning_effort").is_none(), "{sent}");
    assert_eq!(
        sent["temperature"],
        bodies.lock().unwrap()[0]["temperature"]
    );
}

/// The warning about [`MISTYPED`].
const WARNING: &str = "compression_threshold `banana` is not a share of the window";
const MISTYPED: &str = "compression_threshold = \"banana\"\n";

#[tokio::test]
async fn a_setting_that_cannot_be_used_is_warned_about_once_on_the_api() {
    let (model_url, bodies) = noting();
    let server = serve(root("api-warned", MISTYPED), &model_url);
    let session = complete(&server, None, vec![user("hello")]).await;
    complete(&server, Some(&session), vec![user("hello again")]).await;
    assert_eq!(bodies.lock().unwrap().len(), 2);
    // Written before the first turn's model request; the pipe may lag.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let warned = loop {
        let lines = server.log.lock().unwrap().clone();
        let warned = lines.iter().filter(|l| l.contains(WARNING)).count();
        if warned > 0 || std::time::Instant::now() > deadline {
            break warned;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(warned, 1, "{:?}", server.log.lock().unwrap());
}

#[test]
fn a_scheduled_job_sends_the_configured_limits_and_its_own_reasoning_wins() {
    let (model_url, bodies) = noting();
    let env = second_provider(&model_url);
    let env = vars(&env);
    let config = format!("{ON_OPENROUTER}{LIMITS}{MISTYPED}");
    let root = root("cron-limits", &config);
    let last = || bodies.lock().unwrap().last().cloned().unwrap();

    // A job that names nothing: what is configured.
    let (out, err) = job(&root, &model_url, &env, &["Say hello"]);
    assert!(out.contains("noted"), "{out}\n{err}");
    assert_eq!(err.matches(WARNING).count(), 1, "{err}");
    assert_eq!(last()["max_tokens"], 3_000, "{}", last());
    assert_eq!(*effort(&last()), "high", "{}", last());
    assert_eq!(last()["model"], "fake");

    // Its own reasoning level wins; the cap stays the configured one.
    job(
        &root,
        &model_url,
        &env,
        &["Say hello", "--reasoning", "low"],
    );
    assert_eq!(last()["max_tokens"], 3_000, "{}", last());
    assert_eq!(*effort(&last()), "low", "{}", last());

    // Its own model, with the configured limits; and both.
    job(
        &root,
        &model_url,
        &env,
        &["Say hello", "--model", "fake-two"],
    );
    assert_eq!(last()["model"], "fake-two");
    assert_eq!(last()["max_tokens"], 3_000, "{}", last());
    assert_eq!(*effort(&last()), "high", "{}", last());
    let both = ["Say hello", "--model", "fake-two", "--reasoning", "medium"];
    job(&root, &model_url, &env, &both);
    assert_eq!(last()["model"], "fake-two");
    assert_eq!(*effort(&last()), "medium", "{}", last());
    assert_eq!(bodies.lock().unwrap().len(), 4);
}

#[test]
fn an_editor_session_sends_the_configured_limits_and_hears_the_warning_once() {
    let (model_url, bodies) = noting();
    let env = second_provider(&model_url);
    let config = format!("{ON_OPENROUTER}{LIMITS}{MISTYPED}");
    let root = root("acp-limits", &config);
    let home = root.canonicalize().unwrap();
    std::fs::create_dir_all(home.join("project")).unwrap();
    let mut editor = Editor::start(&home, &model_url, &vars(&env));
    let session = editor.open(&home.join("project"));
    editor.prompt(&session, "hello");
    editor.prompt(&session, "hello again");
    let sent = bodies.lock().unwrap().clone();
    assert_eq!(sent.len(), 2);
    for body in &sent {
        assert_eq!(body["max_tokens"], 3_000, "{body}");
        assert_eq!(*effort(body), "high", "{body}");
    }
    let errors = std::fs::read_to_string(home.join("acp.err")).unwrap();
    assert_eq!(errors.matches(WARNING).count(), 1, "{errors}");
}

/// A model of a second provider (OpenRouter's wire, served by a fake), as
/// a client or an editor's picker names it, and as it is sent.
const SECOND: &str = "openrouter:vendor/second";
const SECOND_SENT: &str = "vendor/second";

/// What only the second provider's model is configured with: a smaller
/// output cap, and no eyes.
const SECOND_LIMITS: &str = "[models.\"openrouter:vendor/second\"]\n\
    max_output_tokens = 2000\nsupports_vision = false\n";

/// The second provider's model: asked to delegate, it hands "the helper's
/// part" to a helper (`task`) and reports when the helper has answered;
/// the helper answers at once.
fn delegating() -> (String, Bodies) {
    model(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        let helper = texts(body).iter().any(|t| t.contains("the helper's part"))
            && !texts(body).iter().any(|t| t.contains("please delegate"));
        let answered = messages.iter().any(|m| m["role"] == "tool");
        if helper {
            json!({"content": "the helper's report"})
        } else if texts(body).iter().any(|t| t.contains("please delegate")) && !answered {
            json!({"tool_calls": [{"index": 0, "id": "t1", "function": {
                "name": "task",
                "arguments": json!({"task": "the helper's part"}).to_string()}}]})
        } else {
            json!({"content": "noted"})
        }
    })
}

/// The system prompt of a request.
fn system_of(body: &Value) -> String {
    body["messages"][0]["content"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// A one-pixel PNG, as a client sends an image.
const PIXEL: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk\
    YPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

#[tokio::test]
async fn a_turn_on_a_named_model_of_another_provider_is_built_from_its_settings() {
    let (served_url, served) = noting();
    let (second_url, second) = delegating();
    let env = second_provider(&second_url);
    let config = format!("{LIMITS}unattended_approve = \"auto\"\n{SECOND_LIMITS}");
    let server = serve_with(root("api-second", &config), &served_url, &vars(&env));
    let seeing = |text: &str| {
        json!({"role": "user", "content": [
            {"type": "text", "text": text},
            {"type": "image_url", "image_url": {"url": PIXEL.replace(char::is_whitespace, "")}},
        ]})
    };

    // The served model: its provider's name, the limits for every model,
    // and the picture (nothing says it cannot see).
    let body = json!({"model": "fake", "messages": [seeing("look at this")]});
    let (_, text) = post(&server, None, body).await;
    assert_eq!(text, "noted");
    assert!(second.lock().unwrap().is_empty());
    let sent = served.lock().unwrap()[0].clone();
    assert_eq!(sent["model"], "fake");
    assert_eq!(sent["max_tokens"], 3_000, "{sent}");
    let system = system_of(&sent);
    assert!(system.contains("the model `fake` via "), "{system}");
    assert!(!system.contains("via openrouter"), "{system}");
    assert!(
        sent.to_string().contains("image_url"),
        "the picture is sent"
    );

    // The model of the second provider: everything of the turn is that
    // provider's. Its requests go there under its own model id, the main
    // turn's and its helper's, with that model's own cap; it is told the
    // provider it runs on; and the picture is not sent to a model
    // configured as blind.
    let body = json!({"model": SECOND, "messages": [seeing("please delegate")]});
    let (_, text) = post(&server, None, body).await;
    assert_eq!(text, "noted");
    assert_eq!(
        served.lock().unwrap().len(),
        1,
        "nothing more to the served model"
    );
    let sent = second.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        3,
        "the turn, its helper, the turn again: {sent:?}"
    );
    for body in &sent {
        assert_eq!(body["model"], SECOND_SENT, "{body}");
        assert_eq!(body["max_tokens"], 2_000, "{body}");
        assert_eq!(*effort(body), "high", "{body}");
        assert!(!body.to_string().contains("image_url"), "blind: no picture");
    }
    let system = system_of(&sent[0]);
    assert!(
        system.contains("the model `vendor/second` via openrouter"),
        "{system}"
    );
    assert!(
        system_of(&sent[1]).contains("You are a helper"),
        "the second request is the helper's: {}",
        system_of(&sent[1])
    );
    assert!(
        texts(&sent[2])
            .iter()
            .any(|t| t.contains("the helper's report"))
    );
}

#[test]
fn an_editors_picked_model_of_another_provider_is_built_from_its_settings() {
    let (served_url, served) = noting();
    let (second_url, second) = delegating();
    let env = second_provider(&second_url);
    let root = root("acp-second", &format!("{LIMITS}{SECOND_LIMITS}"));
    let home = root.canonicalize().unwrap();
    std::fs::create_dir_all(home.join("project")).unwrap();
    let mut editor = Editor::start(&home, &served_url, &vars(&env));
    let session = editor.open(&home.join("project"));

    editor.prompt(&session, "hello");
    let sent = served.lock().unwrap()[0].clone();
    assert_eq!(sent["max_tokens"], 3_000, "{sent}");
    assert!(!system_of(&sent).contains("via openrouter"));

    // The picker moves the session to the second provider's model.
    let picked = editor.call(
        "session/set_model",
        json!({"sessionId": session, "modelId": SECOND}),
    );
    assert_eq!(picked["result"], json!({}), "{picked}");
    editor.prompt(&session, "please delegate");
    assert_eq!(
        served.lock().unwrap().len(),
        1,
        "nothing more to the first model"
    );
    let sent = second.lock().unwrap().clone();
    assert_eq!(
        sent.len(),
        3,
        "the prompt, its helper, the prompt again: {sent:?}"
    );
    for body in &sent {
        assert_eq!(body["model"], SECOND_SENT, "{body}");
        assert_eq!(body["max_tokens"], 2_000, "{body}");
        assert_eq!(*effort(body), "high", "{body}");
    }
    let system = system_of(&sent[0]);
    assert!(
        system.contains("the model `vendor/second` via openrouter"),
        "{system}"
    );
    assert!(system_of(&sent[1]).contains("You are a helper"));
}

/// What the main provider's models answer on side tasks: the judge
/// approves, a helper reports, anything else is noted (a summary is
/// written by [`model`] itself).
fn side_tasks() -> (String, Bodies) {
    model(|body| {
        let system = system_of(body);
        if system.contains("You review one action an AI agent wants to take") {
            json!({"content": "{\"decision\": \"approve\", \"reason\": \"routine\"}"})
        } else if system.contains("You are a helper") {
            json!({"content": "the helper's report"})
        } else {
            json!({"content": "noted"})
        }
    })
}

/// A model at work: asked to delegate, it hands "the helper's part" to a
/// helper (`task`), then writes `made.txt`, then answers.
fn working() -> (String, Bodies) {
    model(|body| {
        let asked = texts(body).iter().any(|t| t.contains("please delegate"));
        let done = body["messages"]
            .as_array()
            .map(|m| m.iter().filter(|x| x["role"] == "tool").count())
            .unwrap_or(0);
        let call = |id: &str, name: &str, args: Value| {
            json!({"tool_calls": [{"index": 0, "id": id, "function": {
                "name": name, "arguments": args.to_string()}}]})
        };
        match (asked, done) {
            (true, 0) => call("t1", "task", json!({"task": "the helper's part"})),
            (true, 1) => call(
                "w1",
                "write_file",
                json!({"path": "made.txt", "content": "made"}),
            ),
            _ => json!({"content": "noted"}),
        }
    })
}

/// The models the requests in `bodies` were sent to, each once, sorted.
fn models_of(bodies: &Bodies) -> Vec<String> {
    let mut models: Vec<String> = bodies
        .lock()
        .unwrap()
        .iter()
        .filter_map(|b| b["model"].as_str().map(String::from))
        .collect();
    models.sort();
    models.dedup();
    models
}

/// Side tasks and helpers on models named without a provider.
const BARE_SIDE_MODELS: &str = "approval_model = \"judge\"\nhelper_model = \"helper-x\"\n\
    compression_model = \"summariser\"\n";

#[tokio::test]
async fn side_models_named_without_a_provider_stay_on_the_main_one_for_a_named_model() {
    let (main_url, main) = side_tasks();
    let (second_url, second) = working();
    let env = second_provider(&second_url);
    // The second provider's model compresses at 40,000 tokens; what needs
    // approval is judged (`smart`), with nobody to ask.
    let config = format!(
        "{BARE_SIDE_MODELS}unattended_approve = \"smart\"\n\
         [models.\"{SECOND}\"]\ncontext_window = 80000\ncompression_threshold = \"50%\"\n"
    );
    let root = root("api-side-models", &config);
    let made = root.join("ws/made.txt");
    let server = serve_with(root, &main_url, &vars(&env));

    // About 45,000 tokens on the second provider's model: summarised
    // first, then a helper, then a write the judge has to approve.
    let mut messages = earlier(30, 1_500);
    messages.push(user("please delegate"));
    let (_, text) = post(
        &server,
        None,
        json!({"model": SECOND, "messages": messages}),
    )
    .await;
    assert_eq!(text, "noted");

    // The conversation's own requests went to the second provider, and
    // nothing else did.
    assert_eq!(models_of(&second), [SECOND_SENT]);
    let (summaries, turns) = split(&second);
    assert!(
        summaries.is_empty(),
        "no summary asked of the second provider"
    );
    assert_eq!(turns.len(), 3, "the task, the write, the answer");
    assert!(
        texts(&turns[0])
            .iter()
            .any(|t| t.starts_with(SUMMARY_PREFIX))
    );
    assert!(
        texts(&turns[1])
            .iter()
            .any(|t| t.contains("the helper's report"))
    );
    // The summary, the helper and the judge ran on the main provider,
    // under the names the configuration gives them.
    assert_eq!(models_of(&main), ["helper-x", "judge", "summariser"]);
    let (summaries, others) = split(&main);
    assert!(!summaries.is_empty());
    for summary in &summaries {
        assert_eq!(summary["model"], "summariser");
    }
    let helper = others.iter().find(|b| b["model"] == "helper-x").unwrap();
    assert!(system_of(helper).contains("You are a helper"));
    // The judge was asked about the helper and about the write.
    let judged: Vec<String> = others
        .iter()
        .filter(|b| b["model"] == "judge")
        .map(|b| texts(b).join("\n"))
        .collect();
    assert!(
        judged.iter().any(|t| t.contains("Tool: task")),
        "{judged:?}"
    );
    assert!(judged.iter().any(|t| t.contains("made.txt")), "{judged:?}");
    // It approved, so the write ran.
    assert_eq!(std::fs::read_to_string(&made).unwrap(), "made");
}

/// `oscar --line chat` fed `lines`: (stdout, stderr).
fn line_chat(
    root: &Path,
    model_url: &str,
    env: &[(&str, &str)],
    lines: &[&str],
) -> (String, String) {
    let mut child = oscar(root, model_url)
        .envs(env.iter().copied())
        .env("OSCAR_SESSION_TITLES", "off")
        .args(["--line", "chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    let (stdout, stderr) = (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    );
    assert!(out.status.success(), "{stdout}\n{stderr}");
    (stdout, stderr)
}

#[test]
fn side_models_named_without_a_provider_stay_on_the_main_one_after_a_chat_switches_model() {
    let (main_url, main) = side_tasks();
    let (second_url, second) = working();
    let env = second_provider(&second_url);
    let mut env = vars(&env);
    env.push(("OSCAR_APPROVE", "smart"));
    let config = "approval_model = \"judge\"\nhelper_model = \"helper-x\"\n";
    let root = root("chat-side-models", config);
    let switch = format!("/model {SECOND}");
    let (out, err) = line_chat(&root, &main_url, &env, &[&switch, "please delegate"]);
    assert!(out.contains("noted"), "{out}\n{err}");

    // The chat's turn ran on the model it switched to; its helper and the
    // judge on the main provider, under their configured names.
    assert_eq!(models_of(&second), [SECOND_SENT], "{out}\n{err}");
    assert_eq!(
        second.lock().unwrap().len(),
        3,
        "the task, the write, the answer"
    );
    assert_eq!(models_of(&main), ["helper-x", "judge"], "{out}\n{err}");
    assert_eq!(
        std::fs::read_to_string(root.join("ws/made.txt")).unwrap(),
        "made",
        "the judge approved the write"
    );
}

/// How many lines of the server's log so far say `what`. The log is read
/// from a pipe, which may lag: waits a moment for a first line.
fn logged(server: &Server, what: &str) -> usize {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let lines = server.log.lock().unwrap().clone();
        let count = lines.iter().filter(|l| l.contains(what)).count();
        if count > 0 || std::time::Instant::now() > deadline {
            return count;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[tokio::test]
async fn each_note_is_said_once_also_one_that_only_a_later_model_brings() {
    let (main_url, main) = noting();
    let (second_url, second) = noting();
    let env = second_provider(&second_url);
    // Priority processing is OpenAI's and Anthropic's: neither model here
    // has it, each for a reason of its own. And a summary model without a
    // key.
    let config = "fast_mode = \"on\"\ncompression_model = \"anthropic:claude-none\"\n";
    let server = serve_with(root("api-notes", config), &main_url, &vars(&env));
    let ask = |model: &str| json!({"model": model, "messages": [user("hello")]});

    post(&server, None, ask("fake")).await;
    post(&server, None, ask("fake")).await;
    assert_eq!(logged(&server, "fast_mode is on but not used"), 1);
    // A model of another provider, twice: its own note, once.
    post(&server, None, ask(SECOND)).await;
    post(&server, None, ask(SECOND)).await;
    post(&server, None, ask("fake")).await;
    assert_eq!(main.lock().unwrap().len(), 3);
    assert_eq!(second.lock().unwrap().len(), 2);
    let lines = server.log.lock().unwrap().clone();
    let notes: Vec<&String> = lines
        .iter()
        .filter(|l| l.contains("fast_mode is on but not used"))
        .collect();
    assert_eq!(notes.len(), 2, "one per provider: {notes:?}");
    assert_ne!(
        notes[0].split("not used").nth(1),
        notes[1].split("not used").nth(1),
        "{notes:?}"
    );
    assert!(notes.iter().any(|l| l.contains("openrouter")), "{notes:?}");
    // The summary model that cannot be built: once in five turns.
    let unusable = "compression_model anthropic:claude-none unusable";
    assert_eq!(logged(&server, unusable), 1, "{lines:?}");
}

/// What the API server says of Claude Code.
const NOT_BEHIND_THE_API: &str = "claude-code is for your own chats";

/// Claude Code as every side task's model, the helpers' and a fallback.
const CLAUDE_CODE_EVERYWHERE: &str = "compression_model = \"claude-code:sonnet\"\n\
    approval_model = \"claude-code:haiku\"\nhelper_model = \"claude-code:sonnet\"\n\
    vision_model = \"claude-code:sonnet\"\ntitle_model = \"claude-code:haiku\"\n\
    fallback = \"claude-code:sonnet\"\n";

/// A home for a server that must not start Claude Code, with `config` and
/// a `claude` that leaves a mark when anything starts it: (the home, the
/// environment naming that program, the mark).
fn with_a_marking_claude(
    tag: &str,
    config: &str,
) -> (oscar_testkit::TempDir, String, std::path::PathBuf) {
    let root = root(tag, config);
    let started = root.join("claude-was-started");
    let claude = root.join("bin/claude");
    std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
    oscar_testkit::write_executable(
        &claude,
        format!(
            "#!/bin/sh\necho started >> '{}'\nexit 1\n",
            started.display()
        ),
    );
    let claude = claude.display().to_string();
    (root, claude, started)
}

/// The server's log lines that say `what`: exactly one, about Claude Code.
fn said_once_of_claude_code(server: &Server, what: &str) {
    let count = logged(server, what);
    let lines: Vec<String> = server
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|l| l.contains(what))
        .cloned()
        .collect();
    assert_eq!(count, 1, "{what}: {lines:?}");
    assert!(lines[0].contains(NOT_BEHIND_THE_API), "{lines:?}");
}

#[tokio::test]
async fn claude_code_is_never_used_behind_the_api_as_a_side_or_helper_model_either() {
    let (model_url, bodies) = working();
    let config =
        format!("{CLAUDE_CODE_EVERYWHERE}{AT_FORTY_THOUSAND}unattended_approve = \"auto\"\n");
    let (root, claude, started) = with_a_marking_claude("api-no-claude-code", &config);
    let made = root.join("ws/made.txt");
    let server = serve_with(root, &model_url, &[("OSCAR_CLAUDE_CODE", &claude)]);

    // About 45,000 tokens: a summary is due, then a helper is asked for,
    // then a file is written. Twice, in one session.
    let mut messages = earlier(30, 1_500);
    messages.push(user("please delegate"));
    let ask = |messages: Vec<Value>| json!({"model": "fake", "messages": messages});
    let (session, text) = post(&server, None, ask(messages)).await;
    assert_eq!(text, "noted");
    let (_, text) = post(&server, Some(&session), ask(vec![user("please delegate")])).await;
    assert_eq!(text, "noted");

    assert!(!started.exists(), "Claude Code was started");
    assert_eq!(models_of(&bodies), ["fake"]);
    // The summary: written by the served model, as with any summary model
    // that cannot be used.
    let (summaries, turns) = split(&bodies);
    assert!(!summaries.is_empty(), "the conversation was summarised");
    assert!(
        texts(&turns[0])
            .iter()
            .any(|t| t.starts_with(SUMMARY_PREFIX))
    );
    // The helper: refused, and the model is told why.
    let told = texts(&turns[1]).join("\n");
    assert!(
        told.contains("helper model") && told.contains(NOT_BEHIND_THE_API),
        "{told}"
    );
    // The turn itself goes on.
    assert_eq!(std::fs::read_to_string(&made).unwrap(), "made");

    // Each said once, over two turns.
    for what in [
        "compression_model claude-code:sonnet unusable, summarising with the main model",
        "helper model sonnet",
        "fallback claude-code:sonnet left out",
        "vision_analyze not registered",
    ] {
        said_once_of_claude_code(&server, what);
    }

    // A model on it, named by a client, is refused as before.
    let response = reqwest::Client::new()
        .post(format!("{}/chat/completions", server.url))
        .json(&json!({"model": "claude-code:sonnet", "messages": [user("hello")]}))
        .send()
        .await
        .unwrap();
    assert!(!response.status().is_success());
    let refusal = response.text().await.unwrap();
    assert!(refusal.contains(NOT_BEHIND_THE_API), "{refusal}");
    assert!(!started.exists(), "Claude Code was started");
}

#[tokio::test]
async fn claude_code_as_the_judge_behind_the_api_means_a_person_decides() {
    let (model_url, bodies) = working();
    let config = "approval_model = \"claude-code:haiku\"\nunattended_approve = \"smart\"\n";
    let (root, claude, started) = with_a_marking_claude("api-no-claude-code-judge", config);
    let made = root.join("ws/made.txt");
    let server = serve_with(root, &model_url, &[("OSCAR_CLAUDE_CODE", &claude)]);

    let ask = || json!({"model": "fake", "messages": [user("please delegate")]});
    let (_, text) = post(&server, None, ask()).await;
    assert_eq!(text, "noted");
    let (_, text) = post(&server, None, ask()).await;
    assert_eq!(text, "noted");

    // No judge: what needs approval goes to a person, and nobody is there.
    assert!(!started.exists(), "Claude Code was started");
    assert_eq!(models_of(&bodies), ["fake"]);
    let turns = bodies.lock().unwrap().clone();
    let told = texts(&turns[1]).join("\n");
    assert!(told.contains("no one to ask"), "{told}");
    assert!(!made.exists(), "nothing was approved");
    said_once_of_claude_code(&server, "smart approvals: no judge");
}

#[test]
fn a_job_sets_priority_processing_for_its_own_runs() {
    let (model_url, _) = noting();
    let root = root("cron-fast", "");
    let run = |args: &[&str]| cli(&root, &model_url, &[], args);
    let (ok, out, err) = run(&["cron", "add", "every 1h", "Say hello", "--fast", "off"]);
    assert!(ok, "{err}");
    let id = out
        .split_whitespace()
        .find(|w| w.starts_with('j') && w.len() == 7)
        .unwrap()
        .to_string();
    let (_, out, _) = run(&["cron", "show", &id]);
    assert!(out.contains("fast: off"), "{out}");
    let (ok, _, err) = run(&["cron", "edit", &id, "--fast", "on"]);
    assert!(ok, "{err}");
    let (_, out, _) = run(&["cron", "show", &id]);
    assert!(out.contains("fast: on"), "{out}");
    // On, where the provider has none: the run goes ahead without it, and
    // says so.
    let (ok, out, err) = run(&["cron", "run", &id, "--here"]);
    assert!(ok && out.contains("noted"), "{out}\n{err}");
    assert!(err.contains("fast is on but not used"), "{err}");
    // Back to what `fast_mode` says, either way.
    let (ok, _, err) = run(&["cron", "edit", &id, "--fast", "inherit"]);
    assert!(ok, "{err}");
    let (_, out, _) = run(&["cron", "show", &id]);
    assert!(!out.contains("fast:"), "{out}");
    let (ok, _, err) = run(&["cron", "edit", &id, "--fast", "off"]);
    assert!(ok, "{err}");
    let (ok, _, err) = run(&["cron", "edit", &id, "--clear", "fast"]);
    assert!(ok, "{err}");
    let (_, out, _) = run(&["cron", "show", &id]);
    assert!(!out.contains("fast:"), "{out}");
    let (ok, _, err) = run(&["cron", "edit", &id, "--fast", "sometimes"]);
    assert!(!ok && err.contains("is not on, off or inherit"), "{err}");
}

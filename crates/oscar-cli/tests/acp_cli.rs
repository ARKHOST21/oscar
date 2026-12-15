//! `oscar acp` through the real binary, driven like an editor: the editor's
//! folder becomes the workspace (after the CLI's checks), approvals are
//! asked in the editor, stdout carries protocol messages only, sessions
//! are stored (and load again), and closing ends them. A local fake model.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

/// The model: the user's "make NAME" becomes `mkdir NAME`; after a tool
/// result it says the result back.
fn provider() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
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
            let messages = body["messages"].as_array().cloned().unwrap_or_default();
            let last = messages.last().cloned().unwrap_or_default();
            let delta = if last["role"] == "tool" {
                // With the model the request named, for the model picker.
                json!({"content": format!(
                    "result: {} [model {}]",
                    last["content"].as_str().unwrap_or(""),
                    body["model"].as_str().unwrap_or("?")
                )})
            } else {
                let text = last["content"].as_str().unwrap_or("");
                // "make two NAME": a command of two lines.
                let command = match text.strip_prefix("make two ") {
                    Some(name) => {
                        format!("mkdir {}\ntouch {}/second-line", name.trim(), name.trim())
                    }
                    // "wipe NAME": a dangerous command.
                    None => match text.strip_prefix("wipe ") {
                        Some(name) => format!("rm -rf {}", name.trim()),
                        None => {
                            format!("mkdir {}", text.strip_prefix("make ").unwrap_or("x").trim())
                        }
                    },
                };
                json!({"tool_calls": [{"index": 0, "id": format!("c{}", messages.len()), "function": {
                    "name": "bash", "arguments": json!({"command": command}).to_string()}}]})
            };
            let out = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n\
                 data: {}\n\ndata: [DONE]\n\n",
                json!({"choices": [{"delta": delta}]})
            );
            let _ = stream.write_all(out.as_bytes());
        }
    });
    url
}

struct Editor {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    next: u64,
}

/// An `oscar acp` that one of Oscar's tools started (`OSCAR_TOOL_SHELL`
/// is set) is fed by that tool, not by a person at an editor's mode
/// picker: yolo is not picked there, and the dangerous command still
/// asks.
#[test]
fn yolo_is_not_picked_in_an_editor_session_a_tool_started() {
    let root = root("nested-yolo");
    let model = provider();
    let env = [("OSCAR_APPROVE", "auto"), ("OSCAR_TOOL_SHELL", "1")];
    let mut editor = Editor::start(&root, &model, &env);
    let id = editor.request(
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    editor.until_response(id);
    let project = root.join("project");
    let created = editor.new_session(&project);
    let session = created["result"]["sessionId"].as_str().unwrap().to_string();
    let id = editor.request(
        "session/set_mode",
        json!({"sessionId": session, "modeId": "yolo"}),
    );
    let done = editor.until_response(id).pop().unwrap();
    assert!(done["result"].is_null(), "{done}");
    let why = done["error"].to_string();
    assert!(
        why.contains("yolo") && why.contains("OSCAR_TOOL_SHELL"),
        "{done}"
    );
    std::fs::create_dir_all(project.join("yolo-dir")).unwrap();
    let seen = editor.prompt(&session, "wipe yolo-dir", "deny");
    assert_eq!(asks(&seen).len(), 1, "{seen:?}");
    assert!(project.join("yolo-dir").is_dir(), "{seen:?}");
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Editor {
    fn start(root: &std::path::Path, model: &str, env: &[(&str, &str)]) -> Self {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
        cmd.env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", root)
            .env("OSCAR_HOME", root.join("home"))
            .env("OPENAI_API_KEY", "sk-acp-model-key")
            .env("OPENAI_BASE_URL", model)
            .env("OSCAR_MODEL", "fake")
            .env("OSCAR_REVIEW", "0")
            .env("OSCAR_WEB_KEYLESS", "off")
            .current_dir(root)
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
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

    fn send(&mut self, message: Value) {
        let stdin = self.stdin.as_mut().unwrap();
        writeln!(stdin, "{message}").unwrap();
        stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        id
    }

    fn read(&mut self) -> Value {
        let line = match self.lines.recv_timeout(Duration::from_secs(30)) {
            Ok(line) => line,
            Err(RecvTimeoutError::Timeout) => panic!("oscar acp said nothing"),
            Err(RecvTimeoutError::Disconnected) => panic!("oscar acp closed its output"),
        };
        serde_json::from_str(&line)
            .unwrap_or_else(|_| panic!("stdout must carry protocol messages only: {line}"))
    }

    fn until_response(&mut self, id: u64) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let m = self.read();
            let done = m["id"] == id && m.get("method").is_none();
            seen.push(m);
            if done {
                return seen;
            }
        }
    }

    fn new_session(&mut self, cwd: &std::path::Path) -> Value {
        let id = self.request(
            "session/new",
            json!({"cwd": cwd.display().to_string(), "mcpServers": []}),
        );
        self.until_response(id).pop().unwrap()
    }

    /// A prompt; each permission request gets `answer` (an option id).
    fn prompt(&mut self, session: &str, text: &str, answer: &str) -> Vec<Value> {
        let id = self.request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
        );
        let mut seen = Vec::new();
        loop {
            let m = self.read();
            if m["method"] == "session/request_permission" {
                self.send(json!({"jsonrpc": "2.0", "id": m["id"],
                    "result": {"outcome": {"outcome": "selected", "optionId": answer}}}));
            }
            let done = m["id"] == id && m.get("method").is_none();
            seen.push(m);
            if done {
                return seen;
            }
        }
    }
}

/// A folder's canonical path; the folder goes when this is dropped.
struct Canonical(
    std::path::PathBuf,
    #[allow(dead_code)] oscar_testkit::TempDir,
);

impl std::ops::Deref for Canonical {
    type Target = std::path::PathBuf;

    fn deref(&self) -> &std::path::PathBuf {
        &self.0
    }
}

impl AsRef<std::path::Path> for Canonical {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

impl From<&Canonical> for std::path::PathBuf {
    fn from(c: &Canonical) -> Self {
        c.0.clone()
    }
}

fn root(tag: &str) -> Canonical {
    let root = oscar_testkit::TempDir::new(&format!("acp-cli-{tag}"));
    std::fs::create_dir_all(root.join("project")).unwrap();
    std::fs::create_dir_all(root.join("home")).unwrap();
    Canonical(root.canonicalize().unwrap(), root)
}

#[test]
fn an_editor_session_asks_in_the_editor_and_works_in_its_folder() {
    let root = root("flow");
    let ended = root.join("ended.txt");
    std::fs::write(
        root.join("home/config.toml"),
        format!(
            "[[hooks]]\nevent = \"session_end\"\ncommand = \"cat > {}\"\n",
            ended.display()
        ),
    )
    .unwrap();
    let model = provider();
    // `ask`: the editor is asked (the default, `auto`, would just run it).
    let mut editor = Editor::start(&root, &model, &[("OSCAR_APPROVE", "ask")]);
    let id = editor.request(
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    let init = editor.until_response(id).pop().unwrap();
    assert_eq!(init["result"]["protocolVersion"], 1);
    assert_eq!(init["result"]["agentInfo"]["name"], "oscar");

    let project = root.join("project");
    let created = editor.new_session(&project);
    let session = created["result"]["sessionId"].as_str().unwrap().to_string();

    // Allowed in the editor: the folder is made in the project.
    let seen = editor.prompt(&session, "make allowed-dir", "allow_once");
    assert!(project.join("allowed-dir").is_dir(), "{seen:?}");
    let asks: Vec<&Value> = seen
        .iter()
        .filter(|m| m["method"] == "session/request_permission")
        .collect();
    assert_eq!(asks.len(), 1);
    assert!(
        asks[0]["params"]["toolCall"]["title"]
            .as_str()
            .unwrap()
            .contains("mkdir allowed-dir")
    );
    let item = asks[0]["params"]["toolCall"]["toolCallId"].clone();
    let statuses: Vec<&str> = seen
        .iter()
        .filter(|m| m["method"] == "session/update" && m["params"]["update"]["toolCallId"] == item)
        .filter_map(|m| m["params"]["update"]["status"].as_str())
        .collect();
    assert_eq!(statuses, vec!["pending", "in_progress", "completed"]);
    let text: String = seen
        .iter()
        .filter(|m| m["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
        .collect();
    assert!(text.starts_with("result:"), "{text}");
    assert_eq!(seen.last().unwrap()["result"]["stopReason"], "end_turn");

    // A command of two lines: the title says more follows, the request
    // carries all of it.
    let seen = editor.prompt(&session, "make two both-dir", "deny");
    let ask = seen
        .iter()
        .find(|m| m["method"] == "session/request_permission")
        .unwrap();
    let call = &ask["params"]["toolCall"];
    assert_eq!(call["title"], "bash: mkdir both-dir …", "{call}");
    assert!(
        call["rawInput"]["detail"]
            .as_str()
            .unwrap()
            .ends_with("touch both-dir/second-line"),
        "{call}"
    );
    assert!(!project.join("both-dir").exists());

    // Denied in the editor: nothing is made.
    let seen = editor.prompt(&session, "make denied-dir", "deny");
    assert!(!project.join("denied-dir").exists());
    assert!(
        seen.iter()
            .any(|m| m["params"]["update"]["status"] == "failed")
    );

    // A folder inside Oscar's home is refused, as on the command line.
    let refused = editor.new_session(&root.join("home"));
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("inside OSCAR_HOME"),
        "{refused}"
    );

    // The editor closes: the session ends (hooks) and Oscar exits.
    editor.stdin.take();
    let status = editor.child.wait().unwrap();
    assert!(status.success());
    let hook: Value = serde_json::from_str(&std::fs::read_to_string(&ended).unwrap()).unwrap();
    assert_eq!(hook["event"], "session_end");
    assert_eq!(hook["session"], session.as_str());

    // The session was stored: a new process loads it and replays it.
    let mut editor = Editor::start(&root, &model, &[]);
    let id = editor.request(
        "session/load",
        json!({"sessionId": session, "cwd": project.display().to_string(), "mcpServers": []}),
    );
    let seen = editor.until_response(id);
    assert!(seen.iter().any(
        |m| m["params"]["update"]["sessionUpdate"] == "user_message_chunk"
            && m["params"]["update"]["content"]["text"] == "make allowed-dir"
    ));
    // The answer has no error, only the session's pickers (the approval
    // mode the configuration gives, the configured model).
    let loaded = seen.last().unwrap();
    assert!(loaded.get("error").is_none(), "{loaded}");
    let result = loaded["result"].as_object().unwrap();
    assert!(
        result.keys().all(|k| k == "modes" || k == "models"),
        "{loaded}"
    );
    assert!(result["modes"]["currentModeId"].is_string(), "{loaded}");
}

#[test]
fn the_workspace_sandbox_refuses_the_home_folder() {
    let root = root("sandbox");
    let model = provider();
    let mut editor = Editor::start(&root, &model, &[("OSCAR_SANDBOX", "workspace")]);
    // Started from $HOME, which is no workspace in the sandbox: the start
    // folder does not matter, the session's folder does.
    let refused = editor.new_session(&root);
    let why = refused["error"]["message"].as_str().unwrap();
    assert!(
        why.contains("refusing") && why.contains("workspace"),
        "{refused}"
    );
    let fine = editor.new_session(&root.join("project"));
    assert!(fine["result"]["sessionId"].is_string(), "{fine}");
}

#[test]
fn approve_never_refuses_without_asking() {
    let root = root("never");
    let model = provider();
    let mut editor = Editor::start(&root, &model, &[("OSCAR_APPROVE", "never")]);
    let session = editor.new_session(&root.join("project"))["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = editor.prompt(&session, "make never-dir", "allow_once");
    assert!(
        seen.iter()
            .all(|m| m["method"] != "session/request_permission")
    );
    assert!(!root.join("project/never-dir").exists());
}

/// A turn that uses its whole budget of model calls without a final answer
/// ends with a summary of where it stopped, and the editor is told so: the
/// stop reason is the protocol's own for a turn limit, not that of a
/// finished turn. A turn that answers with its last call has finished.
#[test]
fn a_turn_that_uses_its_budget_ends_with_the_turn_limit_stop_reason() {
    let root = root("limit");
    let model = provider();
    let project = root.join("project");

    // One model call per turn: the call that makes the folder uses it up.
    let mut editor = Editor::start(&root, &model, &[("OSCAR_MAX_TURNS", "1")]);
    let session = editor.new_session(&project)["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = editor.prompt(&session, "make limit-dir", "allow_once");
    assert!(project.join("limit-dir").is_dir(), "{seen:?}");
    let ended = seen.last().unwrap();
    assert_eq!(
        ended["result"]["stopReason"], "max_turn_requests",
        "{ended}"
    );
    // The rest is as for any turn: the summary was said, the call that ran
    // is a finished item, and the answer carries what the turn spent.
    assert!(said(&seen).starts_with("result:"), "{seen:?}");
    let statuses: Vec<&str> = seen
        .iter()
        .filter_map(|m| m["params"]["update"]["status"].as_str())
        .collect();
    assert_eq!(statuses.last(), Some(&"completed"), "{seen:?}");
    assert!(!statuses.contains(&"failed"), "{seen:?}");
    assert!(ended["result"]["usage"].is_object(), "{ended}");

    // A turn that answers with its last model call has finished.
    drop(editor);
    let mut editor = Editor::start(&root, &model, &[("OSCAR_MAX_TURNS", "2")]);
    let session = editor.new_session(&project)["result"]["sessionId"]
        .as_str()
        .unwrap()
        .to_string();
    let seen = editor.prompt(&session, "make answered-dir", "allow_once");
    assert!(project.join("answered-dir").is_dir(), "{seen:?}");
    let ended = seen.last().unwrap();
    assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
}

/// The permission requests among `seen`.
fn asks(seen: &[Value]) -> Vec<&Value> {
    seen.iter()
        .filter(|m| m["method"] == "session/request_permission")
        .collect()
}

/// What the agent said in `seen`.
fn said(seen: &[Value]) -> String {
    seen.iter()
        .filter(|m| m["params"]["update"]["sessionUpdate"] == "agent_message_chunk")
        .filter_map(|m| m["params"]["update"]["content"]["text"].as_str())
        .collect()
}

/// What an editor session offers of its own, through the real binary:
/// "allow for this session" in a permission request (that exact command,
/// in that session, while the mode asks), and the mode and model pickers
/// (`session/set_mode`, `session/set_model`), each for its own session.
#[test]
fn a_sessions_grant_and_pickers_hold_for_that_session() {
    let root = root("session-options");
    let model = provider();
    let mut editor = Editor::start(&root, &model, &[("OSCAR_APPROVE", "ask")]);
    let id = editor.request(
        "initialize",
        json!({"protocolVersion": 1, "clientCapabilities": {}}),
    );
    editor.until_response(id);
    let project = root.join("project");
    let created = editor.new_session(&project);
    let session = created["result"]["sessionId"].as_str().unwrap().to_string();

    // The pickers a new session comes with: the configured mode and model.
    let modes = &created["result"]["modes"];
    assert_eq!(modes["currentModeId"], "ask", "{created}");
    let mode_ids: Vec<&str> = modes["availableModes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect();
    assert_eq!(mode_ids, vec!["ask", "smart", "auto", "never", "yolo"]);
    let first_model = created["result"]["models"]["currentModelId"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(first_model.ends_with("fake"), "{created}");
    // A picker's request (`modeId` or `modelId`) and its answer.
    fn set(editor: &mut Editor, session: &str, method: &str, key: &str, value: &str) -> Value {
        let id = editor.request(method, json!({"sessionId": session, key: value}));
        editor.until_response(id).pop().unwrap()
    }

    // "Allow for this session": offered beside once and deny, as the only
    // kind the protocol has for it.
    let kept = project.join("kept-dir");
    let seen = editor.prompt(&session, "make kept-dir", "allow_session");
    assert!(kept.is_dir(), "{seen:?}");
    let asked = asks(&seen);
    assert_eq!(asked.len(), 1);
    let options: Vec<(&str, &str)> = asked[0]["params"]["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| (o["optionId"].as_str().unwrap(), o["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(
        options,
        vec![
            ("allow_once", "allow_once"),
            ("allow_session", "allow_always"),
            ("deny", "reject_once")
        ]
    );
    // The same command again: it runs without a question (a "deny" is
    // ready for any that came).
    std::fs::remove_dir(&kept).unwrap();
    let seen = editor.prompt(&session, "make kept-dir", "deny");
    assert!(asks(&seen).is_empty(), "covered by the grant: {seen:?}");
    assert!(kept.is_dir());
    // Nothing like it is covered.
    let seen = editor.prompt(&session, "make other-dir", "deny");
    assert_eq!(asks(&seen).len(), 1);
    assert!(!project.join("other-dir").exists());

    // The mode picker. Read only: what needs approval is refused without
    // asking, the granted command too (the mode comes first).
    std::fs::remove_dir(&kept).unwrap();
    let done = set(&mut editor, &session, "session/set_mode", "modeId", "never");
    assert_eq!(done["result"], json!({}), "{done}");
    let seen = editor.prompt(&session, "make kept-dir", "allow_once");
    assert!(asks(&seen).is_empty(), "{seen:?}");
    assert!(!kept.exists(), "refused in read-only mode");
    // Back to asking: the grant holds again.
    set(&mut editor, &session, "session/set_mode", "modeId", "ask");
    let seen = editor.prompt(&session, "make kept-dir", "deny");
    assert!(asks(&seen).is_empty(), "{seen:?}");
    assert!(kept.is_dir());
    // Auto: an ordinary command runs with no question at all.
    set(&mut editor, &session, "session/set_mode", "modeId", "auto");
    let seen = editor.prompt(&session, "make auto-dir", "deny");
    assert!(asks(&seen).is_empty(), "{seen:?}");
    assert!(project.join("auto-dir").is_dir());
    // A dangerous one still asks in auto, and "for this session" is on
    // offer for it too: named with what it covers and for how long, and
    // sent as a kind the editor does not keep.
    let seen = editor.prompt(&session, "wipe auto-dir", "allow_session");
    let asked = asks(&seen);
    assert_eq!(asked.len(), 1, "{seen:?}");
    let options = asked[0]["params"]["options"].as_array().unwrap();
    assert_eq!(options.len(), 3, "{options:?}");
    assert_eq!(options[1]["optionId"], "allow_session");
    assert_eq!(options[1]["kind"], "allow_once");
    let name = options[1]["name"].as_str().unwrap();
    assert_eq!(name, "Allow recursive delete for the rest of the session");
    assert!(!project.join("auto-dir").exists(), "allowed: it ran");
    // Another delete in the folder is the same kind: no question.
    std::fs::create_dir(project.join("spare-dir")).unwrap();
    let seen = editor.prompt(&session, "wipe spare-dir", "deny");
    assert!(asks(&seen).is_empty(), "covered by the grant: {seen:?}");
    assert!(!project.join("spare-dir").exists());
    // A mode that does not exist is refused by name; the mode stays.
    let bad = set(&mut editor, &session, "session/set_mode", "modeId", "loud");
    assert!(
        bad["error"]["message"].as_str().unwrap().contains("loud"),
        "{bad}"
    );
    let seen = editor.prompt(&session, "make still-auto-dir", "deny");
    assert!(project.join("still-auto-dir").is_dir(), "{seen:?}");

    // The model picker: the next prompt goes to the model picked.
    assert!(said(&seen).contains("[model fake]"), "{}", said(&seen));
    let second_model = format!("{first_model}-two");
    let done = set(
        &mut editor,
        &session,
        "session/set_model",
        "modelId",
        &second_model,
    );
    assert_eq!(done["result"], json!({}), "{done}");
    let seen = editor.prompt(&session, "make second-model-dir", "deny");
    assert!(said(&seen).contains("[model fake-two]"), "{}", said(&seen));
    let bad = set(
        &mut editor,
        &session,
        "session/set_model",
        "modelId",
        "not\u{7}a model",
    );
    assert!(
        bad["error"]["message"]
            .as_str()
            .unwrap()
            .contains("not a model name"),
        "{bad}"
    );
    let seen = editor.prompt(&session, "make after-bad-model-dir", "deny");
    assert!(
        said(&seen).contains("[model fake-two]"),
        "a refused pick changes nothing: {}",
        said(&seen)
    );

    // Another session of the same editor has none of it: the configured
    // mode and model, and no grant.
    let other = editor.new_session(&project);
    assert_eq!(other["result"]["modes"]["currentModeId"], "ask", "{other}");
    assert_eq!(
        other["result"]["models"]["currentModelId"],
        first_model.as_str()
    );
    let other = other["result"]["sessionId"].as_str().unwrap().to_string();
    std::fs::remove_dir(&kept).unwrap();
    let seen = editor.prompt(&other, "make kept-dir", "deny");
    assert_eq!(asks(&seen).len(), 1, "another session asks: {seen:?}");
    assert!(!kept.exists());
    assert!(said(&seen).contains("[model fake]"), "{}", said(&seen));

    // Yolo, picked in the editor: a dangerous command runs with no
    // question in this session, which holds no grant (a "deny" is ready
    // for any that came).
    let done = set(&mut editor, &other, "session/set_mode", "modeId", "yolo");
    assert_eq!(done["result"], json!({}), "{done}");
    std::fs::create_dir(project.join("yolo-dir")).unwrap();
    let seen = editor.prompt(&other, "wipe yolo-dir", "deny");
    assert!(asks(&seen).is_empty(), "{seen:?}");
    assert!(!project.join("yolo-dir").exists(), "{seen:?}");
    // Back in auto it asks again.
    set(&mut editor, &other, "session/set_mode", "modeId", "auto");
    std::fs::create_dir(project.join("yolo-dir")).unwrap();
    let seen = editor.prompt(&other, "wipe yolo-dir", "deny");
    assert_eq!(asks(&seen).len(), 1, "{seen:?}");
    assert!(project.join("yolo-dir").is_dir());
}

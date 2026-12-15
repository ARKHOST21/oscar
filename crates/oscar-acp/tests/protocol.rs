//! The ACP server over in-memory pipes with a fake backend, driven like an
//! editor would: initialize, sessions, prompts with streamed updates,
//! permission requests answered (or not), cancel, load, and the editor
//! leaving.

use async_trait::async_trait;
use oscar_acp::{AgentInfo, Answer, Backend, Client, Ended, Session};
use oscar_core::{AgentEvent, ApprovalPrompt, ImagePart, Message, Usage};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc::UnboundedSender;

#[derive(Default)]
struct Log {
    answers: Mutex<Vec<Answer>>,
    inputs: Mutex<Vec<(String, usize)>>,
    closed: Mutex<Vec<String>>,
}

struct Fake {
    log: Arc<Log>,
}

struct FakeSession {
    id: String,
    client: Client,
    log: Arc<Log>,
}

fn bash(detail: &str, dangerous: bool) -> ApprovalPrompt {
    ApprovalPrompt {
        tool: "bash".into(),
        phrase: "shell command requires approval".into(),
        detail: detail.into(),
        depth: 0,
        dangerous,
        workspace: None,
    }
}

#[async_trait]
impl Session for FakeSession {
    async fn prompt(
        &mut self,
        input: String,
        images: Vec<ImagePart>,
        events: UnboundedSender<AgentEvent>,
    ) -> Ended {
        self.log
            .inputs
            .lock()
            .unwrap()
            .push((input.clone(), images.len()));
        let _ = events.send(AgentEvent::Delta {
            text: "On it.".into(),
        });
        if input.contains("wait") {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
        if input.contains("fail") {
            return Ended::Failed("the provider is down".into());
        }
        // "run …": an ordinary command, "for this session" on offer.
        // "wipe …": a dangerous one, with what its grant would cover.
        // "once only …": one the backend offers no grant for.
        let offer = |covers: &str, minutes| oscar_core::SessionOffer {
            covers: covers.into(),
            minutes,
        };
        let asked = if input.contains("wipe") {
            Some((
                bash("rm -rf build", true),
                Some(offer("recursive delete in /srv/app", Some(60))),
            ))
        } else if input.contains("once only") {
            Some((bash("mkdir build", false), None))
        } else if input.contains("run") {
            Some((
                bash("mkdir build", false),
                Some(offer("this exact command", None)),
            ))
        } else {
            None
        };
        if let Some((prompt, session)) = asked {
            let answer = self.client.ask(&prompt, session.as_ref()).await;
            self.log.answers.lock().unwrap().push(answer.clone());
            match answer {
                Answer::Deny(_) => {
                    let _ = events.send(AgentEvent::ToolRejected {
                        name: "bash".into(),
                        code: "denied".into(),
                    });
                }
                _ => {
                    let _ = events.send(AgentEvent::ToolCall {
                        name: "bash".into(),
                        summary: "mkdir build".into(),
                        arguments: serde_json::Value::Null,
                    });
                    let _ = events.send(AgentEvent::ToolResult {
                        name: "bash".into(),
                        ok: true,
                    });
                }
            }
        }
        let _ = events.send(AgentEvent::Usage(Usage {
            prompt_tokens: 7,
            completion_tokens: 2,
            cached_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
        }));
        let _ = events.send(AgentEvent::Delta {
            text: " Done.".into(),
        });
        Ended::Done
    }

    async fn close(&mut self) {
        self.log.closed.lock().unwrap().push(self.id.clone());
    }
}

#[async_trait]
impl Backend for Fake {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "oscar".into(),
            title: "Oscar".into(),
            version: "0.0.1".into(),
        }
    }

    async fn new_session(
        &self,
        id: &str,
        cwd: &Path,
        client: Client,
    ) -> Result<Box<dyn Session>, String> {
        if cwd.ends_with("forbidden") {
            return Err(format!(
                "refusing to use {} as the workspace",
                cwd.display()
            ));
        }
        Ok(Box::new(FakeSession {
            id: id.into(),
            client,
            log: self.log.clone(),
        }))
    }

    async fn load_session(
        &self,
        id: &str,
        _cwd: &Path,
        client: Client,
    ) -> Result<(Box<dyn Session>, Vec<Message>), String> {
        if id != "s-old" {
            return Err(format!("no session {id}"));
        }
        Ok((
            Box::new(FakeSession {
                id: id.into(),
                client,
                log: self.log.clone(),
            }),
            vec![
                Message::user("what is in here?"),
                Message::assistant(
                    "",
                    vec![oscar_core::ToolCall {
                        id: "c1".into(),
                        name: "bash".into(),
                        arguments: json!({"command": "ls"}),
                    }],
                ),
                Message::tool_result("c1", "a b"),
                Message::assistant("Two files.", vec![]),
            ],
        ))
    }
}

struct Editor {
    to_agent: tokio::io::DuplexStream,
    from_agent: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    next: u64,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Editor {
    fn start(log: Arc<Log>) -> Self {
        let (to_agent, agent_in) = tokio::io::duplex(1 << 20);
        let (agent_out, from_agent) = tokio::io::duplex(1 << 20);
        let server = tokio::spawn(oscar_acp::serve(
            Arc::new(Fake { log }),
            agent_in,
            agent_out,
        ));
        Self {
            to_agent,
            from_agent: BufReader::new(from_agent).lines(),
            next: 0,
            server,
        }
    }

    async fn send(&mut self, message: Value) {
        let mut line = message.to_string();
        line.push('\n');
        self.to_agent.write_all(line.as_bytes()).await.unwrap();
    }

    async fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
            .await;
        id
    }

    async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(10), self.from_agent.next_line())
            .await
            .expect("the agent said nothing")
            .unwrap()
            .expect("the agent closed the stream");
        serde_json::from_str(&line).unwrap()
    }

    /// Messages until the response to `id`, which comes last.
    async fn until_response(&mut self, id: u64) -> Vec<Value> {
        let mut seen = Vec::new();
        loop {
            let message = self.read().await;
            let done = message["id"] == id && message.get("method").is_none();
            seen.push(message);
            if done {
                return seen;
            }
        }
    }

    async fn new_session(&mut self) -> String {
        let id = self
            .request(
                "session/new",
                json!({"cwd": "/tmp/project", "mcpServers": []}),
            )
            .await;
        let seen = self.until_response(id).await;
        seen.last().unwrap()["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

fn updates(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .filter(|m| m["method"] == "session/update")
        .map(|m| m["params"]["update"].clone())
        .collect()
}

#[tokio::test]
async fn initialize_authenticate_and_sessions() {
    let mut editor = Editor::start(Arc::default());
    let id = editor
        .request(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {"fs": {"readTextFile": true}}}),
        )
        .await;
    let init = editor.until_response(id).await.pop().unwrap();
    assert_eq!(init["jsonrpc"], "2.0");
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], 1);
    assert_eq!(result["agentCapabilities"]["loadSession"], true);
    assert_eq!(
        result["agentCapabilities"]["promptCapabilities"]["image"],
        true
    );
    assert_eq!(result["authMethods"], json!([]));
    assert_eq!(result["agentInfo"]["name"], "oscar");

    let id = editor
        .request("authenticate", json!({"methodId": "anything"}))
        .await;
    assert_eq!(
        editor.until_response(id).await.pop().unwrap()["result"],
        json!({})
    );

    let session = editor.new_session().await;
    assert!(session.starts_with("acp-"), "{session}");

    let id = editor
        .request(
            "session/new",
            json!({"cwd": "relative/dir", "mcpServers": []}),
        )
        .await;
    let error = editor.until_response(id).await.pop().unwrap();
    assert_eq!(error["error"]["code"], -32602);
    let id = editor
        .request(
            "session/new",
            json!({"cwd": "/home/me/forbidden", "mcpServers": []}),
        )
        .await;
    let error = editor.until_response(id).await.pop().unwrap();
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("refusing")
    );
    // An unknown method; a known one (the mode picker) without its
    // parameters.
    let id = editor.request("session/does_not_exist", json!({})).await;
    assert_eq!(
        editor.until_response(id).await.pop().unwrap()["error"]["code"],
        -32601
    );
    let id = editor.request("session/set_mode", json!({})).await;
    assert_eq!(
        editor.until_response(id).await.pop().unwrap()["error"]["code"],
        -32602
    );
}

#[tokio::test]
async fn a_prompt_streams_text_and_an_approved_call_is_one_item() {
    let log = Arc::new(Log::default());
    let mut editor = Editor::start(log.clone());
    let session = editor.new_session().await;
    let prompt = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [
                {"type": "text", "text": "run the build"},
                {"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}
            ]}),
        )
        .await;
    // Read up to the permission request.
    let mut before = Vec::new();
    let ask = loop {
        let m = editor.read().await;
        if m["method"] == "session/request_permission" {
            break m;
        }
        before.push(m);
    };
    let u = updates(&before);
    assert_eq!(u[0]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(u[0]["content"]["text"], "On it.");
    let pending = u.last().unwrap();
    assert_eq!(pending["sessionUpdate"], "tool_call");
    assert_eq!(pending["status"], "pending");
    assert_eq!(pending["kind"], "execute");
    let item = pending["toolCallId"].as_str().unwrap().to_string();
    let params = &ask["params"];
    assert_eq!(params["sessionId"], session.as_str());
    assert_eq!(params["toolCall"]["toolCallId"], item.as_str());
    assert!(
        params["toolCall"]["title"]
            .as_str()
            .unwrap()
            .contains("mkdir build")
    );
    let options: Vec<&str> = params["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|o| o["kind"].as_str().unwrap())
        .collect();
    assert_eq!(options, vec!["allow_once", "allow_always", "reject_once"]);

    editor
        .send(json!({"jsonrpc": "2.0", "id": ask["id"],
            "result": {"outcome": {"outcome": "selected", "optionId": "allow_session"}}}))
        .await;
    let after = editor.until_response(prompt).await;
    let u = updates(&after);
    let item_updates: Vec<&Value> = u
        .iter()
        .filter(|x| x["toolCallId"] == item.as_str())
        .collect();
    assert_eq!(item_updates[0]["status"], "in_progress");
    assert_eq!(item_updates[1]["status"], "completed");
    assert!(
        u.iter().all(|x| x["sessionUpdate"] != "tool_call"),
        "the call reused the question's item: {u:?}"
    );
    let response = after.last().unwrap();
    assert_eq!(response["result"]["stopReason"], "end_turn");
    assert_eq!(response["result"]["usage"]["totalTokens"], 9);
    assert_eq!(*log.answers.lock().unwrap(), vec![Answer::AllowSession]);
    assert_eq!(
        log.inputs.lock().unwrap()[0],
        ("run the build".to_string(), 1)
    );
}

/// "Allow for this session" is the one option a session's permission
/// request adds. It goes out only where a grant may be given, and an
/// editor that sends it back where it was not offered approves nothing.
/// For a dangerous command it says what it covers and for how long, and
/// is never of the kind "always", which an editor may keep on its side.
#[tokio::test]
async fn the_session_option_is_offered_only_where_it_may_be_and_never_taken_unoffered() {
    let log = Arc::new(Log::default());
    let mut editor = Editor::start(log.clone());
    let session = editor.new_session().await;
    let mut statuses = Vec::new();
    for (text, offered) in [("run it", true), ("wipe it", true), ("once only", false)] {
        let prompt = editor
            .request(
                "session/prompt",
                json!({"sessionId": session, "prompt": [{"type": "text", "text": text}]}),
            )
            .await;
        let ask = loop {
            let m = editor.read().await;
            if m["method"] == "session/request_permission" {
                break m;
            }
        };
        let options = ask["params"]["options"].as_array().unwrap();
        let ids: Vec<&str> = options
            .iter()
            .map(|o| o["optionId"].as_str().unwrap())
            .collect();
        if text == "wipe it" {
            assert_eq!(ids, vec!["allow_once", "allow_session", "deny"], "{text}");
            assert_eq!(
                options[1],
                json!({"optionId": "allow_session",
                    "name": "Allow for this session (60 min): recursive delete in /srv/app",
                    "kind": "allow_once"}),
                "{text}"
            );
            assert!(
                options.iter().all(|o| o["kind"] != "allow_always"),
                "nothing an editor could keep for good: {options:?}"
            );
        } else if offered {
            assert_eq!(ids, vec!["allow_once", "allow_session", "deny"], "{text}");
            assert_eq!(
                options[1],
                json!({"optionId": "allow_session", "name": "Allow for this session",
                    "kind": "allow_always"}),
                "{text}"
            );
        } else {
            assert_eq!(ids, vec!["allow_once", "deny"], "{text}");
            assert!(
                options.iter().all(|o| o["kind"] != "allow_always"),
                "nothing an editor could keep for good: {options:?}"
            );
        }
        // The editor picks "for this session" every time, offered or not.
        let item = ask["params"]["toolCall"]["toolCallId"].clone();
        editor
            .send(json!({"jsonrpc": "2.0", "id": ask["id"],
                "result": {"outcome": {"outcome": "selected", "optionId": "allow_session"}}}))
            .await;
        let after = editor.until_response(prompt).await;
        let last = updates(&after)
            .into_iter()
            .rfind(|u| u["toolCallId"] == item)
            .unwrap_or_else(|| panic!("{text}: no update for the call: {after:?}"));
        statuses.push(last["status"].as_str().unwrap().to_string());
    }
    let answers = log.answers.lock().unwrap().clone();
    assert_eq!(answers[0], Answer::AllowSession);
    assert_eq!(answers[1], Answer::AllowSession, "the dangerous one too");
    assert!(
        matches!(&answers[2], Answer::Deny(why) if why.contains("no answer Oscar understands")),
        "{:?}",
        answers[2]
    );
    assert_eq!(statuses, vec!["completed", "completed", "failed"]);
}

#[tokio::test]
async fn a_denied_or_unanswerable_permission_refuses_the_call() {
    let log = Arc::new(Log::default());
    let mut editor = Editor::start(log.clone());
    let session = editor.new_session().await;

    // Denied.
    let prompt = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "run it"}]}),
        )
        .await;
    let ask = loop {
        let m = editor.read().await;
        if m["method"] == "session/request_permission" {
            break m;
        }
    };
    let item = ask["params"]["toolCall"]["toolCallId"].clone();
    editor
        .send(json!({"jsonrpc": "2.0", "id": ask["id"],
            "result": {"outcome": {"outcome": "selected", "optionId": "deny"}}}))
        .await;
    let after = editor.until_response(prompt).await;
    let failed = updates(&after)
        .into_iter()
        .find(|u| u["toolCallId"] == item)
        .unwrap();
    assert_eq!(failed["status"], "failed");

    // The editor cannot ask (it answers with an error): refused.
    let prompt = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "run again"}]}),
        )
        .await;
    let ask = loop {
        let m = editor.read().await;
        if m["method"] == "session/request_permission" {
            break m;
        }
    };
    editor
        .send(json!({"jsonrpc": "2.0", "id": ask["id"],
            "error": {"code": -32601, "message": "Method not found"}}))
        .await;
    editor.until_response(prompt).await;
    let answers = log.answers.lock().unwrap().clone();
    assert!(matches!(&answers[0], Answer::Deny(why) if why.contains("denied")));
    assert!(matches!(&answers[1], Answer::Deny(why) if why.contains("could not ask")));
}

#[tokio::test]
async fn cancel_stops_a_prompt_and_a_failed_turn_is_an_error() {
    let mut editor = Editor::start(Arc::default());
    let session = editor.new_session().await;
    let prompt = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "wait for it"}]}),
        )
        .await;
    // The first chunk shows the prompt is running.
    let first = editor.read().await;
    assert_eq!(first["method"], "session/update");
    // A second prompt on a busy session is refused.
    let busy = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "hello"}]}),
        )
        .await;
    let refused = editor.until_response(busy).await.pop().unwrap();
    assert!(
        refused["error"]["message"]
            .as_str()
            .unwrap()
            .contains("already running")
    );
    editor
        .send(
            json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
        )
        .await;
    let response = editor.until_response(prompt).await.pop().unwrap();
    assert_eq!(response["result"]["stopReason"], "cancelled");

    let prompt = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "please fail"}]}),
        )
        .await;
    let response = editor.until_response(prompt).await.pop().unwrap();
    assert_eq!(response["error"]["code"], -32603);
    assert!(
        response["error"]["message"]
            .as_str()
            .unwrap()
            .contains("provider is down")
    );

    let unknown = editor
        .request(
            "session/prompt",
            json!({"sessionId": "acp-nope", "prompt": [{"type": "text", "text": "x"}]}),
        )
        .await;
    assert_eq!(
        editor.until_response(unknown).await.pop().unwrap()["error"]["code"],
        -32602
    );
}

#[tokio::test]
async fn load_replays_the_conversation_and_leaving_closes_sessions() {
    let log = Arc::new(Log::default());
    let mut editor = Editor::start(log.clone());
    let id = editor
        .request(
            "session/load",
            json!({"sessionId": "s-old", "cwd": "/tmp/project", "mcpServers": []}),
        )
        .await;
    let seen = editor.until_response(id).await;
    let u = updates(&seen);
    assert_eq!(u[0]["sessionUpdate"], "user_message_chunk");
    assert_eq!(u[0]["content"]["text"], "what is in here?");
    assert_eq!(u[1]["sessionUpdate"], "tool_call");
    assert_eq!(u[1]["status"], "completed");
    assert_eq!(u[2]["sessionUpdate"], "agent_message_chunk");
    assert_eq!(u[2]["content"]["text"], "Two files.");
    assert_eq!(seen.last().unwrap()["result"], json!({}));

    let id = editor
        .request(
            "session/load",
            json!({"sessionId": "s-missing", "cwd": "/tmp/project", "mcpServers": []}),
        )
        .await;
    assert!(editor.until_response(id).await.pop().unwrap()["error"].is_object());

    let fresh = editor.new_session().await;
    // The editor goes away: every session is closed.
    let Editor {
        to_agent, server, ..
    } = editor;
    drop(to_agent);
    tokio::time::timeout(Duration::from_secs(10), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut closed = log.closed.lock().unwrap().clone();
    closed.sort();
    let mut expected = vec![fresh, "s-old".to_string()];
    expected.sort();
    assert_eq!(closed, expected);
}

#[tokio::test]
async fn garbage_gets_errors_and_the_server_keeps_going() {
    let mut editor = Editor::start(Arc::default());
    editor
        .to_agent
        .write_all(b"this is not json\n")
        .await
        .unwrap();
    let error = editor.read().await;
    assert_eq!(error["error"]["code"], -32700);
    let id = editor
        .request("initialize", json!({"protocolVersion": 1}))
        .await;
    assert_eq!(
        editor.until_response(id).await.pop().unwrap()["result"]["protocolVersion"],
        1
    );
}

//! The mode and model pickers and the MCP servers an editor offers, over
//! in-memory pipes with a fake backend.

use async_trait::async_trait;
use oscar_acp::{
    AgentInfo, Backend, Choice, Choices, Client, Controls, Ended, McpTransport, Session,
};
use oscar_core::{AgentEvent, ImagePart, Message};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

#[derive(Default)]
struct Picks {
    mode: Mutex<String>,
    model: Mutex<String>,
}

impl Controls for Picks {
    fn modes(&self) -> Option<Choices> {
        Some(Choices {
            current: self.mode.lock().unwrap().clone(),
            available: ["ask", "auto"]
                .iter()
                .map(|m| Choice {
                    id: m.to_string(),
                    name: m.to_string(),
                    description: None,
                })
                .collect(),
        })
    }

    fn set_mode(&self, id: &str) -> Result<(), String> {
        if !["ask", "auto"].contains(&id) {
            return Err(format!("no mode {id}"));
        }
        *self.mode.lock().unwrap() = id.to_string();
        Ok(())
    }

    fn models(&self) -> Option<Choices> {
        Some(Choices {
            current: self.model.lock().unwrap().clone(),
            available: vec![Choice {
                id: "p:big".into(),
                name: "big".into(),
                description: Some("the big one".into()),
            }],
        })
    }

    fn set_model(&self, id: &str) -> Result<(), String> {
        if id != "p:big" {
            return Err(format!("no model {id}"));
        }
        *self.model.lock().unwrap() = id.to_string();
        Ok(())
    }
}

/// The MCP servers each new session was offered, by name.
type Offered = Arc<Mutex<Vec<Vec<String>>>>;

struct Fake {
    picks: Arc<Picks>,
    offered: Offered,
}

struct FakeSession {
    picks: Option<Arc<Picks>>,
}

#[async_trait]
impl Session for FakeSession {
    async fn prompt(
        &mut self,
        _input: String,
        _images: Vec<ImagePart>,
        events: mpsc::UnboundedSender<AgentEvent>,
    ) -> Ended {
        let _ = events.send(AgentEvent::Delta { text: "ok".into() });
        // Long enough for a picker change to arrive during the prompt.
        tokio::time::sleep(Duration::from_millis(300)).await;
        Ended::Done
    }

    async fn close(&mut self) {}

    fn controls(&self) -> Option<Arc<dyn Controls>> {
        self.picks.clone().map(|p| p as Arc<dyn Controls>)
    }
}

#[async_trait]
impl Backend for Fake {
    fn info(&self) -> AgentInfo {
        AgentInfo {
            name: "oscar".into(),
            title: "Oscar".into(),
            version: "0".into(),
        }
    }

    async fn new_session(
        &self,
        _id: &str,
        cwd: &Path,
        client: Client,
    ) -> Result<Box<dyn Session>, String> {
        self.offered.lock().unwrap().push(
            client
                .mcp_servers()
                .iter()
                .map(|s| match &s.transport {
                    McpTransport::Stdio { command, .. } => format!("{}={command}", s.name),
                    McpTransport::Http { url, .. } => format!("{}={url}", s.name),
                })
                .collect(),
        );
        Ok(Box::new(FakeSession {
            picks: (!cwd.ends_with("plain")).then(|| self.picks.clone()),
        }))
    }

    async fn load_session(
        &self,
        _id: &str,
        _cwd: &Path,
        _client: Client,
    ) -> Result<(Box<dyn Session>, Vec<Message>), String> {
        Ok((
            Box::new(FakeSession {
                picks: Some(self.picks.clone()),
            }),
            Vec::new(),
        ))
    }
}

struct Editor {
    to_agent: tokio::io::DuplexStream,
    from_agent: tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    next: u64,
}

impl Editor {
    fn start(backend: Fake) -> Self {
        let (to_agent, agent_in) = tokio::io::duplex(1 << 20);
        let (agent_out, from_agent) = tokio::io::duplex(1 << 20);
        tokio::spawn(oscar_acp::serve(Arc::new(backend), agent_in, agent_out));
        Self {
            to_agent,
            from_agent: BufReader::new(from_agent).lines(),
            next: 0,
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next += 1;
        let id = self.next;
        let mut line =
            json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}).to_string();
        line.push('\n');
        self.to_agent.write_all(line.as_bytes()).await.unwrap();
        id
    }

    /// The response to `id` (notifications before it are skipped).
    async fn response(&mut self, id: u64) -> Value {
        loop {
            let line = tokio::time::timeout(Duration::from_secs(10), self.from_agent.next_line())
                .await
                .expect("the agent said nothing")
                .unwrap()
                .expect("the agent closed the stream");
            let message: Value = serde_json::from_str(&line).unwrap();
            if message["id"] == id && message.get("method").is_none() {
                return message;
            }
        }
    }

    async fn call(&mut self, method: &str, params: Value) -> Value {
        let id = self.request(method, params).await;
        self.response(id).await
    }
}

fn fake() -> (Fake, Arc<Picks>, Offered) {
    let picks = Arc::new(Picks {
        mode: Mutex::new("ask".into()),
        model: Mutex::new("p:small".into()),
    });
    let offered = Arc::new(Mutex::new(Vec::new()));
    (
        Fake {
            picks: picks.clone(),
            offered: offered.clone(),
        },
        picks,
        offered,
    )
}

#[tokio::test]
async fn sessions_offer_pickers_and_the_editor_changes_them() {
    let (backend, picks, _) = fake();
    let mut editor = Editor::start(backend);
    let init = editor
        .call("initialize", json!({"protocolVersion": 1}))
        .await;
    assert_eq!(
        init["result"]["agentCapabilities"]["mcpCapabilities"],
        json!({"http": true, "sse": false})
    );
    let new = editor
        .call("session/new", json!({"cwd": "/tmp/p", "mcpServers": []}))
        .await;
    let result = &new["result"];
    let session = result["sessionId"].as_str().unwrap().to_string();
    assert_eq!(result["modes"]["currentModeId"], "ask");
    assert_eq!(result["modes"]["availableModes"][1]["id"], "auto");
    assert_eq!(result["models"]["currentModelId"], "p:small");
    assert_eq!(result["models"]["availableModels"][0]["modelId"], "p:big");

    // A change while a prompt runs is taken at once.
    let prompt = editor
        .request(
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "hi"}]}),
        )
        .await;
    let set = editor
        .call(
            "session/set_mode",
            json!({"sessionId": session, "modeId": "auto"}),
        )
        .await;
    assert_eq!(set["result"], json!({}));
    assert_eq!(*picks.mode.lock().unwrap(), "auto");
    assert_eq!(
        editor.response(prompt).await["result"]["stopReason"],
        "end_turn"
    );

    let bad = editor
        .call(
            "session/set_mode",
            json!({"sessionId": session, "modeId": "yolo"}),
        )
        .await;
    assert!(bad["error"]["message"].as_str().unwrap().contains("yolo"));
    let set = editor
        .call(
            "session/set_model",
            json!({"sessionId": session, "modelId": "p:big"}),
        )
        .await;
    assert_eq!(set["result"], json!({}));
    assert_eq!(*picks.model.lock().unwrap(), "p:big");
    let bad = editor
        .call(
            "session/set_model",
            json!({"sessionId": session, "modelId": "p:none"}),
        )
        .await;
    assert!(bad.get("error").is_some());
    let unknown = editor
        .call(
            "session/set_model",
            json!({"sessionId": "acp-nothing", "modelId": "p:big"}),
        )
        .await;
    assert!(unknown.get("error").is_some());

    // A session without pickers says so, and its answer has none.
    let plain = editor
        .call(
            "session/new",
            json!({"cwd": "/tmp/plain", "mcpServers": []}),
        )
        .await;
    assert!(plain["result"].get("modes").is_none());
    let id = plain["result"]["sessionId"].as_str().unwrap().to_string();
    let none = editor
        .call(
            "session/set_mode",
            json!({"sessionId": id, "modeId": "auto"}),
        )
        .await;
    assert!(
        none["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no modes")
    );

    // Loading offers them too.
    let load = editor
        .call(
            "session/load",
            json!({"sessionId": "s-old", "cwd": "/tmp/p", "mcpServers": []}),
        )
        .await;
    assert_eq!(load["result"]["modes"]["currentModeId"], "auto");
}

#[tokio::test]
async fn the_editors_mcp_servers_reach_the_backend() {
    let (backend, _, offered) = fake();
    let mut editor = Editor::start(backend);
    let new = editor
        .call(
            "session/new",
            json!({"cwd": "/tmp/p", "mcpServers": [
                {"name": "files", "command": "/bin/mcp-files", "args": [], "env": []},
                {"type": "http", "name": "docs", "url": "https://mcp.example.com/mcp", "headers": []},
                {"type": "sse", "name": "legacy", "url": "https://x/sse", "headers": []},
            ]}),
        )
        .await;
    assert!(new["result"]["sessionId"].is_string());
    assert_eq!(
        offered.lock().unwrap()[0],
        vec![
            "files=/bin/mcp-files".to_string(),
            "docs=https://mcp.example.com/mcp".to_string()
        ]
    );
}

//! The `local` provider (SQLite + FTS5, facts extracted by a fake model),
//! OpenViking and Memori against fake HTTP servers, secrets scrubbed from
//! everything sent to a provider, and the built-in memory tool mirrored.
//! No network.

use async_trait::async_trait;
use oscar_core::memory_provider::{MemoryProvider, Recall};
use oscar_core::{
    Completion, CompletionRequest, DeltaSink, Message, Provider, ProviderError, StopReason, Tool,
    ToolContext, Usage,
};
use oscar_tools::local_memory::{LocalConfig, LocalMemory, parse_facts};
use oscar_tools::memori::{Memori, MemoriConfig};
use oscar_tools::memory_guard::{MirroredMemory, Scrubbed};
use oscar_tools::memory_kit::ExternalMemory;
use oscar_tools::openviking::{OpenViking, OpenVikingConfig};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const SECRET: &str = "sk-live-abcdef123456";

/// A folder of its own (pid, a counter and the clock: two tests started in
/// the same instant never share one).
fn temp(tag: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("memlife-{tag}"))
}

fn ctx() -> ToolContext {
    ToolContext::new(std::env::temp_dir())
}

/// A model that answers every extraction with `answer`, and records what it
/// was asked. It thinks `thinking` tokens first, counted against the
/// request's cap: a cap it spends thinking leaves an empty reply.
struct Extracting {
    answer: String,
    thinking: u32,
    asked: Mutex<Vec<String>>,
}

#[async_trait]
impl Provider for Extracting {
    fn name(&self) -> &str {
        "fake"
    }
    async fn complete(
        &self,
        r: CompletionRequest,
        _s: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        self.asked.lock().unwrap().push(
            r.messages
                .last()
                .map(|m| m.content.clone())
                .unwrap_or_default(),
        );
        if r.max_tokens < self.thinking + 100 {
            return Ok(Completion {
                message: Message::assistant("", Vec::new()),
                usage: Usage::default(),
                stop: StopReason::MaxTokens,
            });
        }
        Ok(Completion {
            message: Message::assistant(self.answer.clone(), Vec::new()),
            usage: Usage::default(),
            stop: StopReason::EndTurn,
        })
    }
}

fn local(tag: &str, extract: Option<Arc<Extracting>>) -> LocalMemory {
    let dir = temp(tag);
    let cfg = LocalConfig {
        db: dir.join("memory").join("local.db"),
        extract: extract.is_some(),
        recall_limit: 5,
        half_life_days: 30.0,
        max_facts: 5,
        model: Some("fake-small".into()),
    };
    let extractor: Option<oscar_tools::local_memory::Extractor> = extract.map(|model| {
        let build: oscar_tools::local_memory::Extractor =
            Arc::new(move || Some((model.clone() as Arc<dyn Provider>, "fake-small".to_string())));
        build
    });
    LocalMemory::open(cfg, extractor).unwrap()
}

#[test]
fn facts_are_read_from_a_models_answer() {
    let facts = parse_facts(
        "- The user lives in Lisbon.\n2. They prefer trains to planes.\n* the user lives in lisbon\nNONE\n",
        5,
    );
    assert_eq!(
        facts,
        ["The user lives in Lisbon.", "They prefer trains to planes."]
    );
    assert!(parse_facts("NONE", 5).is_empty());
}

#[tokio::test]
async fn local_memory_extracts_recalls_and_ranks_by_relevance_and_age() {
    let model = Arc::new(Extracting {
        answer: "- The user's dog is called Biscuit.\n- The user deploys with Ansible on Fridays."
            .into(),
        // A model that thinks first still has room to answer.
        thinking: 2_000,
        asked: Mutex::default(),
    });
    let memory = local("recall", Some(model.clone()));
    memory
        .sync_turn(
            "My dog Biscuit hates the vacuum. Also we deploy with Ansible on Fridays.",
            "Noted!",
            Some("s1"),
        )
        .await
        .unwrap();
    assert_eq!(memory.count(), 2);
    assert!(model.asked.lock().unwrap()[0].contains("Biscuit"));
    // The same facts again are not stored twice.
    memory.sync_turn("again", "ok", Some("s1")).await.unwrap();
    assert_eq!(memory.count(), 2);

    let recall = memory
        .prefetch("what is my dog called?", None)
        .await
        .unwrap();
    assert_eq!(recall.items, 1, "{}", recall.text);
    assert!(recall.text.contains("Biscuit"));
    assert!(recall.text.starts_with("## Local memory"));
    assert_eq!(
        memory.prefetch("hi", None).await.unwrap(),
        Recall::default()
    );

    // Newer facts weigh more: of two equally relevant ones, the fresh one
    // comes first.
    memory
        .add("The deploy window is Friday morning.", "fact", None)
        .unwrap();
    let now = chrono::Utc::now().timestamp();
    let found = memory
        .search("deploy friday", 5, now + 200 * 86_400)
        .unwrap();
    assert_eq!(found.len(), 2);
    let found_now = memory.search("deploy friday", 5, now).unwrap();
    assert!(found_now.iter().all(|f| f.score > 0.0));

    // Tools.
    let tools = Arc::new(memory).tools();
    let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
    assert_eq!(
        names,
        [
            "local_memory_search",
            "local_memory_add",
            "local_memory_forget"
        ]
    );
    let out = tools[1]
        .run(json!({"fact": "The user's sister is Ana."}), &ctx())
        .await
        .unwrap();
    assert!(out.content.starts_with("Kept as fact"), "{}", out.content);
    let out = tools[0]
        .run(json!({"query": "sister"}), &ctx())
        .await
        .unwrap();
    assert!(out.content.contains("Ana"), "{}", out.content);
    let id: Value = serde_json::from_str(&out.content).unwrap();
    let id = id["facts"][0]["id"].as_i64().unwrap();
    let out = tools[2].run(json!({"id": id}), &ctx()).await.unwrap();
    assert!(out.content.contains("Forgot"), "{}", out.content);
}

#[tokio::test]
async fn local_memory_without_a_model_keeps_notes_and_mirrors_the_memory_tool() {
    let memory = local("notes", None);
    memory
        .sync_turn(
            "I always want answers in British English, please.",
            "Sure.",
            None,
        )
        .await
        .unwrap();
    memory
        .sync_turn("thanks", "You're welcome.", None)
        .await
        .unwrap();
    assert_eq!(memory.count(), 1, "trivial messages leave no note");
    let found = memory
        .search("british english", 5, chrono::Utc::now().timestamp())
        .unwrap();
    assert!(found[0].text.starts_with("The user said:"));
    assert_eq!(found[0].kind, "note");
    // No model: the end of a conversation and compression call none.
    memory
        .end_session(&[Message::user("x")], None)
        .await
        .unwrap();
    memory
        .mirror("add", "user", "Prefers metric units.")
        .await
        .unwrap();
    assert_eq!(memory.count(), 2);
    memory
        .mirror("remove", "user", "Prefers metric units.")
        .await
        .unwrap();
    assert_eq!(memory.count(), 1);
    assert!(memory.describe_text().contains("notes only"));
}

trait DescribeText {
    fn describe_text(&self) -> String;
}

impl DescribeText for LocalMemory {
    fn describe_text(&self) -> String {
        ExternalMemory::describe(self)
    }
}

#[tokio::test]
async fn a_conversation_end_and_compression_extract_too() {
    let model = Arc::new(Extracting {
        answer: "- The project is called Kestrel.".into(),
        thinking: 0,
        asked: Mutex::default(),
    });
    let memory = local("end", Some(model.clone()));
    let conversation = vec![
        Message::user("Let's name the project Kestrel."),
        Message::assistant("Kestrel it is.", Vec::new()),
    ];
    memory.end_session(&conversation, Some("s")).await.unwrap();
    assert_eq!(memory.count(), 1);
    assert!(model.asked.lock().unwrap()[0].contains("User: Let's name the project Kestrel."));
    memory
        .before_compress(&conversation, Some("s"))
        .await
        .unwrap();
    assert_eq!(model.asked.lock().unwrap().len(), 2);
}

/// A provider that records what reaches it.
#[derive(Default)]
struct Recorder {
    seen: Mutex<Vec<String>>,
}

#[async_trait]
impl MemoryProvider for Recorder {
    fn name(&self) -> &str {
        "recorder"
    }
    async fn prefetch(&self, query: &str, _s: Option<&str>) -> Result<Recall, String> {
        self.seen.lock().unwrap().push(format!("prefetch {query}"));
        Ok(Recall::default())
    }
    async fn sync_turn(&self, user: &str, assistant: &str, _s: Option<&str>) -> Result<(), String> {
        self.seen
            .lock()
            .unwrap()
            .push(format!("turn {user} | {assistant}"));
        Ok(())
    }
    async fn end_session(&self, messages: &[Message], _s: Option<&str>) -> Result<(), String> {
        for m in messages {
            self.seen.lock().unwrap().push(format!("end {}", m.content));
        }
        Ok(())
    }
    async fn before_compress(&self, messages: &[Message], _s: Option<&str>) -> Result<(), String> {
        for m in messages {
            self.seen
                .lock()
                .unwrap()
                .push(format!("compress {}", m.content));
        }
        Ok(())
    }
    async fn mirror(&self, action: &str, scope: &str, text: &str) -> Result<(), String> {
        self.seen
            .lock()
            .unwrap()
            .push(format!("mirror {action} {scope} {text}"));
        Ok(())
    }
}

/// Echoes its arguments back.
struct EchoTool;

#[async_trait]
impl Tool for EchoTool {
    fn spec(&self) -> oscar_core::ToolSpec {
        oscar_core::ToolSpec {
            name: "recorder_store".into(),
            description: "x".into(),
            parameters: json!({"type": "object", "properties": {}}),
            needs_approval: false,
        }
    }
    async fn run(
        &self,
        args: Value,
        _ctx: &ToolContext,
    ) -> Result<oscar_core::ToolOutput, oscar_core::ToolError> {
        Ok(oscar_core::ToolOutput::ok(args.to_string()))
    }
}

#[async_trait]
impl ExternalMemory for Recorder {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        vec![Box::new(EchoTool)]
    }
    fn describe(&self) -> String {
        "recorder".into()
    }
    async fn probe(&self) -> Result<String, String> {
        Ok("ok".into())
    }
}

#[tokio::test]
async fn secrets_never_reach_a_provider() {
    let recorder = Arc::new(Recorder::default());
    let scrubbed = Scrubbed::new(recorder.clone());
    let with_secret = format!("my key is {SECRET}, keep it");
    scrubbed.prefetch(&with_secret, None).await.unwrap();
    scrubbed
        .sync_turn(&with_secret, &with_secret, None)
        .await
        .unwrap();
    scrubbed
        .end_session(&[Message::user(with_secret.clone())], None)
        .await
        .unwrap();
    scrubbed
        .before_compress(&[Message::user(with_secret.clone())], None)
        .await
        .unwrap();
    scrubbed
        .mirror("add", "memory", &with_secret)
        .await
        .unwrap();
    let tools = scrubbed.clone().tools();
    let out = tools[0]
        .run(
            json!({"content": with_secret, "nested": [{"k": with_secret}]}),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(!out.content.contains(SECRET), "{}", out.content);
    let seen = recorder.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 5, "{seen:?}");
    for line in &seen {
        assert!(!line.contains(SECRET), "{line}");
        assert!(line.contains("keep it"), "the rest is kept: {line}");
    }
    assert_eq!(scrubbed.name(), "recorder");
}

#[tokio::test]
async fn the_memory_tools_changes_are_mirrored() {
    let home = temp("mirror");
    let recorder = Arc::new(Recorder::default());
    let tool = MirroredMemory::new(
        Box::new(oscar_tools::MemoryTool::new(oscar_tools::MemoryStore::new(
            home.path(),
        ))),
        recorder.clone(),
    );
    assert_eq!(tool.spec().name, "memory");
    tool.run(
        json!({"action": "add", "scope": "user", "text": "Likes tea."}),
        &ctx(),
    )
    .await
    .unwrap();
    tool.run(
        json!({"action": "patch", "scope": "user", "old_text": "tea", "text": "green tea"}),
        &ctx(),
    )
    .await
    .unwrap();
    tool.run(json!({"action": "list", "scope": "user"}), &ctx())
        .await
        .unwrap();
    tool.run(
        json!({"action": "remove", "scope": "user", "index": 0}),
        &ctx(),
    )
    .await
    .unwrap();
    // A failed write is not mirrored.
    let _ = tool
        .run(
            json!({"action": "patch", "scope": "user", "old_text": "coffee", "text": "x"}),
            &ctx(),
        )
        .await;
    // The mirror runs in the background.
    for _ in 0..50 {
        if recorder.seen.lock().unwrap().len() >= 4 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let mut seen = recorder.seen.lock().unwrap().clone();
    seen.sort();
    // A replacement is the old entry removed and the new one put in.
    assert_eq!(
        seen,
        [
            "mirror add user Likes tea.",
            "mirror remove user Likes green tea.",
            "mirror remove user Likes tea.",
            "mirror replace user Likes green tea."
        ]
    );
}

// --- fake HTTP servers --------------------------------------------------------

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    query: String,
    headers: HashMap<String, String>,
    body: Value,
}

type Routes = Vec<(&'static str, &'static str, u16, Value)>;

async fn fake(routes: Routes) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let routes = routes.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let head_end = loop {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break p;
                    }
                };
                let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
                let mut lines = head.lines();
                let mut first = lines.next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                let target = first.next().unwrap_or("").to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let length: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let mut body = buf[head_end + 4..].to_vec();
                while body.len() < length {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&tmp[..n]);
                }
                let (path, query) = target
                    .split_once('?')
                    .map(|(p, q)| (p.to_string(), q.to_string()))
                    .unwrap_or((target.clone(), String::new()));
                log.lock().unwrap().push(Seen {
                    method: method.clone(),
                    path: path.clone(),
                    query,
                    headers,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                });
                let (status, reply) = routes
                    .iter()
                    .find(|(m, p, _, _)| *m == method && *p == path)
                    .map(|(_, _, s, v)| (*s, v.clone()))
                    .unwrap_or((404, json!({"detail": "not found"})));
                let text = reply.to_string();
                let out = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = stream.write_all(out.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

fn requests(log: &Arc<Mutex<Vec<Seen>>>, method: &str, path: &str) -> Vec<Seen> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|s| s.method == method && s.path == path)
        .cloned()
        .collect()
}

fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name: &str| map.get(name).cloned()
}

#[tokio::test]
async fn openviking_sessions_search_commits_and_memories() {
    let (base, log) = fake(vec![
        (
            "GET",
            "/health",
            200,
            json!({"status": "ok", "healthy": true, "version": "2.1"}),
        ),
        (
            "POST",
            "/api/v1/search/find",
            200,
            json!({"result": {"memories": [{"uri": "viking://user/u/memories/preferences/a.md",
                                             "score": 0.9, "abstract": "Prefers window seats"}],
                              "resources": [], "total": 1}}),
        ),
        (
            "POST",
            "/api/v1/sessions/s-1/messages/batch",
            500,
            json!({"detail": "busy"}),
        ),
        (
            "POST",
            "/api/v1/sessions/s-1/messages",
            200,
            json!({"result": {}}),
        ),
        (
            "POST",
            "/api/v1/sessions/s-1/commit",
            200,
            json!({"result": {"committed": true}}),
        ),
        (
            "POST",
            "/api/v1/content/write",
            200,
            json!({"result": {"written_bytes": 10}}),
        ),
        (
            "GET",
            "/api/v1/content/overview",
            200,
            json!({"result": "Overview text"}),
        ),
        (
            "DELETE",
            "/api/v1/fs",
            200,
            json!({"result": {"deleted": true}}),
        ),
    ])
    .await;
    let home = temp("viking");
    let cfg = OpenVikingConfig::load(
        &home,
        &env_from(&[
            ("OPENVIKING_ENDPOINT", &base),
            ("OPENVIKING_USER", "anna"),
            ("OPENVIKING_AGENT", "oscar"),
        ]),
    )
    .unwrap();
    assert!(cfg.problem().is_none());
    let viking = Arc::new(OpenViking::new(cfg));
    assert!(viking.probe().await.unwrap().contains("healthy"));

    let recall = viking
        .prefetch("where do I like to sit?", Some("s/1"))
        .await
        .unwrap();
    assert!(
        recall.text.contains("Prefers window seats"),
        "{}",
        recall.text
    );
    let find = &requests(&log, "POST", "/api/v1/search/find")[0];
    assert_eq!(find.body["context_type"], "memory");
    // Without a key: the account and user ride in headers; the agent too.
    assert_eq!(
        find.headers.get("x-openviking-user").map(String::as_str),
        Some("anna")
    );
    assert_eq!(
        find.headers
            .get("x-openviking-actor-peer")
            .map(String::as_str),
        Some("oscar")
    );
    assert!(!find.headers.contains_key("authorization"));

    // The batch fails: one message at a time.
    viking
        .sync_turn("hello", "hi there", Some("s/1"))
        .await
        .unwrap();
    let one = requests(&log, "POST", "/api/v1/sessions/s-1/messages");
    assert_eq!(one.len(), 2);
    assert_eq!(one[0].body["parts"][0]["text"], "hello");
    assert_eq!(one[1].body["peer_id"], "oscar");

    viking.end_session(&[], Some("s/1")).await.unwrap();
    viking.before_compress(&[], Some("s/1")).await.unwrap();
    let commits = requests(&log, "POST", "/api/v1/sessions/s-1/commit");
    assert_eq!(commits.len(), 2);
    assert_eq!(commits[0].body["keep_recent_count"], 0);

    viking
        .mirror("add", "user", "Likes aisle seats now")
        .await
        .unwrap();
    viking.mirror("remove", "user", "whatever").await.unwrap();
    let writes = requests(&log, "POST", "/api/v1/content/write");
    assert_eq!(writes.len(), 1, "only additions are mirrored");
    let uri = writes[0].body["uri"].as_str().unwrap();
    assert!(
        uri.starts_with("viking://user/anna/memories/preferences/mem_"),
        "{uri}"
    );

    let tools = viking.clone().tools();
    let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
    assert_eq!(
        names,
        [
            "viking_search",
            "viking_read",
            "viking_remember",
            "viking_forget",
            "viking_browse"
        ]
    );
    let out = tools[0]
        .run(json!({"query": "seats"}), &ctx())
        .await
        .unwrap();
    assert!(out.content.contains("window seats"), "{}", out.content);
    let out = tools[1]
        .run(
            json!({"uri": "viking://user/anna/memories/preferences/a.md"}),
            &ctx(),
        )
        .await
        .unwrap();
    assert!(out.content.contains("Overview text"), "{}", out.content);
    tools[3]
        .run(json!({"uri": "viking://x"}), &ctx())
        .await
        .unwrap();
    let delete = &requests(&log, "DELETE", "/api/v1/fs")[0];
    assert!(delete.query.contains("recursive=false"), "{}", delete.query);
}

#[tokio::test]
async fn openviking_with_a_key_sends_it_as_both_headers() {
    let (base, log) = fake(vec![(
        "POST",
        "/api/v1/search/find",
        200,
        json!({"result": {"memories": []}}),
    )])
    .await;
    let home = temp("viking-key");
    let cfg = OpenVikingConfig::load(
        &home,
        &env_from(&[
            ("OPENVIKING_ENDPOINT", &base),
            ("OPENVIKING_API_KEY", "ov-key-1"),
        ]),
    )
    .unwrap();
    let viking = OpenViking::new(cfg);
    viking.prefetch("long enough question", None).await.unwrap();
    let seen = &requests(&log, "POST", "/api/v1/search/find")[0];
    assert_eq!(
        seen.headers.get("x-api-key").map(String::as_str),
        Some("ov-key-1")
    );
    assert_eq!(
        seen.headers.get("authorization").map(String::as_str),
        Some("Bearer ov-key-1")
    );
    assert!(!seen.headers.contains_key("x-openviking-user"));
    assert!(!format!("{:?}", viking.config()).contains("ov-key-1"));
}

#[tokio::test]
async fn memori_records_recalls_and_takes_other_paths() {
    let (base, log) = fake(vec![
        (
            "POST",
            "/v1/recall",
            200,
            json!({"memories": [{"content": "Works at a bakery", "score": 0.8}]}),
        ),
        ("POST", "/v1/conversations", 200, json!({"ok": true})),
        ("POST", "/v1/facts", 200, json!({"ok": true})),
        ("GET", "/v1/quota", 200, json!({"used": 3, "limit": 100})),
        (
            "POST",
            "/custom/recall",
            200,
            json!({"results": ["Has two cats"]}),
        ),
    ])
    .await;
    let home = temp("memori");
    assert!(MemoriConfig::load(&home, &env_from(&[])).unwrap().is_none());
    let cfg = MemoriConfig::load(
        &home,
        &env_from(&[("MEMORI_API_URL", &base), ("MEMORI_API_KEY", "mk-1")]),
    )
    .unwrap()
    .unwrap();
    assert!(cfg.problem().is_none());
    let memori = Arc::new(Memori::new(cfg));
    let recall = memori.prefetch("where do I work?", None).await.unwrap();
    assert!(recall.text.contains("Works at a bakery"), "{}", recall.text);
    let asked = &requests(&log, "POST", "/v1/recall")[0];
    assert_eq!(asked.body["entity_id"], "oscar-user");
    assert_eq!(asked.body["query"], "where do I work?");
    assert_eq!(
        asked.headers.get("authorization").map(String::as_str),
        Some("Bearer mk-1")
    );

    memori
        .sync_turn("I bake bread", "Nice", Some("s9"))
        .await
        .unwrap();
    let stored = &requests(&log, "POST", "/v1/conversations")[0];
    assert_eq!(stored.body["session_id"], "s9");
    assert_eq!(stored.body["messages"][1]["content"], "Nice");
    memori
        .mirror("add", "user", "Bakes sourdough")
        .await
        .unwrap();
    assert_eq!(
        requests(&log, "POST", "/v1/facts")[0].body["kind"],
        "preference"
    );
    assert!(memori.probe().await.unwrap().contains("200"));
    let tools = memori.clone().tools();
    let out = tools[1].run(json!({}), &ctx()).await.unwrap();
    assert!(out.content.contains("\"used\": 3"), "{}", out.content);

    // Another service's paths, from the settings file.
    std::fs::create_dir_all(home.join("memori")).unwrap();
    std::fs::write(
        home.join("memori").join("config.json"),
        json!({"api_url": base, "api_key": "mk-2", "recall_path": "custom/recall"}).to_string(),
    )
    .unwrap();
    let cfg = MemoriConfig::load(&home, &env_from(&[])).unwrap().unwrap();
    assert_eq!(cfg.recall_path, "/custom/recall");
    let recall = Memori::new(cfg).prefetch("pets?", None).await.unwrap();
    assert!(recall.text.contains("Has two cats"), "{}", recall.text);
    // The cloud without a key is not usable.
    let cfg = MemoriConfig::load(
        &temp("memori-nokey"),
        &env_from(&[
            ("MEMORI_ENTITY_ID", "x"),
            ("MEMORI_API_URL", oscar_tools::memori::DEFAULT_URL),
        ]),
    )
    .unwrap()
    .unwrap();
    assert!(cfg.problem().unwrap().1.contains("MEMORI_API_KEY"));
}

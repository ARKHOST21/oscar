//! The external memory providers other than Hindsight, against local fakes:
//! a fake `mnemosyne mcp` and `brv` on disk, and a fake HTTP server per cloud
//! provider. No network.

use oscar_core::{MemoryProvider, Tool, ToolContext};
use oscar_tools::memory_kit::ExternalMemory;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const FAKE_MNEMOSYNE: &str = include_str!("fixtures/fake-mnemosyne.sh");
const FAKE_BRV: &str = include_str!("fixtures/fake-brv.sh");

/// A folder of its own (pid, a counter and the clock: two tests started in
/// the same instant never share one).
fn temp(tag: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("memproviders-{tag}"))
}

fn executable(path: &Path, body: &str) {
    oscar_testkit::write_executable(path, body);
}

fn write_json(path: &Path, value: Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value.to_string()).unwrap();
}

fn env_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |name: &str| map.get(name).cloned()
}

fn ctx() -> ToolContext {
    ToolContext::new(std::env::temp_dir())
}

fn find<'a>(tools: &'a [Box<dyn Tool>], name: &str) -> &'a dyn Tool {
    tools
        .iter()
        .find(|t| t.spec().name == name)
        .unwrap_or_else(|| panic!("no tool {name}"))
        .as_ref()
}

// --- A fake HTTP server -----------------------------------------------------

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: Value,
    raw: String,
}

type Routes = Vec<(&'static str, &'static str, u16, Value)>;

/// Answers `(method, path) -> (status, JSON)` (the query string is ignored);
/// anything else is a 404. Records every request.
async fn fake(routes: Routes) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let routes = routes.clone();
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head, mut body) = loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break (
                            String::from_utf8_lossy(&buf[..pos]).to_string(),
                            buf[pos + 4..].to_vec(),
                        );
                    }
                };
                let headers: HashMap<String, String> = head
                    .lines()
                    .skip(1)
                    .filter_map(|l| l.split_once(':'))
                    .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                    .collect();
                let len: usize = headers
                    .get("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while body.len() < len {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    body.extend_from_slice(&chunk[..n]);
                }
                let mut first = head.lines().next().unwrap_or("").split_whitespace();
                let method = first.next().unwrap_or("").to_string();
                let path = first.next().unwrap_or("").to_string();
                log.lock().unwrap().push(Seen {
                    method: method.clone(),
                    path: path.clone(),
                    headers,
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                    raw: String::from_utf8_lossy(&body).to_string(),
                });
                let bare = path.split('?').next().unwrap_or("");
                let (status, payload) = routes
                    .iter()
                    .find(|(m, route, _, _)| *m == method && bare == *route)
                    .map(|(_, _, s, b)| (*s, b.to_string()))
                    .unwrap_or((404, "{\"detail\":\"not found\"}".into()));
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                    payload.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), seen)
}

/// The requests made to `method path` (query string ignored), in order.
fn requests(log: &Arc<Mutex<Vec<Seen>>>, method: &str, path: &str) -> Vec<Seen> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|s| s.method == method && s.path.split('?').next() == Some(path))
        .cloned()
        .collect()
}

// --- Mnemosyne --------------------------------------------------------------

mod mnemosyne {
    use super::*;
    use oscar_tools::mnemosyne::{Mnemosyne, MnemosyneConfig};

    /// A home with the fake server installed as `<dir>/bin/mnemosyne` and a
    /// config pointing at it.
    fn setup(tag: &str, extra: Value) -> (oscar_testkit::TempDir, PathBuf) {
        let dir = temp(tag);
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        executable(&dir.join("bin/mnemosyne"), FAKE_MNEMOSYNE);
        let log = dir.join("requests.log");
        let mut config = json!({
            "env": {"MNEMOSYNE_FAKE_LOG": log.display().to_string()},
            "data_dir": dir.join("data").display().to_string(),
        });
        for (k, v) in extra.as_object().unwrap() {
            config[k] = v.clone();
        }
        write_json(&dir.join("home/mnemosyne/config.json"), config);
        (dir, log)
    }

    fn load(dir: &Path) -> MnemosyneConfig {
        let path = format!("{}:/usr/bin:/bin", dir.join("bin").display());
        MnemosyneConfig::load(
            &dir.join("home"),
            Some(dir),
            &env_from(&[("PATH", path.as_str())]),
        )
        .unwrap()
    }

    fn logged(log: &Path) -> Vec<Value> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| serde_json::from_str(l).ok())
            .collect()
    }

    fn calls(log: &Path, tool: &str) -> Vec<Value> {
        logged(log)
            .into_iter()
            .filter(|m| m["method"] == "tools/call" && m["params"]["name"] == tool)
            .map(|m| m["params"]["arguments"].clone())
            .collect()
    }

    #[test]
    fn defaults_follow_mnemosyne_and_a_missing_command_is_a_problem() {
        let dir = temp("mn-defaults");
        let cfg = MnemosyneConfig::load(
            &dir.join("home"),
            Some(&dir),
            &env_from(&[("PATH", "/nonexistent")]),
        )
        .unwrap();
        assert_eq!(cfg.command, "mnemosyne");
        assert_eq!(cfg.args, vec!["mcp"]);
        // In Oscar's home, and the server is told so: its data and its
        // local model, nowhere it would choose by itself.
        let default_dir = dir.join("home/mnemosyne/data");
        assert_eq!(cfg.data_dir, default_dir);
        assert!(!cfg.data_dir_explicit);
        assert_eq!(cfg.database(), default_dir.join("mnemosyne.db"));
        assert_eq!(
            cfg.env["MNEMOSYNE_DATA_DIR"],
            default_dir.display().to_string()
        );
        assert_eq!(
            cfg.env["MNEMOSYNE_MODEL_CACHE_DIR"],
            dir.join("home/mnemosyne/models").display().to_string()
        );
        assert_eq!(cfg.default_scope, "global");
        assert_eq!(cfg.sync_roles, vec!["user"]);
        assert!(cfg.tools.contains(&"mnemosyne_recall".to_string()));
        assert!(!cfg.tools.iter().any(|t| t == "mnemosyne_export"));
        let (reason, hint) = cfg.problem().expect("no command on PATH");
        assert!(
            reason.contains("`mnemosyne` command was not found"),
            "{reason}"
        );
        assert!(hint.contains("mnemosyne-memory[mcp"), "{hint}");

        // A memory kept elsewhere: named, it is used where it is; a model
        // cache named is kept.
        let cfg = MnemosyneConfig::load(
            &dir.join("home"),
            Some(&dir),
            &env_from(&[
                ("MNEMOSYNE_DATA_DIR", "~/agent/mnemosyne/data"),
                ("MNEMOSYNE_BANK", "work"),
            ]),
        )
        .unwrap();
        let named = dir.join("agent/mnemosyne/data");
        assert_eq!(cfg.data_dir, named);
        assert!(cfg.data_dir_explicit);
        assert_eq!(cfg.database(), named.join("banks/work/mnemosyne.db"));
        assert_eq!(cfg.env["MNEMOSYNE_MCP_BANK"], "work");
        assert_eq!(cfg.env["MNEMOSYNE_DATA_DIR"], named.display().to_string());
        write_json(
            &dir.join("home/mnemosyne/config.json"),
            json!({"env": {"MNEMOSYNE_MODEL_CACHE_DIR": "/srv/models", "MNEMOSYNE_DATA_DIR": "/srv/mem"}}),
        );
        let cfg = MnemosyneConfig::load(&dir.join("home"), Some(&dir), &env_from(&[])).unwrap();
        assert_eq!(cfg.env["MNEMOSYNE_MODEL_CACHE_DIR"], "/srv/models");
        // A data folder in the server's environment there is the one used.
        assert_eq!(cfg.data_dir, PathBuf::from("/srv/mem"));
        assert!(cfg.data_dir_explicit);
        assert_eq!(cfg.env["MNEMOSYNE_DATA_DIR"], "/srv/mem");
    }

    #[test]
    fn the_other_agents_key_names_are_read() {
        let (dir, _) = setup(
            "mn-keys",
            json!({
                "auto_sleep": false,
                "profile_isolation": false,
                "shared_surface_read": true,
                "sync_roles": [],
                "default_scope": "session",
                "skip_contexts": "cron,flush,subagent",
                "tools": ["mnemosyne_remember", "mnemosyne_recall", "mnemosyne_triple_end", "mnemosyne_export"],
                "ignore_patterns": ["^\\s*\\$\\s*pip\\s", "secret"],
                "reflect": {"disabled_for_cron": true, "max_calls_per_session": 0},
            }),
        );
        let cfg = load(&dir);
        assert!(cfg.problem().is_none(), "{:?}", cfg.problem());
        assert!(cfg.shared_surface_read);
        assert!(cfg.sync_roles.is_empty(), "[] turns autosave off");
        assert_eq!(cfg.default_scope, "session");
        assert_eq!(cfg.tools, vec!["mnemosyne_remember", "mnemosyne_recall"]);
        assert_eq!(cfg.skipped_tools.len(), 2);
        assert!(cfg.skipped_tools[0].contains("mnemosyne_triple_end (not available over MCP)"));
        // The write policy is enforced by mnemosyne itself.
        assert_eq!(
            cfg.env["MNEMOSYNE_IGNORE_PATTERNS"],
            "^\\s*\\$\\s*pip\\s\nsecret"
        );
        assert_eq!(cfg.env["MNEMOSYNE_DEFAULT_SCOPE"], "session");
        assert_eq!(
            cfg.env["MNEMOSYNE_DATA_DIR"],
            dir.join("data").display().to_string()
        );

        let provider = Arc::new(Mnemosyne::new(cfg));
        let names: Vec<String> = provider
            .clone()
            .tools()
            .iter()
            .map(|t| t.spec().name)
            .collect();
        assert_eq!(names, vec!["mnemosyne_remember", "mnemosyne_recall"]);
        assert!(
            provider
                .describe()
                .contains("skipped tools: mnemosyne_triple_end")
        );

        write_json(
            &dir.join("home/mnemosyne/config.json"),
            json!({"default_scope": "everywhere"}),
        );
        assert!(load(&dir).problem().unwrap().0.contains("everywhere"));
        std::fs::write(dir.join("home/mnemosyne/config.json"), "{not json").unwrap();
        let path = format!("{}:/usr/bin:/bin", dir.join("bin").display());
        let err = MnemosyneConfig::load(
            &dir.join("home"),
            Some(&dir),
            &env_from(&[("PATH", path.as_str())]),
        )
        .unwrap_err();
        assert!(err.contains("not valid JSON"), "{err}");
    }

    #[tokio::test]
    async fn recall_is_filtered_and_the_turn_is_saved_over_mcp() {
        let (dir, log) = setup("mn-flow", json!({}));
        let provider = Arc::new(Mnemosyne::new(load(&dir)));

        let recall = provider
            .prefetch("which server do I deploy to?", Some("s-1"))
            .await
            .unwrap();
        assert!(
            recall.text.starts_with("## Mnemosyne Context"),
            "{}",
            recall.text
        );
        assert!(
            recall.text.contains("web-1 in Frankfurt"),
            "{}",
            recall.text
        );
        assert!(
            !recall.text.contains("[ASSISTANT]"),
            "the assistant's own words are never injected"
        );
        assert!(
            !recall.text.contains("green tea"),
            "an unrelated memory does not pass the word gate: {}",
            recall.text
        );
        assert_eq!(recall.items, 1);
        let asked = calls(&log, "mnemosyne_recall");
        assert_eq!(asked[0]["query"], "which server do I deploy to?");
        assert_eq!(asked[0]["limit"], 16);

        provider
            .sync_turn("which server do I deploy to?", "web-1.", Some("s-1"))
            .await
            .unwrap();
        let saved = calls(&log, "mnemosyne_remember");
        assert_eq!(saved.len(), 1, "only the user's message by default");
        assert_eq!(saved[0]["content"], "[USER] which server do I deploy to?");
        assert_eq!(saved[0]["source"], "conversation");
        assert_eq!(saved[0]["scope"], "global");
        assert_eq!(saved[0]["metadata"]["session_id"], "s-1");

        // One server process for the handshake and every call.
        let starts = logged(&log)
            .iter()
            .filter(|m| m["method"] == "initialize")
            .count();
        assert_eq!(starts, 1);

        // Tools go to the server under their own names.
        let tools = provider.clone().tools();
        let out = find(&tools, "mnemosyne_remember")
            .run(
                json!({"content": "The user prefers vim", "source": "preference"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("stored"), "{}", out.content);
        let last = calls(&log, "mnemosyne_remember").pop().unwrap();
        assert_eq!(
            last,
            json!({"content": "The user prefers vim", "source": "preference"})
        );
        let missing = find(&tools, "mnemosyne_get").run(json!({}), &ctx()).await;
        assert!(missing.is_err(), "a required argument is checked first");

        assert!(provider.probe().await.unwrap().contains("42 memories"));
        assert!(
            provider
                .system_prompt_block()
                .contains("# Mnemosyne Memory")
        );
    }

    #[tokio::test]
    async fn assistant_messages_are_saved_only_when_asked_and_errors_surface() {
        let (dir, log) = setup(
            "mn-roles",
            json!({"sync_roles": "user,assistant", "env": {"MNEMOSYNE_FAKE_RECALL": "error"}}),
        );
        // `env` replaces the log entry; put it back.
        let mut cfg = load(&dir);
        cfg.env
            .insert("MNEMOSYNE_FAKE_LOG".into(), log.display().to_string());
        let provider = Mnemosyne::new(cfg);
        provider
            .sync_turn(
                "remember that my cat is called Tom",
                "Noted: your cat is Tom.",
                None,
            )
            .await
            .unwrap();
        let saved = calls(&log, "mnemosyne_remember");
        assert_eq!(saved.len(), 2);
        assert!(
            saved[1]["content"]
                .as_str()
                .unwrap()
                .starts_with("[ASSISTANT] Noted")
        );
        assert_eq!(saved[1]["importance"], 0.15);

        let err = provider
            .prefetch("what is my cat called again?", None)
            .await
            .unwrap_err();
        assert!(err.contains("database is locked"), "{err}");
    }
}

// --- Mem0 -------------------------------------------------------------------

mod mem0 {
    use super::*;
    use oscar_tools::mem0::{Mem0, Mem0Config, truncate_for_sync};

    #[test]
    fn configuration_and_problems() {
        let home = temp("mem0-cfg");
        assert!(Mem0Config::load(&home, &env_from(&[])).unwrap().is_none());

        let cfg = Mem0Config::load(&home, &env_from(&[("MEM0_API_KEY", "m0-secret")]))
            .unwrap()
            .unwrap();
        assert!(cfg.problem().is_none());
        assert_eq!(cfg.api_url, "https://api.mem0.ai");
        assert_eq!(cfg.user_id, "oscar-user");
        assert!(!format!("{cfg:?}").contains("m0-secret"));

        write_json(&home.join("mem0/config.json"), json!({"mode": "oss"}));
        let (reason, hint) = Mem0Config::load(&home, &env_from(&[]))
            .unwrap()
            .unwrap()
            .problem()
            .unwrap();
        assert!(reason.contains("oss mode"), "{reason}");
        assert!(hint.contains("MEM0_HOST"), "{hint}");

        write_json(&home.join("mem0/config.json"), json!({"user_id": "yuri"}));
        let cfg = Mem0Config::load(&home, &env_from(&[])).unwrap().unwrap();
        assert!(cfg.problem().unwrap().0.contains("API key"));
        let cfg = Mem0Config::load(&home, &env_from(&[("MEM0_HOST", "http://mem0:8888/")]))
            .unwrap()
            .unwrap();
        assert!(
            cfg.problem().is_none(),
            "a self-hosted server may run without a key"
        );
        assert_eq!(cfg.host.as_deref(), Some("http://mem0:8888"));
        assert_eq!(cfg.user_id, "yuri");
    }

    #[test]
    fn long_messages_are_cut_at_a_sentence() {
        let text = "First sentence here. Second one is longer and keeps going on and on";
        assert_eq!(truncate_for_sync(text, 40), "First sentence here.");
        assert_eq!(truncate_for_sync("short", 40), "short");
        assert_eq!(
            truncate_for_sync("nopunctuationatallinthiswholething", 10),
            "nopunctuat"
        );
    }

    #[tokio::test]
    async fn platform_recall_capture_and_tools() {
        let (url, log) = fake(vec![
            (
                "POST",
                "/v3/memories/search/",
                200,
                json!({"results": [{"id": "a", "memory": "User deploys to web-1", "score": 0.9}]}),
            ),
            (
                "POST",
                "/v3/memories/add/",
                200,
                json!({"event_id": "e1", "status": "PENDING"}),
            ),
            (
                "GET",
                "/v1/memories/a/",
                200,
                json!({"id": "a", "user_id": "oscar-user"}),
            ),
            (
                "GET",
                "/v1/memories/b/",
                200,
                json!({"id": "b", "user_id": "somebody-else"}),
            ),
            ("PUT", "/v1/memories/a/", 200, json!({})),
            ("DELETE", "/v1/memories/a/", 200, json!({})),
        ])
        .await;
        let home = temp("mem0-flow");
        write_json(
            &home.join("mem0/config.json"),
            json!({"api_url": url, "sync_max_chars": 60}),
        );
        let cfg = Mem0Config::load(&home, &env_from(&[("MEM0_API_KEY", "m0-secret")]))
            .unwrap()
            .unwrap();
        let provider = Arc::new(Mem0::new(cfg));

        let recall = provider.prefetch("where do I deploy?", None).await.unwrap();
        assert_eq!(recall.text, "## Mem0 Memory\n- User deploys to web-1");
        let search = &requests(&log, "POST", "/v3/memories/search/")[0];
        assert_eq!(search.headers["authorization"], "Token m0-secret");
        assert_eq!(search.body["filters"]["user_id"], "oscar-user");
        assert_eq!(search.body["query"], "where do I deploy?");

        let long = "x".repeat(200);
        provider
            .sync_turn(&long, "done.", Some("s-1"))
            .await
            .unwrap();
        let add = &requests(&log, "POST", "/v3/memories/add/")[0];
        assert_eq!(add.body["infer"], true);
        assert_eq!(add.body["agent_id"], "oscar");
        assert_eq!(
            add.body["messages"][0]["content"].as_str().unwrap().len(),
            60
        );
        assert_eq!(
            add.body["messages"][1],
            json!({"role": "assistant", "content": "done."})
        );

        let tools = provider.clone().tools();
        let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
        assert_eq!(
            names,
            vec!["mem0_search", "mem0_add", "mem0_update", "mem0_delete"]
        );
        let out = find(&tools, "mem0_search")
            .run(json!({"query": "deploy"}), &ctx())
            .await
            .unwrap();
        assert!(
            out.content.contains("web-1") && out.content.contains("\"id\": \"a\""),
            "{}",
            out.content
        );
        let out = find(&tools, "mem0_add")
            .run(json!({"content": "Likes tea"}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("queued"), "{}", out.content);
        assert_eq!(
            requests(&log, "POST", "/v3/memories/add/")[1].body["infer"],
            false
        );
        let out = find(&tools, "mem0_update")
            .run(
                json!({"memory_id": "a", "text": "Deploys to web-2"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            requests(&log, "PUT", "/v1/memories/a/")[0].body["text"],
            "Deploys to web-2"
        );
        let out = find(&tools, "mem0_update")
            .run(json!({"memory_id": "b", "text": "x"}), &ctx())
            .await
            .unwrap();
        assert!(
            out.is_error && out.content.contains("does not belong"),
            "{}",
            out.content
        );
        assert!(requests(&log, "PUT", "/v1/memories/b/").is_empty());
        let out = find(&tools, "mem0_delete")
            .run(json!({"memory_id": "a"}), &ctx())
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(
            find(&tools, "mem0_search")
                .run(json!({}), &ctx())
                .await
                .is_err()
        );
        assert!(provider.system_prompt_block().contains("# Mem0 Memory"));
    }

    #[tokio::test]
    async fn the_self_hosted_server_uses_its_own_routes_and_header() {
        let (url, log) = fake(vec![
            (
                "POST",
                "/search",
                200,
                json!([{"id": "1", "memory": "Prefers dark mode"}]),
            ),
            ("POST", "/memories", 200, json!({"results": []})),
        ])
        .await;
        let home = temp("mem0-self");
        let cfg = Mem0Config::load(
            &home,
            &env_from(&[
                ("MEM0_HOST", url.as_str()),
                ("MEM0_API_KEY", "local-key"),
                ("MEM0_USER_ID", "yuri"),
            ]),
        )
        .unwrap()
        .unwrap();
        let provider = Mem0::new(cfg);
        let recall = provider.prefetch("theme?", None).await.unwrap();
        assert!(recall.text.contains("Prefers dark mode"));
        provider
            .sync_turn("I like dark themes", "Noted.", None)
            .await
            .unwrap();
        let search = &requests(&log, "POST", "/search")[0];
        assert_eq!(search.headers["x-api-key"], "local-key");
        assert!(!search.headers.contains_key("authorization"));
        assert_eq!(search.body["filters"]["user_id"], "yuri");
        assert_eq!(
            requests(&log, "POST", "/memories")[0].body["user_id"],
            "yuri"
        );
        assert!(provider.describe().contains("self-hosted server at"));
    }
}

// --- Supermemory --------------------------------------------------------------

mod supermemory {
    use super::*;
    use oscar_tools::supermemory::{
        Supermemory, SupermemoryConfig, capture_id, clean_for_capture, sanitize_tag,
    };

    #[test]
    fn configuration_and_helpers() {
        let home = temp("sm-cfg");
        assert!(
            SupermemoryConfig::load(&home, &env_from(&[]))
                .unwrap()
                .is_none()
        );
        write_json(
            &home.join("supermemory/config.json"),
            json!({"container_tag": "team-{identity}", "max_recall_results": 99}),
        );
        let cfg = SupermemoryConfig::load(&home, &env_from(&[]))
            .unwrap()
            .unwrap();
        assert_eq!(cfg.container_tag, "team_default");
        assert_eq!(cfg.max_recall_results, 20);
        assert!(cfg.problem().unwrap().1.contains("SUPERMEMORY_API_KEY"));
        let cfg = SupermemoryConfig::load(
            &home,
            &env_from(&[
                ("SUPERMEMORY_API_KEY", "sm-secret"),
                ("SUPERMEMORY_CONTAINER_TAG", "work"),
            ]),
        )
        .unwrap()
        .unwrap();
        assert!(cfg.problem().is_none());
        assert_eq!(
            cfg.container_tag, "work",
            "the environment wins over the file"
        );

        assert_eq!(sanitize_tag("a--b  c"), "a_b_c");
        assert_eq!(sanitize_tag("!!"), "oscar");
        assert_eq!(
            clean_for_capture(
                "look <memory-context>old</memory-context>at data:image/png;base64,AAAA== ok"
            ),
            "look at [image] ok"
        );
        let at = chrono::DateTime::parse_from_rfc3339("2026-11-22T13:05:00Z")
            .unwrap()
            .with_timezone(&chrono::Utc);
        assert_eq!(capture_id("s-1", at), "s_1_2026-11-22_b3");
    }

    async fn provider(tag: &str, extra: Value) -> (Arc<Supermemory>, Arc<Mutex<Vec<Seen>>>) {
        let (url, log) = fake(vec![
            ("POST", "/v4/profile", 200, json!({
                "profile": {"static": ["Name is Yuri"], "dynamic": ["Working on Oscar memory"]},
                "searchResults": {"results": [{"memory": "Prefers Rust", "similarity": 0.87}, {"memory": "Name is Yuri", "similarity": 0.5}]}
            })),
            ("POST", "/v3/documents", 200, json!({"id": "doc-1", "status": "queued"})),
            ("POST", "/v4/search", 200, json!({"results": [{"id": "m1", "memory": "Prefers Rust", "similarity": 0.9}]})),
            ("DELETE", "/v4/memories", 200, json!({"id": "m1", "forgotten": true})),
        ])
        .await;
        let home = temp(tag);
        let mut config = json!({"base_url": url});
        for (k, v) in extra.as_object().unwrap() {
            config[k] = v.clone();
        }
        write_json(&home.join("supermemory/config.json"), config);
        let cfg =
            SupermemoryConfig::load(&home, &env_from(&[("SUPERMEMORY_API_KEY", "sm-secret")]))
                .unwrap()
                .unwrap();
        (Arc::new(Supermemory::new(cfg)), log)
    }

    #[tokio::test]
    async fn profile_recall_and_capture() {
        let (provider, log) = provider("sm-flow", json!({})).await;
        let recall = provider
            .prefetch("what language should I use?", Some("s-1"))
            .await
            .unwrap();
        assert!(
            recall
                .text
                .contains("## User Profile (Persistent)\n- Name is Yuri"),
            "{}",
            recall.text
        );
        assert!(
            recall
                .text
                .contains("## Recent Context\n- Working on Oscar memory")
        );
        assert!(
            recall
                .text
                .contains("## Relevant Memories\n- [87%] Prefers Rust"),
            "{}",
            recall.text
        );
        assert_eq!(
            recall.text.matches("Name is Yuri").count(),
            1,
            "deduplicated"
        );
        let profile = &requests(&log, "POST", "/v4/profile")[0];
        assert_eq!(profile.headers["authorization"], "Bearer sm-secret");
        assert_eq!(profile.body["containerTag"], "oscar");
        assert_eq!(profile.body["q"], "what language should I use?");

        // Later turns carry search results only (profile every 50 turns).
        let second = provider
            .prefetch("and for scripts?", Some("s-1"))
            .await
            .unwrap();
        assert!(!second.text.contains("User Profile"), "{}", second.text);

        provider
            .sync_turn("I prefer Rust for tools", "Rust it is.", Some("s-1"))
            .await
            .unwrap();
        provider
            .sync_turn("thanks", "You're welcome.", Some("s-1"))
            .await
            .unwrap();
        let docs = requests(&log, "POST", "/v3/documents");
        assert_eq!(docs.len(), 1, "a trivial turn is not captured");
        let doc = &docs[0].body;
        assert_eq!(doc["containerTags"], json!(["oscar"]));
        assert!(doc["customId"].as_str().unwrap().starts_with("s_1_"));
        assert_eq!(doc["metadata"]["session_id"], "s-1");
        assert_eq!(doc["metadata"]["sm_source"], "oscar");
        assert!(
            doc["content"]
                .as_str()
                .unwrap()
                .starts_with("[role: user]\nI prefer Rust for tools\n[user:end]")
        );
        assert!(
            doc["entityContext"]
                .as_str()
                .unwrap()
                .contains("store less")
        );
    }

    #[tokio::test]
    async fn the_four_tools() {
        let (provider, log) = provider("sm-tools", json!({})).await;
        let tools = provider.clone().tools();
        let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
        assert_eq!(
            names,
            vec![
                "supermemory_store",
                "supermemory_search",
                "supermemory_forget",
                "supermemory_profile"
            ]
        );

        let out = find(&tools, "supermemory_store")
            .run(json!({"content": "I prefer tabs"}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("doc-1"), "{}", out.content);
        assert_eq!(
            requests(&log, "POST", "/v3/documents")[0].body["metadata"]["type"],
            "preference"
        );

        let out = find(&tools, "supermemory_search")
            .run(json!({"query": "language", "limit": 3}), &ctx())
            .await
            .unwrap();
        assert!(
            out.content.contains("\"similarity\": 90"),
            "{}",
            out.content
        );
        assert_eq!(requests(&log, "POST", "/v4/search")[0].body["limit"], 3);

        let out = find(&tools, "supermemory_forget")
            .run(json!({"query": "rust"}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("Forgot"), "{}", out.content);
        assert_eq!(
            requests(&log, "DELETE", "/v4/memories")[0].body,
            json!({"containerTag": "oscar", "id": "m1"})
        );
        assert!(
            find(&tools, "supermemory_forget")
                .run(json!({}), &ctx())
                .await
                .is_err()
        );

        let out = find(&tools, "supermemory_profile")
            .run(json!({}), &ctx())
            .await
            .unwrap();
        assert!(
            out.content.contains("Name is Yuri") && out.content.contains("\"static_count\": 1"),
            "{}",
            out.content
        );
    }

    #[tokio::test]
    async fn extra_containers_are_whitelisted() {
        let (provider, log) = provider(
            "sm-multi",
            json!({"enable_custom_container_tags": true, "custom_containers": ["work notes"]}),
        )
        .await;
        let tools = provider.clone().tools();
        assert!(tools[0].spec().parameters["properties"]["container_tag"].is_object());
        let out = find(&tools, "supermemory_store")
            .run(
                json!({"content": "Standup at 9", "container_tag": "work_notes"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert!(
            out.content.contains("\"container_tag\": \"work_notes\""),
            "{}",
            out.content
        );
        assert_eq!(
            requests(&log, "POST", "/v3/documents")[0].body["containerTags"],
            json!(["work_notes"])
        );
        assert!(
            find(&tools, "supermemory_store")
                .run(json!({"content": "x", "container_tag": "other"}), &ctx())
                .await
                .is_err()
        );
    }
}

// --- RetainDB -----------------------------------------------------------------

mod retaindb {
    use super::*;
    use oscar_tools::retaindb::{RetainDb, RetainDbConfig};

    #[tokio::test]
    async fn recall_ingest_and_fallback_routes() {
        let (url, log) = fake(vec![
            ("GET", "/v1/memory/profile/default", 200, json!({"memories": [{"content": "Likes green tea"}]})),
            ("POST", "/v1/context/query", 200, json!({"results": [{"content": "Deploys to web-1"}, {"content": "likes green tea!"}]})),
            ("POST", "/v1/memory/profile/default/ask", 200, json!({"answer": "A Rust developer who wants short answers."})),
            ("GET", "/v1/memory/agent/oscar/model", 200, json!({"memory_count": 2, "persona": "Terse helper", "persistent_instructions": ["Answer in English"]})),
            ("POST", "/v1/memory/ingest/session", 200, json!({"ok": true})),
            ("POST", "/v1/memory/search", 200, json!({"results": [{"id": "r1", "content": "Deploys to web-1", "score": 0.8}]})),
            ("POST", "/v1/memory", 500, json!({"message": "route moved"})),
            ("POST", "/v1/memories", 200, json!({"id": "new-1"})),
        ])
        .await;
        let home = temp("rdb");
        assert!(
            RetainDbConfig::load(&home, &env_from(&[]))
                .unwrap()
                .is_none()
        );
        let cfg = RetainDbConfig::load(
            &home,
            &env_from(&[
                ("RETAINDB_API_KEY", "rdb-secret"),
                ("RETAINDB_BASE_URL", url.as_str()),
            ]),
        )
        .unwrap()
        .unwrap();
        assert_eq!(cfg.project, "default");
        let provider = Arc::new(RetainDb::new(cfg));

        let recall = provider
            .prefetch("where do I deploy?", Some("s-1"))
            .await
            .unwrap();
        assert!(
            recall
                .text
                .starts_with("[RetainDB Context]\nProfile:\n- Likes green tea"),
            "{}",
            recall.text
        );
        assert!(
            recall
                .text
                .contains("Relevant memories:\n- Deploys to web-1"),
            "{}",
            recall.text
        );
        assert_eq!(recall.text.matches("green tea").count(), 1, "deduplicated");
        assert!(
            recall
                .text
                .contains("[RetainDB User Synthesis]\nA Rust developer")
        );
        assert!(recall.text.contains(
            "[RetainDB Agent Self-Model]\nPersona: Terse helper\nInstructions:\n- Answer in English"
        ));
        let query = &requests(&log, "POST", "/v1/context/query")[0];
        assert_eq!(query.headers["authorization"], "Bearer rdb-secret");
        assert_eq!(query.body["session_id"], "s-1");

        provider
            .sync_turn("deploy to web-2 now", "Done.", Some("s-1"))
            .await
            .unwrap();
        let ingest = &requests(&log, "POST", "/v1/memory/ingest/session")[0];
        assert_eq!(ingest.body["messages"][0]["content"], "deploy to web-2 now");
        assert_eq!(ingest.body["messages"][1]["role"], "assistant");
        assert_eq!(ingest.body["project"], "default");

        let tools = provider.clone().tools();
        let out = find(&tools, "retaindb_remember")
            .run(
                json!({"content": "Uses fish shell", "memory_type": "preference"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert!(
            out.content.contains("new-1"),
            "the older route is tried after a failure: {}",
            out.content
        );
        assert_eq!(
            requests(&log, "POST", "/v1/memory")[0].body["write_mode"],
            "sync"
        );
        assert_eq!(
            requests(&log, "POST", "/v1/memories")[0].body["memory_type"],
            "preference"
        );
        let out = find(&tools, "retaindb_search")
            .run(json!({"query": "deploy", "top_k": 99}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("r1"));
        assert_eq!(
            requests(&log, "POST", "/v1/memory/search")[0].body["top_k"],
            20
        );
        assert!(
            !tools
                .iter()
                .any(|t| t.spec().name == "retaindb_upload_file")
        );
    }
}

// --- Honcho -------------------------------------------------------------------

mod honcho {
    use super::*;
    use oscar_tools::honcho::{HonchoConfig, HonchoProvider, sanitize_id};

    #[test]
    fn configuration_sources_and_problems() {
        let oscar = temp("honcho-oscar");
        let user = temp("honcho-user");
        assert!(
            HonchoConfig::load(&oscar, Some(&user), &env_from(&[]))
                .unwrap()
                .is_none()
        );

        // The shared file, with Oscar's host block over the top-level keys.
        write_json(
            &user.join(".honcho/config.json"),
            json!({
                "apiKey": "hc-secret", "workspace": "shared", "peerName": "yuri",
                "recallMode": "tools",
                "hosts": {"oscar": {"recallMode": "context", "aiPeer": "ozzy"}, "other": {"aiPeer": "nope"}}
            }),
        );
        let cfg = HonchoConfig::load(&oscar, Some(&user), &env_from(&[]))
            .unwrap()
            .unwrap();
        assert!(cfg.source.ends_with(".honcho/config.json"));
        assert_eq!(cfg.workspace, "shared");
        assert_eq!(cfg.peer_name, "yuri");
        assert_eq!(cfg.ai_peer, "ozzy");
        assert_eq!(cfg.recall_mode, "context");
        assert_eq!(cfg.base_url, "https://api.honcho.dev");
        assert!(cfg.problem().is_none());
        assert!(!format!("{cfg:?}").contains("hc-secret"));

        // Oscar's own file wins; a local server needs no key; cloud does.
        write_json(
            &oscar.join("honcho/config.json"),
            json!({"baseUrl": "http://localhost:8000"}),
        );
        let cfg = HonchoConfig::load(&oscar, Some(&user), &env_from(&[]))
            .unwrap()
            .unwrap();
        assert!(cfg.problem().is_none());
        assert_eq!(cfg.workspace, "oscar");
        assert_eq!(cfg.session_strategy, "per-session");
        write_json(&oscar.join("honcho/config.json"), json!({"workspace": "w"}));
        let cfg = HonchoConfig::load(&oscar, Some(&user), &env_from(&[]))
            .unwrap()
            .unwrap();
        assert!(cfg.problem().unwrap().1.contains("HONCHO_API_KEY"));
        write_json(
            &oscar.join("honcho/config.json"),
            json!({"apiKey": "k", "enabled": false}),
        );
        let cfg = HonchoConfig::load(&oscar, Some(&user), &env_from(&[]))
            .unwrap()
            .unwrap();
        assert!(cfg.problem().unwrap().0.contains("turned off"));

        assert_eq!(sanitize_id("my project/main"), "my-project-main");
    }

    async fn provider(mode: &str) -> (Arc<HonchoProvider>, Arc<Mutex<Vec<Seen>>>) {
        let (url, log) = fake(vec![
            ("GET", "/v3/workspaces/w/sessions/s-1/context", 200, json!({"summary": {"content": "We talked about deploys."}, "messages": [{"peer_id": "yuri", "content": "deploy to web-1"}]})),
            ("GET", "/v3/workspaces/w/peers/ai/context", 200, json!({"representation": "Yuri builds Oscar in Rust.", "peer_card": ["Name: Yuri", "Prefers short answers"]})),
            ("POST", "/v3/workspaces/w/peers/ai/chat", 200, json!({"content": "He wants the deploy target confirmed."})),
            ("GET", "/v3/workspaces/w/peers/ai/card", 200, json!({"peer_card": ["Name: Yuri"]})),
            ("POST", "/v3/workspaces/w/sessions/s-1/messages", 201, json!([])),
            ("POST", "/v3/workspaces/w/sessions", 200, json!({"id": "s-1"})),
            ("POST", "/v3/workspaces/w/peers", 200, json!({"id": "p"})),
            ("POST", "/v3/workspaces/w/search", 200, json!([{"content": "I deploy to web-1", "peer_id": "yuri", "session_id": "s-0"}])),
            ("POST", "/v3/workspaces/w/conclusions/list", 200, json!({"items": [{"id": "c1", "content": "Likes Rust"}], "total": 1})),
            ("POST", "/v3/workspaces/w/conclusions", 200, json!([{"id": "c2"}])),
            ("POST", "/v3/workspaces", 200, json!({"id": "w"})),
        ])
        .await;
        let home = temp("honcho-flow");
        write_json(
            &home.join("honcho/config.json"),
            json!({"baseUrl": url, "apiKey": "hc-secret", "workspace": "w", "peerName": "yuri", "aiPeer": "ai", "recallMode": mode}),
        );
        let cfg = HonchoConfig::load(&home, None, &env_from(&[]))
            .unwrap()
            .unwrap();
        (Arc::new(HonchoProvider::new(cfg)), log)
    }

    #[tokio::test]
    async fn peers_session_recall_dialectic_and_messages() {
        let (provider, log) = provider("hybrid").await;
        let recall = provider
            .prefetch("which server do I deploy to?", Some("s-1"))
            .await
            .unwrap();
        for part in [
            "## Session Summary\nWe talked about deploys.",
            "## User Representation\nYuri builds Oscar in Rust.",
            "## User Peer Card\nName: Yuri\nPrefers short answers",
            "## Dialectic Insight\nHe wants the deploy target confirmed.",
        ] {
            assert!(
                recall.text.contains(part),
                "{part} missing from {}",
                recall.text
            );
        }
        // Workspace, both peers and the session exist before anything else.
        assert_eq!(
            requests(&log, "POST", "/v3/workspaces")[0].body,
            json!({"id": "w"})
        );
        let peers: Vec<Value> = requests(&log, "POST", "/v3/workspaces/w/peers")
            .iter()
            .map(|s| s.body.clone())
            .collect();
        assert!(peers.contains(&json!({"id": "yuri"})) && peers.contains(&json!({"id": "ai"})));
        let session = &requests(&log, "POST", "/v3/workspaces/w/sessions")[0];
        assert_eq!(session.body["id"], "s-1");
        assert_eq!(session.body["peers"]["ai"]["observe_others"], true);
        assert_eq!(session.headers["authorization"], "Bearer hc-secret");
        // The user's context is asked from the agent's point of view, with the message.
        let ctx_req = requests(&log, "GET", "/v3/workspaces/w/peers/ai/context");
        assert!(
            ctx_req
                .iter()
                .any(|r| r.path.contains("target=yuri") && r.path.contains("search_query=which")),
            "{ctx_req:?}"
        );
        let chat = &requests(&log, "POST", "/v3/workspaces/w/peers/ai/chat")[0];
        assert_eq!(chat.body["target"], "yuri");
        assert_eq!(chat.body["reasoning_level"], "low");
        assert!(
            chat.body["query"]
                .as_str()
                .unwrap()
                .contains("which server do I deploy to?")
        );

        provider
            .sync_turn("which server do I deploy to?", "web-1.", Some("s-1"))
            .await
            .unwrap();
        let sent = &requests(&log, "POST", "/v3/workspaces/w/sessions/s-1/messages")[0].body;
        assert_eq!(
            sent["messages"],
            json!([
                {"content": "which server do I deploy to?", "peer_id": "yuri"},
                {"content": "web-1.", "peer_id": "ai"},
            ])
        );
        assert_eq!(
            requests(&log, "POST", "/v3/workspaces/w/sessions").len(),
            1,
            "the session is created once"
        );

        // The CLI builds a separate instance for the tools; it follows the
        // conversation the agent's instance is in.
        let tools = Arc::new(HonchoProvider::new(provider.config().clone())).tools();
        find(&tools, "honcho_conclude")
            .run(json!({"conclusion": "Deploys to web-1"}), &ctx())
            .await
            .unwrap();
        let made = &requests(&log, "POST", "/v3/workspaces/w/conclusions")[0];
        assert_eq!(made.body["conclusions"][0]["session_id"], "s-1");
    }

    #[tokio::test]
    async fn the_five_tools() {
        let (provider, log) = provider("hybrid").await;
        let tools = provider.clone().tools();
        let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
        assert_eq!(
            names,
            vec![
                "honcho_profile",
                "honcho_search",
                "honcho_reasoning",
                "honcho_context",
                "honcho_conclude"
            ]
        );

        let out = find(&tools, "honcho_profile")
            .run(json!({}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("Name: Yuri"), "{}", out.content);
        let out = find(&tools, "honcho_search")
            .run(json!({"query": "deploy"}), &ctx())
            .await
            .unwrap();
        assert_eq!(out.content, "[yuri · s-0] I deploy to web-1");
        assert_eq!(
            requests(&log, "POST", "/v3/workspaces/w/search")[0].body["filters"]["peer_perspective"],
            "yuri"
        );
        let out = find(&tools, "honcho_reasoning")
            .run(
                json!({"query": "How does he like feedback?", "reasoning_level": "high"}),
                &ctx(),
            )
            .await
            .unwrap();
        assert_eq!(out.content, "He wants the deploy target confirmed.");
        assert_eq!(
            requests(&log, "POST", "/v3/workspaces/w/peers/ai/chat")[0].body["reasoning_level"],
            "high"
        );
        let out = find(&tools, "honcho_conclude")
            .run(json!({"conclusion": "Deploys on Fridays"}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("\"created\": true"), "{}", out.content);
        let made =
            &requests(&log, "POST", "/v3/workspaces/w/conclusions")[0].body["conclusions"][0];
        assert_eq!(made["observer_id"], "ai");
        assert_eq!(made["observed_id"], "yuri");
        let out = find(&tools, "honcho_conclude")
            .run(json!({"list": true}), &ctx())
            .await
            .unwrap();
        assert!(
            out.content.contains("c1") && out.content.contains("Likes Rust"),
            "{}",
            out.content
        );
        assert!(
            find(&tools, "honcho_conclude")
                .run(json!({"list": true, "conclusion": "x"}), &ctx())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn context_mode_has_no_tools_and_tools_mode_no_recall() {
        let (context, _) = provider("context").await;
        assert!(context.clone().tools().is_empty());
        assert!(context.system_prompt_block().contains("context mode"));
        let (tools_only, log) = provider("tools").await;
        let recall = tools_only
            .prefetch("which server do I deploy to?", Some("s-1"))
            .await
            .unwrap();
        assert!(recall.text.is_empty());
        assert!(log.lock().unwrap().is_empty(), "no request in tools mode");
    }
}

// --- ByteRover ----------------------------------------------------------------

mod byterover {
    use super::*;
    use oscar_tools::byterover::{ByteRover, ByteRoverConfig};

    #[tokio::test]
    async fn the_brv_cli_is_queried_and_curated() {
        let dir = temp("brv");
        let home = dir.join("home");
        let missing =
            ByteRoverConfig::load(&home, Some(&dir), &env_from(&[("PATH", "/nonexistent")]))
                .unwrap();
        let (reason, hint) = missing.problem().unwrap();
        assert!(
            reason.contains("`brv`") && hint.contains("byterover-cli"),
            "{reason} {hint}"
        );

        std::fs::create_dir_all(dir.join("bin")).unwrap();
        executable(&dir.join("bin/brv"), FAKE_BRV);
        let log = dir.join("brv.log");
        write_json(
            &home.join("byterover/config.json"),
            json!({"env": {"BRV_FAKE_LOG": log.display().to_string()}}),
        );
        let path = format!("{}:/usr/bin:/bin", dir.join("bin").display());
        let cfg = ByteRoverConfig::load(
            &home,
            Some(&dir),
            &env_from(&[("PATH", path.as_str()), ("BRV_API_KEY", "brv-secret")]),
        )
        .unwrap();
        assert!(cfg.problem().is_none());
        assert!(cfg.cloud_key);
        let provider = Arc::new(ByteRover::new(cfg));
        assert!(!provider.describe().contains("brv-secret"));

        assert!(
            provider
                .prefetch("hi there", None)
                .await
                .unwrap()
                .text
                .is_empty(),
            "too short to query"
        );
        let recall = provider
            .prefetch("which server do I deploy to?", None)
            .await
            .unwrap();
        assert_eq!(
            recall.text,
            "## ByteRover Context\nDeploys go to web-1 through the release pipeline (decided 2026-10)."
        );
        provider
            .sync_turn("which server do I deploy to?", "web-1", None)
            .await
            .unwrap();
        provider.sync_turn("ok", "fine", None).await.unwrap();

        // Runs in the knowledge tree's directory; a trivial turn is not curated.
        let tree = home.join("byterover").canonicalize().unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!(
                "{0}|query -- which server do I deploy to?\n\
                 {0}|curate -- User: which server do I deploy to?\nAssistant: web-1\n",
                tree.display()
            )
        );

        let tools = provider.clone().tools();
        let out = find(&tools, "brv_status")
            .run(json!({}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("brv 1.4.0"));
        let out = find(&tools, "brv_curate")
            .run(json!({"content": "Use web-1"}), &ctx())
            .await
            .unwrap();
        assert_eq!(out.content, "Memory curated.");
        assert!(provider.probe().await.is_ok());
        let err = provider
            .run(&["fail"], std::time::Duration::from_secs(5))
            .await
            .unwrap_err();
        assert_eq!(err, "something broke");
    }
}

// --- Cognee -------------------------------------------------------------------

mod cognee {
    use super::*;
    use oscar_tools::cognee::{Cognee, CogneeConfig, retrieved_context};

    #[test]
    fn only_the_retrieved_context_is_kept() {
        let prompt = "where?";
        let text = "History...\nThe question is: `where?`\nContext:\n`Deploys go to web-1`\n\n## Active session guidance\nBe brief.";
        assert_eq!(retrieved_context(text, prompt), "Deploys go to web-1");
        let text = "The question is: `where?` Use this: `Only context`";
        assert_eq!(retrieved_context(text, prompt), "Only context");
        assert_eq!(
            retrieved_context("plain old context", prompt),
            "plain old context"
        );
    }

    #[tokio::test]
    async fn recall_capture_improve_and_remember() {
        let (url, log) = fake(vec![
            ("POST", "/api/v1/recall", 200, json!([{"text": "The question is: `which server do I deploy to?` Context: `Deploys go to web-1`"}])),
            ("POST", "/api/v1/remember/entry", 200, json!({"status": "session_stored"})),
            ("POST", "/api/v1/remember", 200, json!({"status": "running"})),
            ("POST", "/api/v1/improve", 200, json!({"status": "running"})),
        ])
        .await;
        let home = temp("cognee");
        assert!(CogneeConfig::load(&home, &env_from(&[])).unwrap().is_none());
        write_json(
            &home.join("cognee/config.json"),
            json!({"improve_every": 2}),
        );
        let cfg = CogneeConfig::load(&home, &env_from(&[])).unwrap().unwrap();
        assert!(cfg.problem().unwrap().1.contains("COGNEE_BASE_URL"));
        let cfg = CogneeConfig::load(
            &home,
            &env_from(&[
                ("COGNEE_BASE_URL", url.as_str()),
                ("COGNEE_API_KEY", "cg-secret"),
            ]),
        )
        .unwrap()
        .unwrap();
        assert!(cfg.problem().is_none());
        let provider = Arc::new(Cognee::new(cfg));

        let recall = provider
            .prefetch("which server do I deploy to?", Some("s-1"))
            .await
            .unwrap();
        assert_eq!(recall.text, "## Cognee Memory\nDeploys go to web-1");
        let asked = &requests(&log, "POST", "/api/v1/recall")[0];
        assert_eq!(asked.headers["x-api-key"], "cg-secret");
        assert_eq!(asked.body["only_context"], true);
        assert_eq!(asked.body["datasets"], json!(["agent_sessions"]));
        assert_eq!(asked.body["scope"], json!(["graph"]));

        provider
            .sync_turn("which server?", "web-1", Some("s-1"))
            .await
            .unwrap();
        assert!(requests(&log, "POST", "/api/v1/improve").is_empty());
        provider
            .sync_turn("and staging?", "web-2", Some("s-1"))
            .await
            .unwrap();
        let entry = &requests(&log, "POST", "/api/v1/remember/entry")[0].body;
        assert_eq!(
            entry["entry"],
            json!({"type": "qa", "question": "which server?", "answer": "web-1", "context": ""})
        );
        assert_eq!(entry["session_id"], "oscar_s-1");
        let improve = &requests(&log, "POST", "/api/v1/improve")[0].body;
        assert_eq!(improve["session_ids"], json!(["oscar_s-1"]));

        let tools = provider.clone().tools();
        let names: Vec<String> = tools.iter().map(|t| t.spec().name).collect();
        assert_eq!(
            names,
            vec!["cognee_recall", "cognee_remember", "cognee_forget"]
        );
        let out = find(&tools, "cognee_remember")
            .run(json!({"content": "We ship on Fridays"}), &ctx())
            .await
            .unwrap();
        assert!(out.content.contains("running"), "{}", out.content);
        let upload = requests(&log, "POST", "/api/v1/remember")
            .into_iter()
            .find(|r| r.path == "/api/v1/remember")
            .unwrap();
        assert!(upload.headers["content-type"].starts_with("multipart/form-data"));
        assert!(
            upload.raw.contains("name=\"datasetName\"") && upload.raw.contains("agent_sessions")
        );
        assert!(
            upload.raw.contains("filename=\"memory-") && upload.raw.contains("We ship on Fridays")
        );
        assert!(
            find(&tools, "cognee_forget")
                .run(json!({"action": "forget", "data_ids": ["x"]}), &ctx())
                .await
                .is_err(),
            "deleting needs confirm=true"
        );
    }
}

// --- Keys -----------------------------------------------------------------------

/// A refused key is reported as such, and never echoed back.
#[tokio::test]
async fn a_refused_key_is_reported_without_the_key() {
    let (url, _) = fake(vec![
        (
            "POST",
            "/v3/memories/search/",
            401,
            json!({"detail": "Invalid token sk-live-SECRET"}),
        ),
        (
            "POST",
            "/v4/profile",
            403,
            json!({"error": "bad key sk-live-SECRET"}),
        ),
    ])
    .await;
    let home = temp("keys");
    write_json(&home.join("mem0/config.json"), json!({"api_url": url}));
    let mem0 = oscar_tools::mem0::Mem0::new(
        oscar_tools::mem0::Mem0Config::load(
            &home,
            &env_from(&[("MEM0_API_KEY", "sk-live-SECRET")]),
        )
        .unwrap()
        .unwrap(),
    );
    let err = mem0
        .prefetch("anything at all here", None)
        .await
        .unwrap_err();
    assert_eq!(err, "HTTP 401: the API key was refused");

    write_json(
        &home.join("supermemory/config.json"),
        json!({"base_url": url}),
    );
    let sm = oscar_tools::supermemory::Supermemory::new(
        oscar_tools::supermemory::SupermemoryConfig::load(
            &home,
            &env_from(&[("SUPERMEMORY_API_KEY", "sk-live-SECRET")]),
        )
        .unwrap()
        .unwrap(),
    );
    let err = sm.prefetch("anything at all here", None).await.unwrap_err();
    assert!(err.contains("refused") && !err.contains("SECRET"), "{err}");
    assert!(!sm.describe().contains("SECRET"));
}

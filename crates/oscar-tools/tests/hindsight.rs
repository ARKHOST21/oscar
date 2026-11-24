//! Hindsight provider: configuration sources, the HTTP calls it makes, and
//! how recall/retain behave, against a local fake server.

use oscar_core::{MemoryProvider, Tool};
use oscar_tools::hindsight::{Hindsight, HindsightConfig, tools};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Clone)]
struct Seen {
    path: String,
    auth: Option<String>,
    body: Value,
}

async fn fake(routes: Vec<(&'static str, u16, Value)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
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
                let path = head
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("")
                    .to_string();
                log.lock().unwrap().push(Seen {
                    path: path.clone(),
                    auth: headers.get("authorization").cloned(),
                    body: serde_json::from_slice(&body).unwrap_or(Value::Null),
                });
                let (status, payload) = routes
                    .iter()
                    .find(|(suffix, _, _)| path.ends_with(suffix))
                    .map(|(_, s, b)| (*s, b.to_string()))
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

/// A folder of its own (pid, a counter and the clock: two tests started in
/// the same instant never share one).
fn temp(tag: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("hindsight-{tag}"))
}

fn no_env(_: &str) -> Option<String> {
    None
}

fn write_config(dir: &Path, value: Value) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("config.json"), value.to_string()).unwrap();
}

#[test]
fn nothing_configured_means_no_provider() {
    let home = temp("none");
    assert!(
        HindsightConfig::load(&home, Some(&home), &no_env)
            .unwrap()
            .is_none()
    );
}

#[test]
fn oscar_home_file_wins_then_the_shared_file_then_env() {
    let oscar = temp("oscar");
    let user = temp("user");
    write_config(
        &user.join(".hindsight"),
        json!({"mode": "local_external", "api_url": "http://shared:1", "bank_id": "shared"}),
    );
    let cfg = HindsightConfig::load(&oscar, Some(&user), &no_env)
        .unwrap()
        .unwrap();
    assert_eq!(cfg.bank_id, "shared");
    assert!(cfg.source.ends_with(".hindsight/config.json"));

    write_config(
        &oscar.join("hindsight"),
        json!({"mode": "local_external", "api_url": "http://mine:2/", "bank_id": "mine",
               "recall_types": "world, experience", "recall_min_scores": {"reranker": 0.1},
               "budget": "high", "memory_mode": "tools"}),
    );
    let cfg = HindsightConfig::load(&oscar, Some(&user), &no_env)
        .unwrap()
        .unwrap();
    assert_eq!(cfg.bank_id, "mine");
    assert_eq!(cfg.api_url, "http://mine:2");
    assert_eq!(cfg.recall_types, vec!["world", "experience"]);
    assert_eq!(cfg.recall_min_scores, vec![("reranker".to_string(), 0.1)]);
    assert_eq!(cfg.budget, "high");
    assert!(cfg.problem().is_none());

    // Env only: the key and URL from credentials.env / the environment.
    let empty = temp("env");
    let env = |name: &str| match name {
        "HINDSIGHT_API_URL" => Some("http://env:3".to_string()),
        "HINDSIGHT_BANK_ID" => Some("from-env".to_string()),
        _ => None,
    };
    let cfg = HindsightConfig::load(&empty, Some(&empty), &env)
        .unwrap()
        .unwrap();
    assert_eq!(
        (cfg.mode.as_str(), cfg.bank_id.as_str()),
        ("local_external", "from-env")
    );
}

#[test]
fn unusable_modes_say_why_and_keys_never_print() {
    let home = temp("modes");
    write_config(&home.join("hindsight"), json!({"mode": "cloud"}));
    let cfg = HindsightConfig::load(&home, None, &no_env)
        .unwrap()
        .unwrap();
    let (reason, hint) = cfg.problem().unwrap();
    assert!(reason.contains("API key") && hint.contains("HINDSIGHT_API_KEY"));

    let with_key = |name: &str| (name == "HINDSIGHT_API_KEY").then(|| "hs-SECRET".to_string());
    let cfg = HindsightConfig::load(&home, None, &with_key)
        .unwrap()
        .unwrap();
    assert!(
        cfg.problem().is_none(),
        "the key may come from credentials.env"
    );
    assert!(!format!("{cfg:?}").contains("SECRET"));

    write_config(&home.join("hindsight"), json!({"mode": "local_embedded"}));
    let cfg = HindsightConfig::load(&home, None, &no_env)
        .unwrap()
        .unwrap();
    assert!(cfg.problem().unwrap().1.contains("local_external"));

    std::fs::write(home.join("hindsight").join("config.json"), "{not json").unwrap();
    assert!(HindsightConfig::load(&home, None, &no_env).is_err());
}

fn provider(base: &str, extra: Value) -> Arc<Hindsight> {
    let home = temp("p");
    let mut cfg = json!({"mode": "local_external", "api_url": base, "bank_id": "test bank", "apiKey": "hs-key"});
    for (k, v) in extra.as_object().unwrap() {
        cfg[k] = v.clone();
    }
    write_config(&home.join("hindsight"), cfg);
    Arc::new(Hindsight::new(
        HindsightConfig::load(&home, None, &no_env)
            .unwrap()
            .unwrap(),
    ))
}

#[tokio::test]
async fn prefetch_recalls_filters_by_score_and_formats() {
    let (base, seen) = fake(vec![(
        "/memories/recall",
        200,
        json!({"results": [
            {"id": "1", "text": "Deploys go through ./ship.sh", "scores": {"reranker": 0.8}},
            {"id": "2", "text": "Off-topic memory", "scores": {"reranker": 0.01}},
            {"id": "3", "text": "Prefers short answers"}
        ]}),
    )])
    .await;
    let hs = provider(
        &base,
        json!({"recall_min_scores": {"reranker": 0.1}, "recall_types": ["world"], "recall_max_input_chars": 10}),
    );
    let recall = hs
        .prefetch("how do I deploy this?", Some("s1"))
        .await
        .unwrap();
    assert_eq!(recall.items, 2);
    assert!(recall.text.starts_with("# Hindsight Memory"));
    assert!(recall.text.contains("- Deploys go through ./ship.sh"));
    assert!(!recall.text.contains("Off-topic"));

    let req = seen.lock().unwrap()[0].clone();
    assert_eq!(req.path, "/v1/default/banks/test%20bank/memories/recall");
    assert_eq!(req.auth.as_deref(), Some("Bearer hs-key"));
    assert_eq!(
        req.body["query"], "how do I d",
        "query capped by recall_max_input_chars"
    );
    assert_eq!(req.body["budget"], "mid");
    assert_eq!(req.body["types"], json!(["world"]));
}

#[tokio::test]
async fn an_unwritten_bank_is_empty_not_an_error() {
    let (base, _) = fake(vec![]).await; // every path 404s
    let hs = provider(&base, json!({}));
    let recall = hs.prefetch("anything at all", None).await.unwrap();
    assert!(recall.text.is_empty());
}

#[tokio::test]
async fn sync_turn_appends_to_the_session_document() {
    let (base, seen) = fake(vec![(
        "/memories",
        200,
        json!({"success": true, "bank_id": "b", "items_count": 1, "async": true}),
    )])
    .await;
    let hs = provider(&base, json!({"retain_tags": ["oscar"]}));
    hs.sync_turn("my server is web-1", "Noted.", Some("s-42"))
        .await
        .unwrap();
    let req = seen.lock().unwrap()[0].clone();
    assert!(req.path.ends_with("/banks/test%20bank/memories"));
    assert_eq!(req.body["async"], true);
    let item = &req.body["items"][0];
    assert_eq!(item["document_id"], "s-42");
    assert_eq!(item["update_mode"], "append");
    assert_eq!(item["tags"], json!(["oscar"]));
    let turn: Value = serde_json::from_str(item["content"].as_str().unwrap()).unwrap();
    assert_eq!(turn[0]["content"], "User: my server is web-1");
    assert_eq!(turn[1]["content"], "Assistant: Noted.");
}

#[tokio::test]
async fn modes_gate_recall_retain_and_tools() {
    let (base, seen) = fake(vec![]).await;
    let tools_only = provider(&base, json!({"memory_mode": "tools"}));
    assert!(
        tools_only
            .prefetch("what is my server?", None)
            .await
            .unwrap()
            .text
            .is_empty()
    );
    assert!(
        seen.lock().unwrap().is_empty(),
        "tools mode never auto-recalls"
    );
    assert_eq!(tools(&tools_only).len(), 3);
    assert!(tools_only.system_prompt_block().contains("tools mode"));

    let context_only = provider(&base, json!({"memory_mode": "context"}));
    assert!(tools(&context_only).is_empty(), "context mode has no tools");

    let no_retain = provider(&base, json!({"auto_retain": false}));
    no_retain.sync_turn("u", "a", None).await.unwrap();
    assert!(seen.lock().unwrap().is_empty());
}

#[tokio::test]
async fn tools_call_recall_reflect_and_retain() {
    let (base, seen) = fake(vec![
        (
            "/memories/recall",
            200,
            json!({"results": [{"id": "1", "text": "Server is web-1"}]}),
        ),
        (
            "/reflect",
            200,
            json!({"text": "You run one server, web-1."}),
        ),
        (
            "/memories",
            200,
            json!({"success": true, "bank_id": "b", "items_count": 1, "async": false}),
        ),
    ])
    .await;
    let hs = provider(&base, json!({"retain_async": false}));
    let by_name: HashMap<String, Box<dyn Tool>> =
        tools(&hs).into_iter().map(|t| (t.spec().name, t)).collect();
    let ctx = oscar_core::ToolContext::new("/tmp");

    let out = by_name["hindsight_recall"]
        .run(json!({"query": "server"}), &ctx)
        .await
        .unwrap();
    assert_eq!(out.content, "1. Server is web-1");

    let out = by_name["hindsight_reflect"]
        .run(json!({"query": "how many servers?"}), &ctx)
        .await
        .unwrap();
    assert_eq!(out.content, "You run one server, web-1.");

    let out = by_name["hindsight_retain"]
        .run(
            json!({"content": "Moved to web-2", "context": "infra", "occurred_at": "2026-11-20"}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(out.content, "Memory stored.");
    let req = seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!(req.body["items"][0]["timestamp"], "2026-11-20");
    assert_eq!(req.body["items"][0]["context"], "infra");

    assert!(
        by_name["hindsight_recall"]
            .run(json!({}), &ctx)
            .await
            .is_err(),
        "missing query is invalid"
    );
}

#[tokio::test]
async fn a_refused_key_is_reported_without_the_key() {
    let (base, _) = fake(vec![(
        "/memories/recall",
        401,
        json!({"detail": "invalid token hs-key"}),
    )])
    .await;
    let hs = provider(&base, json!({}));
    let err = hs.prefetch("what is my server?", None).await.unwrap_err();
    assert!(err.contains("refused"), "{err}");
    assert!(!err.contains("hs-key"), "{err}");
}

#[tokio::test]
async fn an_unreachable_server_is_a_clear_error() {
    let hs = provider("http://127.0.0.1:9", json!({}));
    let err = hs.prefetch("what is my server?", None).await.unwrap_err();
    assert!(err.contains("cannot reach"), "{err}");
}

#[tokio::test]
async fn recall_only_banks_add_memories_but_are_never_written() {
    let (base, seen) = fake(vec![
        (
            "/banks/mine/memories/recall",
            200,
            json!({"results": [{"id": "1", "text": "Shared fact"}, {"id": "2", "text": "New fact"}]}),
        ),
        (
            "/banks/old/memories/recall",
            200,
            json!({"results": [{"id": "9", "text": "Shared fact"}, {"id": "8", "text": "Older fact"}]}),
        ),
        (
            "/banks/mine/memories",
            200,
            json!({"success": true, "bank_id": "mine", "items_count": 1, "async": true}),
        ),
    ])
    .await;
    let hs = provider(
        &base,
        json!({"bank_id": "mine", "recall_additional_banks": ["old", "broken", "mine"]}),
    );
    let memories = hs.recall("what do I know").await.unwrap();
    assert_eq!(
        memories,
        vec!["Shared fact", "New fact", "Older fact"],
        "primary first, duplicates dropped, a failing extra bank skipped"
    );
    hs.sync_turn("u", "a", Some("s")).await.unwrap();
    let writes: Vec<String> = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.path.ends_with("/memories"))
        .map(|r| r.path.clone())
        .collect();
    assert_eq!(writes, vec!["/v1/default/banks/mine/memories"]);
}

#[tokio::test]
async fn a_new_bank_is_created_with_its_mission_and_an_existing_one_is_left_alone() {
    let (base, seen) = fake(vec![(
        "/banks/fresh/memories",
        200,
        json!({"success": true, "bank_id": "fresh", "items_count": 1, "async": true}),
    )])
    .await;
    let hs = provider(
        &base,
        json!({"bank_id": "fresh", "bank_mission": "Continuity for Oscar.", "bank_retain_mission": "Keep durable facts."}),
    );
    hs.sync_turn("u", "a", None).await.unwrap();
    hs.sync_turn("u2", "a2", None).await.unwrap();
    let log = seen.lock().unwrap().clone();
    let puts: Vec<&Seen> = log
        .iter()
        .filter(|r| r.path == "/v1/default/banks/fresh" && r.body.is_object())
        .collect();
    assert_eq!(puts.len(), 1, "created once: {log:?}");
    assert_eq!(puts[0].body["mission"], "Continuity for Oscar.");
    assert_eq!(puts[0].body["retain_mission"], "Keep durable facts.");

    // The bank exists: no create.
    let (base, seen) = fake(vec![
        ("/banks/kept", 200, json!({"bank_id": "kept"})),
        (
            "/banks/kept/memories",
            200,
            json!({"success": true, "bank_id": "kept", "items_count": 1, "async": true}),
        ),
    ])
    .await;
    let hs = provider(&base, json!({"bank_id": "kept", "bank_mission": "x"}));
    hs.sync_turn("u", "a", None).await.unwrap();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|r| !(r.path == "/v1/default/banks/kept" && r.body.is_object())),
        "an existing bank is never changed"
    );
}

#[tokio::test]
async fn an_empty_bank_without_a_mission_counts_as_new() {
    let (base, seen) = fake(vec![
        (
            "/banks/auto",
            200,
            json!({"bank_id": "auto", "mission": "", "fact_count": 0}),
        ),
        ("/banks/auto/memories/recall", 200, json!({"results": []})),
    ])
    .await;
    let hs = provider(
        &base,
        json!({"bank_id": "auto", "bank_mission": "Continuity for Oscar."}),
    );
    hs.recall("anything").await.unwrap();
    let log = seen.lock().unwrap().clone();
    let first_write = log
        .iter()
        .position(|r| r.path == "/v1/default/banks/auto" && r.body.is_object())
        .expect("mission applied");
    let first_recall = log
        .iter()
        .position(|r| r.path.ends_with("/memories/recall"))
        .unwrap();
    assert!(
        first_write < first_recall,
        "the mission is set before the first recall"
    );
    assert_eq!(log[first_write].body["mission"], "Continuity for Oscar.");

    // A bank with memories keeps whatever it has.
    let (base, seen) = fake(vec![
        (
            "/banks/used",
            200,
            json!({"bank_id": "used", "mission": "", "fact_count": 12}),
        ),
        ("/banks/used/memories/recall", 200, json!({"results": []})),
    ])
    .await;
    let hs = provider(&base, json!({"bank_id": "used", "bank_mission": "x"}));
    hs.recall("anything").await.unwrap();
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .all(|r| !(r.path == "/v1/default/banks/used" && r.body.is_object()))
    );
}

use async_trait::async_trait;
use oscar_core::{AgentEvent, Decision};
use oscar_harness::{Emitter, RunError, Runner, serve};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

struct Scripted;

#[async_trait]
impl Runner for Scripted {
    async fn run(&self, task: String, emit: Arc<Emitter>) -> Result<String, RunError> {
        emit.emit(AgentEvent::ToolCall {
            name: "read_file".into(),
            summary: "notes.txt".into(),
            arguments: serde_json::Value::Null,
        });
        emit.emit(AgentEvent::ToolResult {
            name: "read_file".into(),
            ok: true,
        });
        emit.emit(AgentEvent::Delta {
            text: "hello".into(),
        });
        Ok(format!("done: {task}"))
    }
}

struct NeedsApproval;

#[async_trait]
impl Runner for NeedsApproval {
    async fn run(&self, _task: String, emit: Arc<Emitter>) -> Result<String, RunError> {
        let decision = emit.approve("bash", "ls").await;
        Ok(match decision {
            Decision::Allow => "approved".to_string(),
            Decision::Deny(_) => "denied".to_string(),
        })
    }
}

#[tokio::test]
async fn task_round_trip_emits_events_then_done() {
    let (mut client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let handle = tokio::spawn(async move {
        let _ = serve(Arc::new(Scripted), sr, sw).await;
    });

    client
        .write_all(b"{\"type\":\"command\",\"id\":\"t1\",\"command\":\"task.run\",\"task\":\"read notes\"}\n")
        .await
        .unwrap();
    client.flush().await.unwrap();

    let mut lines = BufReader::new(client).lines();
    let mut records: Vec<Value> = Vec::new();
    loop {
        let line = lines.next_line().await.unwrap().expect("line");
        let v: Value = serde_json::from_str(&line).unwrap();
        let done = v.get("event").and_then(Value::as_str) == Some("done");
        records.push(v);
        if done {
            break;
        }
    }

    let kinds: Vec<&str> = records
        .iter()
        .filter_map(|r| r.get("event").and_then(Value::as_str))
        .collect();
    assert_eq!(kinds, vec!["tool.call", "tool.result", "delta", "done"]);
    assert_eq!(records.last().unwrap()["ok"], json!(true));
    assert_eq!(records.last().unwrap()["text"], json!("done: read notes"));
    handle.abort();
}

#[tokio::test]
async fn approval_is_bound_to_its_own_id() {
    let (mut client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let handle = tokio::spawn(async move {
        let _ = serve(Arc::new(NeedsApproval), sr, sw).await;
    });

    client
        .write_all(
            b"{\"type\":\"command\",\"id\":\"t1\",\"command\":\"task.run\",\"task\":\"x\"}\n",
        )
        .await
        .unwrap();
    client.flush().await.unwrap();

    let (cr, mut cw) = tokio::io::split(client);
    let mut lines = BufReader::new(cr);
    let mut line = String::new();

    // Expect an approval request with its own id.
    let mut approval_id = None;
    line.clear();
    lines.read_line(&mut line).await.unwrap();
    let v: Value = serde_json::from_str(line.trim()).unwrap();
    if v["event"] == "approval.request" {
        approval_id = v["approval_id"].as_str().map(str::to_string);
    }
    let approval_id = approval_id.expect("approval id");

    cw.write_all(
        format!(
            "{{\"type\":\"command\",\"approval_id\":\"{approval_id}\",\"decision\":\"allow\"}}\n"
        )
        .as_bytes(),
    )
    .await
    .unwrap();
    cw.flush().await.unwrap();

    loop {
        line.clear();
        let n = lines.read_line(&mut line).await.unwrap();
        if n == 0 {
            panic!("stream closed before done");
        }
        let v: Value = serde_json::from_str(line.trim()).unwrap();
        if v["event"] == "done" {
            assert_eq!(v["text"], json!("approved"));
            break;
        }
    }
    handle.abort();
}

#[tokio::test]
async fn unknown_command_is_reported_not_fatal() {
    let (mut client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let handle = tokio::spawn(async move {
        let _ = serve(Arc::new(Scripted), sr, sw).await;
    });

    client
        .write_all(b"{\"type\":\"command\",\"id\":\"z\",\"command\":\"nope\"}\n")
        .await
        .unwrap();
    client.write_all(b"this is not json\n").await.unwrap();
    client
        .write_all(b"{\"type\":\"command\",\"id\":\"p\",\"command\":\"ping\"}\n")
        .await
        .unwrap();
    client.flush().await.unwrap();

    let mut lines = BufReader::new(client).lines();
    let a: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(a["code"], json!("unknown_command"));
    let b: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(b["command"], json!("parse"));
    let c: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(c["text"], json!("pong"));
    handle.abort();
}

#[tokio::test]
async fn invalid_utf8_is_a_parse_error_not_a_crash() {
    let (mut client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let handle = tokio::spawn(async move {
        let _ = serve(Arc::new(Scripted), sr, sw).await;
    });

    client.write_all(b"\xff\xfe not utf8\n").await.unwrap();
    client
        .write_all(b"{\"type\":\"command\",\"id\":\"p\",\"command\":\"ping\"}\n")
        .await
        .unwrap();
    client.flush().await.unwrap();

    let mut lines = BufReader::new(client).lines();
    let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(first["command"], json!("parse"));
    let second: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(second["text"], json!("pong"));
    handle.abort();
}

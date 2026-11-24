//! `x_search` against a local fake of xAI's Responses API: the request
//! carries the key in a header and the server-side `x_search` tool, the
//! answer comes back with its links, and a refused key says so without
//! showing it. No real network.

use oscar_core::{Tool, ToolContext};
use oscar_tools::XSearch;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers every request with `status` and `body`; keeps (headers, body).
async fn fake(status: u16, body: Value) -> (String, Arc<Mutex<Vec<(String, Value)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let (log, body) = (log.clone(), body.clone());
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 8192];
                let (head, mut rest) = loop {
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
                let len: usize = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().to_string())
                    })
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                while rest.len() < len {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    rest.extend_from_slice(&chunk[..n]);
                }
                let request: Value = serde_json::from_slice(&rest).unwrap_or(Value::Null);
                log.lock().unwrap().push((head, request));
                let text = body.to_string();
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                    text.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}/v1"), seen)
}

#[tokio::test]
async fn posts_come_back_with_links() {
    let (base, seen) = fake(
        200,
        json!({"output": [{"type": "message", "content": [{"type": "output_text",
            "text": "Most people welcome the change.",
            "annotations": [{"type": "url_citation", "url": "https://x.com/u/status/9", "title": "A post"}]}]}]}),
    )
    .await;
    let tool = XSearch::new(Some(&base), "xai-test-key-000000000000", Some("grok-test"));
    let out = tool
        .run(
            json!({"query": "new release", "excluded_x_handles": ["@spam"]}),
            &ToolContext::new(std::env::temp_dir()),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("Most people welcome the change."));
    assert!(out.content.contains("A post — https://x.com/u/status/9"));
    let seen = seen.lock().unwrap();
    let (head, body) = &seen[0];
    assert!(head.starts_with("POST /v1/responses"), "{head}");
    assert!(
        head.to_ascii_lowercase()
            .contains("authorization: bearer xai-test-key-000000000000")
    );
    assert!(head.contains("Oscar-Agent/"), "{head}");
    assert_eq!(body["model"], "grok-test");
    assert_eq!(body["tools"][0]["type"], "x_search");
    assert_eq!(body["tools"][0]["excluded_x_handles"], json!(["spam"]));
}

#[tokio::test]
async fn a_refused_key_is_reported_without_showing_it() {
    let (base, _) = fake(401, json!({"error": "bad key xai-secret-000000000000"})).await;
    let tool = XSearch::new(Some(&base), "xai-secret-000000000000", None);
    let out = tool
        .run(
            json!({"query": "x"}),
            &ToolContext::new(std::env::temp_dir()),
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert!(out.content.contains("XAI_API_KEY"), "{}", out.content);
    assert!(!out.content.contains("xai-secret"), "{}", out.content);
}

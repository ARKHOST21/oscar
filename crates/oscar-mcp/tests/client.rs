use oscar_mcp::{McpClient, McpManager};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

async fn mock_server(stream: DuplexStream) {
    let (r, mut w) = tokio::io::split(stream);
    let mut lines = BufReader::new(r).lines();
    while let Some(line) = lines.next_line().await.unwrap_or(None) {
        let Ok(v) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let Some(id) = v.get("id") else { continue };
        let method = v.get("method").and_then(Value::as_str).unwrap_or("");
        let result = match method {
            "initialize" => json!({
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "serverInfo": {"name": "mock", "version": "0"}
            }),
            "tools/list" => json!({"tools": [
                {"name": "echo", "description": "echo text back", "inputSchema": {"type": "object"}},
                {"name": "explode", "description": "always errors", "inputSchema": {"type": "object"}}
            ]}),
            "tools/call" => {
                let name = v
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if name == "explode" {
                    return_errored(&mut w, id).await;
                    continue;
                }
                let text = v
                    .pointer("/params/arguments/text")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                json!({"content": [{"type": "text", "text": format!("echo: {text}")}]})
            }
            _ => json!({}),
        };
        let out = json!({"jsonrpc": "2.0", "id": id, "result": result});
        let _ = w.write_all(format!("{out}\n").as_bytes()).await;
        let _ = w.flush().await;
    }
}

async fn return_errored<W: tokio::io::AsyncWrite + Unpin>(w: &mut W, id: &Value) {
    let out = json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {"content": [{"type": "text", "text": "boom"}], "isError": true}
    });
    let _ = w.write_all(format!("{out}\n").as_bytes()).await;
    let _ = w.flush().await;
}

async fn connected() -> McpClient {
    let (client, server) = tokio::io::duplex(64 * 1024);
    tokio::spawn(mock_server(server));
    let (cr, cw) = tokio::io::split(client);
    McpClient::connect("mock", cr, cw).await.unwrap()
}

#[tokio::test]
async fn handshake_lists_tools() {
    let client = connected().await;
    let names: Vec<&str> = client.tools().iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["echo", "explode"]);
    assert!(client.tools()[0].description.contains("echo"));
}

#[tokio::test]
async fn calls_a_tool_and_returns_text() {
    let mut client = connected().await;
    let out = client
        .call_tool("echo", json!({"text": "hello"}))
        .await
        .unwrap();
    assert_eq!(out, "echo: hello");
}

#[tokio::test]
async fn tool_reported_error_is_an_error() {
    let mut client = connected().await;
    let err = client.call_tool("explode", json!({})).await.unwrap_err();
    assert!(format!("{err}").contains("boom"), "{err}");
}

#[tokio::test]
async fn unknown_server_is_named_in_the_error() {
    let manager = McpManager::new(Default::default());
    let err = manager
        .call("billing", "query", json!({}))
        .await
        .unwrap_err();
    let text = format!("{err}");
    assert!(text.contains("not configured"), "{text}");
}

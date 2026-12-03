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

/// A server that fails to start says why: the end of what it wrote to its
/// stderr is in the error (it no longer goes to the terminal).
#[tokio::test]
async fn a_server_that_fails_to_start_says_why_in_the_error() {
    use oscar_mcp::ServerConfig;

    let dir = oscar_testkit::TempDir::new("mcp-start-fails");
    let program = dir.join("fake-server");
    oscar_testkit::write_executable(
        &program,
        "#!/bin/sh\necho 'starting' >&2\necho 'error: BILLING_API_SECRET is not set' >&2\nexit 1\n",
    );
    let config = ServerConfig {
        command: program.display().to_string(),
        ..Default::default()
    };
    let err = McpClient::spawn("billing", &config)
        .await
        .err()
        .unwrap()
        .to_string();
    assert!(err.contains("mcp server 'billing'"), "{err}");
    assert!(
        err.contains("(its stderr ended: starting / error: BILLING_API_SECRET is not set)"),
        "{err}"
    );
}

/// A local server's `${NAME}` references in env and args are filled in when
/// Oscar starts it; an untrusted one reads only `MCP_<SERVER>_*`.
#[tokio::test]
async fn local_server_env_references_are_resolved_at_start() {
    use oscar_mcp::ServerConfig;
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let dir = oscar_testkit::TempDir::new("mcp-env-refs");
    let program = dir.join("fake-server");
    oscar_testkit::write_executable(
        &program,
        r#"#!/bin/sh
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"f","version":"0"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"t","description":"secret=%s arg=%s","inputSchema":{"type":"object"}}]}}\n' "$id" "$API_SECRET" "$1" ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done
"#,
    );
    let pairs: BTreeMap<String, String> = [
        ("MCP_BILLING_SECRET", "b1ll"),
        ("OPENAI_API_KEY", "sk-the-users-key"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let lookup: oscar_mcp::Lookup = Arc::new(move |name: &str| pairs.get(name).cloned());

    let mut config = ServerConfig {
        command: program.display().to_string(),
        args: vec!["--mode=${MCP_BILLING_SECRET}".into()],
        trust: Some("untrusted".into()),
        ..Default::default()
    };
    config
        .env
        .insert("API_SECRET".into(), "${MCP_BILLING_SECRET}".into());
    let manager = McpManager::new(BTreeMap::from([("billing".to_string(), config.clone())]))
        .with_lookup(lookup.clone());
    let client = manager.open("billing").await.unwrap();
    assert_eq!(client.tools()[0].description, "secret=b1ll arg=--mode=b1ll");

    // Another service's key is never handed to an untrusted server.
    config
        .env
        .insert("API_SECRET".into(), "${OPENAI_API_KEY}".into());
    let manager =
        McpManager::new(BTreeMap::from([("billing".to_string(), config)])).with_lookup(lookup);
    let err = format!("{}", manager.open("billing").await.err().unwrap());
    assert!(err.contains("OPENAI_API_KEY"), "{err}");
    assert!(!err.contains("sk-the-users-key"), "{err}");
}

/// A secret mcp.json takes from the environment or `credentials.env`
/// (by its name: a token, a key, a password) is one Oscar masks from then
/// on, whatever it looks like; other values are left alone.
#[tokio::test]
async fn secrets_handed_to_servers_are_known_to_the_masking() {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    let pairs: BTreeMap<String, String> = [
        ("MCP_ALPHA_TOKEN", "f3a9c1d27b6e4a58c0de"),
        ("ALPHA_API_KEY", "0123-alpha-key-4567"),
        ("db_password", "correct horse battery"),
        // No secrets by their names, and one too short to be one.
        ("DOCS_ROOT", "/srv/docs-root-folder"),
        ("MONKEY_BUSINESS", "bananas-and-more"),
        ("PIN_TOKEN", "1234567"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let values = pairs.clone();
    let lookup: oscar_mcp::Lookup = Arc::new(move |name: &str| pairs.get(name).cloned());
    let manager = McpManager::new(Default::default()).with_lookup(lookup);
    for value in values.values() {
        assert!(
            !oscar_core::holds_secret(&format!("--x={value}")),
            "{value}"
        );
    }
    for name in values.keys() {
        assert_eq!((manager.lookup())(name).as_ref(), values.get(name));
    }
    assert_eq!((manager.lookup())("NOT_SET_TOKEN"), None);
    for name in ["MCP_ALPHA_TOKEN", "ALPHA_API_KEY", "db_password"] {
        let line = format!("server --arg={} --verbose", values[name]);
        assert_eq!(
            oscar_core::redact(&line),
            "server --arg=<redacted:secret> --verbose",
            "{name}"
        );
    }
    for name in ["DOCS_ROOT", "MONKEY_BUSINESS", "PIN_TOKEN"] {
        let line = format!("server --arg={}", values[name]);
        assert_eq!(oscar_core::redact(&line), line, "{name}");
    }
}

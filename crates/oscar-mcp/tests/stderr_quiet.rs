//! A stdio server's stderr never reaches the terminal: in the full-screen
//! chat its log lines drew over the screen and stayed there (a billing
//! server's JSON log line on top of the input box). They go to Oscar's log.
//! Its own test binary: it points this process's stderr at a file.

use std::io::{Read, Seek, Write};
use std::sync::{Arc, Mutex};

use oscar_mcp::{McpClient, ServerConfig};
use serde_json::json;

const SERVER: &str = r#"#!/bin/sh
echo '{"event": "billing_started", "mode": "read"}' >&2
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  [ -z "$id" ] && continue
  case "$line" in
    *'"initialize"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"f","version":"0"}}}\n' "$id" ;;
    *'"tools/list"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"GetClients","description":"d","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"tools/call"'*)
      printf '\033[2m{"event": "billing_tool_call", "http_status": 200, "outcome": "success"}\033[0m\n' >&2
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"3 clients"}]}}\n' "$id" ;;
    *) printf '{"jsonrpc":"2.0","id":%s,"result":{}}\n' "$id" ;;
  esac
done
"#;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_servers_log_lines_go_to_the_log_not_the_terminal() {
    let log = Captured::default();
    let writer = log.clone();
    tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .init();

    let dir = oscar_testkit::TempDir::new("mcp-stderr-quiet");
    let program = dir.join("billing-server");
    oscar_testkit::write_executable(&program, SERVER);
    let config = ServerConfig {
        command: program.display().to_string(),
        ..Default::default()
    };

    // The terminal: this process's stderr, pointed at a file for the test.
    let mut terminal = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(dir.join("terminal"))
        .unwrap();
    let saved = rustix::io::dup(std::io::stderr()).unwrap();
    rustix::stdio::dup2_stderr(&terminal).unwrap();

    let mut client = McpClient::spawn("billing", &config).await.unwrap();
    let out = client.call_tool("GetClients", json!({})).await.unwrap();
    // The server writes its line before it answers; give the reader a moment.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !String::from_utf8_lossy(&log.0.lock().unwrap()).contains("billing_tool_call")
        && std::time::Instant::now() < deadline
    {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    drop(client);
    rustix::stdio::dup2_stderr(&saved).unwrap();

    assert_eq!(out, "3 clients");
    let mut shown = String::new();
    terminal.rewind().unwrap();
    terminal.read_to_string(&mut shown).unwrap();
    assert!(!shown.contains("billing"), "reached the terminal: {shown}");

    let logged = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
    assert!(
        logged.contains(r#"mcp server stderr: {"event": "billing_started", "mode": "read"}"#),
        "{logged}"
    );
    assert!(
        logged.contains(r#"mcp server stderr: {"event": "billing_tool_call", "http_status": 200, "outcome": "success"}"#),
        "{logged}"
    );
    assert!(logged.contains("server=\"billing\""), "{logged}");
    assert!(!logged.contains('\u{1b}'), "{logged:?}");
}

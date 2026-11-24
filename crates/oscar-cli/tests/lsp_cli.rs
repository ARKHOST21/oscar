//! Diagnostics after edits through the real binary, with a fake language
//! server configured as lsp_rust.

const FAKE_LSP: &str = r#"#!/bin/bash
export LC_ALL=C
log="$(dirname "$0")/lsp-calls.log"
send() { printf 'Content-Length: %d\r\n\r\n%s' "${#1}" "$1"; }
while true; do
  len=""
  while IFS= read -r line; do
    line="${line%$'\r'}"
    [ -z "$line" ] && break
    case "$line" in Content-Length:*) len="${line#Content-Length: }";; esac
  done
  [ -z "$len" ] && exit 0
  IFS= read -r -N "$len" body || exit 0
  method=""; id=""; uri=""; version="null"
  [[ $body =~ \"method\":\"([^\"]+)\" ]] && method="${BASH_REMATCH[1]}"
  [[ $body =~ \"id\":([0-9]+) ]] && id="${BASH_REMATCH[1]}"
  [[ $body =~ \"uri\":\"([^\"]+)\" ]] && uri="${BASH_REMATCH[1]}"
  [[ $body =~ \"version\":([0-9]+) ]] && version="${BASH_REMATCH[1]}"
  echo "$method $uri $version" >> "$log"
  case "$method" in
    initialize) send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"capabilities\":{\"textDocumentSync\":1},\"serverInfo\":{\"name\":\"fake-lsp\",\"version\":\"0.1\"}}}";;
    textDocument/didOpen|textDocument/didChange)
      diags=""
      if [[ $body == *BAD* ]]; then
        diags="{\"range\":{\"start\":{\"line\":0,\"character\":3},\"end\":{\"line\":0,\"character\":6}},\"severity\":1,\"code\":\"E1\",\"message\":\"BAD is not allowed\",\"source\":\"fake\"}"
      fi
      if [[ $body == *TODO* ]]; then
        w="{\"range\":{\"start\":{\"line\":1,\"character\":0},\"end\":{\"line\":1,\"character\":4}},\"severity\":2,\"message\":\"a TODO is left\"}"
        diags="${diags:+$diags,}$w"
      fi
      send "{\"jsonrpc\":\"2.0\",\"method\":\"textDocument/publishDiagnostics\",\"params\":{\"uri\":\"$uri\",\"version\":$version,\"diagnostics\":[$diags]}}";;
    shutdown) send "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":null}";;
    exit) exit 0;;
  esac
done
"#;

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;

fn serve<F>(script: F) -> String
where
    F: Fn(usize, &Value) -> Value + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut count = 0usize;
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&buf[..p]).to_lowercase();
                    let len: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length:"))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if buf.len() >= p + 4 + len {
                        break;
                    }
                }
            }
            let start = buf
                .windows(4)
                .position(|w| w == b"\r\n\r\n")
                .map(|p| p + 4)
                .unwrap_or(0);
            let body: Value = serde_json::from_slice(&buf[start..]).unwrap_or_default();
            count += 1;
            let chunk = json!({"choices": [{"delta": script(count, &body)}]});
            let out = format!("data: {chunk}\n\ndata: [DONE]\n\n");
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{out}",
                    out.len()
                )
                .as_bytes(),
            );
        }
    });
    url
}

fn last_tool(body: &Value) -> String {
    body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|m| m["role"] == "tool")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("")
        .to_string()
}

fn setup(tag: &str) -> (oscar_testkit::TempDir, PathBuf, PathBuf, PathBuf) {
    let root = oscar_testkit::TempDir::new(&format!("lsp-cli-{tag}"));
    let (ws, home, bin) = (root.join("ws"), root.join("home"), root.join("bin"));
    for d in [&ws, &home, &bin] {
        std::fs::create_dir_all(d).unwrap();
    }
    oscar_testkit::write_executable(&bin.join("fake-lsp"), FAKE_LSP);
    (root, ws, home, bin)
}

fn oscar(ws: &PathBuf, home: &PathBuf, url: &str, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", home.parent().unwrap())
        .env("OSCAR_HOME", home)
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .args(args)
        .arg("--workspace")
        .arg(ws)
        .output()
        .unwrap()
}

#[test]
fn a_write_comes_back_with_the_language_servers_diagnostics() {
    let (_root, ws, home, bin) = setup("run");
    std::fs::write(
        home.join("config.toml"),
        format!("lsp_rust = \"{}\"\n", bin.join("fake-lsp").display()),
    )
    .unwrap();
    let url = serve(|n, body| match n {
        1 => json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "write_file",
            "arguments": json!({"path": "main.rs", "content": "fn BAD() {}\n"}).to_string()}}]}),
        _ => json!({"content": last_tool(body)}),
    });
    let out = oscar(
        &ws,
        &home,
        &url,
        &["run", "go", "--json", "--approve", "auto"],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    let text = v["text"].as_str().unwrap();
    assert!(text.starts_with("wrote"), "{text}");
    assert!(text.contains("error 1:4 BAD is not allowed"), "{text}");
    assert!(
        std::fs::read_to_string(bin.join("lsp-calls.log"))
            .unwrap()
            .contains("exit"),
        "the server is shut down when the run ends"
    );

    let status = oscar(&ws, &home, &url, &["lsp", "status", "--probe"]);
    let text = String::from_utf8_lossy(&status.stdout);
    assert!(text.contains("lsp on"), "{text}");
    assert!(text.contains("(configured) — starts (fake-lsp)"), "{text}");
    assert!(
        text.contains("python") && text.contains("not installed"),
        "{text}"
    );
    let doctor = oscar(&ws, &home, &url, &["doctor"]);
    assert!(String::from_utf8_lossy(&doctor.stdout).contains("lsp         on — rust (/"));
}

#[test]
fn lsp_off_means_no_server_is_started() {
    let (_root, ws, home, bin) = setup("off");
    std::fs::write(
        home.join("config.toml"),
        format!(
            "lsp = \"off\"\nlsp_rust = \"{}\"\n",
            bin.join("fake-lsp").display()
        ),
    )
    .unwrap();
    let url = serve(|n, body| match n {
        1 => json!({"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "write_file",
            "arguments": json!({"path": "main.rs", "content": "fn BAD() {}\n"}).to_string()}}]}),
        _ => json!({"content": last_tool(body)}),
    });
    let out = oscar(
        &ws,
        &home,
        &url,
        &["run", "go", "--json", "--approve", "auto"],
    );
    let v: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(!v["text"].as_str().unwrap().contains("Diagnostics"), "{v}");
    assert!(!bin.join("lsp-calls.log").exists());
    let status = oscar(&ws, &home, &url, &["lsp", "status"]);
    assert!(String::from_utf8_lossy(&status.stdout).contains("lsp off"));
}

//! `/browser` in the line chat, through the real binary: attaching the
//! browser tool to a running browser (the fake CDP browser), its status,
//! letting it go, and a refused connection that installs nothing.

#[path = "../../oscar-browser/tests/common/mod.rs"]
#[allow(unused_imports)]
mod browser_common;

use browser_common::FakeCdp;
use std::io::Write;
use std::process::{Command, Stdio};

fn line_chat(dir: &std::path::Path, input: String) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        // No Chromium on this PATH: the chat has no browser of its own.
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9/v1")
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .env("BROWSER_MODE", "off")
        .args([
            "--workspace",
            dir.join("ws").to_str().unwrap(),
            "--line",
            "chat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_connect_attaches_the_chat_to_a_running_browser() {
    let fake = FakeCdp::start().await;
    let dir = oscar_testkit::TempDir::new("browser-cli");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home")).unwrap();

    // Nothing listens on this port.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead_port = free.local_addr().unwrap().port();
    drop(free);
    let input = format!(
        "/browser\n/browser connect {dead_port}\n/browser\n/browser connect {}\n/browser\n/browser disconnect\n/browser disconnect\n",
        fake.http_url()
    );
    let path = dir.to_path_buf();
    let (_out, err) = tokio::task::spawn_blocking(move || line_chat(&path, input))
        .await
        .unwrap();
    assert!(err.contains("not offered here"), "{err}");
    assert!(err.contains("Not connected"), "{err}");
    assert!(
        err.contains("--remote-debugging-port=9222"),
        "says how to start Chrome: {err}"
    );
    assert!(err.contains("now drives the browser at"), "{err}");
    assert!(err.contains("attached to the running browser"), "{err}");
    assert!(err.contains("Let go of the browser"), "{err}");
    assert!(err.contains("was not attached"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

//! End-to-end against a real Chromium. Skips (with a note) when no browser is
//! installed; otherwise it runs as part of the normal test suite.

mod common;

use common::{TempDir, read_request, write_typed};
use oscar_browser::{BrowserConfig, BrowserTool, Mode, find_chromium};
use oscar_core::{Tool, ToolContext};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::TcpListener;

const FORM: &str = r#"<!doctype html>
<html><head><title>Form Test</title></head>
<body>
  <h1>Welcome to the test site</h1>
  <form action="/submit" method="get">
    <label for="q">Your name</label>
    <input id="q" name="q" placeholder="Type here">
    <input type="hidden" name="secret" value="x">
    <button type="submit">Send</button>
  </form>
  <button style="display:none">Invisible</button>
  <p><a href="/about">About us</a></p>
  <p><a href="/about" target="_blank">About in a new tab</a></p>
</body></html>"#;

fn decode(q: &str) -> String {
    let bytes = q.replace('+', " ").into_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&String::from_utf8_lossy(&bytes[i + 1..i + 3]), 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// A small site on 127.0.0.1: a form, its result page, and an about page.
async fn serve_site() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let (line, _, _) = read_request(&mut stream).await;
                let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                let (status, body) = if path == "/" {
                    (200, FORM.to_string())
                } else if let Some(query) = path.strip_prefix("/submit?") {
                    let name = query
                        .split('&')
                        .find_map(|kv| kv.strip_prefix("q="))
                        .map(decode)
                        .unwrap_or_default();
                    (
                        200,
                        format!(
                            "<!doctype html><title>Result</title><p id=greeting>Hello, {name}!</p><a href=\"/\">Home</a>"
                        ),
                    )
                } else if path == "/about" {
                    (
                        200,
                        "<!doctype html><title>About</title><h1>About page</h1><p>Oscar test site.</p>"
                            .to_string(),
                    )
                } else {
                    (
                        404,
                        "<!doctype html><title>404</title>not found".to_string(),
                    )
                };
                let _ = write_typed(&mut stream, status, "text/html; charset=utf-8", &body).await;
            });
        }
    });
    format!("http://{addr}")
}

async fn ok(tool: &BrowserTool, ctx: &ToolContext, args: Value) -> String {
    let out = match tool.run(args.clone(), ctx).await {
        Ok(out) => out,
        Err(e) => panic!("{args} failed: {e}"),
    };
    assert!(!out.is_error, "{args} -> error: {}", out.content);
    out.content
}

/// The ref number on the snapshot line containing `needle`.
fn ref_of(snapshot: &str, needle: &str) -> u64 {
    let line = snapshot
        .lines()
        .find(|l| l.starts_with('[') && l.contains(needle))
        .unwrap_or_else(|| panic!("no element '{needle}' in snapshot:\n{snapshot}"));
    line[1..line.find(']').unwrap()].parse().unwrap()
}

/// Live (non-zombie) processes whose process group is `pgid`, or the
/// process itself.
#[cfg(target_os = "linux")]
fn live_in_group(pgid: u32) -> Vec<u32> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // pid (comm) state ppid pgrp ...
        let Some(rest) = stat.rfind(')').map(|i| &stat[i + 2..]) else {
            continue;
        };
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let state = fields.first().copied().unwrap_or("");
        let pgrp = fields.get(2).and_then(|g| g.parse::<u32>().ok());
        if state != "Z" && (pid == pgid || pgrp == Some(pgid)) {
            found.push(pid);
        }
    }
    found
}

#[cfg(not(target_os = "linux"))]
fn live_in_group(pgid: u32) -> Vec<u32> {
    let alive = std::process::Command::new("kill")
        .args(["-0", &pgid.to_string()])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if alive { vec![pgid] } else { vec![] }
}

async fn assert_gone(pid: u32, profile: &Path) {
    let mut left = live_in_group(pid);
    for _ in 0..100 {
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        left = live_in_group(pid);
    }
    assert!(
        left.is_empty(),
        "browser processes still alive in group {pid}: {left:?}"
    );
    assert!(
        !profile.exists(),
        "temporary profile {} was not removed",
        profile.display()
    );
}

fn browser() -> Option<PathBuf> {
    let found = find_chromium();
    if found.is_none() {
        eprintln!("SKIPPED: no Chromium-family browser found; the real-browser test did not run");
    }
    found
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_chromium_form_link_and_cleanup() {
    let Some(exe) = browser() else {
        return;
    };
    eprintln!("using {}", exe.display());
    let site = serve_site().await;
    let ws = TempDir::new("real");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(exe),
        allow_private: true,
        ..Default::default()
    });

    let out = ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": format!("{site}/")}),
    )
    .await;
    assert!(out.contains("Form Test"), "{out}");
    let pid = tool.browser_pid().await.expect("a local browser pid");
    let profile = tool.browser_profile_dir().await.expect("a profile dir");
    assert!(profile.exists());
    assert!(!live_in_group(pid).is_empty());

    let snap = ok(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert!(snap.contains("Title: Form Test"), "{snap}");
    assert!(snap.contains("Welcome to the test site"), "{snap}");
    assert!(snap.contains("placeholder=\"Type here\""), "{snap}");
    assert!(
        !snap.contains("Invisible"),
        "hidden elements must not be listed:\n{snap}"
    );
    let input = ref_of(&snap, "textbox \"Your name\"");
    let send = ref_of(&snap, "button \"Send\"");
    let about = ref_of(&snap, "link \"About us\"");
    assert!(snap.contains(&format!("-> {site}/about")), "{snap}");

    let out = ok(
        &tool,
        &ctx,
        json!({"action": "fill", "ref": input, "text": "Oscar"}),
    )
    .await;
    assert!(out.contains("with 5 chars"), "{out}");
    let value = ok(
        &tool,
        &ctx,
        json!({"action": "js", "expression": "document.querySelector('#q').value"}),
    )
    .await;
    assert_eq!(value, "\"Oscar\"");

    let out = ok(&tool, &ctx, json!({"action": "click", "ref": send})).await;
    assert!(out.contains("Clicked"), "{out}");
    assert!(
        out.contains("/submit?q=Oscar"),
        "click should report the navigation: {out}"
    );
    let text = ok(&tool, &ctx, json!({"action": "text"})).await;
    assert!(text.contains("Hello, Oscar!"), "{text}");
    let text = ok(
        &tool,
        &ctx,
        json!({"action": "text", "selector": "#greeting"}),
    )
    .await;
    assert_eq!(text, "Hello, Oscar!");

    let out = ok(&tool, &ctx, json!({"action": "back"})).await;
    assert!(
        out.contains(&format!("{site}/")) && out.contains("Form Test"),
        "{out}"
    );

    // fill + submit (Enter) also navigates.
    let snap = ok(&tool, &ctx, json!({"action": "snapshot"})).await;
    let input = ref_of(&snap, "textbox \"Your name\"");
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "fill", "ref": input, "text": "Ada Lovelace", "submit": true}),
    )
    .await;
    assert!(out.contains("pressed Enter"), "{out}");
    let text = ok(&tool, &ctx, json!({"action": "text"})).await;
    assert!(text.contains("Hello, Ada Lovelace!"), "{text}");

    // Follow the link from the form page.
    ok(&tool, &ctx, json!({"action": "back"})).await;
    let snap = ok(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert_eq!(ref_of(&snap, "link \"About us\""), about);
    let out = ok(&tool, &ctx, json!({"action": "click", "ref": about})).await;
    assert!(out.contains("/about"), "{out}");
    let text = ok(&tool, &ctx, json!({"action": "text"})).await;
    assert!(text.contains("About page"), "{text}");
    assert_eq!(
        ok(
            &tool,
            &ctx,
            json!({"action": "js", "expression": "document.title"})
        )
        .await,
        "\"About\""
    );
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "js", "expression": "new Promise(r => setTimeout(() => r({n: 1}), 50))"}),
    )
    .await;
    assert_eq!(out, "{\"n\":1}");
    let err = tool
        .run(json!({"action": "js", "expression": "nope.nope"}), &ctx)
        .await
        .unwrap();
    assert!(
        err.is_error && err.content.contains("ReferenceError"),
        "{}",
        err.content
    );

    // A target=_blank link opens a tab; the tool follows it.
    ok(&tool, &ctx, json!({"action": "back"})).await;
    let snap = ok(&tool, &ctx, json!({"action": "snapshot"})).await;
    let new_tab = ref_of(&snap, "link \"About in a new tab\"");
    let out = ok(&tool, &ctx, json!({"action": "click", "ref": new_tab})).await;
    assert!(out.contains("Opened in a new tab"), "{out}");
    assert!(out.contains("/about"), "{out}");
    let text = ok(&tool, &ctx, json!({"action": "text"})).await;
    assert!(text.contains("About page"), "{text}");

    let out = ok(&tool, &ctx, json!({"action": "press", "key": "End"})).await;
    assert!(out.starts_with("Pressed End"), "{out}");
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "screenshot", "path": "shots/about.png"}),
    )
    .await;
    assert!(out.contains("viewport screenshot"), "{out}");
    let png = std::fs::read(ws.path().join("shots/about.png")).unwrap();
    assert!(png.starts_with(b"\x89PNG\r\n\x1a\n"), "not a PNG");
    assert!(png.len() > 100);

    let out = ok(&tool, &ctx, json!({"action": "close"})).await;
    assert_eq!(out, "Browser session closed.");
    assert_gone(pid, &profile).await;
    assert!(tool.browser_pid().await.is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_chromium_dies_with_the_tool() {
    let Some(exe) = browser() else {
        return;
    };
    let ws = TempDir::new("real-drop");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(exe),
        ..Default::default()
    });
    let out = ok(&tool, &ctx, json!({"action": "open", "url": "about:blank"})).await;
    assert!(out.starts_with("Opened about:blank"), "{out}");
    let pid = tool.browser_pid().await.unwrap();
    let profile = tool.browser_profile_dir().await.unwrap();
    assert!(!live_in_group(pid).is_empty());
    drop(tool);
    assert_gone(pid, &profile).await;
}

/// GET a path from a local HTTP server, returning the body. Reads by
/// Content-Length: Chrome's DevTools server keeps the connection open even
/// when asked to close it.
async fn http_get(addr: &str, path: &str) -> String {
    use tokio::io::AsyncWriteExt;
    let fetch = async {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
        stream.write_all(req.as_bytes()).await.unwrap();
        let (_, _, body) = read_request(&mut stream).await;
        body
    };
    tokio::time::timeout(Duration::from_secs(10), fetch)
        .await
        .expect("DevTools HTTP request timed out")
}

fn page_count(list: &str) -> usize {
    serde_json::from_str::<Vec<Value>>(list)
        .unwrap()
        .iter()
        .filter(|t| t["type"] == "page")
        .count()
}

/// Kills a browser started by the test itself, whatever happens.
/// Started in its own process group; the whole group is killed, so no helper
/// keeps writing into the profile while it is removed.
struct External(std::process::Child);

impl Drop for External {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(self.0.id())
            && pid > 0
        {
            let _ = nix::sys::signal::killpg(
                nix::unistd::Pid::from_raw(pid),
                nix::sys::signal::Signal::SIGKILL,
            );
        }
        let _ = self.0.kill();
        let _ = self.0.wait();
        // Let the killed helpers finish dying before the profile goes.
        for _ in 0..40 {
            if live_in_group(self.0.id()).is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_chromium_over_a_cdp_url() {
    let Some(exe) = browser() else {
        return;
    };
    // A browser someone else started (here: the test), with a DevTools port.
    let profile = TempDir::new("external-profile");
    let mut command = std::process::Command::new(&exe);
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    let child = command
        .args([
            "--remote-debugging-port=0",
            &format!("--user-data-dir={}", profile.path().display()),
            "--headless=new",
            "--no-first-run",
            "--no-sandbox",
            "about:blank",
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut external = External(child);
    let port_file = profile.path().join("DevToolsActivePort");
    let mut port = None;
    for _ in 0..200 {
        if let Ok(text) = std::fs::read_to_string(&port_file)
            && let Some(p) = text
                .lines()
                .next()
                .and_then(|l| l.trim().parse::<u16>().ok())
        {
            port = Some(p);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let devtools = format!("127.0.0.1:{}", port.expect("DevToolsActivePort"));
    let before = page_count(&http_get(&devtools, "/json/list").await);

    let site = serve_site().await;
    let ws = TempDir::new("real-cdp");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(BrowserConfig {
        mode: Mode::Cdp,
        cdp_url: Some(format!("http://{devtools}")),
        allow_private: true,
        ..Default::default()
    });
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": format!("{site}/about")}),
    )
    .await;
    assert!(out.contains("\"About\""), "{out}");
    assert!(tool.browser_pid().await.is_none(), "not our process");
    // We work in a tab of our own.
    assert_eq!(
        page_count(&http_get(&devtools, "/json/list").await),
        before + 1
    );
    let text = ok(&tool, &ctx, json!({"action": "text"})).await;
    assert!(text.contains("Oscar test site."), "{text}");

    assert_eq!(
        ok(&tool, &ctx, json!({"action": "close"})).await,
        "Browser session closed."
    );
    // Our tab is gone; the user's browser keeps running.
    let mut after = 0;
    for _ in 0..50 {
        after = page_count(&http_get(&devtools, "/json/list").await);
        if after == before {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(after, before);
    assert!(
        external.0.try_wait().unwrap().is_none(),
        "the external browser must stay up"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_chromium_keeps_a_persistent_profile() {
    let Some(exe) = browser() else {
        return;
    };
    let ws = TempDir::new("real-persist");
    let ctx = ToolContext::new(ws.path());
    let profile = ws.path().join("profile");
    let tool = BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(exe),
        user_data_dir: Some(profile.clone()),
        ..Default::default()
    });
    ok(&tool, &ctx, json!({"action": "open", "url": "about:blank"})).await;
    let pid = tool.browser_pid().await.unwrap();
    assert_eq!(tool.browser_profile_dir().await.unwrap(), profile);
    assert!(tool.close_session().await);
    let mut left = live_in_group(pid);
    for _ in 0..100 {
        if left.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        left = live_in_group(pid);
    }
    assert!(left.is_empty(), "{left:?}");
    assert!(
        profile.join("Default").is_dir() || profile.join("Local State").exists(),
        "the persistent profile was not kept"
    );
}

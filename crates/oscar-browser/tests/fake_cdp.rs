//! The browser tool against an in-process fake CDP browser.

mod common;

use common::{FakeCdp, SCREENSHOT_BYTES, TempDir};
use oscar_browser::{Availability, BrowserConfig, BrowserTool, Browserbase, Mode, detect};
use oscar_core::{Reach, Tool, ToolContext, ToolError, ToolOutput};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

fn cdp_config(url: String, allow_private: bool) -> BrowserConfig {
    BrowserConfig {
        mode: Mode::Cdp,
        cdp_url: Some(url),
        allow_private,
        ..Default::default()
    }
}

async fn call(tool: &BrowserTool, ctx: &ToolContext, args: Value) -> ToolOutput {
    match tool.run(args.clone(), ctx).await {
        Ok(out) => out,
        Err(e) => panic!("{args} failed: {e}"),
    }
}

async fn ok(tool: &BrowserTool, ctx: &ToolContext, args: Value) -> String {
    let out = call(tool, ctx, args.clone()).await;
    assert!(!out.is_error, "{args} -> error: {}", out.content);
    out.content
}

#[tokio::test]
async fn drives_a_fake_browser_end_to_end() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("flow");
    let ctx = ToolContext::new(ws.path());
    // http:// endpoint, resolved through /json/version.
    let tool = BrowserTool::new(cdp_config(fake.http_url(), false));
    assert_eq!(tool.spec().name, "browser");
    assert!(tool.spec().needs_approval);

    // open (a public IP literal: no DNS needed)
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": "http://93.184.215.14/start"}),
    )
    .await;
    assert!(out.contains("Opened http://93.184.215.14/start"), "{out}");
    assert!(out.contains("\"Fake Page\""), "{out}");
    // An external browser: we opened our own tab and drive it via a session.
    let navs = fake.calls_of("Page.navigate");
    assert_eq!(navs.len(), 1);
    assert_eq!(navs[0].params["url"], "http://93.184.215.14/start");
    assert_eq!(navs[0].session_id.as_deref(), Some("S-T2"));
    assert_eq!(fake.calls_of("Target.createTarget").len(), 1);
    let attach = fake.calls_of("Target.attachToTarget");
    assert_eq!(attach[0].params["flatten"], true);

    // snapshot
    let out = ok(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert!(out.contains("URL: http://93.184.215.14/start"), "{out}");
    assert!(out.contains("Text: Welcome to the fake page"), "{out}");
    assert!(out.contains("[1] textbox \"Search\""), "{out}");
    assert!(out.contains("[2] button \"Go\""), "{out}");
    assert!(
        out.contains("[3] link \"About\" -> https://example.com/about"),
        "{out}"
    );

    // click by ref: the element centre is pressed and released.
    let out = ok(&tool, &ctx, json!({"action": "click", "ref": 2})).await;
    assert!(out.contains("Clicked [2] button \"Go\""), "{out}");
    let mouse = fake.calls_of("Input.dispatchMouseEvent");
    let kinds: Vec<&str> = mouse
        .iter()
        .map(|c| c.params["type"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["mouseMoved", "mousePressed", "mouseReleased"]);
    assert_eq!(mouse[1].params["x"], 120.5);
    assert_eq!(mouse[1].params["y"], 64.0);
    assert_eq!(mouse[1].params["button"], "left");
    let locate = fake
        .calls_of("Runtime.evaluate")
        .into_iter()
        .find(|c| {
            c.params["expression"]
                .as_str()
                .unwrap()
                .starts_with("/*oscar:locate*/")
        })
        .unwrap();
    assert!(
        locate.params["expression"]
            .as_str()
            .unwrap()
            .contains("\"ref\":2")
    );

    // a stale ref is an actionable error, not a failure
    let out = call(&tool, &ctx, json!({"action": "click", "ref": 99})).await;
    assert!(out.is_error);
    assert!(
        out.content.contains("take a new snapshot"),
        "{}",
        out.content
    );

    // fill + submit
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "fill", "ref": 1, "text": "hello world", "submit": true}),
    )
    .await;
    assert!(
        out.contains("Filled [1] textbox \"Search\" with 11 chars"),
        "{out}"
    );
    assert!(out.contains("pressed Enter"), "{out}");
    let typed = fake.calls_of("Input.insertText");
    assert_eq!(typed.len(), 1);
    assert_eq!(typed[0].params["text"], "hello world");
    let keys = fake.calls_of("Input.dispatchKeyEvent");
    assert_eq!(keys.len(), 2);
    assert_eq!(keys[0].params["key"], "Enter");
    assert_eq!(keys[0].params["windowsVirtualKeyCode"], 13);
    assert_eq!(keys[1].params["type"], "keyUp");

    // press, scroll, text
    assert!(
        ok(&tool, &ctx, json!({"action": "press", "key": "Tab"}))
            .await
            .starts_with("Pressed Tab")
    );
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "scroll", "direction": "down"}),
    )
    .await;
    assert!(out.contains("Scrolled down 800px"), "{out}");
    let out = ok(&tool, &ctx, json!({"action": "text"})).await;
    assert_eq!(out, "Welcome to the fake page");

    // js: value as JSON; exceptions are tool errors with the message
    assert_eq!(
        ok(&tool, &ctx, json!({"action": "js", "expression": "1 + 1"})).await,
        "2"
    );
    let out = call(
        &tool,
        &ctx,
        json!({"action": "js", "expression": "throw new Error('boom')"}),
    )
    .await;
    assert!(out.is_error);
    assert!(out.content.contains("Error: boom"), "{}", out.content);

    // screenshot to a nested path inside the workspace (created on demand)
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "screenshot", "path": "shots/run1/page.png"}),
    )
    .await;
    let written = ws.path().join("shots/run1/page.png");
    assert_eq!(std::fs::read(&written).unwrap(), SCREENSHOT_BYTES);
    assert!(out.contains(&written.display().to_string()), "{out}");
    assert!(
        out.contains(&format!("({} bytes)", SCREENSHOT_BYTES.len())),
        "{out}"
    );

    // default path: screenshots/<unix-ms>.png; full page uses a clip
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "screenshot", "full_page": true}),
    )
    .await;
    assert!(out.contains("full-page"), "{out}");
    let shots: Vec<PathBuf> = std::fs::read_dir(ws.path().join("screenshots"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(shots.len(), 1);
    assert!(shots[0].extension().unwrap() == "png");
    let capture = fake.calls_of("Page.captureScreenshot");
    assert_eq!(capture[1].params["clip"]["height"], 3000.0);
    assert_eq!(capture[1].params["captureBeyondViewport"], true);

    // back
    let out = ok(&tool, &ctx, json!({"action": "back"})).await;
    assert!(out.starts_with("Went back to about:blank"), "{out}");

    // raw cdp
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "cdp", "method": "Browser.getVersion"}),
    )
    .await;
    assert!(out.contains("FakeChrome/1.0"), "{out}");
    let out = call(
        &tool,
        &ctx,
        json!({"action": "cdp", "method": "Nope.nothing"}),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("wasn't found"),
        "{}",
        out.content
    );

    // close: our tab is closed, the external browser is left running
    let out = ok(&tool, &ctx, json!({"action": "close"})).await;
    assert_eq!(out, "Browser session closed.");
    let closed = fake.calls_of("Target.closeTarget");
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].params["targetId"], "T2");
    assert!(fake.calls_of("Browser.close").is_empty());
    let out = ok(&tool, &ctx, json!({"action": "close"})).await;
    assert_eq!(out, "No browser session was open.");
}

#[tokio::test]
async fn refuses_forbidden_urls_before_starting_a_browser() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("policy");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(cdp_config(fake.ws_url(), false));

    for url in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "data:text/html,<h1>x</h1>",
        "chrome://settings",
    ] {
        let out = call(&tool, &ctx, json!({"action": "open", "url": url})).await;
        assert!(out.is_error, "{url}");
        assert!(
            out.content.contains("not allowed"),
            "{url}: {}",
            out.content
        );
    }
    for url in [
        "http://127.0.0.1:9/",
        "http://169.254.169.254/",
        "http://[::1]/",
    ] {
        let out = call(&tool, &ctx, json!({"action": "open", "url": url})).await;
        assert!(out.is_error, "{url}");
        assert!(
            out.content.contains("not a public address"),
            "{url}: {}",
            out.content
        );
    }
    // Nothing reached the browser: no session was even started.
    assert!(fake.calls().is_empty(), "{:?}", fake.methods());

    // The raw cdp escape hatch applies the same policy to Page.navigate.
    ok(&tool, &ctx, json!({"action": "open", "url": "about:blank"})).await;
    let out = call(
        &tool,
        &ctx,
        json!({"action": "cdp", "method": "Page.navigate", "params": {"url": "file:///etc/shadow"}}),
    )
    .await;
    assert!(
        out.is_error && out.content.contains("not allowed"),
        "{}",
        out.content
    );
    assert_eq!(fake.calls_of("Page.navigate").len(), 1);

    // allow_private lets loopback through.
    let open = BrowserTool::new(cdp_config(fake.ws_url(), true));
    let out = ok(
        &open,
        &ctx,
        json!({"action": "open", "url": "http://127.0.0.1:9/"}),
    )
    .await;
    assert!(out.contains("Opened http://127.0.0.1:9/"), "{out}");
    open.close_session().await;
    tool.close_session().await;
}

#[tokio::test]
async fn screenshots_cannot_escape_the_workspace() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("escape");
    let outside = TempDir::new("outside");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(cdp_config(fake.ws_url(), false));

    let target = outside.path().join("x.png");
    for path in [
        "../escape.png".to_string(),
        "../../tmp/escape.png".to_string(),
        "deep/../../escape.png".to_string(),
        target.display().to_string(),
        ".git/hooks/pre-commit.png".to_string(),
    ] {
        let res = tool
            .run(json!({"action": "screenshot", "path": path}), &ctx)
            .await;
        match res {
            Err(ToolError::Failed(msg)) => {
                assert!(
                    msg.contains("outside the workspace")
                        || msg.contains("escapes the workspace")
                        || msg.contains(".git"),
                    "{path}: {msg}"
                );
            }
            other => panic!("{path}: expected a refusal, got {other:?}"),
        }
    }
    assert!(!target.exists());
    assert!(!ws.path().parent().unwrap().join("escape.png").exists());
    assert!(
        !ws.path().join("deep").exists(),
        "no directory may be created on the way"
    );
    assert!(fake.calls_of("Page.captureScreenshot").is_empty());

    // Host reach: outside paths are fine, protected ones are not.
    let host = ToolContext::new(ws.path()).with_reach(Reach::Host {
        protected: vec![outside.path().join("secret")],
        readable: vec![],
    });
    std::fs::create_dir_all(outside.path().join("secret")).unwrap();
    let out = ok(
        &tool,
        &host,
        json!({"action": "screenshot", "path": target.display().to_string()}),
    )
    .await;
    assert!(out.contains("x.png"), "{out}");
    assert_eq!(std::fs::read(&target).unwrap(), SCREENSHOT_BYTES);
    let res = tool
        .run(
            json!({"action": "screenshot", "path": outside.path().join("secret/k.png").display().to_string()}),
            &host,
        )
        .await;
    assert!(matches!(res, Err(ToolError::Failed(_))), "{res:?}");
    tool.close_session().await;
}

#[tokio::test]
async fn bad_arguments_and_unavailable_backends() {
    let ws = TempDir::new("args");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(PathBuf::from("/nonexistent/chromium")),
        ..Default::default()
    });
    let res = tool.run(json!({"action": "click"}), &ctx).await;
    assert!(matches!(res, Err(ToolError::InvalidArgs { .. })), "{res:?}");
    let res = tool.run(json!({"action": "fly"}), &ctx).await;
    assert!(matches!(res, Err(ToolError::InvalidArgs { .. })), "{res:?}");

    let res = tool
        .run(json!({"action": "open", "url": "about:blank"}), &ctx)
        .await;
    match res {
        Err(ToolError::Unavailable(msg)) => {
            assert!(msg.contains("/nonexistent/chromium"), "{msg}");
            assert!(msg.contains("Hint:"), "{msg}");
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }

    // A CDP endpoint that is not listening.
    let tool = BrowserTool::new(cdp_config("http://127.0.0.1:1".into(), false));
    let res = tool.run(json!({"action": "snapshot"}), &ctx).await;
    assert!(matches!(res, Err(ToolError::Unavailable(_))), "{res:?}");
}

#[tokio::test]
async fn reconnects_after_the_browser_goes_away() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("reconnect");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(cdp_config(fake.ws_url(), false));
    ok(&tool, &ctx, json!({"action": "open", "url": "about:blank"})).await;
    // Browser.close makes the fake hang up, like a crashed or closed browser.
    ok(
        &tool,
        &ctx,
        json!({"action": "cdp", "method": "Browser.close"}),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let out = ok(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert!(out.contains("previous browser session had ended"), "{out}");
    assert!(out.contains("[2] button \"Go\""), "{out}");
    tool.close_session().await;
}

#[test]
fn detect_reports_without_network() {
    let started = Instant::now();

    let off = BrowserConfig {
        mode: Mode::Off,
        ..Default::default()
    };
    assert_eq!(detect(&off), Availability::Off);

    // An unroutable address: detect must not try to reach it.
    let cdp = cdp_config(
        "ws://10.255.255.1:9222/devtools/browser/x?token=s3cret".into(),
        false,
    );
    match detect(&cdp) {
        Availability::Ready { backend, detail } => {
            assert_eq!(backend, "cdp");
            assert!(detail.contains("10.255.255.1:9222"), "{detail}");
            assert!(!detail.contains("s3cret"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    let cdp_missing = BrowserConfig {
        mode: Mode::Cdp,
        ..Default::default()
    };
    match detect(&cdp_missing) {
        Availability::Unavailable { reason, hint } => {
            assert!(reason.contains("BROWSER_CDP_URL"), "{reason}");
            assert!(!hint.is_empty());
        }
        other => panic!("{other:?}"),
    }
    let cdp_bad = cdp_config("ftp://x".into(), false);
    assert!(matches!(detect(&cdp_bad), Availability::Unavailable { .. }));

    let mut bb = Browserbase::new("bb_live_SECRET_KEY", "proj-1");
    bb.base_url = "http://10.255.255.1:1".into();
    let browserbase = BrowserConfig {
        mode: Mode::Browserbase,
        browserbase: Some(bb.clone()),
        ..Default::default()
    };
    match detect(&browserbase) {
        Availability::Ready { backend, detail } => {
            assert_eq!(backend, "browserbase");
            assert!(detail.contains("proj-1"), "{detail}");
            assert!(!detail.contains("SECRET"), "{detail}");
        }
        other => panic!("{other:?}"),
    }
    let bb_missing = BrowserConfig {
        mode: Mode::Browserbase,
        ..Default::default()
    };
    match detect(&bb_missing) {
        Availability::Unavailable { reason, hint } => {
            assert!(reason.contains("Browserbase"), "{reason}");
            assert!(hint.contains("BROWSERBASE_API_KEY"), "{hint}");
        }
        other => panic!("{other:?}"),
    }

    let local_missing = BrowserConfig {
        mode: Mode::Local,
        executable: Some(PathBuf::from("/nonexistent/oscar/chromium")),
        ..Default::default()
    };
    match detect(&local_missing) {
        Availability::Unavailable { reason, hint } => {
            assert!(reason.contains("/nonexistent/oscar/chromium"), "{reason}");
            assert!(reason.contains("does not exist"), "{reason}");
            assert!(hint.contains("BROWSER_EXECUTABLE"), "{hint}");
        }
        other => panic!("{other:?}"),
    }
    // An explicit executable is never silently replaced in auto mode either.
    let auto_missing = BrowserConfig {
        executable: Some(PathBuf::from("/nonexistent/oscar/chromium")),
        ..Default::default()
    };
    assert!(matches!(
        detect(&auto_missing),
        Availability::Unavailable { .. }
    ));
    // A directory is not an executable.
    let not_exe = BrowserConfig {
        mode: Mode::Local,
        executable: Some(std::env::temp_dir()),
        ..Default::default()
    };
    match detect(&not_exe) {
        Availability::Unavailable { reason, .. } => {
            assert!(reason.contains("not an executable"), "{reason}")
        }
        other => panic!("{other:?}"),
    }

    // Auto order: Browserbase, then cdp_url, then local.
    let auto_all = BrowserConfig {
        cdp_url: Some("ws://10.255.255.1:9222/devtools/browser/x".into()),
        browserbase: Some(bb),
        ..Default::default()
    };
    assert!(matches!(
        detect(&auto_all),
        Availability::Ready {
            backend: "browserbase",
            ..
        }
    ));
    let auto_cdp = BrowserConfig {
        cdp_url: Some("ws://10.255.255.1:9222/devtools/browser/x".into()),
        ..Default::default()
    };
    assert!(matches!(
        detect(&auto_cdp),
        Availability::Ready { backend: "cdp", .. }
    ));
    // Auto with nothing configured: local if a browser is installed.
    match (
        detect(&BrowserConfig::default()),
        oscar_browser::find_chromium(),
    ) {
        (Availability::Ready { backend, detail }, Some(found)) => {
            assert_eq!(backend, "local");
            assert!(detail.contains(&found.display().to_string()), "{detail}");
        }
        (Availability::Unavailable { reason, .. }, None) => {
            assert!(reason.contains("no browser backend"), "{reason}")
        }
        other => panic!("{other:?}"),
    }

    assert!(
        started.elapsed() < Duration::from_secs(1),
        "detect took {:?}",
        started.elapsed()
    );
}

/// A screenshot is saved to the workspace and attached to the tool result,
/// so the model sees it; a blind model gets the path only, and bytes that
/// are not a decodable image are saved but not attached.
#[tokio::test]
async fn screenshots_are_attached_for_the_model() {
    use base64::Engine;
    let fake = FakeCdp::start().await;
    let png = oscar_tools::image_prep::test_png(32, 20);
    fake.set_screenshot(png.clone());
    let ws = TempDir::new("attach");
    let tool = BrowserTool::new(cdp_config(fake.http_url(), false));

    let ctx = ToolContext::new(ws.path());
    let out = call(
        &tool,
        &ctx,
        json!({"action": "screenshot", "path": "s.png"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(std::fs::read(ws.path().join("s.png")).unwrap(), png);
    assert!(
        out.content
            .contains("The screenshot is attached (PNG, 32×20"),
        "{}",
        out.content
    );
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].mime, "image/png");
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(&out.images[0].data)
            .unwrap(),
        png
    );
    assert!(out.images[0].source.as_deref().unwrap().ends_with("s.png"));

    let blind = ToolContext::new(ws.path()).with_vision(oscar_core::Vision::No);
    let out = call(
        &tool,
        &blind,
        json!({"action": "screenshot", "path": "b.png"}),
    )
    .await;
    assert!(out.images.is_empty());
    assert!(!out.content.contains("attached"), "{}", out.content);

    fake.set_screenshot(SCREENSHOT_BYTES.to_vec());
    let out = call(
        &tool,
        &ctx,
        json!({"action": "screenshot", "path": "f.png"}),
    )
    .await;
    assert!(out.images.is_empty());
    assert!(out.content.contains("Not attached"), "{}", out.content);
    assert_eq!(
        std::fs::read(ws.path().join("f.png")).unwrap(),
        SCREENSHOT_BYTES
    );
}

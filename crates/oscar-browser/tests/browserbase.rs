//! Browserbase backend against a fake REST API and a fake CDP browser.

mod common;

use common::{FakeCdp, FakeHttp, Request, TempDir};
use oscar_browser::{BrowserConfig, BrowserTool, Mode};
use oscar_core::{Tool, ToolContext, ToolError};
use serde_json::json;
use std::collections::HashMap;
use std::time::Duration;

const KEY: &str = "bb_live_TEST_KEY_0123456789";

fn api(cdp_ws: String) -> impl Fn(&Request, &[Request]) -> (u16, String) + Send + Sync + 'static {
    move |req: &Request, _earlier: &[Request]| {
        if req.header("x-bb-api-key") != Some(KEY) {
            return (401, json!({"error": "unauthorized"}).to_string());
        }
        let body = req.json();
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/v1/sessions") => {
                if body.get("keepAlive").is_some() {
                    (
                        402,
                        json!({"error": "keepAlive requires a paid plan"}).to_string(),
                    )
                } else {
                    (
                        201,
                        json!({
                            "id": "bb-session-1",
                            "status": "RUNNING",
                            "connectUrl": format!("{cdp_ws}?signingKey=sig-123"),
                        })
                        .to_string(),
                    )
                }
            }
            ("POST", "/v1/sessions/bb-session-1") => (
                200,
                json!({"id": "bb-session-1", "status": "COMPLETED"}).to_string(),
            ),
            _ => (404, json!({"error": "not found"}).to_string()),
        }
    }
}

fn config(base_url: String, keep_alive: bool) -> BrowserConfig {
    let vars: HashMap<&str, String> = HashMap::from([
        ("BROWSER_MODE", "browserbase".to_string()),
        ("BROWSERBASE_API_KEY", KEY.to_string()),
        ("BROWSERBASE_PROJECT_ID", "proj-42".to_string()),
        ("BROWSERBASE_BASE_URL", base_url),
        ("BROWSERBASE_KEEP_ALIVE", keep_alive.to_string()),
        ("BROWSERBASE_ADVANCED_STEALTH", "true".to_string()),
    ]);
    BrowserConfig::from_lookup(&|k| vars.get(k).cloned())
}

#[tokio::test]
async fn retries_on_402_and_releases_on_close() {
    let cdp = FakeCdp::start().await;
    let http = FakeHttp::start(api(cdp.ws_url())).await;
    let ws = TempDir::new("bb");
    let ctx = ToolContext::new(ws.path());
    let cfg = config(http.url(), true);
    assert_eq!(cfg.mode, Mode::Browserbase);
    assert!(!format!("{cfg:?}").contains(KEY));
    let tool = BrowserTool::new(cfg);

    let out = tool
        .run(
            json!({"action": "open", "url": "http://93.184.215.14/"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("keepAlive is not available"),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("Opened http://93.184.215.14/"),
        "{}",
        out.content
    );
    assert!(!out.content.contains(KEY));

    let reqs = http.requests();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    // First try: everything asked for.
    let first = reqs[0].json();
    assert_eq!(first["projectId"], "proj-42");
    assert_eq!(first["keepAlive"], true);
    assert_eq!(first["proxies"], true);
    assert_eq!(first["browserSettings"]["advancedStealth"], true);
    // After the 402: keepAlive dropped, the rest kept.
    let second = reqs[1].json();
    assert!(second.get("keepAlive").is_none(), "{second}");
    assert_eq!(second["proxies"], true);
    assert_eq!(second["browserSettings"]["advancedStealth"], true);
    for r in &reqs {
        assert_eq!(r.header("x-bb-api-key"), Some(KEY));
        assert_eq!(r.path, "/v1/sessions");
    }

    // Browserbase sessions are our own browser: the existing tab is reused.
    assert!(cdp.calls_of("Target.createTarget").is_empty());
    assert_eq!(
        cdp.calls_of("Page.navigate")[0].session_id.as_deref(),
        Some("S-T1")
    );

    let out = tool.run(json!({"action": "close"}), &ctx).await.unwrap();
    assert_eq!(out.content, "Browser session closed.");
    let reqs = http.requests();
    assert_eq!(reqs.len(), 3, "{reqs:?}");
    let release = &reqs[2];
    assert_eq!(release.method, "POST");
    assert_eq!(release.path, "/v1/sessions/bb-session-1");
    assert_eq!(release.header("x-bb-api-key"), Some(KEY));
    assert_eq!(
        release.json(),
        json!({"projectId": "proj-42", "status": "REQUEST_RELEASE"})
    );
}

// Drop releases from a helper thread and waits for it (5s cap); the fake API
// needs a second worker to answer meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn dropping_the_tool_releases_the_session() {
    let cdp = FakeCdp::start().await;
    let http = FakeHttp::start(api(cdp.ws_url())).await;
    let ws = TempDir::new("bb-drop");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(config(http.url(), false));
    let out = tool.run(json!({"action": "snapshot"}), &ctx).await.unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert_eq!(http.requests().len(), 1);
    drop(tool);
    for _ in 0..50 {
        if http.requests().len() == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let reqs = http.requests();
    assert_eq!(reqs.len(), 2, "{reqs:?}");
    assert_eq!(reqs[1].path, "/v1/sessions/bb-session-1");
    assert_eq!(reqs[1].json()["status"], "REQUEST_RELEASE");
}

#[tokio::test]
async fn api_errors_are_unavailable_and_never_echo_the_key() {
    let http = FakeHttp::start(|req: &Request, _: &[Request]| {
        // A hostile or buggy API that echoes the key back.
        let key = req.header("x-bb-api-key").unwrap_or_default().to_string();
        (
            403,
            json!({"error": format!("key {key} is not allowed")}).to_string(),
        )
    })
    .await;
    let ws = TempDir::new("bb-err");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(config(http.url(), false));
    match tool.run(json!({"action": "snapshot"}), &ctx).await {
        Err(ToolError::Unavailable(msg)) => {
            assert!(msg.contains("HTTP 403"), "{msg}");
            assert!(msg.contains("BROWSERBASE_API_KEY"), "{msg}");
            assert!(!msg.contains(KEY), "{msg}");
            assert!(msg.contains("<redacted>"), "{msg}");
        }
        other => panic!("expected Unavailable, got {other:?}"),
    }
}

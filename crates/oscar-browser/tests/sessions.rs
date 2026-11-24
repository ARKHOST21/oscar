//! Named browser sessions side by side, the idle timeout, attaching to a
//! running browser, and a local browser started on a private copy of the
//! user's profile. Against the in-process fake CDP browser and a fake
//! browser program; fake profile folders only.

mod common;

use common::{FakeCdp, TempDir};
use oscar_browser::{BrowserConfig, BrowserTool, MAX_SESSIONS, Mode, ProfileMode};
use oscar_core::{Tool, ToolContext};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

fn cdp(url: String) -> BrowserConfig {
    BrowserConfig {
        mode: Mode::Cdp,
        cdp_url: Some(url),
        idle_timeout: None,
        ..Default::default()
    }
}

async fn ok(tool: &BrowserTool, ctx: &ToolContext, args: Value) -> String {
    let out = tool.run(args.clone(), ctx).await.unwrap();
    assert!(!out.is_error, "{args} -> {}", out.content);
    out.content
}

#[tokio::test]
async fn named_sessions_are_separate_browsers_and_close_alone() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("sessions");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(cdp(fake.http_url()));
    assert!(
        tool.spec().parameters["properties"]["session"].is_object(),
        "the schema names the session parameter"
    );
    ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": "http://93.184.215.14/a"}),
    )
    .await;
    ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": "http://93.184.215.14/b", "session": "shop"}),
    )
    .await;
    // Two sessions: two tabs of our own, on two connections.
    assert_eq!(fake.calls_of("Target.createTarget").len(), 2);
    assert_eq!(tool.open_sessions().await, vec!["default", "shop"]);
    let status = tool.status().await;
    assert!(
        status.contains("open: default") && status.contains("shop"),
        "{status}"
    );

    // Closing one leaves the other.
    let out = ok(&tool, &ctx, json!({"action": "close", "session": "shop"})).await;
    assert!(out.contains("'shop' closed"), "{out}");
    assert_eq!(fake.calls_of("Target.closeTarget").len(), 1);
    assert_eq!(tool.open_sessions().await, vec!["default"]);
    let out = ok(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert!(!out.contains("ended"), "{out}");

    // Bad names and too many sessions are refused before anything starts.
    assert!(
        tool.run(json!({"action": "snapshot", "session": "a b"}), &ctx)
            .await
            .is_err()
    );
    for i in 1..MAX_SESSIONS {
        ok(
            &tool,
            &ctx,
            json!({"action": "open", "url": "about:blank", "session": format!("s{i}")}),
        )
        .await;
    }
    let out = tool
        .run(
            json!({"action": "open", "url": "about:blank", "session": "one-too-many"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        out.is_error && out.content.contains("at most"),
        "{}",
        out.content
    );
    assert!(tool.close_session().await);
    assert!(tool.open_sessions().await.is_empty());
}

#[tokio::test]
async fn idle_sessions_are_closed_and_the_next_call_says_so() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("idle");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(BrowserConfig {
        idle_timeout: Some(Duration::from_secs(1)),
        ..cdp(fake.http_url())
    });
    ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": "http://93.184.215.14/a"}),
    )
    .await;
    let mut closed = false;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if !fake.calls_of("Target.closeTarget").is_empty() && tool.open_sessions().await.is_empty()
        {
            closed = true;
            break;
        }
    }
    assert!(closed, "the idle session was closed: {:?}", fake.methods());
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": "http://93.184.215.14/b"}),
    )
    .await;
    assert!(out.contains("closed after 1 seconds unused"), "{out}");
}

#[tokio::test]
async fn attach_drives_a_running_browser_and_detach_lets_it_go() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("attach");
    let ctx = ToolContext::new(ws.path());
    // Configured off: only the attached browser is used.
    let tool = BrowserTool::new(BrowserConfig {
        mode: Mode::Off,
        idle_timeout: None,
        ..Default::default()
    });
    assert!(tool.run(json!({"action": "snapshot"}), &ctx).await.is_err());

    // Nothing listens there: refused, nothing changes.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let dead = format!("http://{}", free.local_addr().unwrap());
    drop(free);
    assert!(tool.attach(&dead).await.is_err());
    assert!(tool.attached().is_none());
    assert!(tool.attach("ftp://x").await.is_err());

    let said = tool.attach(&fake.http_url()).await.unwrap();
    assert!(said.contains(&fake.http_url()), "{said}");
    assert!(tool.status().await.contains("attached"));
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": "http://93.184.215.14/a"}),
    )
    .await;
    assert!(out.contains("Opened"), "{out}");
    // Its own tab, never one of the user's.
    assert_eq!(fake.calls_of("Target.createTarget").len(), 1);

    let detached = tool.detach().await.unwrap();
    assert!(detached.starts_with(&fake.http_url()), "{detached}");
    assert_eq!(
        fake.calls_of("Target.closeTarget").len(),
        1,
        "our tab closed"
    );
    assert!(tool.detach().await.is_none());
    assert!(tool.run(json!({"action": "snapshot"}), &ctx).await.is_err());
}

fn fake_browser(dir: &Path, port: u16, record: &Path) -> std::path::PathBuf {
    let script = dir.join("fake-chrome");
    oscar_testkit::write_executable(
        &script,
        format!(
            r#"#!/bin/sh
for a in "$@"; do
  case "$a" in --user-data-dir=*) dir="${{a#--user-data-dir=}}";; esac
done
echo "$dir" > "{record}/profile_dir"
echo "$@" > "{record}/args"
(cd "$dir" && find . -type f | sort) > "{record}/files"
printf '%s\n/devtools/browser/fake\n' {port} > "$dir/DevToolsActivePort"
exec sleep 60
"#,
            record = record.display()
        ),
    );
    script
}

#[tokio::test]
async fn a_real_profile_is_used_as_a_private_copy_that_goes_away() {
    let fake = FakeCdp::start().await;
    let dir = TempDir::new("real-profile");
    let ws = dir.path().join("ws");
    let record = dir.path().join("record");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&record).unwrap();
    // A fake user data folder; never a real one.
    let chrome = dir.path().join("fake-config/google-chrome");
    let profile = chrome.join("Profile 1");
    std::fs::create_dir_all(profile.join("Network")).unwrap();
    std::fs::create_dir_all(profile.join("Local Storage/leveldb")).unwrap();
    std::fs::write(chrome.join("Local State"), b"{}").unwrap();
    std::fs::write(profile.join("Network/Cookies"), b"cookies").unwrap();
    std::fs::write(profile.join("Local Storage/leveldb/1.log"), b"storage").unwrap();
    std::fs::write(profile.join("Login Data"), b"SAVED-PASSWORDS").unwrap();
    std::fs::write(profile.join("Web Data"), b"SAVED-CARDS").unwrap();
    let exe = fake_browser(dir.path(), fake.addr.port(), &record);

    let tool = BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(exe),
        profile: ProfileMode::Real {
            source: Some(chrome.clone()),
            profile: "Profile 1".into(),
        },
        idle_timeout: None,
        ..Default::default()
    });
    let ctx = ToolContext::new(&ws);
    let out = ok(
        &tool,
        &ctx,
        json!({"action": "open", "url": "http://93.184.215.14/a"}),
    )
    .await;
    assert!(
        out.contains("private copy of the user's own browser profile"),
        "{out}"
    );

    let files = std::fs::read_to_string(record.join("files")).unwrap();
    assert!(files.contains("./Profile 1/Network/Cookies"), "{files}");
    assert!(
        files.contains("./Profile 1/Local Storage/leveldb/1.log"),
        "{files}"
    );
    assert!(files.contains("./Local State"), "{files}");
    assert!(
        !files.contains("Login Data") && !files.contains("Web Data"),
        "{files}"
    );
    let args = std::fs::read_to_string(record.join("args")).unwrap();
    assert!(args.contains("--profile-directory=Profile 1"), "{args}");
    let copy = std::fs::read_to_string(record.join("profile_dir")).unwrap();
    let copy = Path::new(copy.trim()).to_path_buf();
    assert!(
        !copy.starts_with(&chrome),
        "never the live profile in place"
    );
    assert!(copy.exists());

    assert!(tool.close_session().await);
    assert!(!copy.exists(), "the copy is deleted with the session");
    assert_eq!(
        std::fs::read(profile.join("Login Data")).unwrap(),
        b"SAVED-PASSWORDS",
        "the source is untouched"
    );

    // A persistent profile and a copy at once is a mistake to point out.
    let both = BrowserTool::new(BrowserConfig {
        mode: Mode::Local,
        executable: Some(dir.path().join("fake-chrome")),
        user_data_dir: Some(dir.path().join("mine")),
        profile: ProfileMode::Real {
            source: Some(chrome.clone()),
            profile: "Default".into(),
        },
        idle_timeout: None,
        ..Default::default()
    });
    let err = both
        .run(json!({"action": "open", "url": "about:blank"}), &ctx)
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("both set"), "{err}");
}

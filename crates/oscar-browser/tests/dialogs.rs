//! JavaScript dialogs against the fake CDP browser: reported, answered with
//! the `dialog` action, dismissed after the timeout, or handled at once by
//! policy. A dialog never leaves the tool waiting.

mod common;

use common::{FakeCdp, TempDir};
use oscar_browser::{BrowserConfig, BrowserTool, DialogPolicy, Mode};
use oscar_core::{Tool, ToolContext, ToolOutput};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn config(url: String, dialogs: DialogPolicy, timeout: Duration) -> BrowserConfig {
    BrowserConfig {
        mode: Mode::Cdp,
        cdp_url: Some(url),
        dialogs,
        dialog_timeout: timeout,
        ..Default::default()
    }
}

async fn call(tool: &BrowserTool, ctx: &ToolContext, args: Value) -> ToolOutput {
    match tool.run(args.clone(), ctx).await {
        Ok(out) => out,
        Err(e) => panic!("{args} failed: {e}"),
    }
}

#[tokio::test]
async fn a_confirm_is_reported_blocks_other_actions_and_is_answered() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("dialog-ask");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(config(
        fake.ws_url(),
        DialogPolicy::Ask,
        Duration::from_secs(60),
    ));

    // The evaluation that opens the dialog does not hang the call.
    let started = Instant::now();
    let out = call(
        &tool,
        &ctx,
        json!({"action": "js", "expression": "confirm('Delete everything?')", "timeout_s": 20}),
    )
    .await;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "waited for the dialog"
    );
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains("a confirm dialog open"),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("Delete everything?"),
        "{}",
        out.content
    );
    assert!(out.content.contains("action dialog"), "{}", out.content);

    // Anything else is refused while it is open, with the same explanation.
    let out = call(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert!(out.is_error);
    assert!(
        out.content.contains("Delete everything?"),
        "{}",
        out.content
    );

    let out = call(&tool, &ctx, json!({"action": "dialog", "accept": false})).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content
            .starts_with("Dismissed the confirm dialog \"Delete everything?\""),
        "{}",
        out.content
    );
    let handled = fake.calls_of("Page.handleJavaScriptDialog");
    assert_eq!(handled.len(), 1);
    assert_eq!(handled[0].params["accept"], false);
    assert_eq!(handled[0].session_id.as_deref(), Some("S-T2"));

    // The page works again; nothing is open now.
    let out = call(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert!(!out.is_error, "{}", out.content);
    let out = call(&tool, &ctx, json!({"action": "dialog"})).await;
    assert!(out.content.contains("No dialog is open"), "{}", out.content);
}

#[tokio::test]
async fn a_prompt_gets_the_models_answer() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("dialog-prompt");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(config(
        fake.ws_url(),
        DialogPolicy::Ask,
        Duration::from_secs(60),
    ));
    let out = call(
        &tool,
        &ctx,
        json!({"action": "js", "expression": "prompt('Your name?', 'guest')"}),
    )
    .await;
    assert!(
        out.content.contains("a prompt dialog open"),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("default answer \"guest\""),
        "{}",
        out.content
    );
    let out = call(
        &tool,
        &ctx,
        json!({"action": "dialog", "accept": true, "text": "Ada"}),
    )
    .await;
    assert!(out.content.contains("with \"Ada\""), "{}", out.content);
    let handled = fake.calls_of("Page.handleJavaScriptDialog");
    assert_eq!(handled[0].params["accept"], true);
    assert_eq!(handled[0].params["promptText"], "Ada");
}

#[tokio::test]
async fn alerts_are_closed_and_reported() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("dialog-alert");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(config(
        fake.ws_url(),
        DialogPolicy::Ask,
        Duration::from_secs(60),
    ));
    let out = call(
        &tool,
        &ctx,
        json!({"action": "js", "expression": "alert('Saved!')"}),
    )
    .await;
    assert!(!out.is_error, "{}", out.content);
    // The evaluation finished (the alert was closed), and the alert is named.
    assert!(out.content.starts_with("null"), "{}", out.content);
    assert!(
        out.content
            .contains("The page showed an alert: \"Saved!\" (closed)."),
        "{}",
        out.content
    );
    assert_eq!(
        fake.calls_of("Page.handleJavaScriptDialog")[0].params["accept"],
        true
    );
}

#[tokio::test]
async fn an_unanswered_dialog_is_dismissed_after_the_timeout() {
    let fake = FakeCdp::start().await;
    let ws = TempDir::new("dialog-timeout");
    let ctx = ToolContext::new(ws.path());
    let tool = BrowserTool::new(config(
        fake.ws_url(),
        DialogPolicy::Ask,
        Duration::from_millis(300),
    ));
    let out = call(
        &tool,
        &ctx,
        json!({"action": "js", "expression": "confirm('Leave?')"}),
    )
    .await;
    assert!(out.content.contains("Leave?"), "{}", out.content);
    tokio::time::sleep(Duration::from_millis(800)).await;
    let out = call(&tool, &ctx, json!({"action": "snapshot"})).await;
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content.contains(
            "The confirm dialog \"Leave?\" was not answered within 300 ms and was dismissed."
        ),
        "{}",
        out.content
    );
    assert_eq!(
        fake.calls_of("Page.handleJavaScriptDialog")[0].params["accept"],
        false
    );
}

#[tokio::test]
async fn policies_answer_every_dialog_at_once() {
    for (policy, accept, word) in [
        (DialogPolicy::Accept, true, "accepted"),
        (DialogPolicy::Dismiss, false, "dismissed"),
    ] {
        let fake = FakeCdp::start().await;
        let ws = TempDir::new("dialog-policy");
        let ctx = ToolContext::new(ws.path());
        let tool = BrowserTool::new(config(fake.ws_url(), policy, Duration::from_secs(60)));
        let out = call(
            &tool,
            &ctx,
            json!({"action": "js", "expression": "confirm('Proceed?')"}),
        )
        .await;
        assert!(!out.is_error, "{}", out.content);
        // The evaluation's own result: what the dialog answered.
        assert!(
            out.content.starts_with(&accept.to_string()),
            "{}",
            out.content
        );
        assert!(
            out.content
                .contains(&format!("it was {word} automatically")),
            "{}",
            out.content
        );
        assert_eq!(
            fake.calls_of("Page.handleJavaScriptDialog")[0].params["accept"],
            accept
        );
    }
}

#[test]
fn policy_names_parse() {
    assert_eq!(DialogPolicy::parse("ask"), Some(DialogPolicy::Ask));
    assert_eq!(DialogPolicy::parse(" ACCEPT "), Some(DialogPolicy::Accept));
    assert_eq!(DialogPolicy::parse("dismiss"), Some(DialogPolicy::Dismiss));
    assert_eq!(DialogPolicy::parse("maybe"), None);
}

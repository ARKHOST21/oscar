use oscar_core::Approver;
use oscar_harness::{Emitter, EmitterApprover};
use std::sync::Arc;

fn approver() -> (
    EmitterApprover,
    tokio::sync::mpsc::UnboundedReceiver<serde_json::Value>,
) {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let emitter = Arc::new(Emitter::for_test(tx, "t1"));
    (EmitterApprover { emitter }, rx)
}

fn prompt(tool: &str, detail: &str) -> oscar_core::ApprovalPrompt {
    oscar_core::ApprovalPrompt {
        tool: tool.into(),
        phrase: format!("{tool} requires approval"),
        detail: detail.into(),
        depth: 0,
        dangerous: false,
        workspace: None,
    }
}

#[tokio::test]
async fn forwards_phrase_and_detail_without_the_raw_call() {
    let (approver, mut rx) = approver();
    let started = tokio::spawn(async move { approver.ask(&prompt("bash", "git status")).await });
    let record = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record["event"], "approval.request");
    assert_eq!(record["summary"], "bash requires approval");
    assert_eq!(record["detail"], "git status");
    started.abort();
}

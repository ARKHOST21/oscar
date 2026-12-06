//! A tool card's one line says what a memory or skill call does, not just
//! the tool's name again, on one line, short, with keys redacted.

use oscar_core::ToolCall;
use oscar_core::agent::summarize;
use serde_json::json;

fn summary(name: &str, arguments: serde_json::Value) -> String {
    summarize(&ToolCall {
        id: "c".into(),
        name: name.into(),
        arguments,
    })
}

#[test]
fn a_memory_call_says_what_it_changes() {
    let memory = |args| summary("memory", args);
    assert_eq!(
        memory(json!({"action": "add", "scope": "user", "text": "Deploys with rsync."})),
        "add user: Deploys with rsync."
    );
    assert_eq!(
        memory(json!({"action": "replace", "scope": "memory", "old_text": "scp", "text": "rsync"})),
        "replace memory: rsync"
    );
    assert_eq!(
        memory(json!({"action": "remove", "scope": "memory", "old_text": "the old port"})),
        "remove memory: the old port"
    );
    assert_eq!(
        memory(json!({"action": "remove", "scope": "user", "index": 2})),
        "remove user: entry 2"
    );
    assert_eq!(
        memory(json!({"action": "list", "scope": "user"})),
        "list user"
    );
    assert_eq!(
        memory(json!({"action": "batch", "operations": [{}, {}, {}]})),
        "batch: 3 changes"
    );
    assert_eq!(memory(json!({})), "memory");
}

#[test]
fn a_skill_call_says_what_it_changes() {
    let skill = |args| summary("skill_manage", args);
    assert_eq!(
        skill(json!({"action": "create", "name": "deploy-site", "content": "---\n..."})),
        "create deploy-site"
    );
    assert_eq!(
        skill(
            json!({"action": "write_file", "name": "deploy-site", "file": "scripts/run.sh", "content": "x"})
        ),
        "write_file deploy-site scripts/run.sh"
    );
    assert_eq!(skill(json!({})), "skill_manage");
}

#[test]
fn the_line_is_one_short_line_with_keys_redacted() {
    let long = "word ".repeat(40);
    let line = summary(
        "memory",
        json!({"action": "add", "scope": "user", "text": long}),
    );
    assert!(line.ends_with('…'), "{line}");
    assert_eq!(line.chars().count(), 81, "{line}");
    let line = summary(
        "memory",
        json!({"action": "add", "scope": "user", "text": "first\nsecond\n\nthird"}),
    );
    assert_eq!(line, "add user: first second third");
    let line = summary(
        "memory",
        json!({"action": "add", "scope": "memory", "text": "the key is sk-live-abcdef123456"}),
    );
    assert!(!line.contains("sk-live-abcdef123456"), "{line}");
    assert!(line.contains("<redacted"), "{line}");
}

#[test]
fn any_other_tool_says_what_it_was_asked_not_its_name_again() {
    assert_eq!(
        summary(
            "hindsight_recall",
            json!({"query": "the release checklist"})
        ),
        "the release checklist"
    );
    assert_eq!(
        summary(
            "web_search",
            json!({"query": "nginx allow list", "limit": 5})
        ),
        "nginx allow list"
    );
    assert_eq!(
        summary(
            "web_fetch",
            json!({"urls": ["https://a.example/x", "https://b.example/y"]})
        ),
        "https://a.example/x, https://b.example/y"
    );
    assert_eq!(
        summary(
            "vision_analyze",
            json!({"image_url": "shot.png", "question": "what is on it?"})
        ),
        "shot.png"
    );
    // Keys redacted, one short line.
    let line = summary(
        "hindsight_retain",
        json!({"content": "the key is sk-live-abcdef123456"}),
    );
    assert!(!line.contains("sk-live-abcdef123456"), "{line}");
    // Nothing that says it: the name, as before.
    assert_eq!(
        summary("todo_list", json!({"todos": [{"id": 1}]})),
        "todo_list"
    );
    assert_eq!(summary("mcp_list", json!({})), "mcp_list");
    assert_eq!(summary("web_search", json!({"query": "  "})), "web_search");
}

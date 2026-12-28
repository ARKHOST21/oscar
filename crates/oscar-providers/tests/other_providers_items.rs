//! What one provider keeps on an answer is nothing to another: a chat that
//! goes on elsewhere sends the same request with it as without it, whatever
//! wire the other provider speaks.

mod common;

use common::{Reply, anthropic_ok, chat_ok, responses_ok, serve};
use oscar_core::{CompletionRequest, Message, Provider, ProviderItems, Role, ToolCall, ToolSpec};
use oscar_providers::bedrock::AwsCredentials;
use oscar_providers::{
    Anthropic, Credential, OpenAiCompat, ProviderId, Responses, Target, build_with,
};
use serde_json::{Value, json};
use std::sync::Arc;

/// Builds the provider for a server's address.
type Build = fn(String) -> Arc<dyn Provider>;
/// A wire's name, its model's reply and its provider.
type Wire = (&'static str, fn() -> Reply, Build);

const MODEL: &str = "some-model";

/// A chat Claude Code answered so far, a tool call in it, and the next
/// message; its answers carry the mark of their process or not.
fn chat(marked: bool) -> CompletionRequest {
    let call = ToolCall {
        id: "toolu_1".into(),
        name: "read_file".into(),
        arguments: json!({"path": "a.txt"}),
    };
    let mut messages = vec![
        Message::system("be brief"),
        Message::user("read a.txt"),
        Message::assistant("", vec![call]),
        Message::tool_result("toolu_1", "a heron"),
        Message::assistant("It says heron.", Vec::new()),
        Message::user("and now?"),
    ];
    if marked {
        for (n, m) in messages.iter_mut().enumerate() {
            if m.role == Role::Assistant && m.tool_calls.is_empty() {
                m.provider_items = Some(ProviderItems {
                    api: "claude_code".into(),
                    issuer: "4242-00112233aabbccdd".into(),
                    model: String::new(),
                    items: vec![json!(n)],
                });
            }
        }
    }
    let mut request = CompletionRequest::new(MODEL, messages);
    request.tools = vec![ToolSpec {
        name: "read_file".into(),
        description: "Read a file".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        needs_approval: false,
    }];
    request
}

async fn sent(reply: fn() -> Reply, provider: Build) -> [Value; 2] {
    let (url, seen) = serve(move |_| reply());
    let provider = provider(url);
    for marked in [false, true] {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let done = provider.complete(chat(marked), tx).await.unwrap();
        assert_eq!(done.message.content, "ok");
    }
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    [seen[0].json(), seen[1].json()]
}

#[tokio::test]
async fn a_chat_from_claude_code_goes_on_elsewhere_unchanged() {
    let wires: [Wire; 4] = [
        (
            "chat completions",
            || chat_ok("ok"),
            |url| Arc::new(OpenAiCompat::new(url, "k")),
        ),
        (
            "responses",
            || responses_ok("ok"),
            |url| Arc::new(Responses::new(url, "k")),
        ),
        (
            "anthropic",
            || anthropic_ok("ok"),
            |url| Arc::new(Anthropic::new(url, "k")),
        ),
        (
            "bedrock",
            || {
                Reply::json(
                    200,
                    json!({
                        "output": {"message": {"role": "assistant", "content": [{"text": "ok"}]}},
                        "stopReason": "end_turn",
                        "usage": {"inputTokens": 1, "outputTokens": 1}
                    }),
                )
            },
            |url| {
                let id = ProviderId::parse("bedrock").unwrap();
                let key = AwsCredentials::new("AKIDTESTKEY", "test-secret", None, "eu-west-1");
                build_with(&Target::new(id, MODEL, Some(&url)), Credential::Aws(key))
                    .unwrap()
                    .into()
            },
        ),
    ];
    for (wire, reply, provider) in wires {
        let [without, with] = sent(reply, provider).await;
        assert!(without.to_string().contains("It says heron."), "{wire}");
        assert_eq!(without, with, "{wire}");
    }
}

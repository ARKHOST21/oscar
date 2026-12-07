//! Provider registry, routing and catalogue, against a local mock server.

use oscar_core::{CompletionRequest, Message, ProviderError};
use oscar_providers::{
    ApiMode, CatalogSource, ProviderId, Target, api_mode, build, catalog, normalize_base,
    normalize_model, verify,
};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    headers: HashMap<String, String>,
    body: serde_json::Value,
}

/// Minimal HTTP server. Routes by path suffix; records every request.
fn mock(routes: Vec<(&'static str, u16, String)>) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = Vec::new();
            let mut tmp = [0u8; 65536];
            let found = loop {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&tmp[..n]);
                if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(p);
                }
            };
            let Some(head_end) = found else {
                continue;
            };
            let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
            let mut lines = head.lines();
            let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
            let headers: HashMap<String, String> = lines
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_lowercase(), v.trim().to_string()))
                .collect();
            let len: usize = headers
                .get("content-length")
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            while buf.len() < head_end + 4 + len {
                let n = stream.read(&mut tmp).unwrap_or(0);
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let body = serde_json::from_slice(&buf[head_end + 4..]).unwrap_or_default();
            let path = first.get(1).copied().unwrap_or("").to_string();
            log.lock().unwrap().push(Seen {
                method: first.first().copied().unwrap_or("").to_string(),
                path: path.clone(),
                headers,
                body,
            });
            let (status, payload) = routes
                .iter()
                .find(|(suffix, _, _)| path.ends_with(suffix))
                .map(|(_, s, p)| (*s, p.clone()))
                .unwrap_or((404, "{}".into()));
            let kind = if payload.starts_with("data:") || payload.starts_with("event:") {
                "text/event-stream"
            } else {
                "application/json"
            };
            let reply = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                payload.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    (url, seen)
}

fn chat_ok() -> String {
    format!(
        "data: {}\n\ndata: [DONE]\n\n",
        serde_json::json!({"choices":[{"delta":{"content":"OK"}}]})
    )
}

fn responses_ok() -> String {
    [
        serde_json::json!({"type":"response.output_text.delta","output_index":0,"item_id":"m","delta":"OK"}),
        serde_json::json!({"type":"response.completed","response":{"status":"completed","usage":{"input_tokens":3,"output_tokens":1}}}),
    ]
    .iter()
    .map(|v| format!("data: {v}\n\n"))
    .collect()
}

fn anthropic_ok() -> String {
    [
        serde_json::json!({"type":"message_start","message":{"usage":{"input_tokens":3}}}),
        serde_json::json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"OK"}}),
        serde_json::json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":1}}),
    ]
    .iter()
    .map(|v| format!("data: {v}\n\n"))
    .collect()
}

#[test]
fn registry_knows_the_four_providers_and_their_env_names() {
    let go = ProviderId::OpenCodeGo.spec();
    assert_eq!(go.default_base, "https://opencode.ai/zen/go/v1");
    assert_eq!(go.key_env, "OPENCODE_GO_API_KEY");
    assert_eq!(go.base_env, "OPENCODE_GO_BASE_URL");
    let or = ProviderId::OpenRouter.spec();
    assert_eq!(or.default_base, "https://openrouter.ai/api/v1");
    assert_eq!(or.key_env, "OPENROUTER_API_KEY");
    assert_eq!(or.base_env, "OPENROUTER_BASE_URL");
    assert_eq!(
        ProviderId::parse("openai"),
        Some(ProviderId::OpenAiCompatible)
    );
    assert_eq!(
        ProviderId::parse("OpenRouter"),
        Some(ProviderId::OpenRouter)
    );
    assert_eq!(ProviderId::parse("anthropic"), Some(ProviderId::Anthropic));
    assert_eq!(ProviderId::parse("gpt"), None);
    for id in ProviderId::ALL {
        assert_eq!(ProviderId::parse(id.id()), Some(id));
    }
}

#[test]
fn opencode_ids_are_bare_slugs_and_openrouter_ids_stay_namespaced() {
    assert_eq!(
        normalize_model(ProviderId::OpenCodeGo, "opencode-go/glm-5.3"),
        "glm-5.3"
    );
    assert_eq!(
        normalize_model(ProviderId::OpenCodeGo, "OpenCode-Go/kimi-k3"),
        "kimi-k3"
    );
    assert_eq!(
        normalize_model(ProviderId::OpenCodeGo, "deepseek-v4.1-flash"),
        "deepseek-v4.1-flash"
    );
    assert_eq!(
        normalize_model(ProviderId::OpenRouter, "z-ai/glm-5.3"),
        "z-ai/glm-5.3"
    );
    assert_eq!(
        normalize_model(ProviderId::OpenRouter, "opencode-go/glm-5.3"),
        "opencode-go/glm-5.3",
        "only OpenCode strips its own prefix"
    );
}

#[test]
fn opencode_go_routes_each_model_family_to_its_api() {
    let mode = |m| api_mode(ProviderId::OpenCodeGo, m);
    assert_eq!(mode("deepseek-v4.1-flash"), ApiMode::ChatCompletions);
    assert_eq!(mode("glm-5.3"), ApiMode::ChatCompletions);
    assert_eq!(mode("kimi-k3"), ApiMode::ChatCompletions);
    assert_eq!(mode("claude-sonnet-5"), ApiMode::AnthropicMessages);
    assert_eq!(mode("minimax-m3"), ApiMode::AnthropicMessages);
    assert_eq!(mode("qwen3.8-max"), ApiMode::AnthropicMessages);
    assert_eq!(mode("union-alpha"), ApiMode::AnthropicMessages);
    assert_eq!(mode("opencode-go/minimax-m3"), ApiMode::AnthropicMessages);
    assert_eq!(mode("gpt-5.6-luna"), ApiMode::Responses);
    assert_eq!(mode("grok-4.5"), ApiMode::Responses);
    assert_eq!(mode("muse-spark-1.2-contributor"), ApiMode::Responses);
    // Other providers do not route by model.
    assert_eq!(
        api_mode(ProviderId::OpenRouter, "anthropic/claude-x"),
        ApiMode::ChatCompletions
    );
    assert_eq!(
        api_mode(ProviderId::Anthropic, "claude-x"),
        ApiMode::AnthropicMessages
    );
}

#[test]
fn opencode_base_urls_are_normalised_symmetrically() {
    let go = ProviderId::OpenCodeGo;
    let chat = ApiMode::ChatCompletions;
    let anth = ApiMode::AnthropicMessages;
    assert_eq!(
        normalize_base(go, chat, "https://opencode.ai/zen/go/v1"),
        "https://opencode.ai/zen/go/v1"
    );
    assert_eq!(
        normalize_base(go, anth, "https://opencode.ai/zen/go/v1/"),
        "https://opencode.ai/zen/go"
    );
    // A URL stored in anthropic form is healed for chat on the official host.
    assert_eq!(
        normalize_base(go, chat, "https://opencode.ai/zen/go"),
        "https://opencode.ai/zen/go/v1"
    );
    // The Zen relay path is healed to the Go relay.
    assert_eq!(
        normalize_base(go, chat, "https://opencode.ai/zen/v1"),
        "https://opencode.ai/zen/go/v1"
    );
    // Custom hosts (proxies) are left alone, apart from the anthropic strip.
    assert_eq!(
        normalize_base(go, chat, "http://127.0.0.1:9/proxy"),
        "http://127.0.0.1:9/proxy"
    );
    assert_eq!(
        normalize_base(go, anth, "http://127.0.0.1:9/proxy/v1"),
        "http://127.0.0.1:9/proxy"
    );
    // Other providers only lose a trailing slash.
    assert_eq!(
        normalize_base(
            ProviderId::OpenRouter,
            chat,
            "https://openrouter.ai/api/v1/"
        ),
        "https://openrouter.ai/api/v1"
    );
}

/// The Responses API lives under the same `/zen/go/v1` base as chat
/// completions, so it is normalised the same way.
#[test]
fn opencode_responses_base_urls_share_the_chat_base() {
    let go = ProviderId::OpenCodeGo;
    let resp = ApiMode::Responses;
    for stored in [
        "https://opencode.ai/zen/go/v1",
        "https://opencode.ai/zen/go/v1/",
        "https://opencode.ai/zen/go",
        "https://opencode.ai/zen/v1",
        "https://opencode.ai/zen",
    ] {
        assert_eq!(
            normalize_base(go, resp, stored),
            "https://opencode.ai/zen/go/v1",
            "{stored}"
        );
    }
    // Custom hosts are left alone; no Anthropic-style /v1 strip.
    assert_eq!(
        normalize_base(go, resp, "http://127.0.0.1:9/proxy/v1"),
        "http://127.0.0.1:9/proxy/v1"
    );
    let target = Target::new(go, "gpt-5.6-luna", Some("https://opencode.ai/zen/go"));
    assert_eq!(target.effective_base(), "https://opencode.ai/zen/go/v1");
    assert!(target.needs_session_header());
}

#[tokio::test]
async fn chat_models_use_chat_completions_with_bearer_auth() {
    let (url, seen) = mock(vec![("/v1/chat/completions", 200, chat_ok())]);
    let target = Target::new(
        ProviderId::OpenCodeGo,
        "opencode-go/glm-5.3",
        Some(&format!("{url}/v1")),
    );
    let provider = build(&target, "sk-test-key-123").unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let done = provider
        .complete(
            CompletionRequest::new(target.model.clone(), vec![Message::user("hi")]),
            tx,
        )
        .await
        .unwrap();
    assert_eq!(done.message.content, "OK");
    let req = &seen.lock().unwrap()[0];
    assert_eq!(req.method, "POST");
    assert_eq!(req.path, "/v1/chat/completions");
    assert_eq!(req.headers["authorization"], "Bearer sk-test-key-123");
    assert_eq!(
        req.body["model"], "glm-5.3",
        "model id sent as the bare slug"
    );
}

#[tokio::test]
async fn anthropic_routed_models_use_messages_with_x_api_key() {
    let (url, seen) = mock(vec![("/v1/messages", 200, anthropic_ok())]);
    // Configured with the /v1 base, as for chat: the adapter must strip it.
    let target = Target::new(
        ProviderId::OpenCodeGo,
        "minimax-m3",
        Some(&format!("{url}/v1")),
    );
    assert_eq!(target.mode(), ApiMode::AnthropicMessages);
    assert_eq!(target.effective_base(), url);
    let provider = build(&target, "key-abc").unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let done = provider
        .complete(
            CompletionRequest::new(target.model.clone(), vec![Message::user("hi")]),
            tx,
        )
        .await
        .unwrap();
    assert_eq!(done.message.content, "OK");
    let req = &seen.lock().unwrap()[0];
    assert_eq!(req.path, "/v1/messages", "no doubled /v1");
    assert_eq!(req.headers["x-api-key"], "key-abc");
    assert_eq!(req.headers["anthropic-version"], "2023-06-01");
    assert!(!req.headers.contains_key("authorization"));
    assert_eq!(req.body["model"], "minimax-m3");
}

/// OpenCode's relay answers 400 `MissingSessionID` without this header.
#[tokio::test]
async fn opencode_requests_carry_a_stable_per_conversation_session_header() {
    const H: &str = "x-opencode-session";
    let (url, seen) = mock(vec![
        ("/v1/chat/completions", 200, chat_ok()),
        ("/v1/messages", 200, anthropic_ok()),
        ("/v1/responses", 200, responses_ok()),
    ]);
    let ask = |model: &'static str, conversation: Option<&'static str>| {
        let target = Target::new(ProviderId::OpenCodeGo, model, Some(&format!("{url}/v1")));
        async move {
            let provider = build(&target, "k").unwrap();
            let mut request =
                CompletionRequest::new(target.model.clone(), vec![Message::user("hi")]);
            request.conversation = conversation.map(str::to_string);
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            provider.complete(request, tx).await.unwrap();
        }
    };
    ask("glm-5.3", Some("20261122-session-a")).await;
    ask("glm-5.3", Some("20261122-session-a")).await;
    ask("minimax-m3", Some("20261122-session-a")).await;
    ask("glm-5.3", Some("20261122-session-b")).await;
    ask("glm-5.3", None).await;
    ask("gpt-5.6-luna", Some("20261122-session-a")).await;

    let (paths, values): (Vec<String>, Vec<String>) = seen
        .lock()
        .unwrap()
        .iter()
        .map(|r| (r.path.clone(), r.headers[H].clone()))
        .unzip();
    assert_eq!(paths[2], "/v1/messages", "Anthropic-routed model");
    assert_eq!(paths[5], "/v1/responses", "Responses-routed model");
    assert_eq!(values[0], values[1], "same conversation, same backend");
    assert_eq!(values[0], values[2], "both API modes use the same key");
    assert_eq!(values[0], values[5], "and so does the Responses API");
    assert_ne!(values[0], values[3], "different conversations differ");
    assert!(values[4].starts_with("oscar-oneshot-"), "{}", values[4]);
    assert!(
        values.iter().all(|v| !v.contains("session")),
        "the local session id is not sent verbatim: {values:?}"
    );

    let (url, seen) = mock(vec![("/chat/completions", 200, chat_ok())]);
    let target = Target::new(ProviderId::OpenRouter, "z-ai/glm-5.3", Some(&url));
    let mut request = CompletionRequest::new(target.model.clone(), vec![Message::user("hi")]);
    request.conversation = Some("s".into());
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    build(&target, "k")
        .unwrap()
        .complete(request, tx)
        .await
        .unwrap();
    assert!(
        !seen.lock().unwrap()[0].headers.contains_key(H),
        "OpenRouter gets no OpenCode header"
    );

    let compat = Target::new(
        ProviderId::OpenAiCompatible,
        "glm-5.3",
        Some("https://opencode.ai/zen/go/v1"),
    );
    assert!(
        compat.needs_session_header(),
        "keyed on the host as well as the id"
    );
}

/// OpenCode Go takes a reasoning effort at the levels each model lists in
/// Go's model list: `reasoning_effort` over chat completions,
/// `output_config.effort` or the thinking switch over the messages API,
/// `reasoning.effort` over the Responses API. A level the model does not
/// list goes as the nearest one it does; a model with none is sent none.
#[tokio::test]
async fn opencode_go_gets_the_reasoning_levels_each_model_lists() {
    use oscar_core::ReasoningEffort::{self, High, Low, Max, Medium};
    let (url, seen) = mock(vec![
        ("/v1/chat/completions", 200, chat_ok()),
        ("/v1/messages", 200, anthropic_ok()),
        ("/v1/responses", 200, responses_ok()),
    ]);
    let ask = |model: &'static str, effort: Option<ReasoningEffort>| {
        let target = Target::new(ProviderId::OpenCodeGo, model, Some(&format!("{url}/v1")));
        let seen = seen.clone();
        async move {
            let mut request =
                CompletionRequest::new(target.model.clone(), vec![Message::user("hi")]);
            request.reasoning = effort;
            let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
            build(&target, "k")
                .unwrap()
                .complete(request, tx)
                .await
                .unwrap();
            let last = seen.lock().unwrap().last().cloned().unwrap();
            (last.path, last.body)
        }
    };

    // Chat completions: the nearest listed level (GLM has low, high, max).
    let (path, body) = ask("glm-5.3", Some(Medium)).await;
    assert!(path.ends_with("/chat/completions"), "{path}");
    assert_eq!(body["reasoning_effort"], "high", "{body}");
    let (_, body) = ask("glm-5.3", Some(oscar_core::ReasoningEffort::None)).await;
    assert_eq!(body["reasoning_effort"], "low", "GLM always thinks");
    let (_, body) = ask("kimi-k3", Some(Low)).await;
    assert_eq!(body["reasoning_effort"], "max", "K3 lists only max");
    let (_, body) = ask("mimo-v2.6-pro", Some(High)).await;
    assert!(body.get("reasoning_effort").is_none(), "no levels: {body}");
    let (_, body) = ask("glm-5.3", None).await;
    assert!(
        body.get("reasoning_effort").is_none(),
        "nothing asked: {body}"
    );

    // Messages API: output_config.effort, or the thinking switch.
    let (path, body) = ask("minimax-m4", Some(Low)).await;
    assert!(path.ends_with("/v1/messages"), "{path}");
    assert_eq!(body["output_config"]["effort"], "low", "{body}");
    assert!(body.get("thinking").is_none(), "{body}");
    let (_, body) = ask("minimax-m3", Some(High)).await;
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert!(body.get("output_config").is_none(), "{body}");
    let (_, body) = ask("qwen3.8-flash", Some(oscar_core::ReasoningEffort::None)).await;
    assert_eq!(body["thinking"]["type"], "disabled", "{body}");
    let (_, body) = ask("minimax-m4", None).await;
    assert!(
        body.get("output_config").is_none() && body.get("thinking").is_none(),
        "nothing asked: {body}"
    );
    // Claude on Go keeps Claude's own thinking settings.
    let (_, body) = ask("claude-haiku-5-5", Some(High)).await;
    assert_eq!(body["thinking"]["type"], "adaptive", "{body}");
    assert_eq!(body["output_config"]["effort"], "high", "{body}");

    // Responses API: the listed level, not OpenAI's mapping.
    let (path, body) = ask("gpt-6-luna", Some(Max)).await;
    assert!(path.ends_with("/v1/responses"), "{path}");
    assert_eq!(body["reasoning"]["effort"], "max", "{body}");
    let (_, body) = ask("grok-4.7", Some(oscar_core::ReasoningEffort::None)).await;
    assert_eq!(body["reasoning"]["effort"], "low", "{body}");
}

#[tokio::test]
async fn responses_only_models_use_the_responses_api_without_falling_back() {
    let (url, seen) = mock(vec![
        ("/v1/responses", 200, responses_ok()),
        ("/v1/chat/completions", 200, chat_ok()),
    ]);
    let target = Target::new(
        ProviderId::OpenCodeGo,
        "opencode-go/gpt-5.6-luna",
        Some(&format!("{url}/v1")),
    );
    assert_eq!(target.mode(), ApiMode::Responses);
    assert_eq!(target.effective_base(), format!("{url}/v1"));
    let provider = build(&target, "key-xyz").unwrap();
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let done = provider
        .complete(
            CompletionRequest::new(target.model.clone(), vec![Message::user("hi")]),
            tx,
        )
        .await
        .unwrap();
    assert_eq!(done.message.content, "OK");
    let req = &seen.lock().unwrap()[0];
    assert_eq!(req.path, "/v1/responses", "never chat completions");
    assert_eq!(req.headers["authorization"], "Bearer key-xyz");
    assert_eq!(req.body["model"], "gpt-5.6-luna");
    assert_eq!(req.body["store"], false);
}

/// The error type stays for any API surface Oscar does not implement.
#[test]
fn the_unsupported_error_names_the_api_surface() {
    let target = Target::new(ProviderId::OpenCodeGo, "gpt-5.6-luna", None);
    match oscar_providers::registry::unsupported(&target) {
        ProviderError::Unsupported {
            provider,
            model,
            reason,
        } => {
            assert_eq!(provider, "opencode-go");
            assert_eq!(model, "gpt-5.6-luna");
            assert!(reason.contains("responses API"), "{reason}");
        }
        other => panic!("wrong error: {other}"),
    }
    assert!(ApiMode::Responses.supported());
    assert_eq!(ApiMode::Responses.label(), "responses");
}

#[tokio::test]
async fn provider_errors_name_the_provider_and_hide_the_key() {
    let (url, _) = mock(vec![(
        "/chat/completions",
        401,
        r#"{"error":"invalid key sk-or-v1-SECRETSECRETSECRET1234"}"#.into(),
    )]);
    let target = Target::new(ProviderId::OpenRouter, "z-ai/glm-5.3", Some(&url));
    let err = verify(&target, "sk-or-v1-SECRETSECRETSECRET1234")
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("openrouter"), "{err}");
    assert!(err.contains("401"), "{err}");
    assert!(!err.contains("SECRETSECRETSECRET"), "key leaked: {err}");
}

#[tokio::test]
async fn verify_sends_one_small_request_with_a_tool_definition() {
    let (url, seen) = mock(vec![("/chat/completions", 200, chat_ok())]);
    let target = Target::new(ProviderId::OpenRouter, "z-ai/glm-5.3", Some(&url));
    verify(&target, "k").await.unwrap();
    let req = &seen.lock().unwrap()[0];
    assert_eq!(req.body["model"], "z-ai/glm-5.3");
    assert_eq!(req.body["max_tokens"], 16);
    assert_eq!(req.body["tools"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn the_catalogue_is_live_then_cached_then_static() {
    let dir = oscar_testkit::TempDir::new("catalog");
    let models = serde_json::json!({"data": [
        {"id": "opencode-go/deepseek-v4.1-flash"},
        {"id": "glm-5.3"},
        {"id": "minimax-m3"},
        {"id": "gpt-5.6-luna"}
    ]})
    .to_string();
    let (url, seen) = mock(vec![("/v1/models", 200, models)]);
    let base = format!("{url}/v1");

    let live = catalog(
        ProviderId::OpenCodeGo,
        Some(&base),
        Some("k"),
        Some(&dir),
        false,
    )
    .await;
    assert_eq!(live.source, CatalogSource::Live);
    let ids: Vec<&str> = live.entries.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "deepseek-v4.1-flash",
            "glm-5.3",
            "minimax-m3",
            "gpt-5.6-luna"
        ]
    );
    assert_eq!(live.find("gpt-5.6-luna").unwrap().mode, ApiMode::Responses);
    assert!(live.find("gpt-5.6-luna").unwrap().usable());
    assert_eq!(live.find("gpt-5.6-luna").unwrap().problem(), None);
    assert_eq!(
        live.find("minimax-m3").unwrap().mode,
        ApiMode::AnthropicMessages
    );
    assert_eq!(seen.lock().unwrap()[0].headers["authorization"], "Bearer k");

    // Within the TTL the cache answers; the server is not asked again.
    let cached = catalog(
        ProviderId::OpenCodeGo,
        Some(&base),
        Some("k"),
        Some(&dir),
        false,
    )
    .await;
    assert_eq!(cached.source, CatalogSource::Cache);
    assert_eq!(seen.lock().unwrap().len(), 1);

    // Unreachable endpoint, no cache: static seeds, with a note saying why.
    let dead = "http://127.0.0.1:9/v1";
    let fallback = catalog(ProviderId::OpenCodeGo, Some(dead), Some("k"), None, false).await;
    assert_eq!(fallback.source, CatalogSource::Static);
    assert!(fallback.find("deepseek-v4.1-flash").is_some());
    assert!(fallback.note.unwrap().contains("unavailable"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn openrouter_tool_support_comes_from_supported_parameters() {
    let models = serde_json::json!({"data": [
        {"id": "z-ai/glm-5.3", "supported_parameters": ["tools", "temperature"]},
        {"id": "some/text-only", "supported_parameters": ["temperature"]},
        {"id": "vendor/unknown"}
    ]})
    .to_string();
    let (url, _) = mock(vec![("/models", 200, models)]);
    let cat = catalog(ProviderId::OpenRouter, Some(&url), None, None, true).await;
    assert_eq!(cat.find("z-ai/glm-5.3").unwrap().tools, Some(true));
    let text_only = cat.find("some/text-only").unwrap();
    assert_eq!(text_only.tools, Some(false));
    assert_eq!(text_only.problem(), Some("does not accept tool calls"));
    assert_eq!(cat.find("vendor/unknown").unwrap().tools, None);
    assert!(cat.find("vendor/unknown").unwrap().usable());
}

#[tokio::test]
async fn image_input_comes_from_the_catalogue_modalities_and_is_cached() {
    let dir = oscar_testkit::TempDir::new("catalog-vision");
    let models = serde_json::json!({"data": [
        {"id": "vendor/sees", "architecture": {"input_modalities": ["text", "image"]}},
        {"id": "vendor/reads", "architecture": {"input_modalities": ["text"]}},
        {"id": "vendor/dev", "modalities": {"input": ["text", "image", "audio"]}},
        {"id": "vendor/unknown"}
    ]})
    .to_string();
    let (url, _) = mock(vec![("/models", 200, models)]);
    let cat = catalog(ProviderId::OpenRouter, Some(&url), None, Some(&dir), true).await;
    assert_eq!(cat.find("vendor/sees").unwrap().vision, Some(true));
    assert_eq!(cat.find("vendor/reads").unwrap().vision, Some(false));
    assert_eq!(cat.find("vendor/dev").unwrap().vision, Some(true));
    assert_eq!(cat.find("vendor/unknown").unwrap().vision, None);

    // The cache keeps it, and can be read without any request.
    let cached = oscar_providers::cached_catalog(ProviderId::OpenRouter, Some(&url), &dir).unwrap();
    assert_eq!(cached.find("vendor/sees").unwrap().vision, Some(true));
    assert_eq!(cached.find("vendor/reads").unwrap().vision, Some(false));
    assert!(oscar_providers::cached_catalog(ProviderId::OpenCodeGo, None, &dir).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn image_types_in_opencode_go_lists_are_image_input() {
    // OpenCode's lists name file types, not the word "image".
    let models = serde_json::json!({"data": [
        {"id": "deepseek-v4.1-flash", "type": "chat",
         "modalities": {"input": ["text", "image/jpeg", "image/png"], "output": ["text"]},
         "limit": {"context": 1000000, "output": 384000}},
        {"id": "glm-5.3", "type": "chat",
         "modalities": {"input": ["text"], "output": ["text"]}},
        {"id": "gemini-4-argon", "type": "chat",
         "modalities": {"input": ["text", "video/mp4", "image/webp", "application/pdf"]}}
    ]})
    .to_string();
    let (url, _) = mock(vec![("/models", 200, models)]);
    let cat = catalog(ProviderId::OpenCodeGo, Some(&url), None, None, true).await;
    let flash = cat.find("deepseek-v4.1-flash").unwrap();
    assert_eq!(flash.vision, Some(true));
    assert_eq!(
        flash.context,
        Some(1_000_000),
        "models.dev-style limit.context"
    );
    assert_eq!(cat.find("glm-5.3").unwrap().vision, Some(false));
    assert_eq!(cat.find("gemini-4-argon").unwrap().vision, Some(true));
}

#[tokio::test]
async fn a_model_the_provider_list_no_longer_has_is_retired() {
    let dir = oscar_testkit::TempDir::new("catalog-retired");
    let none_yet = oscar_providers::retired(ProviderId::OpenCodeGo, None, "glm-5", &dir);
    assert!(!none_yet, "no list yet: nothing to tell");
    let models = serde_json::json!({"data": [
        {"id": "deepseek-v4.1-flash"}, {"id": "glm-5.3"}
    ]})
    .to_string();
    let (url, _) = mock(vec![("/models", 200, models)]);
    catalog(ProviderId::OpenCodeGo, Some(&url), None, Some(&dir), true).await;
    let retired = |model| oscar_providers::retired(ProviderId::OpenCodeGo, Some(&url), model, &dir);
    assert!(retired("glm-5"));
    assert!(!retired("deepseek-v4.1-flash"));
    assert!(
        !retired("opencode-go/glm-5.3"),
        "named with the provider's prefix"
    );
}

#[tokio::test]
async fn the_api_an_opencode_list_names_wins_over_the_family_guess() {
    use oscar_providers::{ApiMode, Target};
    let dir = oscar_testkit::TempDir::new("catalog-apis");
    // As OpenCode Go lists them: the recommended API and every API served.
    let models = serde_json::json!({"data": [
        {"id": "subq-savant-1.4-free", "recommended_api": "responses",
         "api": {"responses": {}}},
        {"id": "minimax-m3.1-flash", "recommended_api": "chat-completions",
         "api": {"chat-completions": {}}},
        {"id": "claude-haiku-5-5", "recommended_api": "messages",
         "api": {"messages": {}, "chat-completions": {}}},
        {"id": "gemini-4-argon", "recommended_api": "interactions",
         "api": {"generate-content": {}, "interactions": {}}},
        {"id": "deepseek-v4.1-flash"}
    ]})
    .to_string();
    let (url, _) = mock(vec![("/models", 200, models)]);
    let cat = catalog(ProviderId::OpenCodeGo, Some(&url), None, Some(&dir), true).await;
    let mode = |id: &str| cat.find(id).unwrap().mode;
    // Not a family with an API of its own: chat completions was guessed,
    // but only the Responses API serves it.
    assert_eq!(mode("subq-savant-1.4-free"), ApiMode::Responses);
    // The family's API (Anthropic messages) does not serve this one.
    assert_eq!(mode("minimax-m3.1-flash"), ApiMode::ChatCompletions);
    // The family's API serves it: kept.
    assert_eq!(mode("claude-haiku-5-5"), ApiMode::AnthropicMessages);
    // Only APIs Oscar does not speak, or nothing said: the family's.
    assert_eq!(mode("gemini-4-argon"), ApiMode::ChatCompletions);
    assert_eq!(mode("deepseek-v4.1-flash"), ApiMode::ChatCompletions);

    // The cache keeps them, and a request target built with them follows.
    let cached = oscar_providers::cached_catalog(ProviderId::OpenCodeGo, Some(&url), &dir).unwrap();
    let apis = cached.find("subq-savant-1.4-free").unwrap().apis.clone();
    assert_eq!(apis, vec![ApiMode::Responses]);
    let target = Target::new(ProviderId::OpenCodeGo, "subq-savant-1.4-free", None);
    assert_eq!(
        target.mode(),
        ApiMode::ChatCompletions,
        "without the list: the guess"
    );
    assert_eq!(target.with_listed_apis(apis).mode(), ApiMode::Responses);

    // A cache an older version wrote (no form, image input misread) is not
    // trusted: it is fetched again.
    let file = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("models-opencode-go-")
        })
        .unwrap();
    let mut old: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    old.as_object_mut().unwrap().remove("format");
    std::fs::write(&file, old.to_string()).unwrap();
    assert!(oscar_providers::cached_catalog(ProviderId::OpenCodeGo, Some(&url), &dir).is_none());
}

#[test]
fn the_family_rule_knows_only_the_well_known() {
    use oscar_providers::vision_rule;
    assert_eq!(vision_rule("anthropic/claude-sonnet-4.6"), Some(true));
    assert_eq!(vision_rule("gpt-4o-mini"), Some(true));
    assert_eq!(vision_rule("qwen2.5-vl-72b"), Some(true));
    assert_eq!(vision_rule("gpt-3.5-turbo"), Some(false));
    assert_eq!(vision_rule("deepseek/deepseek-r1"), Some(false));
    assert_eq!(vision_rule("glm-5.3"), None);
    assert_eq!(vision_rule("kimi-k3"), None);
}

#[test]
fn a_model_name_with_a_multi_byte_character_is_kept() {
    for id in ProviderId::ALL {
        for model in ["opencode-gé/x", "é", "日本/model", "opencodé", "models/é"] {
            let _ = normalize_model(id, model);
        }
    }
}

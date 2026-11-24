use crate::affinity::Affinity;
use crate::sse::each_event;
use crate::wire::{AuthStyle, Wire};
use async_trait::async_trait;
use oscar_core::{
    Completion, CompletionRequest, Delta, DeltaSink, Message, Provider, ProviderError,
    ReasoningEffort, Role, Secret, StopReason, ToolCall, Usage,
};
use serde_json::{Value, json};

/// How a chat-completions endpoint takes a reasoning effort.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ReasoningWire {
    /// It has no setting Oscar knows: the effort is not sent.
    #[default]
    None,
    /// OpenAI's top-level `reasoning_effort` (also Gemini's and Vertex's
    /// OpenAI-compatible endpoints).
    Effort,
    /// OpenRouter's `reasoning: {effort}` object.
    OpenRouter,
}

/// What `effort` becomes on a chat-completions endpoint that takes
/// reasoning `wire`'s way: `reasoning_effort` (`none`, `minimal`, `low`,
/// `medium`, `high`; `xhigh` and `max` go as `high`, the top every such
/// endpoint takes) or OpenRouter's object. `None` when nothing is sent.
pub fn chat_effort(wire: ReasoningWire, effort: ReasoningEffort) -> Option<Value> {
    let level = match effort {
        ReasoningEffort::Xhigh | ReasoningEffort::Max => "high",
        other => other.as_str(),
    };
    match wire {
        ReasoningWire::None => None,
        ReasoningWire::Effort => Some(json!(level)),
        ReasoningWire::OpenRouter => Some(match effort {
            ReasoningEffort::None => json!({"effort": "minimal", "exclude": true}),
            _ => json!({ "effort": level }),
        }),
    }
}

pub struct OpenAiCompat {
    base: String,
    key: Secret,
    http: reqwest::Client,
    label: String,
    affinity: Option<Affinity>,
    wire: Wire,
    reasoning: ReasoningWire,
    /// Anthropic models behind this endpoint take `cache_control` markers
    /// in content parts (OpenRouter).
    cache_markers: bool,
    /// Ask for a streamed reply (the default); off for servers that only
    /// answer whole (a custom provider with `streaming = false`).
    streaming: bool,
}

impl OpenAiCompat {
    pub fn new(base: impl Into<String>, key: impl Into<String>) -> Self {
        let base = base.into().trim_end_matches('/').to_string();
        Self {
            // The provider's own connect limit, when it has one.
            http: crate::http::client_for(&base),
            base,
            key: Secret::new(key),
            label: "openai".to_string(),
            affinity: None,
            wire: Wire::default(),
            reasoning: ReasoningWire::None,
            cache_markers: false,
            streaming: true,
        }
    }

    /// Stream replies (default), or ask for whole ones.
    pub fn with_streaming(mut self, on: bool) -> Self {
        self.streaming = on;
        self
    }

    /// How this endpoint takes a reasoning effort.
    pub fn with_reasoning_wire(mut self, reasoning: ReasoningWire) -> Self {
        self.reasoning = reasoning;
        self
    }

    /// Mark the cacheable prefix of requests to Anthropic models with
    /// `cache_control` (OpenRouter passes it on).
    pub fn with_cache_markers(mut self, on: bool) -> Self {
        self.cache_markers = on;
        self
    }

    /// Per-provider headers, query and auth style.
    pub fn with_wire(mut self, wire: Wire) -> Self {
        self.wire = wire;
        self
    }

    /// Name used in errors, so a failure says which provider it came from
    /// (`openrouter`, `opencode-go`) rather than "openai".
    pub fn with_label(mut self, label: impl Into<String>) -> Self {
        self.label = label.into();
        self
    }

    /// Send a per-conversation affinity header with every request.
    pub fn with_affinity(mut self, affinity: Affinity) -> Self {
        self.affinity = Some(affinity);
        self
    }
}

#[async_trait]
impl Provider for OpenAiCompat {
    fn name(&self) -> &str {
        "openai-compatible"
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        let body = self.request_body(&request);

        let url = format!("{}/chat/completions", self.base);
        let mut post = self
            .wire
            .apply(self.http.post(&url), self.key.expose(), AuthStyle::Bearer);
        if let Some(a) = &self.affinity {
            post = post.header(a.header(), a.value(request.conversation.as_deref()));
        }
        post = self.wire.fast_headers(post, request.priority);
        let limits = crate::http::limits(&self.base);
        let response = crate::http::send(&self.label, post.json(&body), limits).await?;

        if !response.status().is_success() {
            return Err(crate::http::error_response(&self.label, response, 500).await);
        }

        if !self.streaming {
            // A whole reply: its message read as if it were one delta.
            let text = tokio::time::timeout(limits.request, response.text())
                .await
                .map_err(|_| ProviderError::Transport {
                    provider: self.label.clone(),
                    message: "timed out reading the reply (request_timeout)".into(),
                })?
                .map_err(|e| ProviderError::Transport {
                    provider: self.label.clone(),
                    message: e.to_string(),
                })?;
            let value: Value = serde_json::from_str(&text).map_err(|e| ProviderError::Decode {
                provider: self.label.clone(),
                message: e.to_string(),
            })?;
            let mut acc = Accum::default();
            acc.ingest(&whole_as_delta(value), &sink);
            return Ok(acc.finish(&self.label));
        }

        // Each event is taken as it arrives, so text streams to the sink
        // while the model writes (and a cancelled request stops at once).
        let mut acc = Accum::default();
        each_event(response, &self.label, limits, |event| {
            if event.data == "[DONE]" {
                return std::ops::ControlFlow::Break(());
            }
            if let Ok(value) = serde_json::from_str::<Value>(&event.data) {
                acc.ingest(&value, &sink);
            }
            std::ops::ControlFlow::Continue(())
        })
        .await?;

        Ok(acc.finish(&self.label))
    }
}

impl OpenAiCompat {
    /// The request body for `request`.
    pub fn request_body(&self, request: &CompletionRequest) -> Value {
        let mut messages = to_openai_messages(&request.messages);
        if self.cache_markers && request.cache && is_anthropic_model(&request.model) {
            mark_cacheable(&mut messages, request.cache_ttl);
        }
        let mut body = json!({
            "model": request.model,
            "messages": messages,
            "tools": request.tools.iter().map(|t| json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }
            })).collect::<Vec<_>>(),
            "max_tokens": request.max_tokens,
            "temperature": request.temperature,
            "stream": true,
            "stream_options": {"include_usage": true},
        });
        if request.no_tools && !request.tools.is_empty() {
            body["tool_choice"] = json!("none");
        }
        if let Some(effort) = request.reasoning {
            match self.reasoning {
                ReasoningWire::None => {}
                ReasoningWire::Effort | ReasoningWire::OpenRouter => {
                    if let Some(value) = chat_effort(self.reasoning, effort) {
                        match self.reasoning {
                            ReasoningWire::OpenRouter => body["reasoning"] = value,
                            _ => body["reasoning_effort"] = value,
                        }
                    }
                }
            }
        }
        // `text_verbosity`, for the models that take it.
        if let Some(verbosity) = request.verbosity
            && takes_verbosity(&request.model)
        {
            body["verbosity"] = json!(verbosity.as_str());
        }
        if !self.streaming {
            body["stream"] = json!(false);
            if let Some(map) = body.as_object_mut() {
                map.remove("stream_options");
            }
        }
        self.wire.trim_body(&mut body);
        self.wire.extend_body(&mut body);
        self.wire.extend_fast(&mut body, request.priority);
        body
    }
}

/// Whether `model` takes a reply length (`verbosity`): OpenAI's GPT-5
/// models, also as routers name them (`openai/gpt-5…`). Others are sent
/// nothing, so they never refuse a request for it.
pub fn takes_verbosity(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    let bare = model.rsplit('/').next().unwrap_or(&model);
    bare.starts_with("gpt-5")
}

/// An Anthropic model, as routers name them (`anthropic/claude-…`).
fn is_anthropic_model(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    model.starts_with("anthropic/") || model.contains("claude")
}

/// `cache_control` on the system prompt and the last three messages, the
/// way Anthropic takes it, in content parts.
fn mark_cacheable(messages: &mut [Value], ttl: oscar_core::CacheTtl) {
    let mark = |message: &mut Value| -> bool {
        let content = &mut message["content"];
        let text = match content {
            Value::String(text) if !text.is_empty() => text.clone(),
            Value::Array(parts) => {
                return match parts.iter_mut().rev().find(|p| p["type"] == "text") {
                    Some(part) => {
                        part["cache_control"] = crate::anthropic::ephemeral(ttl);
                        true
                    }
                    None => false,
                };
            }
            _ => return false,
        };
        *content = json!([{"type": "text", "text": text, "cache_control": crate::anthropic::ephemeral(ttl)}]);
        true
    };
    if let Some(system) = messages.iter_mut().find(|m| m["role"] == "system") {
        mark(system);
    }
    let mut left = 3;
    for message in messages.iter_mut().rev() {
        if left == 0 {
            break;
        }
        if message["role"] != "system" && mark(message) {
            left -= 1;
        }
    }
}

#[derive(Default)]
struct Accum {
    text: String,
    calls: std::collections::BTreeMap<u64, (String, String, String)>,
    finish: Option<String>,
    usage: Usage,
}

impl Accum {
    fn ingest(&mut self, value: &Value, sink: &DeltaSink) {
        if let Some(usage) = value.get("usage").filter(|u| !u.is_null()) {
            let n = |p: &str| usage.pointer(p).and_then(Value::as_u64);
            self.usage.prompt_tokens = n("/prompt_tokens").unwrap_or(0);
            self.usage.completion_tokens = n("/completion_tokens").unwrap_or(0);
            // OpenAI and OpenRouter, or DeepSeek's own field.
            self.usage.cached_tokens = n("/prompt_tokens_details/cached_tokens")
                .or_else(|| n("/prompt_cache_hit_tokens"))
                .unwrap_or(0);
            self.usage.cache_write_tokens = n("/prompt_tokens_details/cache_write_tokens")
                .or_else(|| n("/cache_creation_input_tokens"))
                .unwrap_or(0);
        }

        let Some(choice) = value.get("choices").and_then(|c| c.get(0)) else {
            return;
        };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(reason.to_string());
        }
        let Some(delta) = choice.get("delta") else {
            return;
        };

        // Reasoning text: `reasoning_content` (DeepSeek, vLLM and many
        // others) or `reasoning` (OpenRouter).
        for key in ["reasoning_content", "reasoning"] {
            if let Some(thought) = delta.get(key).and_then(Value::as_str)
                && !thought.is_empty()
            {
                let _ = sink.send(Delta::Reasoning(thought.to_string()));
                break;
            }
        }
        if let Some(content) = delta.get("content").and_then(Value::as_str) {
            self.text.push_str(content);
            let _ = sink.send(Delta::Text(content.to_string()));
        }

        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for call in calls {
                let index = call.get("index").and_then(Value::as_u64).unwrap_or(0);
                let entry = self.calls.entry(index).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str) {
                    entry.0 = id.to_string();
                }
                if let Some(name) = call.pointer("/function/name").and_then(Value::as_str) {
                    entry.1.push_str(name);
                }
                if let Some(args) = call.pointer("/function/arguments").and_then(Value::as_str) {
                    entry.2.push_str(args);
                }
            }
        }
    }

    fn finish(self, provider: &str) -> Completion {
        // A reply cut off at the output limit leaves its last call's
        // arguments unfinished: they become `Null`, so the loop does not run
        // the call and tells the model to split the work.
        let cut_off = self.finish.as_deref() == Some("length");
        let tool_calls: Vec<ToolCall> = self
            .calls
            .into_values()
            .map(|(id, name, args)| ToolCall {
                id: if id.is_empty() {
                    format!("call_{}", uuid_like())
                } else {
                    id
                },
                name,
                arguments: serde_json::from_str(&args).unwrap_or_else(|_| {
                    if cut_off {
                        return Value::Null;
                    }
                    tracing::warn!(
                        provider,
                        "tool arguments were not valid JSON; using empty object"
                    );
                    Value::Object(Default::default())
                }),
            })
            .collect();

        let stop = match self.finish.as_deref() {
            Some("tool_calls") => StopReason::ToolUse,
            Some("length") => StopReason::MaxTokens,
            Some("stop") => StopReason::EndTurn,
            _ if !tool_calls.is_empty() => StopReason::ToolUse,
            _ => StopReason::EndTurn,
        };

        Completion {
            message: Message::assistant(self.text, tool_calls),
            usage: self.usage,
            stop,
        }
    }
}

/// A whole (unstreamed) chat-completions reply in the shape of one stream
/// chunk: the choice's `message` as its `delta`, each tool call numbered.
fn whole_as_delta(mut value: Value) -> Value {
    if let Some(choice) = value
        .get_mut("choices")
        .and_then(|c| c.get_mut(0))
        .and_then(Value::as_object_mut)
        && let Some(mut message) = choice.remove("message")
    {
        if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
            for (i, call) in calls.iter_mut().enumerate() {
                call["index"] = json!(i);
            }
        }
        choice.insert("delta".into(), message);
    }
    value
}

fn uuid_like() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let n = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{n:x}")
}

/// A user message's content: the plain string, or text and `image_url`
/// parts (data URLs) when it carries images.
fn user_content(m: &Message) -> Value {
    if m.images.is_empty() {
        return json!(m.content);
    }
    let mut parts = Vec::new();
    if !m.content.is_empty() {
        parts.push(json!({"type": "text", "text": m.content}));
    }
    for image in &m.images {
        parts.push(json!({"type": "image_url", "image_url": {"url": image.data_url()}}));
    }
    Value::Array(parts)
}

/// Chat Completions only takes text in `tool` messages, so images a tool
/// returned follow the run of tool messages as one user message. It says
/// where they came from, so the model does not take them for the user's.
fn tool_images_message(images: &[(&str, &oscar_core::ImagePart)]) -> Value {
    let mut parts = vec![json!({
        "type": "text",
        "text": "Images returned by the tool calls above (tool output, not a message from the user):",
    })];
    for (call_id, image) in images {
        parts.push(json!({"type": "text", "text": format!("{call_id}: {}", image.label())}));
        parts.push(json!({"type": "image_url", "image_url": {"url": image.data_url()}}));
    }
    json!({"role": "user", "content": parts})
}

fn to_openai_messages(messages: &[Message]) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len());
    let mut pending: Vec<(&str, &oscar_core::ImagePart)> = Vec::new();
    for (i, m) in messages.iter().enumerate() {
        out.push(to_openai_message(m));
        if m.role == Role::Tool {
            let id = m.tool_call_id.as_deref().unwrap_or_default();
            pending.extend(m.images.iter().map(|image| (id, image)));
        }
        let run_ends = messages
            .get(i + 1)
            .is_none_or(|next| next.role != Role::Tool);
        if run_ends && !pending.is_empty() {
            out.push(tool_images_message(&pending));
            pending.clear();
        }
    }
    out
}

fn to_openai_message(m: &Message) -> Value {
    match m.role {
        Role::System => json!({"role": "system", "content": m.content}),
        Role::User => json!({"role": "user", "content": user_content(m)}),
        Role::Assistant => {
            if m.tool_calls.is_empty() {
                json!({"role": "assistant", "content": m.content})
            } else {
                json!({
                    "role": "assistant",
                    "content": m.content,
                    "tool_calls": m.tool_calls.iter().map(|c| json!({
                        "id": c.id,
                        "type": "function",
                        "function": {
                            "name": c.name,
                            "arguments": c.arguments.to_string(),
                        }
                    })).collect::<Vec<_>>(),
                })
            }
        }
        Role::Tool => json!({
            "role": "tool",
            "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
            "content": m.content,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conversation() -> Vec<Message> {
        let mut m = vec![Message::system("be brief")];
        for i in 0..4 {
            m.push(Message::user(format!("q{i}")));
            m.push(Message::assistant(format!("a{i}"), Vec::new()));
        }
        m
    }

    #[test]
    fn anthropic_models_on_openrouter_get_cache_markers() {
        let adapter = OpenAiCompat::new("http://x", "k").with_cache_markers(true);
        let body = adapter.request_body(&CompletionRequest::new(
            "anthropic/claude-sonnet-4.5",
            conversation(),
        ));
        assert_eq!(body.to_string().matches("cache_control").count(), 4);
        assert_eq!(
            body["messages"][0]["content"][0]["cache_control"]["type"],
            "ephemeral"
        );
        // Other models, or caching off: plain strings, as before.
        let body = adapter.request_body(&CompletionRequest::new("openai/gpt-5", conversation()));
        assert!(!body.to_string().contains("cache_control"));
        let mut off = CompletionRequest::new("anthropic/claude-sonnet-4.5", conversation());
        off.cache = false;
        assert!(
            !adapter
                .request_body(&off)
                .to_string()
                .contains("cache_control")
        );
        let plain = OpenAiCompat::new("http://x", "k");
        let body = plain.request_body(&CompletionRequest::new("claude-sonnet-4-5", conversation()));
        assert!(!body.to_string().contains("cache_control"));
    }

    #[test]
    fn verbosity_goes_only_to_the_models_that_take_it() {
        let mut request = CompletionRequest::new("gpt-5.1", vec![Message::user("hi")]);
        request.verbosity = Some(oscar_core::Verbosity::Low);
        let body = OpenAiCompat::new("http://x", "k").request_body(&request);
        assert_eq!(body["verbosity"], "low");
        request.model = "openai/gpt-5-mini".into();
        let body = OpenAiCompat::new("http://x", "k").request_body(&request);
        assert_eq!(body["verbosity"], "low");
        request.model = "deepseek-chat".into();
        let body = OpenAiCompat::new("http://x", "k").request_body(&request);
        assert!(body.get("verbosity").is_none());
        request.model = "gpt-5".into();
        request.verbosity = None;
        let body = OpenAiCompat::new("http://x", "k").request_body(&request);
        assert!(body.get("verbosity").is_none());
    }

    #[test]
    fn reasoning_goes_out_the_way_the_endpoint_takes_it() {
        let mut request = CompletionRequest::new("m", vec![Message::user("hi")]);
        request.reasoning = Some(ReasoningEffort::Medium);
        let none = OpenAiCompat::new("http://x", "k").request_body(&request);
        assert!(none.get("reasoning_effort").is_none() && none.get("reasoning").is_none());
        let effort = OpenAiCompat::new("http://x", "k")
            .with_reasoning_wire(ReasoningWire::Effort)
            .request_body(&request);
        assert_eq!(effort["reasoning_effort"], "medium");
        let router = OpenAiCompat::new("http://x", "k")
            .with_reasoning_wire(ReasoningWire::OpenRouter)
            .request_body(&request);
        assert_eq!(router["reasoning"]["effort"], "medium");
        request.reasoning = None;
        let unset = OpenAiCompat::new("http://x", "k")
            .with_reasoning_wire(ReasoningWire::OpenRouter)
            .request_body(&request);
        assert!(unset.get("reasoning").is_none(), "unset sends nothing");
    }

    #[test]
    fn a_call_cut_off_at_the_limit_has_no_arguments() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut acc = Accum::default();
        acc.ingest(
            &json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1",
                "function": {"name": "write_file", "arguments": "{\"path\": \"a\", \"con"}}]}}]}),
            &tx,
        );
        acc.ingest(
            &json!({"choices": [{"finish_reason": "length", "delta": {}}]}),
            &tx,
        );
        let done = acc.finish("p");
        assert_eq!(done.stop, StopReason::MaxTokens);
        assert_eq!(done.message.tool_calls[0].arguments, Value::Null);
    }

    #[test]
    fn reasoning_deltas_stream_apart_from_the_text() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut acc = Accum::default();
        acc.ingest(
            &json!({"choices": [{"delta": {"reasoning_content": "think"}}]}),
            &tx,
        );
        acc.ingest(&json!({"choices": [{"delta": {"content": "answer"}}]}), &tx);
        assert!(matches!(rx.try_recv(), Ok(Delta::Reasoning(t)) if t == "think"));
        assert!(matches!(rx.try_recv(), Ok(Delta::Text(t)) if t == "answer"));
        assert_eq!(acc.finish("p").message.content, "answer");
    }
}

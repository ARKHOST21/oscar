//! The OpenAI request and response shapes, read into and written from
//! Oscar's own types. Only what a chat client needs: the client's own tool
//! definitions and tool messages are ignored (Oscar runs its own tools).

#![forbid(unsafe_code)]

use base64::Engine;
use oscar_core::{ImagePart, Message, Usage};
use serde_json::{Value, json};

/// A request turned into a turn: who said what before, the client's
/// instructions, and the new user message.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Conversation {
    /// The client's system / developer text, joined.
    pub instructions: Option<String>,
    /// Earlier user and assistant messages (text and images only).
    pub history: Vec<Message>,
    pub input: String,
    pub images: Vec<ImagePart>,
}

/// A request the server cannot take, with the message for the client.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub String);

impl Invalid {
    fn new(msg: impl Into<String>) -> Self {
        Self(msg.into())
    }
}

/// The image types model APIs accept.
const IMAGE_TYPES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/gif"];
/// Images in one request.
const MAX_IMAGES: usize = 8;

/// A `data:` URL image. Remote URLs are refused: the server would fetch
/// whatever a client named.
fn image_from_url(url: &str) -> Result<ImagePart, Invalid> {
    let Some(rest) = url.strip_prefix("data:") else {
        return Err(Invalid::new(
            "images must be sent inline as data: URLs (data:image/png;base64,...); this \
             server does not fetch remote images",
        ));
    };
    let (mime, data) = rest
        .split_once(";base64,")
        .ok_or_else(|| Invalid::new("image data: URLs must be base64"))?;
    let mime = mime.to_ascii_lowercase();
    if !IMAGE_TYPES.contains(&mime.as_str()) {
        return Err(Invalid(format!(
            "image type {mime} is not one of {}",
            IMAGE_TYPES.join(", ")
        )));
    }
    base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .map_err(|_| Invalid::new("image data is not valid base64"))?;
    Ok(ImagePart::new(mime, data.trim()).with_source("api request"))
}

/// Text and images from a message `content`: a string, `null`, or a list of
/// parts (`text` / `input_text` / `output_text`, `image_url` / `input_image`).
fn content(value: &Value) -> Result<(String, Vec<ImagePart>), Invalid> {
    match value {
        Value::Null => Ok((String::new(), Vec::new())),
        Value::String(text) => Ok((text.clone(), Vec::new())),
        Value::Array(parts) => {
            let mut texts = Vec::new();
            let mut images = Vec::new();
            for part in parts {
                match part["type"].as_str().unwrap_or("") {
                    "text" | "input_text" | "output_text" => {
                        if let Some(t) = part["text"].as_str() {
                            texts.push(t.to_string());
                        }
                    }
                    "image_url" => {
                        let url = part["image_url"]["url"]
                            .as_str()
                            .or_else(|| part["image_url"].as_str())
                            .ok_or_else(|| Invalid::new("image_url part without a url"))?;
                        images.push(image_from_url(url)?);
                    }
                    "input_image" => {
                        let url = part["image_url"]
                            .as_str()
                            .ok_or_else(|| Invalid::new("input_image part without image_url"))?;
                        images.push(image_from_url(url)?);
                    }
                    other => {
                        return Err(Invalid(format!(
                            "content part type `{other}` is not supported (text and images only)"
                        )));
                    }
                }
            }
            Ok((texts.join("\n"), images))
        }
        _ => Err(Invalid::new(
            "message content must be a string or a list of parts",
        )),
    }
}

/// Messages (`role` + `content`), in order, into a conversation. The last
/// one must be the user's.
fn conversation(messages: &[Value], instructions: Option<String>) -> Result<Conversation, Invalid> {
    let mut system: Vec<String> = instructions.into_iter().collect();
    let mut turns: Vec<(String, String, Vec<ImagePart>)> = Vec::new();
    for message in messages {
        // Responses API items other than messages (function calls and
        // their outputs) belong to the client's own tools.
        if let Some(kind) = message["type"].as_str()
            && kind != "message"
        {
            continue;
        }
        let role = message["role"].as_str().unwrap_or("");
        match role {
            "system" | "developer" => {
                let (text, _) = content(&message["content"])?;
                if !text.trim().is_empty() {
                    system.push(text);
                }
            }
            "user" | "assistant" => {
                let (text, images) = content(&message["content"])?;
                turns.push((role.to_string(), text, images));
            }
            // The client's tool messages answer the client's tool calls.
            "tool" | "function" => {}
            other => return Err(Invalid(format!("unknown message role `{other}`"))),
        }
    }
    let Some((role, input, images)) = turns.pop() else {
        return Err(Invalid::new("there is no user message"));
    };
    if role != "user" {
        return Err(Invalid::new("the last message must be from the user"));
    }
    if input.trim().is_empty() && images.is_empty() {
        return Err(Invalid::new("the user message is empty"));
    }
    let count = images.len()
        + turns
            .iter()
            .map(|(_, _, images)| images.len())
            .sum::<usize>();
    if count > MAX_IMAGES {
        return Err(Invalid(format!(
            "too many images ({count}); at most {MAX_IMAGES} per request"
        )));
    }
    let history = turns
        .into_iter()
        .filter(|(_, text, images)| !text.trim().is_empty() || !images.is_empty())
        .map(|(role, text, images)| {
            if role == "user" {
                Message::user(text).with_images(images)
            } else {
                Message::assistant(text, Vec::new())
            }
        })
        .collect();
    Ok(Conversation {
        instructions: (!system.is_empty()).then(|| system.join("\n\n")),
        history,
        input,
        images,
    })
}

/// `POST /v1/chat/completions` body.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    pub stream: bool,
    pub include_usage: bool,
    pub conversation: Conversation,
}

pub fn chat_request(body: &Value) -> Result<ChatRequest, Invalid> {
    let messages = body["messages"]
        .as_array()
        .ok_or_else(|| Invalid::new("`messages` must be a list"))?;
    Ok(ChatRequest {
        model: body["model"].as_str().unwrap_or("").to_string(),
        stream: body["stream"].as_bool().unwrap_or(false),
        include_usage: body["stream_options"]["include_usage"]
            .as_bool()
            .unwrap_or(false),
        conversation: conversation(messages, None)?,
    })
}

/// `POST /v1/responses` body.
#[derive(Debug, Clone, PartialEq)]
pub struct ResponsesRequest {
    pub model: String,
    pub stream: bool,
    pub previous_response_id: Option<String>,
    pub conversation: Conversation,
}

pub fn responses_request(body: &Value) -> Result<ResponsesRequest, Invalid> {
    let instructions = body["instructions"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let conversation = match &body["input"] {
        Value::String(text) => {
            conversation(&[json!({"role": "user", "content": text})], instructions)?
        }
        Value::Array(items) => conversation(items, instructions)?,
        _ => return Err(Invalid::new("`input` must be a string or a list of items")),
    };
    Ok(ResponsesRequest {
        model: body["model"].as_str().unwrap_or("").to_string(),
        stream: body["stream"].as_bool().unwrap_or(false),
        previous_response_id: body["previous_response_id"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string),
        conversation,
    })
}

/// `POST /v1/runs` body.
#[derive(Debug, Clone, PartialEq)]
pub struct RunRequest {
    pub model: String,
    /// The session to continue (as `X-Oscar-Session` would name it).
    pub session_id: Option<String>,
    pub previous_response_id: Option<String>,
    /// The client asked for the unattended policy (`"approvals":
    /// "unattended"`) instead of answering approvals itself.
    pub unattended: bool,
    pub conversation: Conversation,
}

pub fn run_request(body: &Value) -> Result<RunRequest, Invalid> {
    if !body.is_object() {
        return Err(Invalid::new("the body must be a JSON object"));
    }
    let instructions = body["instructions"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .map(str::to_string);
    let mut items: Vec<Value> = match &body["conversation_history"] {
        Value::Null => Vec::new(),
        Value::Array(items) => items.clone(),
        _ => {
            return Err(Invalid::new(
                "`conversation_history` must be a list of messages",
            ));
        }
    };
    match &body["input"] {
        Value::String(text) => items.push(json!({"role": "user", "content": text})),
        Value::Array(more) => items.extend(more.iter().cloned()),
        _ => return Err(Invalid::new("`input` must be a string or a list of items")),
    }
    let unattended = match body["approvals"].as_str().unwrap_or("api") {
        "api" | "ask" | "" => false,
        "unattended" => true,
        other => {
            return Err(Invalid(format!(
                "`approvals` must be \"api\" or \"unattended\" (got {})",
                other.chars().take(40).collect::<String>()
            )));
        }
    };
    let text = |key: &str| {
        body[key]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    Ok(RunRequest {
        model: body["model"].as_str().unwrap_or("").to_string(),
        session_id: text("session_id"),
        previous_response_id: text("previous_response_id"),
        unattended,
        conversation: conversation(&items, instructions)?,
    })
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn new_id(prefix: &str) -> String {
    format!("{prefix}{}", uuid::Uuid::new_v4().simple())
}

/// An OpenAI-style error body.
pub fn error_body(message: &str, kind: &str, code: Option<&str>) -> Value {
    json!({"error": {"message": message, "type": kind, "code": code}})
}

pub fn chat_usage(usage: &Usage) -> Value {
    json!({
        "prompt_tokens": usage.prompt_tokens,
        "completion_tokens": usage.completion_tokens,
        "total_tokens": usage.prompt_tokens + usage.completion_tokens,
        "prompt_tokens_details": {"cached_tokens": usage.cached_tokens},
    })
}

/// A whole `chat.completion`.
pub fn chat_completion(id: &str, created: u64, model: &str, text: &str, usage: &Usage) -> Value {
    json!({
        "id": id,
        "object": "chat.completion",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": text},
            "finish_reason": "stop",
        }],
        "usage": chat_usage(usage),
    })
}

/// One `chat.completion.chunk` with `delta` and `finish_reason`.
pub fn chat_chunk(
    id: &str,
    created: u64,
    model: &str,
    delta: Value,
    finish: Option<&str>,
) -> Value {
    json!({
        "id": id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish}],
    })
}

/// The message item of a response.
pub fn response_message(item_id: &str, text: &str, done: bool) -> Value {
    json!({
        "type": "message",
        "id": item_id,
        "status": if done { "completed" } else { "in_progress" },
        "role": "assistant",
        "content": if done {
            json!([{"type": "output_text", "text": text, "annotations": []}])
        } else {
            json!([])
        },
    })
}

/// A `response` object.
#[allow(clippy::too_many_arguments)]
pub fn response_object(
    id: &str,
    created: u64,
    model: &str,
    status: &str,
    output: Vec<Value>,
    usage: Option<&Usage>,
    previous: Option<&str>,
    error: Option<&str>,
) -> Value {
    let text: String = output
        .iter()
        .filter_map(|item| item["content"].as_array())
        .flatten()
        .filter_map(|part| part["text"].as_str())
        .collect();
    json!({
        "id": id,
        "object": "response",
        "created_at": created,
        "status": status,
        "model": model,
        "output": output,
        "output_text": text,
        "previous_response_id": previous,
        "error": error.map(|e| json!({"code": "server_error", "message": e})),
        "usage": usage.map(|u| json!({
            "input_tokens": u.prompt_tokens,
            "input_tokens_details": {"cached_tokens": u.cached_tokens},
            "output_tokens": u.completion_tokens,
            "total_tokens": u.prompt_tokens + u.completion_tokens,
        })),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIXEL: &str = "data:image/png;base64,iVBORw0KGgo=";

    #[test]
    fn chat_messages_become_history_instructions_and_input() {
        let body = json!({
            "model": "m",
            "stream": true,
            "stream_options": {"include_usage": true},
            "messages": [
                {"role": "system", "content": "Be brief."},
                {"role": "user", "content": "hi"},
                {"role": "assistant", "content": "hello", "tool_calls": [{"id": "x"}]},
                {"role": "tool", "content": "client tool output", "tool_call_id": "x"},
                {"role": "developer", "content": [{"type": "text", "text": "Use metric."}]},
                {"role": "user", "content": [
                    {"type": "text", "text": "what is this?"},
                    {"type": "image_url", "image_url": {"url": PIXEL}}
                ]}
            ]
        });
        let r = chat_request(&body).unwrap();
        assert!(r.stream && r.include_usage);
        assert_eq!(r.model, "m");
        let c = r.conversation;
        assert_eq!(c.instructions.as_deref(), Some("Be brief.\n\nUse metric."));
        assert_eq!(
            c.history,
            vec![Message::user("hi"), Message::assistant("hello", vec![])]
        );
        assert_eq!(c.input, "what is this?");
        assert_eq!(c.images.len(), 1);
        assert_eq!(c.images[0].mime, "image/png");
    }

    #[test]
    fn bad_requests_are_explained() {
        let bad = |messages: Value| chat_request(&json!({"messages": messages})).unwrap_err().0;
        assert!(bad(json!([])).contains("no user message"));
        assert!(
            bad(json!([{"role": "user", "content": "a"}, {"role": "assistant", "content": "b"}]))
                .contains("last message must be from the user")
        );
        assert!(bad(json!([{"role": "user", "content": "  "}])).contains("empty"));
        assert!(bad(json!([{"role": "wizard", "content": "a"}])).contains("unknown message role"));
        assert!(
            bad(json!([{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "https://example.com/x.png"}}]}]))
                .contains("data: URLs")
        );
        assert!(
            bad(json!([{"role": "user", "content": [{"type": "image_url", "image_url": {"url": "data:image/tiff;base64,AAAA"}}]}]))
                .contains("not one of")
        );
        assert!(
            bad(json!([{"role": "user", "content": [{"type": "input_audio"}]}]))
                .contains("not supported")
        );
        let many: Vec<Value> = (0..9)
            .map(|_| json!({"type": "image_url", "image_url": {"url": PIXEL}}))
            .collect();
        assert!(bad(json!([{"role": "user", "content": many}])).contains("too many images"));
        assert!(chat_request(&json!({})).unwrap_err().0.contains("messages"));
    }

    #[test]
    fn responses_input_can_be_text_or_items() {
        let r = responses_request(&json!({"input": "hello", "instructions": "Be kind."})).unwrap();
        assert_eq!(r.conversation.input, "hello");
        assert_eq!(r.conversation.instructions.as_deref(), Some("Be kind."));
        let r = responses_request(&json!({
            "model": "m",
            "previous_response_id": "resp_1",
            "stream": true,
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "a"}]},
                {"type": "function_call_output", "call_id": "c", "output": "x"},
                {"role": "assistant", "content": [{"type": "output_text", "text": "b"}]},
                {"role": "user", "content": [{"type": "input_text", "text": "c"}, {"type": "input_image", "image_url": PIXEL}]}
            ]
        }))
        .unwrap();
        assert!(r.stream);
        assert_eq!(r.previous_response_id.as_deref(), Some("resp_1"));
        assert_eq!(r.conversation.history.len(), 2);
        assert_eq!(r.conversation.input, "c");
        assert_eq!(r.conversation.images.len(), 1);
        assert!(responses_request(&json!({"input": 3})).is_err());
    }

    #[test]
    fn response_objects_carry_the_text() {
        let item = response_message("msg_1", "hi there", true);
        let r = response_object(
            "resp_1",
            1,
            "m",
            "completed",
            vec![item],
            Some(&Usage {
                prompt_tokens: 3,
                completion_tokens: 2,
                cached_tokens: 0,
                cache_write_tokens: 0,
                cache_write_1h_tokens: 0,
            }),
            None,
            None,
        );
        assert_eq!(r["output_text"], "hi there");
        assert_eq!(r["usage"]["total_tokens"], 5);
        assert_eq!(r["output"][0]["content"][0]["type"], "output_text");
    }
}

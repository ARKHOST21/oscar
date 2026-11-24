//! `x_search`: posts on X, found by xAI's server-side `x_search` tool
//! through its Responses API.
//!
//! Offered only when `XAI_API_KEY` is set (environment or credentials.env).
//! Grok runs the search on xAI's side and answers with what it found; the
//! tool returns that answer as text with the posts it cites as links. The
//! query leaves the machine, so it is approved like a `web_search` (it is in
//! the `web` group). Read-only: it never posts, likes or follows.
//!
//! Settings: `x_search_model` (default `grok-4.5`), `XAI_BASE_URL` for
//! another endpoint. The key is sent in a header and never appears in an
//! error.

#![forbid(unsafe_code)]

use oscar_core::{Secret, Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use std::time::Duration;

/// The model asked when nobody chose one.
pub const DEFAULT_MODEL: &str = "grok-4.5";
/// xAI's API.
pub const DEFAULT_BASE: &str = "https://api.x.ai/v1";
/// A search with Grok's reasoning can take a while.
const TIMEOUT: Duration = Duration::from_secs(180);
/// Handles one call may name.
const MAX_HANDLES: usize = 10;
/// The longest answer returned.
const MAX_ANSWER: usize = 12_000;

pub struct XSearch {
    base: String,
    key: Secret,
    model: String,
    http: reqwest::Client,
}

impl XSearch {
    pub fn new(base: Option<&str>, key: &str, model: Option<&str>) -> Self {
        Self {
            base: base
                .filter(|b| !b.trim().is_empty())
                .unwrap_or(DEFAULT_BASE)
                .trim_end_matches('/')
                .to_string(),
            key: Secret::new(key.trim()),
            model: model
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(DEFAULT_MODEL)
                .trim()
                .to_string(),
            http: oscar_net::builder()
                .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
                .timeout(TIMEOUT)
                .build()
                .unwrap_or_default(),
        }
    }

    /// From a lookup (environment, then credentials.env, then config):
    /// `None` without `XAI_API_KEY`.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Option<Self> {
        let key = get("XAI_API_KEY").filter(|k| !k.trim().is_empty())?;
        Some(Self::new(
            get("XAI_BASE_URL").as_deref(),
            &key,
            get("OSCAR_X_SEARCH_MODEL").as_deref(),
        ))
    }
}

/// `@handle` → `handle`; at most [`MAX_HANDLES`].
fn handles(args: &Value, key: &str) -> Result<Vec<String>, String> {
    let list: Vec<String> = args
        .get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(|h| h.trim().trim_start_matches('@').to_string())
                .filter(|h| !h.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if list.len() > MAX_HANDLES {
        return Err(format!("{key}: at most {MAX_HANDLES} handles"));
    }
    if list
        .iter()
        .any(|h| !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
    {
        return Err(format!("{key}: handles are letters, digits and _"));
    }
    Ok(list)
}

fn date(args: &Value, key: &str) -> Result<Option<String>, String> {
    let Some(raw) = args.get(key).and_then(Value::as_str).map(str::trim) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d")
        .map(|_| Some(raw.to_string()))
        .map_err(|_| format!("{key} must be YYYY-MM-DD"))
}

/// The request body for `query` with the call's filters.
pub fn request_body(model: &str, args: &Value) -> Result<Value, String> {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|q| !q.is_empty())
        .ok_or("missing 'query'")?;
    let allowed = handles(args, "allowed_x_handles")?;
    let excluded = handles(args, "excluded_x_handles")?;
    if !allowed.is_empty() && !excluded.is_empty() {
        return Err("give allowed_x_handles or excluded_x_handles, not both".into());
    }
    let from = date(args, "from_date")?;
    let to = date(args, "to_date")?;
    if let (Some(from), Some(to)) = (&from, &to)
        && from > to
    {
        return Err("from_date is after to_date".into());
    }
    let mut tool = json!({"type": "x_search"});
    if !allowed.is_empty() {
        tool["allowed_x_handles"] = json!(allowed);
    }
    if !excluded.is_empty() {
        tool["excluded_x_handles"] = json!(excluded);
    }
    if let Some(from) = from {
        tool["from_date"] = json!(from);
    }
    if let Some(to) = to {
        tool["to_date"] = json!(to);
    }
    Ok(json!({
        "model": model,
        "input": [{"role": "user", "content": query}],
        "tools": [tool],
    }))
}

/// The answer and its sources from a Responses API reply.
pub fn render(reply: &Value, filtered: bool) -> String {
    let mut answer = String::new();
    let mut sources: Vec<(String, String)> = Vec::new();
    let mut push = |url: &str, title: &str| {
        let url = url.trim();
        if url.starts_with("http") && !sources.iter().any(|(u, _)| u == url) {
            sources.push((url.to_string(), title.trim().to_string()));
        }
    };
    for item in reply["output"].as_array().into_iter().flatten() {
        if item["type"] != "message" {
            continue;
        }
        for part in item["content"].as_array().into_iter().flatten() {
            if part["type"] == "output_text" {
                if !answer.is_empty() {
                    answer.push('\n');
                }
                answer.push_str(part["text"].as_str().unwrap_or(""));
                for note in part["annotations"].as_array().into_iter().flatten() {
                    if note["type"] == "url_citation" {
                        push(
                            note["url"].as_str().unwrap_or(""),
                            note["title"].as_str().unwrap_or(""),
                        );
                    }
                }
            }
        }
    }
    if answer.is_empty() {
        answer = reply["output_text"].as_str().unwrap_or("").to_string();
    }
    for citation in reply["citations"].as_array().into_iter().flatten() {
        match citation {
            Value::String(url) => push(url, ""),
            other => push(
                other["url"].as_str().unwrap_or(""),
                other["title"].as_str().unwrap_or(""),
            ),
        }
    }
    let mut out = if answer.trim().is_empty() {
        "X search returned no answer.".to_string()
    } else {
        let mut text: String = answer.trim().chars().take(MAX_ANSWER).collect();
        if text.len() < answer.trim().len() {
            text.push_str(" …");
        }
        text
    };
    if sources.is_empty() {
        out.push_str(if filtered {
            "\n\n(No posts were cited: nothing matched the handles or dates given, so treat the \
             answer as unsourced.)"
        } else {
            "\n\n(No posts were cited.)"
        });
    } else {
        out.push_str("\n\nSources on X:");
        for (i, (url, title)) in sources.iter().enumerate() {
            if title.is_empty() {
                out.push_str(&format!("\n{}. {url}", i + 1));
            } else {
                out.push_str(&format!("\n{}. {title} — {url}", i + 1));
            }
        }
    }
    out
}

#[async_trait::async_trait]
impl Tool for XSearch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "x_search".into(),
            description: "Search posts on X (Twitter) through xAI: current discussion, \
                          reactions, claims, profiles and threads, answered with links to the \
                          posts. Read-only. Use web_search for the rest of the web."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "What to look for on X."},
                    "allowed_x_handles": {"type": "array", "items": {"type": "string"},
                        "description": "Only posts by these accounts (at most 10)."},
                    "excluded_x_handles": {"type": "array", "items": {"type": "string"},
                        "description": "Never posts by these accounts (at most 10)."},
                    "from_date": {"type": "string", "description": "YYYY-MM-DD, the earliest day."},
                    "to_date": {"type": "string", "description": "YYYY-MM-DD, the latest day."}
                },
                "required": ["query"],
                "additionalProperties": false
            }),
            // The query leaves the machine, like a web search.
            needs_approval: true,
        }
    }

    fn parallel_safe(&self, _args: &Value) -> bool {
        true
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let body = request_body(&self.model, &args).map_err(|message| ToolError::InvalidArgs {
            tool: "x_search".into(),
            message,
        })?;
        let filtered = [
            "allowed_x_handles",
            "excluded_x_handles",
            "from_date",
            "to_date",
        ]
        .iter()
        .any(|k| args.get(*k).is_some_and(|v| !v.is_null()));
        let response = self
            .http
            .post(format!("{}/responses", self.base))
            .bearer_auth(self.key.expose())
            .json(&body)
            .send()
            .await;
        let response = match response {
            Ok(r) => r,
            Err(e) => {
                return Ok(ToolOutput::error(format!(
                    "X search failed: {}",
                    e.without_url()
                )));
            }
        };
        let status = response.status();
        if !status.is_success() {
            let why = match status.as_u16() {
                401 | 403 => "the xAI key was refused (XAI_API_KEY)".to_string(),
                429 => "xAI rate limit; try again later".to_string(),
                code => format!("xAI answered HTTP {code}"),
            };
            return Ok(ToolOutput::error(format!("X search failed: {why}")));
        }
        match response.json::<Value>().await {
            Ok(reply) => Ok(ToolOutput::ok(render(&reply, filtered))),
            Err(_) => Ok(ToolOutput::error("X search failed: an unreadable reply")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_carries_the_filters() {
        let body = request_body(
            "grok-x",
            &json!({"query": " rust 2026 ", "allowed_x_handles": ["@rustlang", "x"],
                    "from_date": "2026-01-01", "to_date": "2026-02-01"}),
        )
        .unwrap();
        assert_eq!(body["model"], "grok-x");
        assert_eq!(body["input"][0]["content"], "rust 2026");
        let tool = &body["tools"][0];
        assert_eq!(tool["type"], "x_search");
        assert_eq!(tool["allowed_x_handles"], json!(["rustlang", "x"]));
        assert_eq!(tool["from_date"], "2026-01-01");
        for (args, want) in [
            (json!({}), "missing 'query'"),
            (
                json!({"query": "q", "from_date": "01/02/2026"}),
                "YYYY-MM-DD",
            ),
            (
                json!({"query": "q", "from_date": "2026-03-01", "to_date": "2026-02-01"}),
                "after",
            ),
            (
                json!({"query": "q", "allowed_x_handles": ["a"], "excluded_x_handles": ["b"]}),
                "not both",
            ),
            (
                json!({"query": "q", "allowed_x_handles": ["no spaces"]}),
                "letters",
            ),
        ] {
            let err = request_body("m", &args).unwrap_err();
            assert!(err.contains(want), "{args}: {err}");
        }
    }

    #[test]
    fn answers_come_with_their_links() {
        let reply = json!({
            "output": [
                {"type": "x_search_call", "status": "completed"},
                {"type": "message", "content": [{"type": "output_text",
                    "text": "People like the release.",
                    "annotations": [{"type": "url_citation", "url": "https://x.com/a/status/1",
                                     "title": "Post by a"}]}]}
            ],
            "citations": ["https://x.com/a/status/1", "https://x.com/b/status/2"]
        });
        let text = render(&reply, false);
        assert!(text.starts_with("People like the release."));
        assert!(text.contains("1. Post by a — https://x.com/a/status/1"));
        assert!(text.contains("2. https://x.com/b/status/2"));
        let empty = render(&json!({"output": []}), true);
        assert!(empty.contains("treat the answer as unsourced"));
    }

    #[test]
    fn only_with_a_key() {
        assert!(XSearch::from_lookup(&|_| None).is_none());
        let tool = XSearch::from_lookup(&|k| (k == "XAI_API_KEY").then(|| "xai-k".into())).unwrap();
        assert_eq!(tool.model, DEFAULT_MODEL);
        assert_eq!(tool.base, DEFAULT_BASE);
        assert!(tool.spec().needs_approval);
    }
}

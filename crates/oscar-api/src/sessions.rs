//! Sessions over REST: `GET /v1/sessions` (newest first; `limit`,
//! `search`, `origin`, `archived`), `GET /v1/sessions/{id}`,
//! `GET /v1/sessions/{id}/messages` (`limit`, `offset`) and
//! `DELETE /v1/sessions/{id}`.
//!
//! Text is redacted on the way out; a tool call shows its name and its
//! arguments cut short, images only as a count. Deleting is for sessions the
//! API itself started (`api-…`): the others belong to a terminal, a chat or
//! an editor, and are deleted with `oscar sessions delete`.

use crate::{Body, State, error, full, invalid};
use hyper::StatusCode;
use oscar_core::{Message, Role};
use serde_json::{Value, json};
use std::collections::HashMap;

/// Sessions listed by default, and at most.
const DEFAULT_LIST: usize = 50;
const MAX_LIST: usize = 500;
/// Messages returned by default, and at most.
const DEFAULT_MESSAGES: usize = 200;
const MAX_MESSAGES: usize = 1000;
/// Characters of a tool call's arguments.
const ARGUMENTS: usize = 2_000;

/// A session as the API lists it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionSummary {
    pub id: String,
    pub title: Option<String>,
    /// RFC 3339.
    pub created_at: String,
    pub updated_at: String,
    pub model: String,
    pub messages: u64,
    pub archived: bool,
    pub pinned: bool,
    /// Where it came from (`api`, `terminal`, `telegram`, …).
    pub origin: String,
    /// The first user message, as stored (redacted when shown).
    pub first_prompt: Option<String>,
}

/// Which sessions to list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionsQuery {
    pub limit: usize,
    pub search: Option<String>,
    pub origin: Option<String>,
    /// `None`: active ones; `Some(true)`: archived ones too.
    pub archived: Option<bool>,
}

type Response = hyper::Response<Body>;

fn shown(s: &SessionSummary) -> Value {
    let preview = s.first_prompt.as_deref().map(|p| {
        let line = oscar_core::redact(p)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        line.chars().take(200).collect::<String>()
    });
    json!({
        "object": "oscar.session",
        "id": s.id,
        "title": s.title.as_deref().map(oscar_core::redact),
        "created_at": s.created_at,
        "updated_at": s.updated_at,
        "model": s.model,
        "messages": s.messages,
        "archived": s.archived,
        "pinned": s.pinned,
        "origin": s.origin,
        "first_prompt": preview,
    })
}

fn message(m: &Message) -> Value {
    let role = match m.role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    };
    let mut out = json!({
        "role": role,
        "content": oscar_core::redact(&m.content),
    });
    if !m.tool_calls.is_empty() {
        out["tool_calls"] = json!(
            m.tool_calls
                .iter()
                .map(|c| {
                    let args = oscar_core::redact(&c.arguments.to_string());
                    let mut cut: String = args.chars().take(ARGUMENTS).collect();
                    if args.chars().count() > ARGUMENTS {
                        cut.push('…');
                    }
                    json!({"id": c.id, "name": c.name, "arguments": cut})
                })
                .collect::<Vec<_>>()
        );
    }
    if let Some(id) = &m.tool_call_id {
        out["tool_call_id"] = json!(id);
    }
    if !m.images.is_empty() {
        out["images"] = json!(m.images.len());
    }
    out
}

fn backend_failed(why: &str) -> Response {
    error(
        StatusCode::INTERNAL_SERVER_ERROR,
        &oscar_core::redact(why),
        "server_error",
        None,
    )
}

fn unsupported() -> Response {
    error(
        StatusCode::NOT_IMPLEMENTED,
        "this server does not list sessions",
        "invalid_request_error",
        Some("not_supported"),
    )
}

fn no_session(id: &str) -> Response {
    error(
        StatusCode::NOT_FOUND,
        &format!("no session {id}"),
        "invalid_request_error",
        Some("session_not_found"),
    )
}

fn number(
    query: &HashMap<String, String>,
    key: &str,
    default: usize,
    max: usize,
) -> Result<usize, String> {
    match query.get(key).map(|v| v.trim()) {
        None | Some("") => Ok(default),
        Some(v) => v
            .parse::<usize>()
            .map(|n| n.min(max))
            .map_err(|_| format!("`{key}` must be a number")),
    }
}

/// `GET /v1/sessions`.
pub(crate) fn list(state: &State, query: &HashMap<String, String>) -> Response {
    let limit = match number(query, "limit", DEFAULT_LIST, MAX_LIST) {
        Ok(n) => n.max(1),
        Err(why) => return invalid(&why),
    };
    let archived = match query.get("archived").map(|v| v.trim().to_ascii_lowercase()) {
        None => None,
        Some(v) if matches!(v.as_str(), "1" | "true" | "yes" | "on") => Some(true),
        Some(v) if matches!(v.as_str(), "0" | "false" | "no" | "off" | "") => None,
        Some(_) => return invalid("`archived` must be true or false"),
    };
    let q = SessionsQuery {
        limit,
        search: query
            .get("search")
            .filter(|s| !s.trim().is_empty())
            .cloned(),
        origin: query
            .get("origin")
            .filter(|s| !s.trim().is_empty())
            .cloned(),
        archived,
    };
    match state.backend.list_sessions(&q) {
        None => unsupported(),
        Some(Err(why)) => backend_failed(&why),
        Some(Ok(found)) => full(
            StatusCode::OK,
            json!({"object": "list", "data": found.iter().map(shown).collect::<Vec<_>>()}),
        ),
    }
}

/// `GET /v1/sessions/{id}`.
pub(crate) fn show(state: &State, id: &str) -> Response {
    match state.backend.session_summary(id) {
        None => unsupported(),
        Some(Err(why)) => backend_failed(&why),
        Some(Ok(None)) => no_session(id),
        Some(Ok(Some(s))) => full(StatusCode::OK, shown(&s)),
    }
}

/// `GET /v1/sessions/{id}/messages`.
pub(crate) fn messages(state: &State, id: &str, query: &HashMap<String, String>) -> Response {
    let limit = match number(query, "limit", DEFAULT_MESSAGES, MAX_MESSAGES) {
        Ok(n) => n.max(1),
        Err(why) => return invalid(&why),
    };
    let offset = match number(query, "offset", 0, usize::MAX) {
        Ok(n) => n,
        Err(why) => return invalid(&why),
    };
    match state.backend.session_messages(id) {
        None => unsupported(),
        Some(Err(why)) => backend_failed(&why),
        Some(Ok(None)) => no_session(id),
        Some(Ok(Some(all))) => {
            let total = all.len();
            let data: Vec<Value> = all.iter().skip(offset).take(limit).map(message).collect();
            full(
                StatusCode::OK,
                json!({"object": "list", "session_id": id, "total": total,
                       "offset": offset, "data": data}),
            )
        }
    }
}

/// `DELETE /v1/sessions/{id}`: API sessions only, and not while a turn
/// runs in it.
pub(crate) fn delete(state: &State, id: &str) -> Response {
    if !id.starts_with("api-") {
        return error(
            StatusCode::FORBIDDEN,
            "only sessions the API started (api-…) can be deleted here; delete others with \
             `oscar sessions delete`",
            "invalid_request_error",
            Some("permission_denied"),
        );
    }
    let Some(_claim) = state.busy.claim(id) else {
        return error(
            StatusCode::CONFLICT,
            &format!("session {id} is answering a request; stop it first"),
            "invalid_request_error",
            Some("session_busy"),
        );
    };
    match state.backend.delete_session(id) {
        None => unsupported(),
        Some(Err(why)) => error(
            StatusCode::CONFLICT,
            &oscar_core::redact(&why),
            "invalid_request_error",
            Some("session_referenced"),
        ),
        Some(Ok(false)) => no_session(id),
        Some(Ok(true)) => {
            state.forget_responses(id);
            full(
                StatusCode::OK,
                json!({"id": id, "object": "oscar.session", "deleted": true}),
            )
        }
    }
}

/// `a=1&b=x%20y` into a map (later keys win).
pub(crate) fn query(raw: Option<&str>) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in raw.unwrap_or("").split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(decode(k), decode(v));
    }
    out
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = |b: u8| (b as char).to_digit(16);
                match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                    (Some(h), Some(l)) => {
                        out.push((h * 16 + l) as u8);
                        i += 2;
                    }
                    _ => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_strings_decode() {
        let q = query(Some("limit=5&search=trip%20to+lisbon&origin=api&x"));
        assert_eq!(q["limit"], "5");
        assert_eq!(q["search"], "trip to lisbon");
        assert_eq!(q["origin"], "api");
        assert_eq!(q["x"], "");
        assert_eq!(decode("100%"), "100%");
        assert_eq!(decode("%zz"), "%zz");
        assert!(query(None).is_empty());
    }

    #[test]
    fn messages_are_redacted_and_arguments_cut() {
        let m = Message::assistant(
            "key sk-or-v1-abcdefghijklmnopqrstuvwxyz0123456789",
            vec![oscar_core::ToolCall {
                id: "c1".into(),
                name: "bash".into(),
                arguments: json!({"command": "x".repeat(5000)}),
            }],
        );
        let v = message(&m);
        assert!(!v["content"].as_str().unwrap().contains("abcdefghijklmnop"));
        assert!(
            v["tool_calls"][0]["arguments"]
                .as_str()
                .unwrap()
                .chars()
                .count()
                <= ARGUMENTS + 1
        );
    }
}

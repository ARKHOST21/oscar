//! Streamable HTTP transport.
//!
//! Every JSON-RPC message is POSTed to the server's endpoint. The answer is
//! either a JSON body or an event stream whose `data:` lines carry messages;
//! Oscar takes the message with the request's id and stops reading. The
//! session id the server assigns at `initialize` rides on every later
//! request, as does the negotiated protocol version. A 404 on a request that
//! carried a session means the server forgot it: the client starts a new
//! session once and retries.
//!
//! Header values may be secrets: they are never logged, and error text is
//! scrubbed of them before it leaves this module.

#![forbid(unsafe_code)]

use crate::McpError;
use reqwest::StatusCode;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

/// `User-Agent` for every request Oscar makes to an MCP or OAuth server.
pub const USER_AGENT: &str = concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION"));

const SESSION_HEADER: &str = "mcp-session-id";
const VERSION_HEADER: &str = "mcp-protocol-version";
/// Upper bound on one response body; a runaway stream is cut off here.
const MAX_BODY: usize = 64 * 1024 * 1024;

/// Supplies the bearer token of an OAuth sign-in.
#[async_trait::async_trait]
pub trait Bearer: Send + Sync {
    /// A current access token. `renew` asks for a fresh one after the server
    /// refused the last one.
    async fn token(&self, renew: bool) -> Result<String, McpError>;
}

/// How to reach a remote server. Not `Debug`: headers hold secrets.
pub struct HttpOptions {
    pub url: String,
    /// Resolved header values.
    pub headers: Vec<(String, String)>,
    pub timeout: Duration,
    pub bearer: Option<Arc<dyn Bearer>>,
    /// A client certificate and its key, PEM, for mutual TLS.
    pub identity: Option<Vec<u8>>,
    /// Who answers the server's own requests (sampling, elicitation).
    pub handler: Option<Arc<dyn crate::ClientHandler>>,
    /// The server may ask for completions.
    pub sampling: bool,
}

impl HttpOptions {
    /// A plain endpoint: no headers, no sign-in, no certificate.
    pub fn new(url: impl Into<String>, timeout: Duration) -> Self {
        Self {
            url: url.into(),
            headers: Vec::new(),
            timeout,
            bearer: None,
            identity: None,
            handler: None,
            sampling: false,
        }
    }
}

pub(crate) enum Failure {
    /// 404 on a request that carried a session id.
    SessionExpired,
    Error(McpError),
}

/// A reqwest client with Oscar's User-Agent that follows redirects only
/// within the same origin, so headers never travel to another host.
pub(crate) fn client(timeout: Duration) -> Result<reqwest::Client, String> {
    client_with(timeout, None)
}

/// [`client`], presenting a client certificate (PEM: the certificate and
/// its key) for mutual TLS.
pub(crate) fn client_with(
    timeout: Duration,
    identity: Option<&[u8]>,
) -> Result<reqwest::Client, String> {
    let mut builder = oscar_net::builder();
    if let Some(pem) = identity {
        let identity = reqwest::Identity::from_pem(pem).map_err(|e| {
            format!(
                "the client certificate could not be read (PEM with the certificate and its \
                 private key): {}",
                describe(e)
            )
        })?;
        builder = builder.identity(identity);
    }
    builder
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15).min(timeout))
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            let same_origin = attempt
                .previous()
                .first()
                .map(|first| first.origin() == attempt.url().origin())
                .unwrap_or(false);
            if attempt.previous().len() > 5 {
                attempt.error("too many redirects")
            } else if same_origin {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .build()
        .map_err(describe)
}

/// A reqwest error, without its URL (which may carry a resolved secret).
pub(crate) fn describe(e: reqwest::Error) -> String {
    let e = e.without_url();
    if e.is_timeout() {
        return "timed out".into();
    }
    let mut text = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        let part = s.to_string();
        if !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = s.source();
    }
    text
}

pub(crate) struct HttpChannel {
    server: String,
    client: reqwest::Client,
    url: reqwest::Url,
    headers: HeaderMap,
    bearer: Option<Arc<dyn Bearer>>,
    pub(crate) session: Option<String>,
    pub(crate) protocol: Option<String>,
    /// Values to scrub from any error text.
    secrets: Vec<String>,
}

impl HttpChannel {
    pub(crate) fn new(server: &str, options: HttpOptions) -> Result<Self, McpError> {
        let config = |message: String| McpError::Config {
            server: server.to_string(),
            message,
        };
        let url = reqwest::Url::parse(&options.url)
            .map_err(|e| config(format!("the url is not valid: {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(config("the url must start with http:// or https://".into()));
        }
        let mut headers = HeaderMap::new();
        let mut secrets = Vec::new();
        for (name, value) in &options.headers {
            let header = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| config(format!("'{name}' is not a valid header name")))?;
            let mut value_header = HeaderValue::from_str(value)
                .map_err(|_| config(format!("header '{name}' has an invalid value")))?;
            value_header.set_sensitive(true);
            headers.insert(header, value_header);
            secrets.push(value.clone());
            // `Bearer xyz`: the bare token is a secret on its own too.
            if let Some((_, token)) = value.split_once(' ') {
                secrets.push(token.to_string());
            }
        }
        let client = client_with(options.timeout, options.identity.as_deref()).map_err(config)?;
        Ok(Self {
            server: server.to_string(),
            client,
            url,
            headers,
            bearer: options.bearer,
            session: None,
            protocol: None,
            secrets,
        })
    }

    fn error(&self, message: impl Into<String>) -> McpError {
        McpError::Transport {
            server: self.server.clone(),
            message: self.scrub(message.into()),
        }
    }

    fn scrub(&self, mut text: String) -> String {
        for secret in &self.secrets {
            if secret.len() >= 4 {
                text = text.replace(secret.as_str(), "[redacted]");
            }
        }
        text
    }

    /// The headers every request carries: the configured ones, the bearer
    /// token, the session and the protocol version.
    async fn request_headers(&self, renew: bool) -> Result<(HeaderMap, Option<String>), Failure> {
        let token = match &self.bearer {
            Some(bearer) => Some(bearer.token(renew).await.map_err(Failure::Error)?),
            None => None,
        };
        let mut headers = self.headers.clone();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/json, text/event-stream"),
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if let Some(token) = &token {
            let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| Failure::Error(self.error("the access token is malformed")))?;
            value.set_sensitive(true);
            headers.insert(AUTHORIZATION, value);
        }
        if let Some(session) = &self.session
            && let Ok(value) = HeaderValue::from_str(session)
        {
            headers.insert(SESSION_HEADER, value);
        }
        if let Some(version) = &self.protocol
            && let Ok(value) = HeaderValue::from_str(version)
        {
            headers.insert(VERSION_HEADER, value);
        }
        Ok((headers, token))
    }

    /// Send Oscar's answer to a request the server made in an event stream
    /// (the server acknowledges it with 202).
    async fn post_answer(&self, answer: &Value) -> Result<(), McpError> {
        let (headers, token) = self.request_headers(false).await.map_err(|f| match f {
            Failure::Error(e) => e,
            Failure::SessionExpired => self.error("the session ended"),
        })?;
        let response = self
            .client
            .post(self.url.clone())
            .headers(headers)
            .body(answer.to_string())
            .send()
            .await
            .map_err(|e| {
                let mut text = describe(e);
                if let Some(token) = &token {
                    text = text.replace(token.as_str(), "[redacted]");
                }
                self.error(text)
            })?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(self.error(format!(
                "the server did not take Oscar's answer (HTTP {})",
                response.status()
            )))
        }
    }

    /// POST one message. `id` is the request id to wait for, or `None` for a
    /// notification (which the server acknowledges with 202). Requests the
    /// server makes meanwhile (in an event stream) are answered by `side`;
    /// what it says is noted in `heard`.
    pub(crate) async fn exchange(
        &mut self,
        message: &Value,
        id: Option<u64>,
        side: &crate::Side,
        heard: &mut crate::Heard,
    ) -> Result<Option<Value>, Failure> {
        let mut renewed = false;
        loop {
            let token = match &self.bearer {
                Some(bearer) => Some(bearer.token(renewed).await.map_err(Failure::Error)?),
                None => None,
            };
            let mut headers = self.headers.clone();
            headers.insert(
                ACCEPT,
                HeaderValue::from_static("application/json, text/event-stream"),
            );
            headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
            if let Some(token) = &token {
                let mut value = HeaderValue::from_str(&format!("Bearer {token}"))
                    .map_err(|_| Failure::Error(self.error("the access token is malformed")))?;
                value.set_sensitive(true);
                headers.insert(AUTHORIZATION, value);
            }
            let sent_session = self.session.clone();
            if let Some(session) = &sent_session
                && let Ok(value) = HeaderValue::from_str(session)
            {
                headers.insert(SESSION_HEADER, value);
            }
            if let Some(version) = &self.protocol
                && let Ok(value) = HeaderValue::from_str(version)
            {
                headers.insert(VERSION_HEADER, value);
            }

            let response = self
                .client
                .post(self.url.clone())
                .headers(headers)
                .body(message.to_string())
                .send()
                .await
                .map_err(|e| {
                    let mut text = describe(e);
                    if let Some(token) = &token {
                        text = text.replace(token.as_str(), "[redacted]");
                    }
                    Failure::Error(self.error(text))
                })?;

            let status = response.status();
            if let Some(session) = response
                .headers()
                .get(SESSION_HEADER)
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty())
            {
                self.session = Some(session.to_string());
            }

            match status {
                StatusCode::UNAUTHORIZED if self.bearer.is_some() && !renewed => {
                    renewed = true;
                    continue;
                }
                StatusCode::UNAUTHORIZED if self.bearer.is_some() => {
                    return Err(Failure::Error(McpError::LoginRequired {
                        server: self.server.clone(),
                        reason: "the server refused the saved sign-in".into(),
                    }));
                }
                StatusCode::UNAUTHORIZED => {
                    return Err(Failure::Error(self.error(
                        "the server requires authorization (401): check the headers in mcp.json, \
                         or set \"auth\": \"oauth\" if it signs in with OAuth",
                    )));
                }
                StatusCode::FORBIDDEN => {
                    return Err(Failure::Error(self.error(
                        "the server refused access (403): the credentials lack permission",
                    )));
                }
                StatusCode::NOT_FOUND if sent_session.is_some() => {
                    return Err(Failure::SessionExpired);
                }
                StatusCode::ACCEPTED | StatusCode::NO_CONTENT => {
                    return match id {
                        None => Ok(None),
                        Some(_) => Err(Failure::Error(
                            self.error("the server accepted the request but sent no answer"),
                        )),
                    };
                }
                s if s.is_success() => {
                    return self
                        .read_answer(response, id, side, heard)
                        .await
                        .map_err(Failure::Error);
                }
                s => {
                    let body = read_capped(response, 4096).await.unwrap_or_default();
                    let snippet: String = String::from_utf8_lossy(&body)
                        .chars()
                        .filter(|c| !c.is_control() || *c == ' ')
                        .take(300)
                        .collect();
                    let message = if snippet.trim().is_empty() {
                        format!("HTTP {s}")
                    } else {
                        format!("HTTP {s}: {}", snippet.trim())
                    };
                    return Err(Failure::Error(self.error(message)));
                }
            }
        }
    }

    async fn read_answer(
        &self,
        response: reqwest::Response,
        id: Option<u64>,
        side: &crate::Side,
        heard: &mut crate::Heard,
    ) -> Result<Option<Value>, McpError> {
        let kind = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if kind.starts_with("text/event-stream") {
            return self.read_events(response, id, side, heard).await;
        }
        let body = read_capped(response, MAX_BODY)
            .await
            .map_err(|e| self.error(e))?;
        if body.iter().all(u8::is_ascii_whitespace) {
            return match id {
                None => Ok(None),
                Some(_) => Err(self.error("the server sent an empty answer")),
            };
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|e| self.error(format!("the answer is not JSON: {e}")))?;
        match id {
            None => Ok(None),
            Some(id) => pick(value, id)
                .map(Some)
                .ok_or_else(|| self.error("the answer does not answer this request")),
        }
    }

    /// Read `data:` events until the one answering `id` arrives; requests
    /// from the server on the way are answered, notifications noted.
    async fn read_events(
        &self,
        mut response: reqwest::Response,
        id: Option<u64>,
        side: &crate::Side,
        heard: &mut crate::Heard,
    ) -> Result<Option<Value>, McpError> {
        let mut pending: Vec<u8> = Vec::new();
        let mut data = String::new();
        let mut total = 0usize;
        let mut done = false;
        loop {
            while let Some(end) = pending.iter().position(|b| *b == b'\n') {
                let raw: Vec<u8> = pending.drain(..=end).collect();
                let line = String::from_utf8_lossy(&raw);
                let line = line.trim_end_matches(['\n', '\r']);
                if line.is_empty() {
                    if let Some(message) = take_server_message(&mut data) {
                        if message.get("id").is_some_and(|i| !i.is_null()) {
                            let answer = side.answer(&message, heard).await;
                            self.post_answer(&answer).await?;
                        } else {
                            crate::Side::notice(&message, heard);
                        }
                        continue;
                    }
                    if let Some(found) = take_event(&mut data, id) {
                        return Ok(Some(found));
                    }
                } else if let Some(rest) = line.strip_prefix("data:") {
                    if !data.is_empty() {
                        data.push('\n');
                    }
                    data.push_str(rest.strip_prefix(' ').unwrap_or(rest));
                }
                // `event:`, `id:`, `retry:` and `:` comments carry nothing we need.
            }
            if done {
                break;
            }
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    total += chunk.len();
                    if total > MAX_BODY {
                        return Err(self.error("the event stream is too large"));
                    }
                    pending.extend_from_slice(&chunk);
                }
                Ok(None) => {
                    done = true;
                    pending.push(b'\n');
                }
                Err(e) => return Err(self.error(describe(e))),
            }
        }
        if let Some(found) = take_event(&mut data, id) {
            return Ok(Some(found));
        }
        match id {
            None => Ok(None),
            Some(_) => Err(self.error("the event stream ended without an answer")),
        }
    }
}

/// A request or notification from the server in a finished event (it has
/// a `method`): taken out of `data`. Anything else is left for
/// [`take_event`].
fn take_server_message(data: &mut String) -> Option<Value> {
    if data.is_empty() {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    value.get("method")?;
    data.clear();
    Some(value)
}

/// The message in a finished event, if it answers `id`. Clears `data`.
fn take_event(data: &mut String, id: Option<u64>) -> Option<Value> {
    if data.is_empty() {
        return None;
    }
    let text = std::mem::take(data);
    let value: Value = serde_json::from_str(&text).ok()?;
    pick(value, id?)
}

/// The response with `id` in a message or a batch.
fn pick(value: Value, id: u64) -> Option<Value> {
    let matches = |v: &Value| {
        let is_response = v.get("result").is_some() || v.get("error").is_some();
        let same = match v.get("id") {
            Some(Value::Number(n)) => n.as_u64() == Some(id),
            Some(Value::String(s)) => s == &id.to_string(),
            _ => false,
        };
        is_response && same
    };
    match value {
        Value::Array(items) => items.into_iter().find(|v| matches(v)),
        v if matches(&v) => Some(v),
        _ => None,
    }
}

async fn read_capped(mut response: reqwest::Response, cap: usize) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(describe)? {
        if body.len() + chunk.len() > cap {
            if cap >= MAX_BODY {
                return Err("the answer is too large".into());
            }
            body.extend_from_slice(&chunk[..cap - body.len()]);
            break;
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn picks_the_matching_response_from_a_batch() {
        let batch = json!([
            {"jsonrpc":"2.0","method":"notifications/progress","params":{}},
            {"jsonrpc":"2.0","id":3,"result":{"x":1}},
            {"jsonrpc":"2.0","id":4,"result":{"x":2}}
        ]);
        assert_eq!(pick(batch, 4).unwrap()["result"]["x"], 2);
        assert!(pick(json!({"jsonrpc":"2.0","id":"7","result":{}}), 7).is_some());
        // A server request with the same id is not an answer.
        assert!(pick(json!({"jsonrpc":"2.0","id":7,"method":"ping"}), 7).is_none());
    }
}

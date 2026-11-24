//! Shared pieces for the external memory providers: reading a provider's
//! settings (its config file, then the environment / `credentials.env`), a
//! small JSON-over-HTTP client that never shows a key, closure-backed tools,
//! and the [`ExternalMemory`] trait the CLI uses to register, describe and
//! probe whichever provider is active.

#![forbid(unsafe_code)]

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use oscar_core::memory_provider::MemoryProvider;
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// A provider as the CLI sees it: the memory hooks plus its tools, a
/// `doctor` line and a reachability probe.
#[async_trait]
pub trait ExternalMemory: MemoryProvider {
    /// The provider's tools; empty in a recall-only configuration.
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>>;
    /// One `doctor` line: where it points and how it is set up. No secrets.
    fn describe(&self) -> String;
    /// `doctor --probe`: is the backend there? Says what it checked.
    async fn probe(&self) -> Result<String, String>;
}

/// Name lookup used by every provider: environment, then `credentials.env`
/// (the CLI's `Lookup`), already trimmed.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// A config file's object and where it was read from.
pub type Found = (Map<String, Value>, PathBuf);

/// Read the first config file that exists and holds a non-empty JSON object.
/// `Ok(None)` when there is none; an unreadable or invalid file is an error
/// (silently ignoring it would send memories somewhere unexpected).
pub fn first_config(files: &[PathBuf]) -> Result<Option<Found>, String> {
    for path in files {
        let Ok(text) = std::fs::read_to_string(path) else {
            continue;
        };
        let data: Value = serde_json::from_str(&text)
            .map_err(|e| format!("{}: not valid JSON: {e}", path.display()))?;
        match data {
            Value::Object(map) if !map.is_empty() => return Ok(Some((map, path.clone()))),
            Value::Object(_) => continue,
            _ => return Err(format!("{}: expected a JSON object", path.display())),
        }
    }
    Ok(None)
}

/// A provider's settings: one JSON object (from its config file, possibly
/// empty) with typed accessors. Keys may be spelled several ways; the first
/// one present wins.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    data: Map<String, Value>,
}

impl Settings {
    pub fn new(data: Map<String, Value>) -> Self {
        Self { data }
    }

    /// Lay `top` over these settings (a host block over the root, say).
    pub fn overlay(mut self, top: Option<&Map<String, Value>>) -> Self {
        if let Some(top) = top {
            for (k, v) in top {
                self.data.insert(k.clone(), v.clone());
            }
        }
        self
    }

    pub fn raw(&self, key: &str) -> Option<&Value> {
        self.data.get(key).filter(|v| !v.is_null())
    }

    pub fn has(&self, key: &str) -> bool {
        self.raw(key).is_some()
    }

    /// The first non-empty string among `keys` (numbers and booleans are
    /// accepted and turned into text).
    pub fn str(&self, keys: &[&str]) -> Option<String> {
        keys.iter().find_map(|k| match self.raw(k)? {
            Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        })
    }

    pub fn flag(&self, key: &str, default: bool) -> bool {
        match self.raw(key) {
            Some(Value::Bool(b)) => *b,
            Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
            Some(Value::String(s)) => crate::search::switch(Some(s.clone()), default),
            _ => default,
        }
    }

    pub fn number(&self, keys: &[&str]) -> Option<f64> {
        keys.iter().find_map(|k| match self.raw(k)? {
            Value::Number(n) => n.as_f64(),
            Value::String(s) => s.trim().parse().ok(),
            _ => None,
        })
    }

    /// A list given as a JSON array or a comma/newline separated string.
    /// `None` when the key is absent; `Some(vec![])` when it is explicitly
    /// empty (which usually means "none").
    pub fn list(&self, key: &str) -> Option<Vec<String>> {
        match self.raw(key)? {
            Value::Array(items) => Some(
                items
                    .iter()
                    .filter_map(|v| match v {
                        Value::String(s) => Some(s.trim().to_string()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .filter(|s| !s.is_empty())
                    .collect(),
            ),
            Value::String(s) => Some(split_list(s)),
            _ => None,
        }
    }

    pub fn object(&self, key: &str) -> Option<&Map<String, Value>> {
        self.raw(key).and_then(Value::as_object)
    }
}

fn sessions() -> &'static std::sync::Mutex<std::collections::HashMap<String, String>> {
    static SESSIONS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<String, String>>,
    > = std::sync::OnceLock::new();
    SESSIONS.get_or_init(Default::default)
}

/// Record the conversation a provider (identified by `key`) is serving.
/// The CLI builds one provider instance for the agent loop and another for
/// the tools; tools have no conversation of their own, so they read it here.
pub fn note_session(key: &str, session: &str) {
    if let Ok(mut map) = sessions().lock() {
        map.insert(key.to_string(), session.to_string());
    }
}

/// The conversation last recorded for `key` in this process.
pub fn last_session(key: &str) -> Option<String> {
    sessions().lock().ok()?.get(key).cloned()
}

/// Split a comma or newline separated list, dropping blanks.
pub fn split_list(s: &str) -> Vec<String> {
    s.split([',', '\n'])
        .map(|p| p.trim().to_string())
        .filter(|p| !p.is_empty())
        .collect()
}

/// `get(name)`, trimmed and non-empty.
pub fn env_var(get: Env<'_>, name: &str) -> Option<String> {
    get(name)
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// `true`/`false`-ish environment value.
pub fn env_flag(get: Env<'_>, name: &str, default: bool) -> bool {
    crate::search::switch(env_var(get, name), default)
}

/// At most `max` characters of `text` (never splitting a character).
pub fn clip(text: &str, max: usize) -> String {
    if max == 0 || text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect()
}

/// [`clip`], preferring to end at a word boundary, with an ellipsis.
pub fn clip_words(text: &str, max: usize) -> String {
    if max == 0 || text.chars().count() <= max {
        return text.to_string();
    }
    let cut: String = text.chars().take(max).collect();
    let cut = match cut.rfind(char::is_whitespace) {
        Some(i) if i >= cut.len() / 2 => cut[..i].trim_end().to_string(),
        _ => cut,
    };
    format!("{cut} …")
}

/// Collapse runs of whitespace into single spaces.
pub fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Whether `name` is an executable: a path is checked directly, a bare name
/// is looked up on `path` (a `PATH`-style list). No process is started.
pub fn which(name: &str, path: Option<&str>) -> Option<PathBuf> {
    fn executable(p: &Path) -> bool {
        let Ok(meta) = std::fs::metadata(p) else {
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            meta.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    }
    if name.contains(std::path::MAIN_SEPARATOR) || name.contains('/') {
        let p = PathBuf::from(name);
        return executable(&p).then_some(p);
    }
    std::env::split_paths(path?)
        .map(|dir| dir.join(name))
        .find(|p| executable(p))
}

// --- HTTP -----------------------------------------------------------------

/// How a request proves who it is. The secret never appears in `Debug`,
/// errors or logs.
#[derive(Clone, Default)]
pub enum Auth {
    #[default]
    None,
    /// `Authorization: Bearer <key>`
    Bearer(String),
    /// `Authorization: <scheme> <key>` (Mem0's cloud uses `Token`).
    Scheme(&'static str, String),
    /// A custom header, e.g. `X-API-Key: <key>`.
    Header(&'static str, String),
}

impl std::fmt::Debug for Auth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Auth::None => f.write_str("none"),
            Auth::Bearer(_) => f.write_str("bearer (set)"),
            Auth::Scheme(s, _) => write!(f, "{s} (set)"),
            Auth::Header(h, _) => write!(f, "{h} (set)"),
        }
    }
}

/// A failed call: the HTTP status when there was one, and a message safe to
/// show (no key, no URL query).
#[derive(Debug, Clone)]
pub struct HttpError {
    pub status: Option<u16>,
    pub message: String,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl From<HttpError> for String {
    fn from(e: HttpError) -> Self {
        e.message
    }
}

/// JSON over HTTP to one service.
#[derive(Clone)]
pub struct Http {
    name: &'static str,
    base: String,
    auth: Auth,
    client: reqwest::Client,
    /// More headers on every request (never secrets: those go in `auth`,
    /// or are marked sensitive here by the caller's choice of name).
    headers: Vec<(String, String)>,
}

impl Http {
    pub fn new(name: &'static str, base: &str, auth: Auth, timeout: Duration) -> Self {
        let client = oscar_net::builder()
            .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
            .timeout(timeout)
            .build()
            .unwrap_or_default();
        Self {
            name,
            base: base.trim_end_matches('/').to_string(),
            auth,
            client,
            headers: Vec::new(),
        }
    }

    /// Send these headers with every request too.
    pub fn with_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.headers = headers;
        self
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    fn authorize(&self, mut request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        for (name, value) in &self.headers {
            request = request.header(name.as_str(), value.as_str());
        }
        match &self.auth {
            Auth::None => request,
            Auth::Bearer(key) => request.bearer_auth(key),
            Auth::Scheme(scheme, key) => request.header("Authorization", format!("{scheme} {key}")),
            Auth::Header(name, key) => request.header(*name, key),
        }
    }

    /// One request. `path` starts with `/`; `query` pairs are URL-encoded.
    /// A 2xx answer gives its JSON body (`Null` when empty or not JSON).
    pub async fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
    ) -> Result<Value, HttpError> {
        let mut request = self.client.request(method, format!("{}{path}", self.base));
        if !query.is_empty() {
            request = request.query(query);
        }
        if let Some(body) = body {
            request = request.json(body);
        }
        self.finish(self.authorize(request)).await
    }

    /// A multipart form request (file uploads).
    pub async fn multipart(
        &self,
        path: &str,
        form: reqwest::multipart::Form,
    ) -> Result<Value, HttpError> {
        let request = self
            .client
            .post(format!("{}{path}", self.base))
            .multipart(form);
        self.finish(self.authorize(request)).await
    }

    async fn finish(&self, request: reqwest::RequestBuilder) -> Result<Value, HttpError> {
        let response = request.send().await.map_err(|e| self.transport(e))?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if (200..300).contains(&status) {
            return Ok(data);
        }
        Err(HttpError {
            status: Some(status),
            message: status_message(status, &data, &text),
        })
    }

    fn transport(&self, e: reqwest::Error) -> HttpError {
        let message = if e.is_timeout() {
            format!("{} did not answer in time", self.name)
        } else if e.is_connect() {
            format!("cannot reach {} at {}", self.name, self.base)
        } else {
            format!("request to {} failed: {}", self.name, e.without_url())
        };
        HttpError {
            status: None,
            message,
        }
    }

    pub async fn get(&self, path: &str, query: &[(&str, String)]) -> Result<Value, HttpError> {
        self.call(reqwest::Method::GET, path, query, None).await
    }

    pub async fn post(&self, path: &str, body: &Value) -> Result<Value, HttpError> {
        self.call(reqwest::Method::POST, path, &[], Some(body))
            .await
    }

    pub async fn put(&self, path: &str, body: &Value) -> Result<Value, HttpError> {
        self.call(reqwest::Method::PUT, path, &[], Some(body)).await
    }

    pub async fn delete(&self, path: &str, body: Option<&Value>) -> Result<Value, HttpError> {
        self.call(reqwest::Method::DELETE, path, &[], body).await
    }

    /// GET a body as text (file contents), following redirects.
    pub async fn get_text(&self, path: &str) -> Result<String, HttpError> {
        let request = self.client.get(format!("{}{path}", self.base));
        let response = self
            .authorize(request)
            .send()
            .await
            .map_err(|e| self.transport(e))?;
        let status = response.status().as_u16();
        let text = response.text().await.unwrap_or_default();
        if (200..300).contains(&status) {
            Ok(text)
        } else {
            let data: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            Err(HttpError {
                status: Some(status),
                message: status_message(status, &data, &text),
            })
        }
    }

    /// For `doctor --probe`: GET `path` with the credentials. Any answer
    /// other than a refused key counts as reachable.
    pub async fn probe(&self, path: &str) -> Result<String, String> {
        let request = self
            .client
            .get(format!("{}{path}", self.base))
            .timeout(Duration::from_secs(8));
        let response = self
            .authorize(request)
            .send()
            .await
            .map_err(|e| self.transport(e).message)?;
        match response.status().as_u16() {
            401 | 403 => Err(format!(
                "{} answered HTTP {}: the API key was refused",
                self.base,
                response.status().as_u16()
            )),
            s => Ok(format!("{} answered HTTP {s}", self.base)),
        }
    }
}

/// `HTTP <status>: <detail>`, with a fixed message for a refused key (the
/// server's text could echo it).
pub fn status_message(status: u16, data: &Value, text: &str) -> String {
    if matches!(status, 401 | 403) {
        return format!("HTTP {status}: the API key was refused");
    }
    let detail = ["detail", "message", "error"]
        .iter()
        .find_map(|k| data.get(*k))
        .map(|d| match d {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
        .unwrap_or_else(|| {
            if data.is_null() {
                text.trim().to_string()
            } else {
                String::new()
            }
        });
    let detail = one_line(&clip(&detail, 200));
    if detail.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {detail}")
    }
}

/// Percent-encode one path segment (ids are user- or server-chosen).
pub fn segment(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

// --- Tools ----------------------------------------------------------------

type Call = dyn Fn(Value) -> BoxFuture<'static, Result<ToolOutput, ToolError>> + Send + Sync;

/// A tool whose body is a closure; keeps each provider's tools short.
pub struct FnTool {
    spec: ToolSpec,
    call: Box<Call>,
}

/// Build a tool. Memory tools never ask for approval: the built-in `memory`
/// tool does not either, and the exchange is saved after every turn anyway.
pub fn tool<F, Fut>(name: &str, description: &str, parameters: Value, f: F) -> Box<dyn Tool>
where
    F: Fn(Value) -> Fut + Send + Sync + 'static,
    Fut: std::future::Future<Output = Result<ToolOutput, ToolError>> + Send + 'static,
{
    Box::new(FnTool {
        spec: ToolSpec {
            name: name.to_string(),
            description: description.to_string(),
            parameters,
            needs_approval: false,
        },
        call: Box::new(move |args| Box::pin(f(args))),
    })
}

#[async_trait]
impl Tool for FnTool {
    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        (self.call)(args).await
    }
}

/// A required, non-empty string argument.
pub fn arg(tool: &str, args: &Value, key: &str) -> Result<String, ToolError> {
    opt(args, key).ok_or_else(|| ToolError::InvalidArgs {
        tool: tool.into(),
        message: format!("missing '{key}'"),
    })
}

/// An optional, non-empty string argument.
pub fn opt(args: &Value, key: &str) -> Option<String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(String::from)
}

pub fn opt_u64(args: &Value, key: &str) -> Option<u64> {
    match args.get(key)? {
        Value::Number(n) => n.as_u64().or_else(|| n.as_f64().map(|f| f.max(0.0) as u64)),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn opt_f64(args: &Value, key: &str) -> Option<f64> {
    match args.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub fn opt_bool(args: &Value, key: &str) -> Option<bool> {
    match args.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// A tool result: pretty JSON on success, `"<what> failed: <error>"` as an
/// error result otherwise (the model sees both; neither aborts the turn).
pub fn json_result(what: &str, result: Result<Value, impl std::fmt::Display>) -> ToolOutput {
    match result {
        Ok(value) => ToolOutput::ok(
            serde_json::to_string_pretty(&value).unwrap_or_else(|_| value.to_string()),
        ),
        Err(e) => ToolOutput::error(format!("{what} failed: {e}")),
    }
}

/// A JSON schema object with the given properties and required keys.
pub fn params(properties: Value, required: &[&str]) -> Value {
    serde_json::json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// Seconds as a `Duration`, at least `min`.
pub fn seconds(value: Option<f64>, default: f64, min: f64) -> Duration {
    let v = value.filter(|v| v.is_finite()).unwrap_or(default).max(min);
    Duration::from_millis((v * 1000.0) as u64)
}

// --- Hindsight ------------------------------------------------------------

#[async_trait]
impl ExternalMemory for crate::hindsight::Hindsight {
    fn tools(self: Arc<Self>) -> Vec<Box<dyn Tool>> {
        crate::hindsight::tools(&self)
    }

    fn describe(&self) -> String {
        let c = self.config();
        let extra = if c.recall_additional_banks.is_empty() {
            String::new()
        } else {
            format!(
                ", also recalls from {} (read-only)",
                c.recall_additional_banks.join(", ")
            )
        };
        format!(
            "hindsight: {} at {}, bank {}{extra} ({} mode; settings from {})",
            c.mode, c.api_url, c.bank_id, c.memory_mode, c.source
        )
    }

    async fn probe(&self) -> Result<String, String> {
        self.health().await?;
        Ok(self.config().api_url.clone())
    }
}

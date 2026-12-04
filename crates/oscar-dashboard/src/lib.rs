//! Oscar's local web dashboard: an HTTP server for a small page (static
//! HTML, CSS and JavaScript compiled into the binary) and the JSON API it
//! uses. The work behind each endpoint is the [`Backend`]'s; this crate is
//! the HTTP side and its security:
//!
//! - **Loopback by default.** Anything else needs `public` and a configured
//!   key ([`check_listen`]). On loopback the `Host` header must name the
//!   loopback address, so a page on another site cannot rebind its name to
//!   this server.
//! - **A token on every request.** The access token (random per run, or the
//!   configured key) is typed into the login form once, or a dashboard
//!   user's name and password (Argon2id hashes, see [`users`]); the server
//!   then sets an HttpOnly, SameSite=Strict session cookie (a separate
//!   random id). Scripts may send `Authorization: Bearer <token>` instead.
//!   Only the login page and its assets are served without it. Wrong
//!   tokens and passwords count together towards the lockout.
//! - **CSRF.** Every state-changing request is a POST that must carry the
//!   session's CSRF token (`X-CSRF-Token`) and come from this origin
//!   (`Origin`, or `Referer`). Nothing changes on GET.
//! - **A strict Content-Security-Policy** on every response: scripts and
//!   styles from this server only, no inline code, no third-party assets,
//!   no framing.
//! - **No secrets to the browser.** The backend masks what it returns, and
//!   every string in every JSON response and stream event goes through
//!   Oscar's redaction again on the way out.
//! - **Limits** on body size, connections and concurrent turns.
//! - **A read-only view.** While the backend shows another profile without
//!   the owner's confirmation ([`Backend::read_only`]), every state-changing
//!   request is refused.
//! - **Plugin pages are sandboxed.** A plugin's static pages are served
//!   under `/plugins/<name>/<key>/…` (the key is random per run and handed
//!   only to signed-in pages) with the same policy plus `sandbox
//!   allow-scripts`: they run in an origin of their own, so they can never
//!   use the owner's sign-in, read the API or answer an approval.

#![forbid(unsafe_code)]

pub mod chat;
pub mod users;

pub use chat::{
    Answer, ApprovalChoice, ApprovalRequest, Asker, ChatEvent, ClarifyQuestion, Pending, ToolState,
};

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::body::{Body as _, Incoming};
use hyper::header::{HeaderMap, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use tokio::sync::{Semaphore, mpsc};

/// Default address: loopback only.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8650";
/// Largest request body.
pub const MAX_BODY: usize = 256 * 1024;
/// Largest login form.
const MAX_LOGIN_BODY: usize = 4 * 1024;
/// Connections open at once; more are closed on arrival.
pub const MAX_CONNECTIONS: usize = 32;
/// Shortest key accepted when listening beyond loopback.
pub const MIN_PUBLIC_KEY: usize = 16;
/// The session cookie.
pub const COOKIE: &str = "oscar_dashboard";
/// The header carrying the CSRF token.
pub const CSRF_HEADER: &str = "x-csrf-token";
/// How long a sign-in lasts.
const SESSION_TTL: Duration = Duration::from_secs(12 * 3600);
/// Sign-ins kept at once (the oldest goes first).
const MAX_SESSIONS: usize = 16;
/// Failed sign-ins tolerated in [`FAILURE_WINDOW`] before refusing all.
const MAX_FAILURES: usize = 10;
const FAILURE_WINDOW: Duration = Duration::from_secs(300);
/// Longest a client may take to send the request headers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// Keeps a quiet stream (and proxies) open.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// Longest chat message.
const MAX_MESSAGE_CHARS: usize = 32_000;

/// Every response carries these.
pub const CSP: &str = "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; \
                       connect-src 'self'; font-src 'self'; form-action 'self'; \
                       frame-ancestors 'none'; base-uri 'none'";

const INDEX_HTML: &str = include_str!("../assets/index.html");
const LOGIN_HTML: &str = include_str!("../assets/login.html");
const APP_JS: &str = include_str!("../assets/app.js");
const LOGIN_JS: &str = include_str!("../assets/login.js");
const APP_CSS: &str = include_str!("../assets/app.css");
const FAVICON: &str = include_str!("../assets/favicon.svg");

/// `n` random bytes as hex.
pub fn random_hex(n: usize) -> String {
    let mut buf = vec![0u8; n];
    if getrandom::fill(&mut buf).is_err() {
        // No secure randomness: refuse to make guessable tokens.
        panic!("no secure random numbers available");
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

/// A fresh access token (256 bits).
pub fn new_token() -> String {
    random_hex(32)
}

/// Whether listening on `addr` is allowed: loopback always; anything else
/// only with `public` and a key of at least [`MIN_PUBLIC_KEY`] characters.
pub fn check_listen(addr: &SocketAddr, key: Option<&str>, public: bool) -> Result<(), String> {
    check_listen_with(addr, key, 0, public)
}

/// [`check_listen`], where `users` dashboard users (name and password) may
/// stand in for the key.
pub fn check_listen_with(
    addr: &SocketAddr,
    key: Option<&str>,
    users: usize,
    public: bool,
) -> Result<(), String> {
    if addr.ip().is_loopback() {
        return Ok(());
    }
    if !public {
        return Err(format!(
            "{addr} can be reached from other machines, and the dashboard acts as you. Listen on \
             127.0.0.1, or pass --public (with OSCAR_DASHBOARD_KEY set or a dashboard user) to \
             confirm."
        ));
    }
    match key {
        None if users > 0 => Ok(()),
        None => Err(
            "--public needs OSCAR_DASHBOARD_KEY (credentials.env or the environment): a key you \
             chose, not a token that changes every run; or a dashboard user (`oscar dashboard \
             user add <name>`)"
                .into(),
        ),
        Some(k) if k.chars().count() < MIN_PUBLIC_KEY => Err(format!(
            "OSCAR_DASHBOARD_KEY is too short to listen beyond this machine (at least \
             {MIN_PUBLIC_KEY} characters)"
        )),
        Some(_) => Ok(()),
    }
}

// ---- the backend ------------------------------------------------------------

/// An error to show in the page: an HTTP status and a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

impl ApiError {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::new(400, message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(404, message)
    }

    pub fn unavailable() -> Self {
        Self::new(501, "not available in this dashboard")
    }
}

impl From<String> for ApiError {
    fn from(message: String) -> Self {
        Self::bad_request(message)
    }
}

pub type ApiResult = Result<Value, ApiError>;

/// A file to download.
#[derive(Debug, Clone)]
pub struct Download {
    pub filename: String,
    pub mime: String,
    pub body: String,
}

/// A chat message from the page.
#[derive(Debug, Clone)]
pub struct ChatTurn {
    /// Continue this session; `None` starts a new one.
    pub session: Option<String>,
    pub text: String,
}

/// What a turn came to.
#[derive(Debug, Clone)]
pub struct ChatReply {
    pub session: String,
    pub text: String,
    /// `{"prompt_tokens":…, "completion_tokens":…, "cost_usd":…}`.
    pub usage: Value,
}

/// The work behind the endpoints. Every value returned must already be
/// safe to show (secrets masked); the server redacts again regardless.
/// Methods default to "not available".
#[async_trait]
#[allow(unused_variables)]
pub trait Backend: Send + Sync + 'static {
    fn status(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Recent sessions, newest first: active ones, or with `archived` the
    /// archived ones.
    fn sessions(&self, limit: usize, archived: bool) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// `archive`, `unarchive`, `pin` or `unpin` one session.
    fn session_action(&self, id: &str, action: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn search_sessions(&self, query: &str, limit: usize) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn transcript(&self, id: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn export(&self, id: &str, format: &str) -> Result<Download, ApiError> {
        Err(ApiError::unavailable())
    }
    fn jobs(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn create_job(&self, spec: &Value) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// `pause`, `resume` or `remove`.
    fn job_action(&self, id: &str, action: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn board(&self, board: Option<&str>) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn move_card(&self, id: i64, column: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn skills(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn skill(&self, name: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn proposals(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn proposal(&self, id: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn decide_proposal(&self, id: &str, accept: bool) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn memory(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// `edit`: `{"action": "add"|"replace"|"remove", "index": n, "text": …}`.
    fn edit_memory(&self, scope: &str, edit: &Value) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn config(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn set_config(&self, key: &str, value: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn unset_config(&self, key: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Write-only: the value is never returned or shown again.
    fn set_secret(&self, name: &str, value: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn logs(&self, source: &str, lines: usize) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Run one chat turn, streaming through `asker`.
    async fn chat(&self, turn: ChatTurn, asker: Asker) -> Result<ChatReply, String> {
        Err("chat is not available in this dashboard".into())
    }
    /// How Oscar has been used over the last `days` days.
    fn analytics(&self, days: u32) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Change a job: `{"name", "schedule", "prompt", "deliver"}` (absent
    /// keys stay as they are).
    fn update_job(&self, id: &str, spec: &Value) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// A job's recent runs, newest first.
    fn job_runs(&self, id: &str, limit: usize) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// The inbox, newest first: `{"unread": n, "items": [...]}`, all of
    /// it or only the unread results.
    fn inbox(&self, limit: usize, unread_only: bool) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// One inbox result in full, marked read.
    fn inbox_item(&self, id: i64) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// `read`, `unread` or `remove` one inbox result; `read-all` for all
    /// (`id` 0).
    fn inbox_action(&self, id: i64, action: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Turn a skill on or off.
    fn toggle_skill(&self, name: &str, enabled: bool) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Skills the hub's sources offer that match `query`.
    async fn hub_search(&self, query: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Fetch a skill and scan it, installing nothing: what it is, the scan's
    /// findings and the content hash an install must confirm.
    async fn hub_preview(&self, source: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Install a skill whose preview the owner saw: only when the fetched
    /// content still has hash `confirm`; dangerous findings need `force`.
    async fn hub_install(&self, source: &str, confirm: &str, force: bool) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// The skill curator's state.
    fn curator(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// MCP servers, their tools and sign-ins.
    fn mcp(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn mcp_add(&self, spec: &Value) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// `remove`, `enable`, `disable` or `logout`.
    fn mcp_action(&self, name: &str, action: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Connect and list a server's tools again.
    async fn mcp_refresh(&self, name: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Start an OAuth sign-in: the address to open (or a device code); it
    /// completes in the background.
    async fn mcp_login(&self, name: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// The address the browser ended on, for a sign-in waiting for it.
    fn mcp_login_paste(&self, name: &str, url: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Chat platforms' settings (secrets as set / not set) and the pairing
    /// queue.
    fn channels(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn set_channel(&self, platform: &str, key: &str, value: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Write-only: the value is never returned or shown again.
    fn set_channel_secret(&self, platform: &str, name: &str, value: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    fn pairing_action(&self, code: &str, approve: bool, platform: Option<&str>) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// The gateway service and processes.
    fn gateway(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// `start`, `stop` or `restart` the gateway service.
    fn gateway_control(&self, verb: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Hooks, their consent, and event webhooks.
    fn hooks(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Run the hooks of `event` with a made-up event.
    async fn test_hook(&self, event: &str, tool: &str) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// The profiles, and which one the dashboard shows.
    fn profiles(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// Show profile `name`: read-only unless `write` (the owner confirmed).
    fn switch_profile(&self, name: &str, write: bool) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// `Some(why)` while state-changing requests are refused (another
    /// profile shown read-only).
    fn read_only(&self) -> Option<String> {
        None
    }
    /// Installed plugins and the dashboard pages of enabled ones
    /// (`{"plugins": […], "pages": [{"plugin", "title", "file"}]}`).
    fn plugins(&self) -> ApiResult {
        Err(ApiError::unavailable())
    }
    /// A file of an enabled plugin's dashboard folder: (MIME type, bytes).
    fn plugin_file(&self, plugin: &str, path: &str) -> Result<(String, Vec<u8>), ApiError> {
        Err(ApiError::unavailable())
    }
}

// ---- options and state ------------------------------------------------------

/// How the server runs.
#[derive(Debug, Clone)]
pub struct Options {
    /// The access token typed into the login form (or sent as a bearer).
    pub token: String,
    /// Listening beyond loopback was confirmed: the `Host` check is off.
    pub public: bool,
    pub max_body: usize,
    /// Chat turns running at once; more get HTTP 429.
    pub max_turns: usize,
    /// Dashboard users who may sign in with a name and password.
    pub users: users::Users,
}

impl Options {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into(),
            public: false,
            max_body: MAX_BODY,
            max_turns: 2,
            users: users::Users::default(),
        }
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    let mut out = [0u8; 32];
    out.copy_from_slice(&sha2::Sha256::digest(bytes));
    out
}

fn same(a: &[u8; 32], given: &str) -> bool {
    use subtle::ConstantTimeEq;
    a.ct_eq(&digest(given.as_bytes())).into()
}

struct SignIn {
    csrf: String,
    started: Instant,
    /// The dashboard user who signed in (`None`: the access token).
    user: Option<String>,
}

/// Tokens, sign-ins and failed attempts.
struct Auth {
    token: [u8; 32],
    users: Arc<users::Users>,
    sessions: Mutex<HashMap<[u8; 32], SignIn>>,
    failures: Mutex<VecDeque<Instant>>,
}

/// Who is asking.
enum Caller {
    /// Signed in with the cookie: the session id's digest.
    Cookie([u8; 32]),
    /// The token as a bearer: no ambient credential, no CSRF token needed.
    Bearer,
}

impl Auth {
    fn new(token: &str, users: users::Users) -> Self {
        Self {
            token: digest(token.as_bytes()),
            users: Arc::new(users),
            sessions: Mutex::default(),
            failures: Mutex::default(),
        }
    }

    fn user(&self, key: &[u8; 32]) -> Option<String> {
        self.sessions.lock().ok()?.get(key)?.user.clone()
    }

    fn identify(&self, headers: &HeaderMap) -> Option<Caller> {
        if let Some(given) = headers
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            })
        {
            return same(&self.token, given.trim()).then_some(Caller::Bearer);
        }
        let sid = cookie(headers, COOKIE)?;
        let key = digest(sid.as_bytes());
        let mut sessions = self.sessions.lock().ok()?;
        match sessions.get(&key) {
            Some(s) if s.started.elapsed() < SESSION_TTL => Some(Caller::Cookie(key)),
            Some(_) => {
                sessions.remove(&key);
                None
            }
            None => None,
        }
    }

    fn csrf_ok(&self, key: &[u8; 32], given: Option<&str>) -> bool {
        let Some(given) = given else { return false };
        let Ok(sessions) = self.sessions.lock() else {
            return false;
        };
        sessions
            .get(key)
            .is_some_and(|s| same(&digest(s.csrf.as_bytes()), given))
    }

    fn csrf(&self, key: &[u8; 32]) -> Option<String> {
        self.sessions.lock().ok()?.get(key).map(|s| s.csrf.clone())
    }

    /// Too many recent failures: refuse sign-ins for now.
    fn locked(&self) -> bool {
        let Ok(mut failures) = self.failures.lock() else {
            return true;
        };
        while failures
            .front()
            .is_some_and(|t| t.elapsed() > FAILURE_WINDOW)
        {
            failures.pop_front();
        }
        failures.len() >= MAX_FAILURES
    }

    fn failed(&self) {
        if let Ok(mut failures) = self.failures.lock() {
            failures.push_back(Instant::now());
        }
    }

    /// A new sign-in: (session id for the cookie).
    fn sign_in(&self, user: Option<String>) -> String {
        let sid = random_hex(32);
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.retain(|_, s| s.started.elapsed() < SESSION_TTL);
            while sessions.len() >= MAX_SESSIONS {
                let oldest = sessions
                    .iter()
                    .min_by_key(|(_, s)| s.started)
                    .map(|(k, _)| *k);
                match oldest {
                    Some(k) => sessions.remove(&k),
                    None => break,
                };
            }
            sessions.insert(
                digest(sid.as_bytes()),
                SignIn {
                    csrf: random_hex(32),
                    started: Instant::now(),
                    user,
                },
            );
        }
        sid
    }

    fn sign_out(&self, key: &[u8; 32]) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(key);
        }
    }
}

/// A cookie's value from the `Cookie` headers.
fn cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all("cookie")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .find_map(|pair| {
            let (k, v) = pair.trim().split_once('=')?;
            (k == name).then(|| v.trim().to_string())
        })
        .filter(|v| !v.is_empty())
}

struct State {
    backend: Arc<dyn Backend>,
    auth: Auth,
    pending: Arc<Pending>,
    turns: Arc<Semaphore>,
    busy: Arc<Mutex<HashSet<String>>>,
    max_body: usize,
    local: SocketAddr,
    public: bool,
    /// The path key of plugin pages this run (see the module notes).
    plugin_key: String,
}

type Body = BoxBody<Bytes, Infallible>;
/// A response that ends a request early (boxed: responses are large).
type Refusal = Box<Response<Body>>;

/// Serve on `listener` until `shutdown` resolves.
pub async fn serve(
    listener: tokio::net::TcpListener,
    backend: Arc<dyn Backend>,
    options: Options,
    shutdown: impl std::future::Future<Output = ()>,
) -> std::io::Result<()> {
    let local = listener.local_addr()?;
    let state = Arc::new(State {
        backend,
        auth: Auth::new(&options.token, options.users),
        pending: Arc::default(),
        turns: Arc::new(Semaphore::new(options.max_turns.max(1))),
        busy: Arc::default(),
        max_body: options.max_body,
        local,
        public: options.public,
        plugin_key: random_hex(16),
    });
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!("dashboard accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => return Ok(()),
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            tracing::warn!("dashboard: too many connections; closing one from {peer}");
            continue;
        };
        let state = state.clone();
        tokio::spawn(async move {
            let service = hyper::service::service_fn(move |req| {
                let state = state.clone();
                async move { Ok::<_, Infallible>(handle(state, req).await) }
            });
            let conn = hyper::server::conn::http1::Builder::new()
                .timer(hyper_util::rt::TokioTimer::new())
                .header_read_timeout(HEADER_TIMEOUT)
                .max_buf_size(64 * 1024)
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service);
            if let Err(e) = conn.await {
                tracing::debug!("dashboard connection from {peer}: {e}");
            }
            drop(permit);
        });
    }
}

// ---- responses --------------------------------------------------------------

fn with_body(status: StatusCode, mime: &str, body: impl Into<Bytes>) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", mime)
        .body(Full::new(body.into()).boxed())
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

/// Every string in `value` through Oscar's redaction.
pub fn redact_value(value: Value) -> Value {
    match value {
        Value::String(s) => Value::String(oscar_core::redact(&s)),
        Value::Array(items) => Value::Array(items.into_iter().map(redact_value).collect()),
        Value::Object(map) => {
            Value::Object(map.into_iter().map(|(k, v)| (k, redact_value(v))).collect())
        }
        other => other,
    }
}

fn json_response(status: StatusCode, value: Value) -> Response<Body> {
    with_body(status, "application/json", redact_value(value).to_string())
}

fn json_error(status: u16, message: &str) -> Response<Body> {
    json_response(
        StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_REQUEST),
        json!({"error": message}),
    )
}

fn redirect(to: &str) -> Response<Body> {
    Response::builder()
        .status(StatusCode::SEE_OTHER)
        .header("location", to)
        .body(Full::new(Bytes::new()).boxed())
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

/// The security headers every response carries.
fn secure(response: &mut Response<Body>) {
    let h = response.headers_mut();
    let has_cache = h.contains_key("cache-control");
    // Only plugin assets say otherwise (see `plugin_page`).
    let has_corp = h.contains_key("cross-origin-resource-policy");
    // A response may carry a stricter policy of its own (plugin pages add
    // `sandbox`); anything that does not start with the policy is replaced.
    let stricter = h
        .get("content-security-policy")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with(CSP));
    let mut set = |name: &'static str, value: &'static str| {
        h.insert(name, HeaderValue::from_static(value));
    };
    if !stricter {
        set("content-security-policy", CSP);
    }
    set("x-content-type-options", "nosniff");
    set("x-frame-options", "DENY");
    // Not no-referrer: under it a form POST carries `Origin: null`, and the
    // login's origin check would refuse it. Nothing leaves this origin.
    set("referrer-policy", "same-origin");
    set("cross-origin-opener-policy", "same-origin");
    if !has_corp {
        set("cross-origin-resource-policy", "same-origin");
    }
    set(
        "permissions-policy",
        "camera=(), microphone=(), geolocation=(), payment=(), usb=()",
    );
    if !has_cache {
        set("cache-control", "no-store");
    }
}

async fn handle(state: Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let started = Instant::now();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let mut response = route(&state, req).await;
    secure(&mut response);
    // The path only: queries may carry search words, never logged.
    tracing::info!(
        "dashboard {method} {path} {} {}ms",
        response.status().as_u16(),
        started.elapsed().as_millis()
    );
    response
}

// ---- request checks ---------------------------------------------------------

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// On loopback, the `Host` header must name this server's loopback address
/// (a page whose name was rebound to 127.0.0.1 sends its own name).
fn host_ok(state: &State, headers: &HeaderMap) -> bool {
    if state.public {
        return true;
    }
    let Some(host) = header(headers, "host") else {
        return false;
    };
    let port = state.local.port();
    let mut allowed = vec![
        format!("127.0.0.1:{port}"),
        format!("localhost:{port}"),
        format!("[::1]:{port}"),
        state.local.to_string(),
    ];
    if port == 80 {
        allowed.extend(["127.0.0.1".into(), "localhost".into(), "[::1]".into()]);
    }
    allowed.iter().any(|a| a.eq_ignore_ascii_case(host))
}

/// `scheme://authority/...` → `authority`.
fn authority(url: &str) -> Option<&str> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))?;
    Some(rest.split(['/', '?', '#']).next().unwrap_or(rest))
}

/// A state-changing request must come from this origin: `Origin` (or,
/// without one, `Referer`) names the same host as `Host`. `require`: one
/// of the two must be present (cookie sign-ins).
fn origin_ok(headers: &HeaderMap, require: bool) -> bool {
    let Some(host) = header(headers, "host") else {
        return false;
    };
    match header(headers, "origin").or_else(|| header(headers, "referer")) {
        Some(source) => authority(source).is_some_and(|a| a.eq_ignore_ascii_case(host)),
        None => !require,
    }
}

/// `a=1&b=x%20y` → map (later keys win).
fn form(text: &str) -> HashMap<String, String> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (percent_decode(k), percent_decode(v))
        })
        .collect()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                    }
                    None => {
                        out.push(b'%');
                        i += 1;
                    }
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn read_body(req: Request<Incoming>, limit: usize) -> Result<Bytes, Refusal> {
    if req.body().size_hint().lower() > limit as u64 {
        return Err(Box::new(json_error(
            413,
            &format!("the body is larger than {limit} bytes"),
        )));
    }
    match Limited::new(req.into_body(), limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => Err(Box::new(json_error(
            413,
            &format!("the body is larger than {limit} bytes"),
        ))),
        Err(_) => Err(Box::new(json_error(400, "could not read the request body"))),
    }
}

async fn read_json(state: &State, req: Request<Incoming>) -> Result<Value, Refusal> {
    let is_json = header(req.headers(), "content-type").is_some_and(|c| {
        c.trim()
            .to_ascii_lowercase()
            .starts_with("application/json")
    });
    if !is_json {
        return Err(Box::new(json_error(
            415,
            "send JSON (Content-Type: application/json)",
        )));
    }
    let bytes = read_body(req, state.max_body).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| Box::new(json_error(400, &format!("the body is not JSON: {e}"))))
}

/// A sync backend call, off the async threads.
async fn call<T: Send + 'static>(
    state: &State,
    f: impl FnOnce(&dyn Backend) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let backend = state.backend.clone();
    tokio::task::spawn_blocking(move || f(backend.as_ref()))
        .await
        .unwrap_or_else(|e| Err(ApiError::new(500, format!("the request stopped: {e}"))))
}

fn reply(result: ApiResult) -> Response<Body> {
    match result {
        Ok(value) => json_response(StatusCode::OK, value),
        Err(e) => json_error(e.status, &e.message),
    }
}

fn str_field<'a>(body: &'a Value, key: &str) -> Option<&'a str> {
    body.get(key).and_then(Value::as_str)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
}

// ---- routes -----------------------------------------------------------------

fn asset(path: &str) -> Option<(&'static str, &'static str)> {
    Some(match path {
        "/assets/app.js" => ("text/javascript; charset=utf-8", APP_JS),
        "/assets/login.js" => ("text/javascript; charset=utf-8", LOGIN_JS),
        "/assets/app.css" => ("text/css; charset=utf-8", APP_CSS),
        "/assets/favicon.svg" => ("image/svg+xml", FAVICON),
        _ => return None,
    })
}

async fn route(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    if !host_ok(state, req.headers()) {
        return with_body(
            StatusCode::MISDIRECTED_REQUEST,
            "text/plain; charset=utf-8",
            "this dashboard answers on its loopback address only\n",
        );
    }
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    // Plugin pages carry their own key (a sandboxed page has no cookie).
    if method == Method::GET && path.starts_with("/plugins/") {
        return plugin_page(state, &path).await;
    }
    // The login page and what it needs are the only public resources.
    match (&method, path.as_str()) {
        (&Method::GET, "/login") => {
            return with_body(StatusCode::OK, "text/html; charset=utf-8", LOGIN_HTML);
        }
        (&Method::POST, "/login") => return login(state, req).await,
        (&Method::GET, "/assets/login.js" | "/assets/app.css" | "/assets/favicon.svg") => {
            let (mime, body) = asset(&path).unwrap_or(("text/plain", ""));
            let mut r = with_body(StatusCode::OK, mime, body);
            r.headers_mut()
                .insert("cache-control", HeaderValue::from_static("no-cache"));
            return r;
        }
        _ => {}
    }
    let Some(caller) = state.auth.identify(req.headers()) else {
        if path.starts_with("/api/") || method != Method::GET {
            let mut r = json_error(
                401,
                "sign in first (the access token is on Oscar's terminal)",
            );
            r.headers_mut()
                .insert("www-authenticate", HeaderValue::from_static("Bearer"));
            return r;
        }
        return redirect("/login");
    };
    if method != Method::GET && method != Method::HEAD {
        let cookie_caller = matches!(caller, Caller::Cookie(_));
        if !origin_ok(req.headers(), cookie_caller) {
            return json_error(
                403,
                "refused: the request does not come from this dashboard",
            );
        }
        if let Caller::Cookie(key) = &caller
            && !state.auth.csrf_ok(key, header(req.headers(), CSRF_HEADER))
        {
            return json_error(
                403,
                "refused: missing or wrong CSRF token (reload the page)",
            );
        }
    }
    let segments: Vec<String> = path
        .trim_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .map(percent_decode)
        .collect();
    let seg: Vec<&str> = segments.iter().map(String::as_str).collect();
    // Another profile shown read-only: nothing changes but the view.
    if method != Method::GET
        && method != Method::HEAD
        && !matches!(seg.as_slice(), ["logout"] | ["api", "profiles", "switch"])
    {
        let backend = state.backend.clone();
        if let Ok(Some(why)) = tokio::task::spawn_blocking(move || backend.read_only()).await {
            return json_response(
                StatusCode::FORBIDDEN,
                json!({"error": why, "read_only": true}),
            );
        }
    }
    let query = form(req.uri().query().unwrap_or(""));
    let limit = |default: usize, max: usize| {
        query
            .get("limit")
            .or_else(|| query.get("lines"))
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(default)
            .clamp(1, max)
    };

    match (method.clone(), seg.as_slice()) {
        (Method::GET, []) => with_body(StatusCode::OK, "text/html; charset=utf-8", INDEX_HTML),
        (Method::GET, ["assets", _]) => match asset(&path) {
            Some((mime, body)) => {
                let mut r = with_body(StatusCode::OK, mime, body);
                r.headers_mut()
                    .insert("cache-control", HeaderValue::from_static("no-cache"));
                r
            }
            None => json_error(404, "no such asset"),
        },
        (Method::POST, ["logout"]) => {
            if let Caller::Cookie(key) = &caller {
                state.auth.sign_out(key);
            }
            let mut r = json_response(StatusCode::OK, json!({"ok": true}));
            r.headers_mut().insert(
                "set-cookie",
                HeaderValue::from_static(
                    "oscar_dashboard=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
                ),
            );
            r
        }
        (Method::GET, ["api", "session"]) => {
            let (csrf, user) = match &caller {
                Caller::Cookie(key) => (state.auth.csrf(key), state.auth.user(key)),
                Caller::Bearer => (None, None),
            };
            let backend = state.backend.clone();
            let read_only = tokio::task::spawn_blocking(move || backend.read_only())
                .await
                .ok()
                .flatten();
            // The CSRF token is not a credential on its own; it is the
            // one value the page needs from here.
            with_body(
                StatusCode::OK,
                "application/json",
                json!({
                    "csrf": csrf,
                    "user": user,
                    "read_only": read_only.map(|r| oscar_core::redact(&r)),
                    "version": env!("CARGO_PKG_VERSION"),
                })
                .to_string(),
            )
        }
        (Method::GET, ["api", "status"]) => reply(call(state, |b| b.status()).await),
        (Method::GET, ["api", "sessions"]) => {
            let n = limit(50, 500);
            let archived = query
                .get("archived")
                .is_some_and(|v| matches!(v.as_str(), "1" | "true" | "yes"));
            reply(call(state, move |b| b.sessions(n, archived)).await)
        }
        (Method::GET, ["api", "sessions", "search"]) => {
            let q = query.get("q").cloned().unwrap_or_default();
            if q.trim().is_empty() || q.chars().count() > 500 {
                return json_error(400, "search words: 1 to 500 characters (?q=…)");
            }
            let n = limit(30, 200);
            reply(call(state, move |b| b.search_sessions(&q, n)).await)
        }
        (Method::GET, ["api", "sessions", id]) if valid_id(id) => {
            let id = id.to_string();
            reply(call(state, move |b| b.transcript(&id)).await)
        }
        (Method::GET, ["api", "sessions", id, "export"]) if valid_id(id) => {
            let id = id.to_string();
            let format = query.get("format").cloned().unwrap_or_else(|| "md".into());
            match call(state, move |b| b.export(&id, &format)).await {
                Ok(download) => download_response(download),
                Err(e) => json_error(e.status, &e.message),
            }
        }
        (Method::POST, ["api", "sessions", id, action])
            if valid_id(id) && matches!(*action, "archive" | "unarchive" | "pin" | "unpin") =>
        {
            let (id, action) = (id.to_string(), action.to_string());
            reply(call(state, move |b| b.session_action(&id, &action)).await)
        }
        (Method::POST, ["api", "chat"]) => chat(state, req).await,
        (Method::POST, ["api", "chat", "answer"]) => answer(state, req).await,
        (Method::GET, ["api", "jobs"]) => reply(call(state, |b| b.jobs()).await),
        (Method::POST, ["api", "jobs"]) => match read_json(state, req).await {
            Ok(body) => reply(call(state, move |b| b.create_job(&body)).await),
            Err(r) => *r,
        },
        (Method::POST, ["api", "jobs", id, action])
            if valid_id(id) && matches!(*action, "pause" | "resume" | "remove" | "run") =>
        {
            let (id, action) = (id.to_string(), action.to_string());
            reply(call(state, move |b| b.job_action(&id, &action)).await)
        }
        (Method::POST, ["api", "jobs", id]) if valid_id(id) => {
            let id = id.to_string();
            match read_json(state, req).await {
                Ok(body) => reply(call(state, move |b| b.update_job(&id, &body)).await),
                Err(r) => *r,
            }
        }
        (Method::GET, ["api", "jobs", id, "runs"]) if valid_id(id) => {
            let (id, n) = (id.to_string(), limit(30, 200));
            reply(call(state, move |b| b.job_runs(&id, n)).await)
        }
        (Method::GET, ["api", "inbox"]) => {
            let n = limit(50, 500);
            let unread = query.get("unread").is_some_and(|v| v == "1" || v == "true");
            reply(call(state, move |b| b.inbox(n, unread)).await)
        }
        (Method::POST, ["api", "inbox", "read-all"]) => {
            reply(call(state, |b| b.inbox_action(0, "read-all")).await)
        }
        (Method::GET, ["api", "inbox", id]) => match id.parse::<i64>() {
            Ok(id) if id > 0 => reply(call(state, move |b| b.inbox_item(id)).await),
            _ => json_error(400, "an inbox result is a number"),
        },
        (Method::POST, ["api", "inbox", id, action])
            if matches!(*action, "read" | "unread" | "remove") =>
        {
            match id.parse::<i64>() {
                Ok(id) if id > 0 => {
                    let action = action.to_string();
                    reply(call(state, move |b| b.inbox_action(id, &action)).await)
                }
                _ => json_error(400, "an inbox result is a number"),
            }
        }
        (Method::GET, ["api", "kanban"]) => {
            let board = query.get("board").cloned().filter(|b| !b.is_empty());
            reply(call(state, move |b| b.board(board.as_deref())).await)
        }
        (Method::POST, ["api", "kanban", "cards", id, "move"]) => {
            let Ok(id) = id.parse::<i64>() else {
                return json_error(400, "a card id is a number");
            };
            match read_json(state, req).await {
                Ok(body) => match str_field(&body, "column").map(str::to_string) {
                    Some(column) => reply(call(state, move |b| b.move_card(id, &column)).await),
                    None => json_error(400, "say which column: {\"column\": \"…\"}"),
                },
                Err(r) => *r,
            }
        }
        (Method::GET, ["api", "skills"]) => reply(call(state, |b| b.skills()).await),
        (Method::GET, ["api", "skills", name]) if valid_id(name) => {
            let name = name.to_string();
            reply(call(state, move |b| b.skill(&name)).await)
        }
        (Method::POST, ["api", "skills", name, verdict])
            if valid_id(name) && matches!(*verdict, "enable" | "disable") =>
        {
            let (name, on) = (name.to_string(), *verdict == "enable");
            reply(call(state, move |b| b.toggle_skill(&name, on)).await)
        }
        (Method::GET, ["api", "hub"]) => {
            let q = query.get("q").cloned().unwrap_or_default();
            if q.chars().count() > 200 {
                return json_error(400, "search words: at most 200 characters");
            }
            reply(state.backend.clone().hub_search(q.trim()).await)
        }
        (Method::POST, ["api", "hub", step]) if matches!(*step, "preview" | "install") => {
            let body = match read_json(state, req).await {
                Ok(b) => b,
                Err(r) => return *r,
            };
            let Some(source) = str_field(&body, "source")
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 2000)
            else {
                return json_error(400, "send {\"source\": …}");
            };
            let backend = state.backend.clone();
            if *step == "preview" {
                reply(backend.hub_preview(source).await)
            } else {
                let Some(confirm) = str_field(&body, "confirm").filter(|c| !c.is_empty()) else {
                    return json_error(
                        400,
                        "send the hash the preview showed as {\"confirm\": …} (preview first)",
                    );
                };
                let force = body.get("force").and_then(Value::as_bool) == Some(true);
                reply(backend.hub_install(source, confirm, force).await)
            }
        }
        (Method::GET, ["api", "curator"]) => reply(call(state, |b| b.curator()).await),
        (Method::GET, ["api", "proposals"]) => reply(call(state, |b| b.proposals()).await),
        (Method::GET, ["api", "proposals", id]) if valid_id(id) => {
            let id = id.to_string();
            reply(call(state, move |b| b.proposal(&id)).await)
        }
        (Method::POST, ["api", "proposals", id, verdict])
            if valid_id(id) && matches!(*verdict, "accept" | "reject") =>
        {
            let (id, accept) = (id.to_string(), *verdict == "accept");
            reply(call(state, move |b| b.decide_proposal(&id, accept)).await)
        }
        (Method::GET, ["api", "memory"]) => reply(call(state, |b| b.memory()).await),
        (Method::POST, ["api", "memory", scope]) if matches!(*scope, "memory" | "user") => {
            let scope = scope.to_string();
            match read_json(state, req).await {
                Ok(body) => reply(call(state, move |b| b.edit_memory(&scope, &body)).await),
                Err(r) => *r,
            }
        }
        (Method::GET, ["api", "config"]) => reply(call(state, |b| b.config()).await),
        (Method::POST, ["api", "config"]) => match read_json(state, req).await {
            Ok(body) => match (str_field(&body, "key"), str_field(&body, "value")) {
                (Some(key), Some(value)) => {
                    let (key, value) = (key.to_string(), value.to_string());
                    reply(call(state, move |b| b.set_config(&key, &value)).await)
                }
                _ => json_error(400, "send {\"key\": …, \"value\": …}"),
            },
            Err(r) => *r,
        },
        (Method::POST, ["api", "config", "unset"]) => match read_json(state, req).await {
            Ok(body) => match str_field(&body, "key").map(str::to_string) {
                Some(key) => reply(call(state, move |b| b.unset_config(&key)).await),
                None => json_error(400, "send {\"key\": …}"),
            },
            Err(r) => *r,
        },
        (Method::POST, ["api", "config", "secret"]) => match read_json(state, req).await {
            Ok(body) => match (str_field(&body, "name"), str_field(&body, "value")) {
                (Some(name), Some(value)) => {
                    let (name, value) = (name.to_string(), value.to_string());
                    reply(call(state, move |b| b.set_secret(&name, &value)).await)
                }
                _ => json_error(400, "send {\"name\": …, \"value\": …}"),
            },
            Err(r) => *r,
        },
        (Method::GET, ["api", "analytics"]) => {
            let days = query
                .get("days")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(30)
                .clamp(1, 365);
            reply(call(state, move |b| b.analytics(days)).await)
        }
        (Method::GET, ["api", "mcp"]) => reply(call(state, |b| b.mcp()).await),
        (Method::POST, ["api", "mcp"]) => match read_json(state, req).await {
            Ok(body) => reply(call(state, move |b| b.mcp_add(&body)).await),
            Err(r) => *r,
        },
        (Method::POST, ["api", "mcp", name, "refresh"]) if valid_id(name) => {
            reply(state.backend.clone().mcp_refresh(name).await)
        }
        (Method::POST, ["api", "mcp", name, "login"]) if valid_id(name) => {
            reply(state.backend.clone().mcp_login(name).await)
        }
        (Method::POST, ["api", "mcp", name, "paste"]) if valid_id(name) => {
            let name = name.to_string();
            match read_json(state, req).await {
                Ok(body) => match str_field(&body, "url").map(str::to_string) {
                    Some(url) if url.len() <= 8192 => {
                        reply(call(state, move |b| b.mcp_login_paste(&name, &url)).await)
                    }
                    _ => json_error(400, "send {\"url\": …} (the address the browser ended on)"),
                },
                Err(r) => *r,
            }
        }
        (Method::POST, ["api", "mcp", name, action])
            if valid_id(name) && matches!(*action, "remove" | "enable" | "disable" | "logout") =>
        {
            let (name, action) = (name.to_string(), action.to_string());
            reply(call(state, move |b| b.mcp_action(&name, &action)).await)
        }
        (Method::GET, ["api", "channels"]) => reply(call(state, |b| b.channels()).await),
        (Method::POST, ["api", "channels", platform])
            if matches!(*platform, "matrix" | "telegram" | "discord" | "slack") =>
        {
            let platform = platform.to_string();
            match read_json(state, req).await {
                Ok(body) => match (str_field(&body, "key"), str_field(&body, "value")) {
                    (Some(key), Some(value)) => {
                        let (key, value) = (key.to_string(), value.to_string());
                        reply(call(state, move |b| b.set_channel(&platform, &key, &value)).await)
                    }
                    _ => json_error(400, "send {\"key\": …, \"value\": …}"),
                },
                Err(r) => *r,
            }
        }
        (Method::POST, ["api", "channels", platform, "secret"])
            if matches!(*platform, "matrix" | "telegram" | "discord" | "slack") =>
        {
            let platform = platform.to_string();
            match read_json(state, req).await {
                Ok(body) => match (str_field(&body, "name"), str_field(&body, "value")) {
                    (Some(name), Some(value)) => {
                        let (name, value) = (name.to_string(), value.to_string());
                        reply(
                            call(state, move |b| {
                                b.set_channel_secret(&platform, &name, &value)
                            })
                            .await,
                        )
                    }
                    _ => json_error(400, "send {\"name\": …, \"value\": …}"),
                },
                Err(r) => *r,
            }
        }
        (Method::POST, ["api", "pairing", code, verdict])
            if valid_id(code) && matches!(*verdict, "approve" | "deny") =>
        {
            let (code, approve) = (code.to_string(), *verdict == "approve");
            match read_json(state, req).await {
                Ok(body) => {
                    let platform = str_field(&body, "platform")
                        .filter(|p| matches!(*p, "matrix" | "telegram" | "discord" | "slack"))
                        .map(str::to_string);
                    reply(
                        call(state, move |b| {
                            b.pairing_action(&code, approve, platform.as_deref())
                        })
                        .await,
                    )
                }
                Err(r) => *r,
            }
        }
        (Method::GET, ["api", "gateway"]) => reply(call(state, |b| b.gateway()).await),
        (Method::POST, ["api", "gateway", verb])
            if matches!(*verb, "start" | "stop" | "restart") =>
        {
            let verb = verb.to_string();
            reply(call(state, move |b| b.gateway_control(&verb)).await)
        }
        (Method::GET, ["api", "hooks"]) => reply(call(state, |b| b.hooks()).await),
        (Method::POST, ["api", "hooks", "test"]) => match read_json(state, req).await {
            Ok(body) => {
                let event = str_field(&body, "event").unwrap_or("").to_string();
                let tool = str_field(&body, "tool")
                    .filter(|t| !t.is_empty())
                    .unwrap_or("bash")
                    .to_string();
                if !valid_id(&event) || !valid_id(&tool) {
                    return json_error(400, "send {\"event\": …, \"tool\": …}");
                }
                reply(state.backend.clone().test_hook(&event, &tool).await)
            }
            Err(r) => *r,
        },
        (Method::GET, ["api", "profiles"]) => reply(call(state, |b| b.profiles()).await),
        (Method::POST, ["api", "profiles", "switch"]) => match read_json(state, req).await {
            Ok(body) => match str_field(&body, "name").map(str::to_string) {
                Some(name) if valid_id(&name) => {
                    let write = body.get("write").and_then(Value::as_bool) == Some(true);
                    // Writing to another profile needs its name typed again.
                    if write && str_field(&body, "confirm") != Some(name.as_str()) {
                        return json_error(
                            400,
                            "to change another profile from here, type its name to confirm",
                        );
                    }
                    reply(call(state, move |b| b.switch_profile(&name, write)).await)
                }
                _ => json_error(400, "send {\"name\": …}"),
            },
            Err(r) => *r,
        },
        (Method::GET, ["api", "plugins"]) => {
            let key = state.plugin_key.clone();
            reply(call(state, |b| b.plugins()).await.map(|mut v| {
                if let Some(pages) = v.get_mut("pages").and_then(Value::as_array_mut) {
                    for page in pages {
                        let url = match (page["plugin"].as_str(), page["file"].as_str()) {
                            (Some(p), Some(f)) => Some(format!("/plugins/{p}/{key}/{f}")),
                            _ => None,
                        };
                        page["url"] = json!(url);
                    }
                }
                v
            }))
        }
        (Method::GET, ["api", "logs"]) => {
            let source = query
                .get("source")
                .cloned()
                .unwrap_or_else(|| "errors".into());
            let n = limit(200, 2000);
            reply(call(state, move |b| b.logs(&source, n)).await)
        }
        (_, ["api", ..]) => json_error(404, &format!("no endpoint {method} {path}")),
        _ => json_error(404, "not found"),
    }
}

/// The largest plugin page file served.
const MAX_PLUGIN_FILE: usize = 2 * 1024 * 1024;

/// `GET /plugins/<name>/<key>/<file…>`: a plugin's static page or asset.
/// The key (random per run, handed only to signed-in pages) stands in for
/// the sign-in: a sandboxed page has none. Pages are served with the
/// dashboard's policy plus `sandbox allow-scripts`, so they run in an origin
/// of their own.
async fn plugin_page(state: &Arc<State>, path: &str) -> Response<Body> {
    let segments: Vec<String> = path
        .trim_start_matches('/')
        .split('/')
        .map(percent_decode)
        .collect();
    let (name, key, rest) = match segments.as_slice() {
        [first, name, key, rest @ ..] if first == "plugins" && !rest.is_empty() => {
            (name.clone(), key.clone(), rest.join("/"))
        }
        _ => return json_error(404, "not found"),
    };
    if !same(&digest(state.plugin_key.as_bytes()), &key) {
        return json_error(404, "not found");
    }
    let plugin_name_ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let rest_ok = !rest.is_empty()
        && rest.len() <= 300
        && !rest.contains('\\')
        && rest
            .split('/')
            .all(|p| !p.is_empty() && !p.starts_with('.') && !p.chars().any(char::is_control));
    if !plugin_name_ok || !rest_ok {
        return json_error(404, "not found");
    }
    let found = call(state, move |b| b.plugin_file(&name, &rest)).await;
    let (mime, bytes) = match found {
        Ok(found) => found,
        Err(e) => return json_error(e.status.clamp(400, 599), &e.message),
    };
    if bytes.len() > MAX_PLUGIN_FILE {
        return json_error(413, "the file is too large");
    }
    let mut r = with_body(StatusCode::OK, &mime, bytes);
    let h = r.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&format!("{CSP}; sandbox allow-scripts")) {
        h.insert("content-security-policy", v);
    }
    // Loaded by a page in an origin of its own: allowed across origins
    // (the key in the path is what guards it).
    h.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    r
}

fn download_response(download: Download) -> Response<Body> {
    let name: String = download
        .filename
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(100)
        .collect();
    let name = if name.is_empty() {
        "export.txt".to_string()
    } else {
        name
    };
    let mut r = with_body(
        StatusCode::OK,
        &download.mime,
        oscar_core::redact(&download.body),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")) {
        r.headers_mut().insert("content-disposition", v);
    }
    r
}

async fn login(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    if !origin_ok(req.headers(), false) {
        return redirect("/login?failed=origin");
    }
    if state.auth.locked() {
        return redirect("/login?failed=wait");
    }
    let body = match read_body(req, MAX_LOGIN_BODY).await {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let fields = form(&String::from_utf8_lossy(&body));
    let user = fields
        .get("user")
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    let signed_in = match &user {
        // A name and password: Argon2 off the async threads.
        Some(name) => {
            let password = fields.get("password").cloned().unwrap_or_default();
            let users = state.auth.users.clone();
            let name = name.clone();
            !password.is_empty()
                && tokio::task::spawn_blocking(move || users.verify(&name, &password))
                    .await
                    .unwrap_or(false)
        }
        None => {
            let given = fields.get("token").map(|t| t.trim()).unwrap_or("");
            !given.is_empty() && same(&state.auth.token, given)
        }
    };
    if !signed_in {
        state.auth.failed();
        // A pause per wrong token slows guessing further.
        tokio::time::sleep(Duration::from_millis(250)).await;
        return redirect(if user.is_some() {
            "/login?failed=user"
        } else {
            "/login?failed=token"
        });
    }
    if let Some(name) = &user {
        tracing::info!("dashboard: {name} signed in");
    }
    let sid = state.auth.sign_in(user);
    let mut r = redirect("/");
    if let Ok(v) = HeaderValue::from_str(&format!(
        "{COOKIE}={sid}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}",
        SESSION_TTL.as_secs()
    )) {
        r.headers_mut().insert("set-cookie", v);
    }
    r
}

async fn answer(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let body = match read_json(state, req).await {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let Some(id) = str_field(&body, "id").filter(|id| valid_id(id)) else {
        return json_error(400, "send the question's id");
    };
    let answer = if let Some(choice) = str_field(&body, "choice") {
        Answer::Approval(match choice {
            "once" => ApprovalChoice::Once,
            "session" => ApprovalChoice::Session,
            "deny" => ApprovalChoice::Deny,
            _ => return json_error(400, "choice is once, session or deny"),
        })
    } else if body.get("cancel").and_then(Value::as_bool) == Some(true) {
        Answer::Clarify(None)
    } else if let Some(items) = body.get("answers").and_then(Value::as_array) {
        let answers: Vec<Option<String>> = items
            .iter()
            .take(20)
            .map(|v| v.as_str().map(|s| s.chars().take(4000).collect()))
            .collect();
        Answer::Clarify(Some(answers))
    } else {
        return json_error(
            400,
            "send choice (approvals), answers or cancel (questions)",
        );
    };
    match state.pending.answer(id, answer) {
        Ok(()) => json_response(StatusCode::OK, json!({"ok": true})),
        Err(why) => json_error(410, &why),
    }
}

/// Holds a session busy while its turn runs.
struct BusyGuard {
    busy: Arc<Mutex<HashSet<String>>>,
    session: Option<String>,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        if let (Some(s), Ok(mut set)) = (&self.session, self.busy.lock()) {
            set.remove(s);
        }
    }
}

async fn chat(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let body = match read_json(state, req).await {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let text = str_field(&body, "text").unwrap_or("").trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_MESSAGE_CHARS {
        return json_error(
            400,
            &format!("a message has 1 to {MAX_MESSAGE_CHARS} characters"),
        );
    }
    let session = match body.get("session") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if valid_id(s) => Some(s.clone()),
        Some(_) => return json_error(400, "session: letters, digits, '-', '_', '.' or ':'"),
    };
    let Ok(permit) = state.turns.clone().try_acquire_owned() else {
        return json_error(429, "Oscar is answering other messages; try again shortly");
    };
    if let Some(s) = &session {
        let Ok(mut busy) = state.busy.lock() else {
            return json_error(500, "busy");
        };
        if !busy.insert(s.clone()) {
            return json_error(409, &format!("session {s} is already answering"));
        }
    }
    let guard = BusyGuard {
        busy: state.busy.clone(),
        session: session.clone(),
    };
    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<ChatEvent>();
    let asker = Asker::new(events_tx, state.pending.clone());
    let backend = state.backend.clone();
    let turn = ChatTurn { session, text };
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    tokio::spawn(async move {
        let _held = (permit, guard);
        let mut task = tokio::spawn(async move { backend.chat(turn, asker).await });
        let mut keepalive = tokio::time::interval(KEEPALIVE);
        keepalive.tick().await;
        let send = |name: &str, data: Value| {
            Bytes::from(format!("event: {name}\ndata: {}\n\n", redact_value(data)))
        };
        let mut open = true;
        loop {
            tokio::select! {
                event = events_rx.recv(), if open => match event {
                    Some(event) => {
                        let (name, data) = event.frame();
                        if tx.send(send(name, data)).await.is_err() {
                            task.abort();
                            return;
                        }
                    }
                    None => open = false,
                },
                joined = &mut task => {
                    while let Ok(event) = events_rx.try_recv() {
                        let (name, data) = event.frame();
                        if tx.send(send(name, data)).await.is_err() {
                            return;
                        }
                    }
                    let last = match joined {
                        Ok(Ok(reply)) => send("done", json!({
                            "session": reply.session,
                            "text": reply.text,
                            "usage": reply.usage,
                        })),
                        Ok(Err(why)) => send("error", json!({"message": why})),
                        Err(e) => send("error", json!({"message": format!("the turn stopped: {e}")})),
                    };
                    let _ = tx.send(last).await;
                    return;
                }
                _ = keepalive.tick() => {
                    if tx.send(Bytes::from_static(b": keepalive\n\n")).await.is_err() {
                        task.abort();
                        return;
                    }
                }
            }
        }
    });
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-store")
        .header("x-accel-buffering", "no")
        .body(ChannelBody(rx).boxed())
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

/// A body fed from a channel; the client leaving drops the receiver.
struct ChannelBody(mpsc::Receiver<Bytes>);

impl hyper::body::Body for ChannelBody {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<hyper::body::Frame<Bytes>, Infallible>>> {
        self.0
            .poll_recv(cx)
            .map(|chunk| chunk.map(|b| Ok(hyper::body::Frame::data(b))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_beyond_loopback_needs_public_and_a_long_key() {
        let local: SocketAddr = "127.0.0.1:8650".parse().unwrap();
        let any: SocketAddr = "0.0.0.0:8650".parse().unwrap();
        let long = "k".repeat(MIN_PUBLIC_KEY);
        assert!(check_listen(&local, None, false).is_ok());
        assert!(
            check_listen(&any, Some(&long), false)
                .unwrap_err()
                .contains("--public")
        );
        assert!(
            check_listen(&any, None, true)
                .unwrap_err()
                .contains("OSCAR_DASHBOARD_KEY")
        );
        assert!(
            check_listen(&any, Some("short"), true)
                .unwrap_err()
                .contains("too short")
        );
        assert!(check_listen(&any, Some(&long), true).is_ok());
    }

    #[test]
    fn forms_cookies_and_origins() {
        let f = form("token=a%2Bb+c&x=1&bad=%zz");
        assert_eq!(f["token"], "a+b c");
        assert_eq!(f["bad"], "%zz");
        let mut h = HeaderMap::new();
        h.insert(
            "cookie",
            HeaderValue::from_static("a=1; oscar_dashboard=abc ; b=2"),
        );
        assert_eq!(cookie(&h, COOKIE).as_deref(), Some("abc"));
        h.insert("host", HeaderValue::from_static("127.0.0.1:8650"));
        assert!(!origin_ok(&h, true), "neither Origin nor Referer");
        assert!(origin_ok(&h, false));
        h.insert("origin", HeaderValue::from_static("http://127.0.0.1:8650"));
        assert!(origin_ok(&h, true));
        h.insert("origin", HeaderValue::from_static("http://evil.example"));
        assert!(!origin_ok(&h, true));
        h.insert("origin", HeaderValue::from_static("null"));
        assert!(!origin_ok(&h, false));
    }

    #[test]
    fn tokens_are_random_and_redaction_walks_everything() {
        let a = new_token();
        assert_eq!(a.len(), 64);
        assert_ne!(a, new_token());
        let key = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
        let out = redact_value(json!({"a": [key], "b": {"c": key}}));
        assert!(!out.to_string().contains("abcdefghijklmnop"), "{out}");
    }
}

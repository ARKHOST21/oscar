//! An OpenAI-compatible HTTP API in front of Oscar's agent.
//!
//! - `GET /health` (no key): `{"status":"ok"}`.
//! - `GET /v1/models`: the model this server answers with.
//! - `POST /v1/chat/completions`: whole or streamed (server-sent events).
//! - `POST /v1/responses`: whole or streamed.
//! - `POST /v1/runs` and `/v1/runs/{id}[/events|/approve|/deny|/clarify|/stop]`:
//!   a turn in the background, its events as server-sent events, and what
//!   it waits for answered over HTTP (see [`runs`]).
//! - `GET /v1/sessions[/{id}[/messages]]`, `DELETE /v1/sessions/{id}`: the
//!   stored sessions, redacted (see [`sessions`]).
//!
//! The agent runs with its own tools; the client sees the reply text only.
//! Tool activity is never sent as the model's tool calls: in a stream it
//! shows as SSE comments (`: tool bash`), which clients ignore.
//!
//! A key holder can make Oscar run tools on this machine, so: a bearer key
//! (`Authorization: Bearer ...`, compared in constant time), refusal to
//! listen beyond loopback without a key and an explicit `public` flag,
//! refusal of what a web page could send (a rebound `Host` on loopback, a
//! foreign `Origin`, a body not declared JSON; see `guard`),
//! limits on body size, connections and concurrent turns, and approvals
//! that never wait for a human on the OpenAI endpoints (the [`Backend`]
//! decides with the approve mode). Runs may ask the API caller, and only
//! when the server has a key (the caller proved to be the owner). This
//! crate does no I/O besides HTTP: the turn itself is the [`Backend`]'s.

#![forbid(unsafe_code)]

mod guard;
pub mod runs;
pub mod sessions;
pub mod wire;

pub use runs::{ApprovalAnswer, RunLink, RunStatus};
pub use sessions::{SessionSummary, SessionsQuery};

use async_trait::async_trait;
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited, combinators::BoxBody};
use hyper::body::{Body as _, Incoming};
use hyper::{Method, Request, Response, StatusCode};
use oscar_core::{AgentEvent, Attachment, ImagePart, Message, Usage};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::{Semaphore, mpsc};

/// Default address: loopback only.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8642";
/// Largest request body (images are inline, so it is not tiny).
pub const MAX_BODY: usize = 8 * 1024 * 1024;
/// Connections open at once; more are closed on arrival.
pub const MAX_CONNECTIONS: usize = 64;
/// Longest a client may take to send the request headers.
const HEADER_TIMEOUT: Duration = Duration::from_secs(30);
/// A comment line keeps idle streams (and proxies) from timing out, and
/// tells the server when a client left.
const KEEPALIVE: Duration = Duration::from_secs(15);
/// Shortest key accepted when listening beyond loopback.
pub const MIN_PUBLIC_KEY: usize = 16;
/// Session ids a client may name.
const MAX_SESSION_ID: usize = 128;
/// Response ids remembered for `previous_response_id`.
const REMEMBERED_RESPONSES: usize = 1000;
/// The session header.
pub const SESSION_HEADER: &str = "x-oscar-session";

/// One turn for the backend to run.
#[derive(Debug, Clone)]
pub struct Turn {
    /// The Oscar session the turn belongs to.
    pub session: String,
    /// `true`: continue `session` from its stored history (the request's
    /// earlier messages are ignored). `false`: a new session, seeded with
    /// `history`.
    pub resume: bool,
    pub history: Vec<Message>,
    /// The client's system / developer text, for this turn.
    pub instructions: Option<String>,
    pub input: String,
    pub images: Vec<ImagePart>,
    /// The model the client asked for, when it is not the served one (as
    /// the client named it; [`Backend::resolve_model`] accepted it).
    pub model: Option<String>,
}

/// What a turn came to.
#[derive(Debug, Clone, Default)]
pub struct Reply {
    pub text: String,
    pub usage: Usage,
    pub attachments: Vec<Attachment>,
}

/// Runs turns for the server: the agent, its tools and its approvals.
#[async_trait]
pub trait Backend: Send + Sync + 'static {
    /// The model replies come from (listed by `/v1/models`).
    fn model(&self) -> String;
    /// Whether `session` exists and can be continued.
    fn session_exists(&self, session: &str) -> bool;
    /// Run one turn. Events (text deltas, tool activity) go to `events`
    /// when given. An error is a message safe to show the client.
    async fn turn(
        &self,
        turn: Turn,
        events: Option<mpsc::UnboundedSender<AgentEvent>>,
    ) -> Result<Reply, String>;

    /// A model the client named other than the served one: `Some(Ok(id))`
    /// (the id replies show) when turns can run on it, `Some(Err(why))`
    /// when not, `None` when this backend answers with its model only.
    fn resolve_model(&self, asked: &str) -> Option<Result<String, String>> {
        let _ = asked;
        None
    }

    /// Other models clients may name, listed by `/v1/models` after the
    /// served one.
    fn models(&self) -> Vec<String> {
        Vec::new()
    }

    /// One turn of a run: like [`Backend::turn`], and `link` asks the API
    /// caller (approvals when [`RunLink::approvals_answerable`], `clarify`
    /// questions).
    async fn run_turn(
        &self,
        turn: Turn,
        events: mpsc::UnboundedSender<AgentEvent>,
        link: RunLink,
    ) -> Result<Reply, String> {
        let _ = link;
        self.turn(turn, Some(events)).await
    }

    /// Keep "response `id` continues `session`" across restarts (for
    /// `previous_response_id`). The server also remembers it in memory.
    fn remember_response(&self, id: &str, session: &str) {
        let _ = (id, session);
    }

    /// The session response `id` continues, when it was kept.
    fn response_session(&self, id: &str) -> Option<String> {
        let _ = id;
        None
    }

    /// Stored sessions; `None` when this backend has none to list.
    fn list_sessions(&self, query: &SessionsQuery) -> Option<Result<Vec<SessionSummary>, String>> {
        let _ = query;
        None
    }

    /// One stored session.
    fn session_summary(&self, id: &str) -> Option<Result<Option<SessionSummary>, String>> {
        let _ = id;
        None
    }

    /// A stored session's messages, oldest first.
    fn session_messages(&self, id: &str) -> Option<Result<Option<Vec<Message>>, String>> {
        let _ = id;
        None
    }

    /// Delete a stored session: `Ok(false)` when there was none, `Err(why)`
    /// when it is kept (something refers to it).
    fn delete_session(&self, id: &str) -> Option<Result<bool, String>> {
        let _ = id;
        None
    }
}

/// How the server runs.
#[derive(Debug, Clone)]
pub struct Options {
    /// Bearer key; `None` = no key (allowed on loopback only).
    pub key: Option<String>,
    /// Turns running at once; more get HTTP 429.
    pub max_concurrent: usize,
    pub max_body: usize,
    /// How long a run's approval or question waits for its answer before
    /// it is refused (approval) or left to the model (question).
    pub answer_timeout: Duration,
}

/// The default wait for an answer over the API.
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(600);

impl Default for Options {
    fn default() -> Self {
        Self {
            key: None,
            max_concurrent: 4,
            max_body: MAX_BODY,
            answer_timeout: ANSWER_TIMEOUT,
        }
    }
}

/// Whether listening on `addr` is allowed: loopback always; anything else
/// only with a key of at least [`MIN_PUBLIC_KEY`] characters and `public`.
pub fn check_listen(addr: &SocketAddr, key: Option<&str>, public: bool) -> Result<(), String> {
    if addr.ip().is_loopback() {
        return Ok(());
    }
    let Some(key) = key else {
        return Err(format!(
            "refusing to listen on {addr} without OSCAR_API_SERVER_KEY: whoever can reach it \
             could make Oscar run tools on this machine. Set the key (credentials.env), or \
             listen on 127.0.0.1."
        ));
    };
    if key.chars().count() < MIN_PUBLIC_KEY {
        return Err(format!(
            "OSCAR_API_SERVER_KEY is too short to listen beyond this machine (at least \
             {MIN_PUBLIC_KEY} characters)"
        ));
    }
    if !public {
        return Err(format!(
            "{addr} can be reached from other machines, and a key holder can make Oscar run \
             tools here. Pass --public to confirm (and put TLS in front of it)."
        ));
    }
    Ok(())
}

/// A key as stored: its SHA-256, so comparing takes the same time whatever
/// the key's length or how much of it matches.
struct Key([u8; 32]);

impl Key {
    fn new(key: &str) -> Self {
        Self(digest(key.as_bytes()))
    }

    fn matches(&self, given: &str) -> bool {
        use subtle::ConstantTimeEq;
        self.0.ct_eq(&digest(given.as_bytes())).into()
    }
}

fn digest(bytes: &[u8]) -> [u8; 32] {
    use sha2::Digest;
    let mut out = [0u8; 32];
    out.copy_from_slice(&sha2::Sha256::digest(bytes));
    out
}

/// Sessions with a turn running: a second turn on one session is refused,
/// or the two would interleave in one transcript.
#[derive(Default)]
struct Busy(Mutex<HashSet<String>>);

/// Holds a session busy until dropped.
struct BusyGuard {
    busy: Arc<Busy>,
    session: String,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.busy.0.lock() {
            set.remove(&self.session);
        }
    }
}

impl Busy {
    fn claim(self: &Arc<Self>, session: &str) -> Option<BusyGuard> {
        let mut set = self.0.lock().ok()?;
        set.insert(session.to_string()).then(|| BusyGuard {
            busy: self.clone(),
            session: session.to_string(),
        })
    }
}

/// Response ids and the session each continues, for `previous_response_id`.
#[derive(Default)]
struct Responses {
    map: HashMap<String, String>,
    order: VecDeque<String>,
}

impl Responses {
    fn remember(&mut self, id: &str, session: &str) {
        self.map.insert(id.to_string(), session.to_string());
        self.order.push_back(id.to_string());
        while self.order.len() > REMEMBERED_RESPONSES {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
    }
}

struct State {
    backend: Arc<dyn Backend>,
    /// The address served (for the `Host` check on loopback).
    local: SocketAddr,
    key: Option<Key>,
    turns: Arc<Semaphore>,
    max_body: usize,
    busy: Arc<Busy>,
    responses: Mutex<Responses>,
    runs: runs::Runs,
    answer_timeout: Duration,
}

impl State {
    /// Remember that response `id` continues `session`, here and with the
    /// backend (which may keep it across restarts).
    fn remember_response(&self, id: &str, session: &str) {
        if let Ok(mut r) = self.responses.lock() {
            r.remember(id, session);
        }
        self.backend.remember_response(id, session);
    }

    /// The session response `id` continues.
    fn response_session(&self, id: &str) -> Option<String> {
        self.responses
            .lock()
            .ok()
            .and_then(|r| r.map.get(id).cloned())
            .or_else(|| self.backend.response_session(id))
    }

    /// A deleted session's responses are not continued any more.
    fn forget_responses(&self, session: &str) {
        if let Ok(mut r) = self.responses.lock() {
            r.map.retain(|_, s| s != session);
        }
    }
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
        local,
        key: options.key.as_deref().map(Key::new),
        turns: Arc::new(Semaphore::new(options.max_concurrent.max(1))),
        max_body: options.max_body,
        busy: Arc::default(),
        responses: Mutex::default(),
        runs: runs::Runs::default(),
        answer_timeout: options.answer_timeout,
    });
    let connections = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    tokio::pin!(shutdown);
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(pair) => pair,
                Err(e) => {
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            },
            _ = &mut shutdown => return Ok(()),
        };
        let Ok(permit) = connections.clone().try_acquire_owned() else {
            tracing::warn!("too many connections; closing one from {peer}");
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
                .serve_connection(hyper_util::rt::TokioIo::new(stream), service);
            if let Err(e) = conn.await {
                tracing::debug!("connection from {peer}: {e}");
            }
            drop(permit);
        });
    }
}

fn full(status: StatusCode, body: Value) -> Response<Body> {
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())).boxed())
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

fn error(status: StatusCode, message: &str, kind: &str, code: Option<&str>) -> Response<Body> {
    full(status, wire::error_body(message, kind, code))
}

fn invalid(message: &str) -> Response<Body> {
    error(
        StatusCode::BAD_REQUEST,
        message,
        "invalid_request_error",
        None,
    )
}

async fn handle(state: Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let started = std::time::Instant::now();
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let response = route(&state, req).await;
    tracing::info!(
        "{method} {path} {} {}ms",
        response.status().as_u16(),
        started.elapsed().as_millis()
    );
    response
}

async fn route(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let path = req.uri().path().trim_end_matches('/').to_string();
    if req.method() == Method::GET && (path == "/health" || path == "/v1/health") {
        return full(StatusCode::OK, json!({"status": "ok"}));
    }
    // What a web page could send: a rebound host name, a foreign origin, a
    // body that is not declared JSON (see `guard`).
    let has_body = req.body().size_hint().exact() != Some(0);
    if let Some((status, message)) =
        guard::refusal(&state.local, req.method(), req.headers(), has_body)
    {
        return error(status, &message, "invalid_request_error", Some("forbidden"));
    }
    if let Some(key) = &state.key {
        let given = req
            .headers()
            .get("authorization")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            })
            .map(str::trim)
            .unwrap_or("");
        if !key.matches(given) {
            return Response::builder()
                .status(StatusCode::UNAUTHORIZED)
                .header("content-type", "application/json")
                .header("www-authenticate", "Bearer")
                .body(
                    Full::new(Bytes::from(
                        wire::error_body(
                            "missing or wrong API key (Authorization: Bearer ...)",
                            "invalid_request_error",
                            Some("invalid_api_key"),
                        )
                        .to_string(),
                    ))
                    .boxed(),
                )
                .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()));
        }
    }
    if path == "/v1/runs" || path.starts_with("/v1/runs/") {
        return run_route(state, req, &path).await;
    }
    if path == "/v1/sessions" || path.starts_with("/v1/sessions/") {
        return session_route(state, req, &path);
    }
    match (req.method().clone(), path.as_str()) {
        (Method::GET, "/v1/models") => {
            let mut ids = vec![state.backend.model()];
            for id in state.backend.models() {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            let data: Vec<Value> = ids
                .iter()
                .map(|id| json!({"id": id, "object": "model", "created": 0, "owned_by": "oscar"}))
                .collect();
            full(StatusCode::OK, json!({"object": "list", "data": data}))
        }
        (Method::POST, "/v1/chat/completions") => chat(state, req).await,
        (Method::POST, "/v1/responses") => responses(state, req).await,
        (_, "/v1/models" | "/v1/chat/completions" | "/v1/responses") => error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method not allowed",
            "invalid_request_error",
            None,
        ),
        _ => error(
            StatusCode::NOT_FOUND,
            &format!("no route for {path}"),
            "invalid_request_error",
            Some("not_found"),
        ),
    }
}

fn method_not_allowed() -> Response<Body> {
    error(
        StatusCode::METHOD_NOT_ALLOWED,
        "method not allowed",
        "invalid_request_error",
        None,
    )
}

fn no_route(path: &str) -> Response<Body> {
    error(
        StatusCode::NOT_FOUND,
        &format!("no route for {path}"),
        "invalid_request_error",
        Some("not_found"),
    )
}

/// `/v1/runs…`.
async fn run_route(state: &Arc<State>, req: Request<Incoming>, path: &str) -> Response<Body> {
    let rest: Vec<String> = path
        .trim_start_matches("/v1/runs")
        .split('/')
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    let method = req.method().clone();
    match (method, rest.as_slice()) {
        (Method::POST, []) => create_run(state, req).await,
        (Method::GET, []) => runs::list(state),
        (Method::GET, [id]) => runs::show(state, id),
        (Method::GET, [id, events]) if events == "events" => {
            let query = sessions::query(req.uri().query());
            match runs::resume_point(req.headers(), &query) {
                Ok(after) => runs::events(state, id, after),
                Err(r) => *r,
            }
        }
        (Method::POST, [id, action])
            if matches!(action.as_str(), "approve" | "deny" | "clarify" | "stop") =>
        {
            let body = if req.body().size_hint().exact() == Some(0) {
                json!({})
            } else {
                match read_json(state, req).await {
                    Ok(b) => b,
                    Err(r) => return *r,
                }
            };
            match action.as_str() {
                "approve" => runs::approve(state, id, &body, true),
                "deny" => runs::approve(state, id, &body, false),
                "clarify" => runs::clarify(state, id, &body),
                _ => runs::stop(state, id),
            }
        }
        (_, [] | [_]) => method_not_allowed(),
        (_, [_, action])
            if matches!(
                action.as_str(),
                "events" | "approve" | "deny" | "clarify" | "stop"
            ) =>
        {
            method_not_allowed()
        }
        _ => no_route(path),
    }
}

/// `/v1/sessions…`.
fn session_route(state: &Arc<State>, req: Request<Incoming>, path: &str) -> Response<Body> {
    let rest: Vec<&str> = path
        .trim_start_matches("/v1/sessions")
        .split('/')
        .filter(|p| !p.is_empty())
        .collect();
    let query = sessions::query(req.uri().query());
    match (req.method().clone(), rest.as_slice()) {
        (Method::GET, []) => sessions::list(state, &query),
        (Method::GET, [id]) => sessions::show(state, id),
        (Method::DELETE, [id]) => sessions::delete(state, id),
        (Method::GET, [id, "messages"]) => sessions::messages(state, id, &query),
        (_, [] | [_] | [_, "messages"]) => method_not_allowed(),
        _ => no_route(path),
    }
}

/// `POST /v1/runs`: `input` (a string or items), optional `instructions`,
/// `conversation_history`, `session_id` (or `X-Oscar-Session`),
/// `previous_response_id`, `model`, and `approvals` (`"api"`, the default
/// on a keyed server, or `"unattended"`). Answers 202 with the run's id.
async fn create_run(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let header_session = match named_session(state, &req) {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let body = match read_json(state, req).await {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let request = match wire::run_request(&body) {
        Ok(r) => r,
        Err(wire::Invalid(why)) => return invalid(&why),
    };
    let (model, asked) = match check_model(state, &request.model) {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let body_session = match &request.session_id {
        Some(id) => match checked_session(state, id) {
            Ok(id) => Some(id),
            Err(r) => return *r,
        },
        None => None,
    };
    let session = match (
        &request.previous_response_id,
        body_session.or(header_session),
    ) {
        (Some(previous), _) => match continued(state, previous) {
            Ok(session) => Some(session),
            Err(r) => return *r,
        },
        (None, named) => named,
    };
    let mut turn = turn_for(session, request.conversation);
    turn.model = asked;
    let session = turn.session.clone();
    let (permit, guard) = match admit(state, &session) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let answerable = state.key.is_some() && !request.unattended;
    let run = runs::Run::new(
        wire::new_id("run_"),
        session.clone(),
        model,
        answerable,
        state.answer_timeout,
    );
    // The run's id continues its session, like a response id.
    state.remember_response(&run.id, &session);
    run.started();
    state.runs.insert(run.clone());
    tokio::spawn(runs::drive(
        run.clone(),
        state.backend.clone(),
        turn,
        (permit, guard),
    ));
    with_session(
        full(
            StatusCode::ACCEPTED,
            json!({
                "object": "oscar.run",
                "run_id": run.id,
                "status": "started",
                "session_id": session,
                "model": run.model,
                "approvals": if answerable { "api" } else { "unattended" },
            }),
        ),
        &session,
    )
}

/// The session `previous` continues, or the refusal.
fn continued(state: &State, previous: &str) -> Result<String, Refusal> {
    match state.response_session(previous) {
        Some(session) if state.backend.session_exists(&session) => Ok(session),
        _ => Err(Box::new(error(
            StatusCode::NOT_FOUND,
            &format!(
                "unknown previous_response_id {previous} (X-Oscar-Session continues a session \
                 at any time)"
            ),
            "invalid_request_error",
            Some("previous_response_not_found"),
        ))),
    }
}

/// The JSON body, within the size limit.
async fn read_json(state: &State, req: Request<Incoming>) -> Result<Value, Refusal> {
    let too_large = || {
        error(
            StatusCode::PAYLOAD_TOO_LARGE,
            &format!("the request body is larger than {} bytes", state.max_body),
            "invalid_request_error",
            None,
        )
    };
    if req.body().size_hint().lower() > state.max_body as u64 {
        return Err(Box::new(too_large()));
    }
    let bytes = match Limited::new(req.into_body(), state.max_body)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(e) if e.is::<http_body_util::LengthLimitError>() => {
            return Err(Box::new(too_large()));
        }
        Err(_) => return Err(Box::new(invalid("could not read the request body"))),
    };
    serde_json::from_slice(&bytes)
        .map_err(|e| Box::new(invalid(&format!("the body is not JSON: {e}"))))
}

/// The model the client asked for, checked: empty, `oscar` or the served
/// model's id answer with the served model; another one only when the
/// backend can run on it. The id replies show, and the model for the turn
/// (`None`: the served one).
fn check_model(state: &State, asked: &str) -> Result<(String, Option<String>), Refusal> {
    let model = state.backend.model();
    let asked = asked.trim();
    if asked.is_empty() || asked == "oscar" || asked == model {
        return Ok((model, None));
    }
    let refuse = |why: String| {
        Box::new(error(
            StatusCode::NOT_FOUND,
            &why,
            "invalid_request_error",
            Some("model_not_found"),
        ))
    };
    if asked.len() > 200 || asked.chars().any(char::is_control) {
        return Err(refuse("the model name is not valid".into()));
    }
    match state.backend.resolve_model(asked) {
        Some(Ok(id)) => Ok((id, Some(asked.to_string()))),
        Some(Err(why)) => Err(refuse(oscar_core::redact(&why))),
        None => Err(refuse(format!(
            "this server answers with `{model}` (or `oscar`), not `{asked}`"
        ))),
    }
}

/// The session named in the header, checked.
fn named_session(state: &State, req: &Request<Incoming>) -> Result<Option<String>, Refusal> {
    let Some(raw) = req.headers().get(SESSION_HEADER) else {
        return Ok(None);
    };
    let id = raw
        .to_str()
        .map(str::trim)
        .map_err(|_| Box::new(invalid("X-Oscar-Session must be text")))?;
    checked_session(state, id).map(Some)
}

/// A session id a client named, checked: well formed and existing.
fn checked_session(state: &State, id: &str) -> Result<String, Refusal> {
    if id.is_empty()
        || id.len() > MAX_SESSION_ID
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(Box::new(invalid(
            "a session id must be 1 to 128 letters, digits, '-', '_', '.' or ':'",
        )));
    }
    if !state.backend.session_exists(id) {
        return Err(Box::new(error(
            StatusCode::NOT_FOUND,
            &format!("no session {id}; leave out X-Oscar-Session to start one"),
            "invalid_request_error",
            Some("session_not_found"),
        )));
    }
    Ok(id.to_string())
}

/// A permit for one turn and a claim on its session, or the refusal.
fn admit(
    state: &State,
    session: &str,
) -> Result<(tokio::sync::OwnedSemaphorePermit, BusyGuard), Refusal> {
    let Ok(permit) = state.turns.clone().try_acquire_owned() else {
        return Err(Box::new(error(
            StatusCode::TOO_MANY_REQUESTS,
            "too many requests are running; try again shortly",
            "rate_limit_error",
            Some("concurrency_limit"),
        )));
    };
    let Some(guard) = state.busy.claim(session) else {
        return Err(Box::new(error(
            StatusCode::CONFLICT,
            &format!("session {session} is already answering another request"),
            "invalid_request_error",
            Some("session_busy"),
        )));
    };
    Ok((permit, guard))
}

fn new_session_id() -> String {
    format!(
        "api-{}",
        uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .get(..16)
            .unwrap_or("0")
    )
}

fn turn_for(session: Option<String>, conversation: wire::Conversation) -> Turn {
    let resume = session.is_some();
    Turn {
        session: session.unwrap_or_else(new_session_id),
        resume,
        // A continued session has its own history; the request's earlier
        // messages are what the client remembers of it.
        history: if resume {
            Vec::new()
        } else {
            conversation.history
        },
        instructions: conversation.instructions,
        input: conversation.input,
        images: conversation.images,
        model: None,
    }
}

async fn chat(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let session = match named_session(state, &req) {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let body = match read_json(state, req).await {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let request = match wire::chat_request(&body) {
        Ok(r) => r,
        Err(wire::Invalid(why)) => return invalid(&why),
    };
    let (model, asked) = match check_model(state, &request.model) {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let mut turn = turn_for(session, request.conversation);
    turn.model = asked;
    let session = turn.session.clone();
    let (permit, guard) = match admit(state, &session) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let id = wire::new_id("chatcmpl-");
    let created = wire::now();

    if !request.stream {
        let result = state.backend.turn(turn, None).await;
        drop((permit, guard));
        return match result {
            Ok(reply) => {
                let text = oscar_core::redact(&reply.text);
                let mut body = wire::chat_completion(&id, created, &model, &text, &reply.usage);
                body["oscar"] = json!({
                    "session": session,
                    "attachments": attachments(&reply.attachments),
                });
                with_session(full(StatusCode::OK, body), &session)
            }
            Err(why) => turn_failed(&why, &session),
        };
    }

    let include_usage = request.include_usage;
    let (tx, body) = channel_body();
    let backend = state.backend.clone();
    let session_for_task = session.clone();
    tokio::spawn(async move {
        let _held = (permit, guard);
        let out = Sse(tx);
        let first = wire::chat_chunk(
            &id,
            created,
            &model,
            json!({"role": "assistant", "content": ""}),
            None,
        );
        if !out.data(&first).await {
            return;
        }
        let mut gap = false;
        let mut said = false;
        // Redacted as it goes; a secret split across deltas is held back
        // until it can be masked whole.
        let mut redactor = oscar_core::StreamRedactor::new();
        let outcome = drive(
            backend,
            turn,
            |event| {
                let mut frames = Vec::new();
                match event {
                    AgentEvent::Delta { text } if !text.is_empty() => {
                        let text = if gap && said {
                            format!("\n\n{text}")
                        } else {
                            text
                        };
                        gap = false;
                        said = true;
                        let text = redactor.push(&text);
                        if !text.is_empty() {
                            frames.push(Frame::Data(wire::chat_chunk(
                                &id,
                                created,
                                &model,
                                json!({"content": text}),
                                None,
                            )));
                        }
                    }
                    other => {
                        if let Some(note) = progress(&other) {
                            gap = true;
                            frames.push(Frame::Comment(note));
                        }
                    }
                }
                frames
            },
            &out,
        )
        .await;
        let rest = redactor.finish();
        if !rest.is_empty() && matches!(outcome, Some(Ok(_))) {
            let chunk = wire::chat_chunk(&id, created, &model, json!({"content": rest}), None);
            if !out.data(&chunk).await {
                return;
            }
        }
        match outcome {
            Some(Ok(reply)) => {
                let mut last = wire::chat_chunk(&id, created, &model, json!({}), Some("stop"));
                last["oscar"] = json!({
                    "session": session_for_task,
                    "attachments": attachments(&reply.attachments),
                });
                if !out.data(&last).await {
                    return;
                }
                if include_usage {
                    let mut usage = wire::chat_chunk(&id, created, &model, json!({}), None);
                    usage["choices"] = json!([]);
                    usage["usage"] = wire::chat_usage(&reply.usage);
                    if !out.data(&usage).await {
                        return;
                    }
                }
                out.done().await;
            }
            Some(Err(why)) => {
                let _ = out
                    .data(&wire::error_body(
                        &oscar_core::redact(&why),
                        "server_error",
                        None,
                    ))
                    .await;
                out.done().await;
            }
            // The client left; the turn was stopped.
            None => {}
        }
    });
    with_session(sse_response(body), &session)
}

async fn responses(state: &Arc<State>, req: Request<Incoming>) -> Response<Body> {
    let header_session = match named_session(state, &req) {
        Ok(s) => s,
        Err(r) => return *r,
    };
    let body = match read_json(state, req).await {
        Ok(b) => b,
        Err(r) => return *r,
    };
    let request = match wire::responses_request(&body) {
        Ok(r) => r,
        Err(wire::Invalid(why)) => return invalid(&why),
    };
    let (model, asked) = match check_model(state, &request.model) {
        Ok(m) => m,
        Err(r) => return *r,
    };
    let session = match (&request.previous_response_id, header_session) {
        (Some(previous), _) => match continued(state, previous) {
            Ok(session) => Some(session),
            Err(r) => return *r,
        },
        (None, header) => header,
    };
    let mut turn = turn_for(session, request.conversation);
    turn.model = asked;
    let session = turn.session.clone();
    let (permit, guard) = match admit(state, &session) {
        Ok(a) => a,
        Err(r) => return *r,
    };
    let id = wire::new_id("resp_");
    let item_id = wire::new_id("msg_");
    let created = wire::now();
    let previous = request.previous_response_id.clone();
    state.remember_response(&id, &session);

    if !request.stream {
        let result = state.backend.turn(turn, None).await;
        drop((permit, guard));
        return match result {
            Ok(reply) => {
                let mut body = wire::response_object(
                    &id,
                    created,
                    &model,
                    "completed",
                    vec![wire::response_message(
                        &item_id,
                        &oscar_core::redact(&reply.text),
                        true,
                    )],
                    Some(&reply.usage),
                    previous.as_deref(),
                    None,
                );
                body["oscar"] = json!({
                    "session": session,
                    "attachments": attachments(&reply.attachments),
                });
                with_session(full(StatusCode::OK, body), &session)
            }
            Err(why) => turn_failed(&why, &session),
        };
    }

    let (tx, body) = channel_body();
    let backend = state.backend.clone();
    let session_for_task = session.clone();
    tokio::spawn(async move {
        let _held = (permit, guard);
        let out = Sse(tx);
        let mut seq = 0u64;
        let mut event = |kind: &str, mut payload: Value| {
            payload["type"] = json!(kind);
            payload["sequence_number"] = json!(seq);
            seq += 1;
            Frame::Event(kind.to_string(), payload)
        };
        let shell = |status: &str| {
            wire::response_object(
                &id,
                created,
                &model,
                status,
                Vec::new(),
                None,
                previous.as_deref(),
                None,
            )
        };
        let opening = [
            event(
                "response.created",
                json!({"response": shell("in_progress")}),
            ),
            event(
                "response.output_item.added",
                json!({"output_index": 0, "item": wire::response_message(&item_id, "", false)}),
            ),
            event(
                "response.content_part.added",
                json!({"item_id": item_id, "output_index": 0, "content_index": 0,
                       "part": {"type": "output_text", "text": "", "annotations": []}}),
            ),
        ];
        for frame in opening {
            if !out.frame(frame).await {
                return;
            }
        }
        let mut text = String::new();
        let mut gap = false;
        let mut said = false;
        // Redacted as it goes (see the chat stream).
        let mut redactor = oscar_core::StreamRedactor::new();
        let outcome = drive(backend, turn, |ev| {
            let mut frames = Vec::new();
            match ev {
                AgentEvent::Delta { text: delta } if !delta.is_empty() => {
                    let delta = if gap && said {
                        format!("\n\n{delta}")
                    } else {
                        delta
                    };
                    gap = false;
                    said = true;
                    let delta = redactor.push(&delta);
                    if !delta.is_empty() {
                        text.push_str(&delta);
                        frames.push(event(
                            "response.output_text.delta",
                            json!({"item_id": item_id, "output_index": 0, "content_index": 0, "delta": delta}),
                        ));
                    }
                }
                other => {
                    if let Some(note) = progress(&other) {
                        gap = true;
                        frames.push(Frame::Comment(note));
                    }
                }
            }
            frames
        }, &out)
        .await;
        let rest = redactor.finish();
        if !rest.is_empty() && matches!(outcome, Some(Ok(_))) {
            text.push_str(&rest);
            let frame = event(
                "response.output_text.delta",
                json!({"item_id": item_id, "output_index": 0, "content_index": 0, "delta": rest}),
            );
            if !out.frame(frame).await {
                return;
            }
        }
        let closing = match outcome {
            Some(Ok(reply)) => {
                let part = json!({"type": "output_text", "text": text, "annotations": []});
                let mut done = wire::response_object(
                    &id,
                    created,
                    &model,
                    "completed",
                    vec![wire::response_message(&item_id, &text, true)],
                    Some(&reply.usage),
                    previous.as_deref(),
                    None,
                );
                done["oscar"] = json!({
                    "session": session_for_task,
                    "attachments": attachments(&reply.attachments),
                });
                vec![
                    event(
                        "response.output_text.done",
                        json!({"item_id": item_id, "output_index": 0, "content_index": 0, "text": text}),
                    ),
                    event(
                        "response.content_part.done",
                        json!({"item_id": item_id, "output_index": 0, "content_index": 0, "part": part}),
                    ),
                    event(
                        "response.output_item.done",
                        json!({"output_index": 0, "item": wire::response_message(&item_id, &text, true)}),
                    ),
                    event("response.completed", json!({"response": done})),
                ]
            }
            Some(Err(why)) => {
                let failed = wire::response_object(
                    &id,
                    created,
                    &model,
                    "failed",
                    Vec::new(),
                    None,
                    previous.as_deref(),
                    Some(&oscar_core::redact(&why)),
                );
                vec![event("response.failed", json!({"response": failed}))]
            }
            None => return,
        };
        for frame in closing {
            if !out.frame(frame).await {
                return;
            }
        }
        out.done().await;
    });
    with_session(sse_response(body), &session)
}

fn attachments(files: &[Attachment]) -> Value {
    json!(
        files
            .iter()
            .map(|f| json!({"path": f.path.display().to_string(), "mime": f.mime}))
            .collect::<Vec<_>>()
    )
}

fn with_session(mut response: Response<Body>, session: &str) -> Response<Body> {
    if let Ok(value) = hyper::header::HeaderValue::from_str(session) {
        response.headers_mut().insert(SESSION_HEADER, value);
    }
    response
}

fn turn_failed(why: &str, session: &str) -> Response<Body> {
    with_session(
        error(
            StatusCode::INTERNAL_SERVER_ERROR,
            &oscar_core::redact(why),
            "server_error",
            None,
        ),
        session,
    )
}

/// A one-line note for the stream about tool activity: the tool's name
/// only, never its arguments (they can carry credentials).
fn progress(event: &AgentEvent) -> Option<String> {
    let clean = |name: &str| -> String {
        name.chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
            .take(64)
            .collect()
    };
    match event {
        AgentEvent::ToolCall { name, .. } => Some(format!("tool {} running", clean(name))),
        AgentEvent::ToolResult { name, ok } => Some(format!(
            "tool {} {}",
            clean(name),
            if *ok { "done" } else { "failed" }
        )),
        AgentEvent::ToolRejected { name, code } => Some(format!(
            "tool {} {}",
            clean(name),
            oscar_core::not_run(code)
        )),
        AgentEvent::Attachment { tool, mime, .. } => {
            Some(format!("{} produced a file ({})", clean(tool), clean(mime)))
        }
        _ => None,
    }
}

/// What goes down a stream.
enum Frame {
    /// `data: <json>`
    Data(Value),
    /// `event: <name>` + `data: <json>`
    Event(String, Value),
    /// `: <text>` (ignored by clients)
    Comment(String),
}

/// The sending half of a streamed response.
struct Sse(mpsc::Sender<Bytes>);

impl Sse {
    /// `false` when the client has gone.
    async fn frame(&self, frame: Frame) -> bool {
        let text = match frame {
            Frame::Data(value) => format!("data: {value}\n\n"),
            Frame::Event(name, value) => format!("event: {name}\ndata: {value}\n\n"),
            Frame::Comment(text) => format!(": {}\n\n", text.replace(['\n', '\r'], " ")),
        };
        self.0.send(Bytes::from(text)).await.is_ok()
    }

    async fn data(&self, value: &Value) -> bool {
        self.frame(Frame::Data(value.clone())).await
    }

    async fn done(&self) {
        let _ = self.0.send(Bytes::from_static(b"data: [DONE]\n\n")).await;
    }
}

/// Run the turn, turning each event into frames, with keep-alive comments
/// while it is quiet. `None` when the client left (the turn is stopped).
async fn drive(
    backend: Arc<dyn Backend>,
    turn: Turn,
    mut render: impl FnMut(AgentEvent) -> Vec<Frame>,
    out: &Sse,
) -> Option<Result<Reply, String>> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut task = tokio::spawn(async move { backend.turn(turn, Some(tx)).await });
    let mut keepalive = tokio::time::interval(KEEPALIVE);
    keepalive.tick().await;
    let mut open = true;
    loop {
        tokio::select! {
            event = rx.recv(), if open => match event {
                Some(event) => {
                    for frame in render(event) {
                        if !out.frame(frame).await {
                            task.abort();
                            return None;
                        }
                    }
                }
                None => open = false,
            },
            joined = &mut task => {
                // Events sent just before the end belong before it.
                while let Ok(event) = rx.try_recv() {
                    for frame in render(event) {
                        if !out.frame(frame).await {
                            return None;
                        }
                    }
                }
                return Some(joined.unwrap_or_else(|e| Err(format!("the turn stopped: {e}"))));
            }
            _ = keepalive.tick() => {
                if !out.frame(Frame::Comment("keepalive".into())).await {
                    task.abort();
                    return None;
                }
            }
        }
    }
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

fn channel_body() -> (mpsc::Sender<Bytes>, Body) {
    let (tx, rx) = mpsc::channel(64);
    (tx, ChannelBody(rx).boxed())
}

fn sse_response(body: Body) -> Response<Body> {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .header("x-accel-buffering", "no")
        .body(body)
        .unwrap_or_else(|_| Response::new(Full::new(Bytes::new()).boxed()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_beyond_loopback_needs_a_long_key_and_public() {
        let local: SocketAddr = "127.0.0.1:8642".parse().unwrap();
        let v6: SocketAddr = "[::1]:8642".parse().unwrap();
        let any: SocketAddr = "0.0.0.0:8642".parse().unwrap();
        let long = "k".repeat(MIN_PUBLIC_KEY);
        assert!(check_listen(&local, None, false).is_ok());
        assert!(check_listen(&v6, None, false).is_ok());
        assert!(
            check_listen(&any, None, true)
                .unwrap_err()
                .contains("OSCAR_API_SERVER_KEY")
        );
        assert!(
            check_listen(&any, Some("short"), true)
                .unwrap_err()
                .contains("too short")
        );
        assert!(
            check_listen(&any, Some(&long), false)
                .unwrap_err()
                .contains("--public")
        );
        assert!(check_listen(&any, Some(&long), true).is_ok());
    }

    #[test]
    fn keys_compare_by_digest() {
        let key = Key::new("secret-key-1234567890");
        assert!(key.matches("secret-key-1234567890"));
        assert!(!key.matches("secret-key-123456789"));
        assert!(!key.matches(""));
    }

    #[test]
    fn progress_notes_name_the_tool_only() {
        let note = progress(&AgentEvent::ToolCall {
            name: "bash".into(),
            summary: "curl -H 'Authorization: sk-123' x".into(),
            arguments: serde_json::Value::Null,
        })
        .unwrap();
        assert_eq!(note, "tool bash running");
        assert_eq!(progress(&AgentEvent::Delta { text: "x".into() }), None);
        assert_eq!(
            progress(&AgentEvent::ToolCall {
                name: "evil\nname".into(),
                summary: String::new(),
                arguments: serde_json::Value::Null,
            })
            .unwrap(),
            "tool evilname running"
        );
    }

    #[test]
    fn remembered_responses_are_bounded() {
        let mut r = Responses::default();
        for i in 0..(REMEMBERED_RESPONSES + 5) {
            r.remember(&format!("resp_{i}"), "s");
        }
        assert_eq!(r.map.len(), REMEMBERED_RESPONSES);
        assert!(!r.map.contains_key("resp_0"));
    }
}

//! A fake homeserver implementing the E2EE subset of the client-server API
//! for tests: whoami, keys upload/query/claim/signatures,
//! sendToDevice, sync (to-device, device lists, one-time-key counts, room
//! timelines), room send, redaction, joined members, encryption state,
//! join, and the media repository (upload; authenticated and legacy download). It does
//! no cryptography; it stores and relays what real clients send, which is
//! exactly what a real homeserver does for E2EE.

#![allow(dead_code)]

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

type Device = (String, String);

#[derive(Default)]
struct State {
    /// Every request's target as sent (path and query).
    targets: Vec<String>,
    tokens: BTreeMap<String, Device>,
    device_keys: BTreeMap<String, BTreeMap<String, Value>>,
    one_time_keys: BTreeMap<Device, Vec<(String, Value)>>,
    fallback_keys: BTreeMap<Device, BTreeMap<String, Value>>,
    to_device: BTreeMap<Device, Vec<Value>>,
    changed: BTreeMap<Device, BTreeSet<String>>,
    rooms: BTreeMap<String, Room>,
    delivered: BTreeMap<(Device, String), usize>,
    master_keys: BTreeMap<String, Value>,
    self_signing_keys: BTreeMap<String, Value>,
    user_signing_keys: BTreeMap<String, Value>,
    next_event: u64,
    /// Every request path, for assertions (`PUT /send/m.room.message` etc.).
    log: Vec<String>,
    /// Media repository: media id -> (bytes, content type).
    media: BTreeMap<String, (Vec<u8>, String)>,
    /// Answer the authenticated download endpoint with 404 (an older server).
    legacy_media_only: bool,
    /// Leave out the rooms' member-count summaries (a sync after a restart,
    /// where nothing about the members changed).
    no_summaries: bool,
    /// Answer this many room sends with 429 `M_LIMIT_EXCEEDED` first.
    rate_limited_sends: usize,
    /// The `retry_after_ms` those answers carry (0: 200 ms).
    rate_limit_retry_ms: u64,
    /// Global account data by (user, type): secret storage lives there.
    account_data: BTreeMap<(String, String), Value>,
    /// Redacted events by room, in order (kept out of the timeline).
    redactions: BTreeMap<String, Vec<String>>,
    /// What goes wrong with which requests (see [`Fault`]).
    faults: Vec<Trouble>,
    /// Who made each request in `log` (`None`: no known token).
    askers: Vec<Option<String>>,
}

/// How a homeserver fails a request other than by answering with an error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Taken and never answered (the connection stays open): a server that
    /// hangs, or a connection that died without a word. Answered after all
    /// once the trouble is over ([`FakeHomeserver::heal`]).
    Stall,
    /// The connection is closed without an answer (a restart mid-request).
    Drop,
    /// The answer starts (status, headers, the length of the body) and the
    /// body never comes.
    HalfAnswer,
    /// Answered after this long.
    Delay(std::time::Duration),
    /// Answered at once, the body in ten pieces with this long between
    /// them: a slow link that works.
    Slowly(std::time::Duration),
}

/// A fault for the requests whose `METHOD path` contains `what`.
#[derive(Debug, Clone)]
struct Trouble {
    what: String,
    fault: Fault,
    /// How many more requests it is for (`None`: all of them).
    left: Option<usize>,
    /// Only this user's requests (`None`: everyone's).
    who: Option<String>,
    /// Only requests whose body contains this (`None`: whatever it says).
    saying: Option<String>,
}

/// A request as a fault sees it.
#[derive(Clone, Copy)]
struct Asked<'a> {
    /// `METHOD path`.
    line: &'a str,
    user: Option<&'a str>,
    body: &'a str,
}

impl Trouble {
    /// Whether it is for the request `asked`.
    fn meets(&self, asked: Asked<'_>) -> bool {
        asked.line.contains(&self.what)
            && self
                .who
                .as_deref()
                .is_none_or(|who| Some(who) == asked.user)
            && self
                .saying
                .as_deref()
                .is_none_or(|saying| asked.body.contains(saying))
    }
}

#[derive(Default, Clone)]
struct Room {
    members: BTreeSet<String>,
    encrypted: bool,
    timeline: Vec<Value>,
    /// Display names by user, sent as member state on first sync.
    names: BTreeMap<String, String>,
    /// The room's name, sent as state on first sync.
    name: Option<String>,
}

#[derive(Clone)]
pub struct FakeHomeserver {
    pub url: String,
    state: Arc<Mutex<State>>,
}

impl FakeHomeserver {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let shared = shared.clone();
                std::thread::spawn(move || serve(stream, &shared));
            }
        });
        Self { url, state }
    }

    /// Register a user's device and return its access token.
    pub fn login(&self, user: &str, device: &str) -> String {
        let token = format!("token-{user}-{device}");
        self.state
            .lock()
            .unwrap()
            .tokens
            .insert(token.clone(), (user.into(), device.into()));
        token
    }

    /// Syncs carry no member counts from now on.
    pub fn without_summaries(&self) {
        self.state.lock().unwrap().no_summaries = true;
    }

    pub fn create_room(&self, room: &str, members: &[&str], encrypted: bool) {
        self.state.lock().unwrap().rooms.insert(
            room.into(),
            Room {
                members: members.iter().map(|m| m.to_string()).collect(),
                encrypted,
                timeline: Vec::new(),
                names: BTreeMap::new(),
                name: None,
            },
        );
    }

    /// A member's display name (sent as member state on the first sync).
    pub fn set_display_name(&self, room: &str, user: &str, name: &str) {
        if let Some(r) = self.state.lock().unwrap().rooms.get_mut(room) {
            r.names.insert(user.into(), name.into());
        }
    }

    /// The room's name (sent as state on the first sync).
    pub fn set_room_name(&self, room: &str, name: &str) {
        if let Some(r) = self.state.lock().unwrap().rooms.get_mut(room) {
            r.name = Some(name.into());
        }
    }

    /// Room events as stored (what the server can see).
    pub fn timeline(&self, room: &str) -> Vec<Value> {
        self.state.lock().unwrap().rooms[room].timeline.clone()
    }

    /// The events redacted in `room`, in order.
    pub fn redacted(&self, room: &str) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .redactions
            .get(room)
            .cloned()
            .unwrap_or_default()
    }

    pub fn published_ed25519(&self, user: &str, device: &str) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .device_keys
            .get(user)?
            .get(device)?
            .pointer(&format!("/keys/ed25519:{device}"))?
            .as_str()
            .map(str::to_string)
    }

    pub fn log(&self) -> Vec<String> {
        self.state.lock().unwrap().log.clone()
    }

    /// Every request's target with its query string.
    pub fn targets(&self) -> Vec<String> {
        self.state.lock().unwrap().targets.clone()
    }

    /// Store media as if a client had uploaded it; returns its `mxc://` URI.
    pub fn put_media(&self, bytes: &[u8], content_type: &str) -> String {
        let mut state = self.state.lock().unwrap();
        store_media(&mut state, bytes.to_vec(), content_type)
    }

    /// Uploaded media by `mxc://` URI: (bytes, content type).
    pub fn media(&self, mxc: &str) -> Option<(Vec<u8>, String)> {
        let id = mxc.rsplit('/').next()?;
        self.state.lock().unwrap().media.get(id).cloned()
    }

    /// Behave like a server without authenticated media (404 on
    /// `/_matrix/client/v1/media/download`).
    pub fn legacy_media_only(&self) {
        self.state.lock().unwrap().legacy_media_only = true;
    }

    /// Refuse the next `n` room sends (`PUT .../send/...`) with 429, as a
    /// homeserver does when a client sends too fast.
    pub fn rate_limit_sends(&self, n: usize) {
        self.state.lock().unwrap().rate_limited_sends = n;
    }

    /// [`FakeHomeserver::rate_limit_sends`], asking to wait `retry_after_ms`.
    pub fn rate_limit_sends_for(&self, n: usize, retry_after_ms: u64) {
        let mut state = self.state.lock().unwrap();
        state.rate_limited_sends = n;
        state.rate_limit_retry_ms = retry_after_ms;
    }

    /// From now on, requests whose `METHOD path` contains `what` (say
    /// `"PUT /_matrix/client/v3/sendToDevice"`, or `"/send/m.room"`) meet
    /// `fault` instead of an answer. Every request is still in
    /// [`FakeHomeserver::log`] as it arrives.
    pub fn fail(&self, what: &str, fault: Fault) {
        self.state.lock().unwrap().faults.push(Trouble {
            what: what.into(),
            fault,
            left: None,
            who: None,
            saying: None,
        });
    }

    /// [`FakeHomeserver::fail`] for the next `n` such requests only.
    pub fn fail_next(&self, what: &str, fault: Fault, n: usize) {
        self.state.lock().unwrap().faults.push(Trouble {
            what: what.into(),
            fault,
            left: Some(n),
            who: None,
            saying: None,
        });
    }

    /// [`FakeHomeserver::fail`] for the requests of `user` only (the
    /// others, say the person writing to the bot, are answered as usual).
    pub fn fail_for(&self, user: &str, what: &str, fault: Fault) {
        self.state.lock().unwrap().faults.push(Trouble {
            what: what.into(),
            fault,
            left: None,
            who: Some(user.into()),
            saying: None,
        });
    }

    /// [`FakeHomeserver::fail`] for the requests whose body contains
    /// `saying` only (one message of many, in a room that is not
    /// encrypted).
    pub fn fail_saying(&self, what: &str, saying: &str, fault: Fault) {
        self.state.lock().unwrap().faults.push(Trouble {
            what: what.into(),
            fault,
            left: None,
            who: None,
            saying: Some(saying.into()),
        });
    }

    /// The trouble is over: requests are answered again, the stalled ones
    /// too (those whose client is still waiting).
    pub fn heal(&self) {
        self.state.lock().unwrap().faults.clear();
    }

    /// How many requests whose `METHOD path` contains `what` arrived.
    pub fn arrived(&self, what: &str) -> usize {
        self.state
            .lock()
            .unwrap()
            .log
            .iter()
            .filter(|line| line.contains(what))
            .count()
    }

    /// How many requests of `user` whose `METHOD path` contains `what`
    /// arrived.
    pub fn arrived_from(&self, user: &str, what: &str) -> usize {
        let state = self.state.lock().unwrap();
        state
            .log
            .iter()
            .zip(&state.askers)
            .filter(|(line, asker)| line.contains(what) && asker.as_deref() == Some(user))
            .count()
    }

    /// Append a raw event to a room, as if sent by `sender` (for tests that
    /// need a forged or plaintext event).
    pub fn inject(&self, room: &str, sender: &str, kind: &str, content: Value) -> String {
        let mut state = self.state.lock().unwrap();
        append(&mut state, room, sender, kind, content)
    }
}

fn store_media(state: &mut State, bytes: Vec<u8>, content_type: &str) -> String {
    let id = format!("media{}", state.media.len() + 1);
    state
        .media
        .insert(id.clone(), (bytes, content_type.to_string()));
    format!("mxc://test/{id}")
}

/// The media repository endpoints: `Some((status, content type, body))`
/// when `path` is one of them.
fn media_route(
    state: &mut State,
    method: &str,
    path: &str,
    headers: &BTreeMap<String, String>,
    body: &[u8],
) -> Option<(u16, String, Vec<u8>)> {
    let json = |status: u16, value: Value| {
        Some((
            status,
            "application/json".to_string(),
            value.to_string().into_bytes(),
        ))
    };
    if method == "POST" && path == "/_matrix/media/v3/upload" {
        let kind = headers
            .get("content-type")
            .cloned()
            .unwrap_or_else(|| "application/octet-stream".into());
        let uri = store_media(state, body.to_vec(), &kind);
        return json(200, json!({"content_uri": uri}));
    }
    let id = if let Some(rest) = path.strip_prefix("/_matrix/client/v1/media/download/") {
        if state.legacy_media_only {
            return json(404, json!({"errcode": "M_UNRECOGNIZED"}));
        }
        rest
    } else {
        path.strip_prefix("/_matrix/media/v3/download/")?
    };
    let id = id.rsplit('/').next().unwrap_or_default();
    match state.media.get(id) {
        Some((bytes, kind)) if method == "GET" => Some((200, kind.clone(), bytes.clone())),
        _ => json(404, json!({"errcode": "M_NOT_FOUND"})),
    }
}

fn append(state: &mut State, room: &str, sender: &str, kind: &str, content: Value) -> String {
    state.next_event += 1;
    let id = format!("$event{}", state.next_event);
    let event = json!({
        "type": kind, "sender": sender, "event_id": id,
        "origin_server_ts": 1_700_000_000_000u64 + state.next_event,
        "content": content,
    });
    state.rooms.get_mut(room).unwrap().timeline.push(event);
    id
}

fn notify_others(state: &mut State, me: &Device) {
    let others: Vec<Device> = state
        .tokens
        .values()
        .filter(|d| *d != me)
        .cloned()
        .collect();
    for other in others {
        state.changed.entry(other).or_default().insert(me.0.clone());
    }
}

fn merge_signatures(target: &mut Value, signatures: &Value) {
    let Some(incoming) = signatures.as_object() else {
        return;
    };
    if target.get("signatures").is_none() {
        target["signatures"] = json!({});
    }
    for (signer, sigs) in incoming {
        let entry = &mut target["signatures"][signer];
        if entry.is_null() {
            *entry = json!({});
        }
        for (key_id, sig) in sigs.as_object().cloned().unwrap_or_default() {
            entry[key_id] = sig;
        }
    }
}

pub fn has_master_key(hs: &FakeHomeserver, user: &str) -> bool {
    hs.state.lock().unwrap().master_keys.contains_key(user)
}

/// Store global account data for `user` (secret storage, as a client
/// would have put it).
pub fn put_account_data(hs: &FakeHomeserver, user: &str, kind: &str, content: Value) {
    hs.state
        .lock()
        .unwrap()
        .account_data
        .insert((user.to_string(), kind.to_string()), content);
}

/// The key id (`ed25519:...`) of `user`'s self-signing key, once published.
pub fn self_signing_key_id(hs: &FakeHomeserver, user: &str) -> Option<String> {
    let state = hs.state.lock().unwrap();
    let keys = state
        .self_signing_keys
        .get(user)?
        .get("keys")?
        .as_object()?;
    keys.keys().next().cloned()
}

/// The key ids that signed `user`'s `device`.
pub fn device_signers(hs: &FakeHomeserver, user: &str, device: &str) -> Vec<String> {
    let state = hs.state.lock().unwrap();
    state
        .device_keys
        .get(user)
        .and_then(|d| d.get(device))
        .and_then(|k| k.get("signatures"))
        .and_then(|s| s.get(user))
        .and_then(|s| s.as_object())
        .map(|s| s.keys().cloned().collect())
        .unwrap_or_default()
}

fn decode(segment: &str) -> String {
    let bytes = segment.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&segment[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The fault the request `line` meets, if any (one of a counted fault's
/// requests is used up).
fn take_fault(state: &mut State, asked: Asked<'_>) -> Option<Fault> {
    let at = state
        .faults
        .iter()
        .position(|t| t.meets(asked) && t.left != Some(0))?;
    let trouble = &mut state.faults[at];
    if let Some(left) = &mut trouble.left {
        *left -= 1;
    }
    Some(trouble.fault)
}

/// Hold a request without answering for as long as a fault for it stands.
/// `true`: the trouble is over and the client still waits (answer it now);
/// `false`: the client hung up.
fn wait_out(stream: &std::net::TcpStream, shared: &Arc<Mutex<State>>, asked: Asked<'_>) -> bool {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(25)));
    let mut probe = [0u8; 1];
    loop {
        // Nothing more is due from the client: a read that ends means it
        // closed the connection (it gave up, or the test is over).
        match stream.peek(&mut probe) {
            Ok(0) => return false,
            Ok(_) => std::thread::sleep(std::time::Duration::from_millis(25)),
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(_) => return false,
        }
        let standing = shared.lock().unwrap().faults.iter().any(|t| t.meets(asked));
        if !standing {
            let _ = stream.set_read_timeout(None);
            return true;
        }
    }
}

/// Whether the client closed the connection.
fn gone(stream: &std::net::TcpStream) -> bool {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(1)));
    let there = match stream.peek(&mut [0u8; 1]) {
        Ok(n) => n > 0,
        Err(e) => matches!(
            e.kind(),
            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
        ),
    };
    let _ = stream.set_read_timeout(None);
    !there
}

/// Hold a `/sync` as long as its `timeout` asks for, until there is
/// something for this device. `false`: its client is gone, and what there
/// is stays for its next sync (this server marks it as delivered when it
/// answers; a real one goes by the `since` it is asked with).
fn hold_sync(
    stream: &std::net::TcpStream,
    shared: &Arc<Mutex<State>>,
    token: &str,
    target: &str,
) -> bool {
    let wait = target
        .split(['?', '&'])
        .find_map(|p| p.strip_prefix("timeout="))
        .and_then(|ms| ms.parse().ok())
        .unwrap_or(0);
    let until = std::time::Instant::now() + std::time::Duration::from_millis(wait);
    while std::time::Instant::now() < until {
        let news = {
            let state = shared.lock().unwrap();
            state.tokens.get(token).is_none_or(|me| {
                state.to_device.get(me).is_some_and(|m| !m.is_empty())
                    || state.changed.get(me).is_some_and(|c| !c.is_empty())
                    || state.rooms.iter().any(|(id, room)| {
                        let seen = state.delivered.get(&(me.clone(), id.clone()));
                        room.members.contains(&me.0)
                            && seen.is_none_or(|seen| *seen < room.timeline.len())
                    })
            })
        };
        if gone(stream) {
            return false;
        }
        if news {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    true
}

fn serve(mut stream: std::net::TcpStream, shared: &Arc<Mutex<State>>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 65536];
    let head_end = loop {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            return;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p;
        }
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).to_string();
    let mut lines = head.lines();
    let first: Vec<&str> = lines.next().unwrap_or("").split(' ').collect();
    let (method, target) = (first[0].to_string(), first.get(1).copied().unwrap_or(""));
    let headers: BTreeMap<String, String> = lines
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
    let raw = buf[head_end + 4..].to_vec();
    let body: Value = serde_json::from_slice(&raw).unwrap_or(Value::Null);
    let token = headers
        .get("authorization")
        .and_then(|a| a.strip_prefix("Bearer "))
        .unwrap_or("")
        .to_string();
    let path = target.split('?').next().unwrap_or("");
    let segments: Vec<String> = path
        .trim_start_matches("/_matrix/client/v3/")
        .split('/')
        .map(decode)
        .collect();

    // Logged as it arrives, whatever becomes of it.
    let line = format!("{method} {path}");
    let said = String::from_utf8_lossy(&raw);
    let (fault, user) = {
        let mut state = shared.lock().unwrap();
        state.log.push(line.clone());
        state.targets.push(target.to_string());
        let user = state.tokens.get(&token).map(|(user, _)| user.clone());
        state.askers.push(user.clone());
        let asked = Asked {
            line: &line,
            user: user.as_deref(),
            body: &said,
        };
        (take_fault(&mut state, asked), user)
    };
    let asked = Asked {
        line: &line,
        user: user.as_deref(),
        body: &said,
    };
    match fault {
        None | Some(Fault::Slowly(_)) => {}
        Some(Fault::Drop) => return,
        Some(Fault::Delay(by)) => std::thread::sleep(by),
        Some(Fault::Stall) => {
            if !wait_out(&stream, shared, asked) {
                return;
            }
        }
        Some(Fault::HalfAnswer) => {
            let head = "HTTP/1.1 200 X\r\nContent-Type: application/json\r\n\
                        Content-Length: 4096\r\nConnection: close\r\n\r\n{\"";
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.flush();
            // The rest never comes; the connection closes when the client
            // gives up or the trouble is over.
            wait_out(&stream, shared, asked);
            return;
        }
    }

    if path.ends_with("/sync")
        && target.contains("since=")
        && !hold_sync(&stream, shared, &token, target)
    {
        return;
    }

    let (status, kind, reply) = {
        let mut state = shared.lock().unwrap();
        match state.tokens.get(&token).cloned() {
            None => (
                401,
                "application/json".to_string(),
                json!({"errcode": "M_UNKNOWN_TOKEN"})
                    .to_string()
                    .into_bytes(),
            ),
            Some(_)
                if state.rate_limited_sends > 0
                    && method == "PUT"
                    && segments.get(2).is_some_and(|s| s == "send") =>
            {
                state.rate_limited_sends -= 1;
                let retry_after_ms = match state.rate_limit_retry_ms {
                    0 => 200,
                    ms => ms,
                };
                (
                    429,
                    "application/json".to_string(),
                    json!({"errcode": "M_LIMIT_EXCEEDED", "error": "Too Many Requests",
                        "retry_after_ms": retry_after_ms})
                    .to_string()
                    .into_bytes(),
                )
            }
            Some(device) => match media_route(&mut state, &method, path, &headers, &raw) {
                Some(answer) => answer,
                None => {
                    let (status, value) = route(&mut state, &device, &method, &segments, &body);
                    (
                        status,
                        "application/json".to_string(),
                        value.to_string().into_bytes(),
                    )
                }
            },
        }
    };
    let head = format!(
        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.len()
    );
    let _ = stream.write_all(head.as_bytes());
    if let Some(Fault::Slowly(pause)) = fault {
        for piece in reply.chunks(reply.len().div_ceil(10).max(1)) {
            let _ = stream.write_all(piece);
            let _ = stream.flush();
            std::thread::sleep(pause);
        }
        return;
    }
    let _ = stream.write_all(&reply);
}

fn route(
    state: &mut State,
    me: &Device,
    method: &str,
    seg: &[String],
    body: &Value,
) -> (u16, Value) {
    let s: Vec<&str> = seg.iter().map(String::as_str).collect();
    match (method, s.as_slice()) {
        ("GET", ["account", "whoami"]) => (200, json!({"user_id": me.0, "device_id": me.1})),
        ("GET", ["user", user, "account_data", kind]) => {
            match state
                .account_data
                .get(&(user.to_string(), kind.to_string()))
            {
                Some(content) if *user == me.0 => (200, content.clone()),
                Some(_) => (403, json!({"errcode": "M_FORBIDDEN"})),
                None => (404, json!({"errcode": "M_NOT_FOUND"})),
            }
        }
        ("PUT", ["user", user, "account_data", kind]) if *user == me.0 => {
            state
                .account_data
                .insert((user.to_string(), kind.to_string()), body.clone());
            (200, json!({}))
        }
        ("POST", ["keys", "upload"]) => {
            if let Some(keys) = body.get("device_keys").filter(|v| !v.is_null()) {
                let first = !state
                    .device_keys
                    .get(&me.0)
                    .is_some_and(|d| d.contains_key(&me.1));
                if let Some(existing) = state.device_keys.get(&me.0).and_then(|d| d.get(&me.1))
                    && existing.get("keys") != keys.get("keys")
                {
                    return (
                        400,
                        json!({"errcode": "M_INVALID_PARAM", "error": "device keys differ"}),
                    );
                }
                state
                    .device_keys
                    .entry(me.0.clone())
                    .or_default()
                    .insert(me.1.clone(), keys.clone());
                if first {
                    let others: Vec<Device> = state
                        .tokens
                        .values()
                        .filter(|d| *d != me)
                        .cloned()
                        .collect();
                    for other in others {
                        state.changed.entry(other).or_default().insert(me.0.clone());
                    }
                }
            }
            if let Some(otks) = body.get("one_time_keys").and_then(|v| v.as_object()) {
                let list = state.one_time_keys.entry(me.clone()).or_default();
                for (id, key) in otks {
                    list.push((id.clone(), key.clone()));
                }
            }
            if let Some(fbs) = body.get("fallback_keys").and_then(|v| v.as_object())
                && !fbs.is_empty()
            {
                let map = state.fallback_keys.entry(me.clone()).or_default();
                map.clear();
                for (id, key) in fbs {
                    map.insert(id.clone(), key.clone());
                }
            }
            let n = state.one_time_keys.get(me).map(Vec::len).unwrap_or(0);
            (
                200,
                json!({"one_time_key_counts": {"signed_curve25519": n}}),
            )
        }
        ("POST", ["keys", "query"]) => {
            let mut out = serde_json::Map::new();
            if let Some(users) = body.get("device_keys").and_then(|v| v.as_object()) {
                for (user, devices) in users {
                    let wanted: Vec<String> = devices
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(|d| d.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let mut per = serde_json::Map::new();
                    for (device, keys) in state.device_keys.get(user).cloned().unwrap_or_default() {
                        if wanted.is_empty() || wanted.contains(&device) {
                            per.insert(device, keys);
                        }
                    }
                    out.insert(user.clone(), Value::Object(per));
                }
            }
            let queried: Vec<String> = out.keys().cloned().collect();
            let pick = |map: &BTreeMap<String, Value>,
                        users: &[String]|
             -> serde_json::Map<String, Value> {
                users
                    .iter()
                    .filter_map(|u| map.get(u).map(|k| (u.clone(), k.clone())))
                    .collect()
            };
            let own = vec![me.0.clone()];
            (
                200,
                json!({
                    "device_keys": out, "failures": {},
                    "master_keys": pick(&state.master_keys, &queried),
                    "self_signing_keys": pick(&state.self_signing_keys, &queried),
                    "user_signing_keys": pick(&state.user_signing_keys, &own),
                }),
            )
        }
        ("POST", ["keys", "claim"]) => {
            let mut out = serde_json::Map::new();
            if let Some(users) = body.get("one_time_keys").and_then(|v| v.as_object()) {
                for (user, devices) in users {
                    let mut per = serde_json::Map::new();
                    for device in devices
                        .as_object()
                        .map(|d| d.keys().cloned().collect::<Vec<_>>())
                        .unwrap_or_default()
                    {
                        let key = (user.clone(), device.clone());
                        let claimed = state
                            .one_time_keys
                            .get_mut(&key)
                            .and_then(|l| {
                                if l.is_empty() {
                                    None
                                } else {
                                    Some(l.remove(0))
                                }
                            })
                            .or_else(|| {
                                state
                                    .fallback_keys
                                    .get(&key)
                                    .and_then(|m| m.iter().next())
                                    .map(|(k, v)| (k.clone(), v.clone()))
                            });
                        if let Some((id, value)) = claimed {
                            per.insert(device, json!({ id: value }));
                        }
                    }
                    out.insert(user.clone(), Value::Object(per));
                }
            }
            (200, json!({"one_time_keys": out, "failures": {}}))
        }
        ("POST", ["keys", "device_signing", "upload"]) => {
            for (field, store) in [
                ("master_key", &mut state.master_keys),
                ("self_signing_key", &mut state.self_signing_keys),
                ("user_signing_key", &mut state.user_signing_keys),
            ] {
                if let Some(key) = body.get(field).filter(|v| !v.is_null()) {
                    store.insert(me.0.clone(), key.clone());
                }
            }
            notify_others(state, me);
            (200, json!({}))
        }
        ("POST", ["keys", "signatures", "upload"]) => {
            for (user, objects) in body.as_object().cloned().unwrap_or_default() {
                for (id, signed) in objects.as_object().cloned().unwrap_or_default() {
                    let Some(signatures) = signed.get("signatures") else {
                        continue;
                    };
                    let target = if let Some(device) = state
                        .device_keys
                        .get_mut(&user)
                        .and_then(|d| d.get_mut(&id))
                    {
                        Some(device)
                    } else {
                        state
                            .master_keys
                            .get_mut(&user)
                            .filter(|m| m.pointer(&format!("/keys/ed25519:{id}")).is_some())
                    };
                    if let Some(target) = target {
                        merge_signatures(target, signatures);
                    }
                }
            }
            notify_others(state, me);
            (200, json!({"failures": {}}))
        }
        ("PUT", ["sendToDevice", kind, _txn]) => {
            if let Some(users) = body.get("messages").and_then(|v| v.as_object()) {
                for (user, devices) in users {
                    for (device, content) in devices.as_object().cloned().unwrap_or_default() {
                        let targets: Vec<String> = if device == "*" {
                            state
                                .device_keys
                                .get(user)
                                .map(|d| d.keys().cloned().collect())
                                .unwrap_or_default()
                        } else {
                            vec![device]
                        };
                        for target in targets {
                            state
                                .to_device
                                .entry((user.clone(), target))
                                .or_default()
                                .push(json!({"type": kind, "sender": me.0, "content": content}));
                        }
                    }
                }
            }
            (200, json!({}))
        }
        ("GET", ["sync"]) => {
            let to_device = state.to_device.remove(me).unwrap_or_default();
            let changed: Vec<String> = state
                .changed
                .remove(me)
                .unwrap_or_default()
                .into_iter()
                .collect();
            let count = state.one_time_keys.get(me).map(Vec::len).unwrap_or(0);
            let mut join = serde_json::Map::new();
            let rooms: Vec<(String, Room)> = state
                .rooms
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            for (id, room) in rooms {
                if !room.members.contains(&me.0) {
                    continue;
                }
                let seen = state
                    .delivered
                    .get(&(me.clone(), id.clone()))
                    .copied()
                    .unwrap_or(0);
                let fresh: Vec<Value> = room.timeline[seen..].to_vec();
                state
                    .delivered
                    .insert((me.clone(), id.clone()), room.timeline.len());
                let mut state_events = Vec::new();
                if seen == 0 && room.encrypted {
                    state_events.push(json!({"type": "m.room.encryption", "state_key": "", "sender": "@admin:test", "event_id": "$enc", "origin_server_ts": 1, "content": {"algorithm": "m.megolm.v1.aes-sha2"}}));
                }
                if seen == 0 {
                    for (user, name) in &room.names {
                        state_events.push(json!({"type": "m.room.member", "state_key": user, "sender": user, "event_id": format!("$member-{user}"), "origin_server_ts": 1, "content": {"membership": "join", "displayname": name}}));
                    }
                    if let Some(name) = &room.name {
                        state_events.push(json!({"type": "m.room.name", "state_key": "", "sender": "@admin:test", "event_id": "$name", "origin_server_ts": 1, "content": {"name": name}}));
                    }
                }
                let mut entry =
                    json!({"timeline": {"events": fresh}, "state": {"events": state_events}});
                if seen == 0 && !state.no_summaries {
                    entry["summary"] = json!({"m.joined_member_count": room.members.len()});
                }
                join.insert(id, entry);
            }
            (
                200,
                json!({
                    "next_batch": format!("s{}", state.next_event),
                    "to_device": {"events": to_device},
                    "device_lists": {"changed": changed, "left": []},
                    "device_one_time_keys_count": {"signed_curve25519": count},
                    "device_unused_fallback_key_types": if state.fallback_keys.contains_key(me) { json!(["signed_curve25519"]) } else { json!([]) },
                    "rooms": {"join": join},
                }),
            )
        }
        ("PUT", ["rooms", room, "send", kind, _txn]) => {
            if !state
                .rooms
                .get(*room)
                .is_some_and(|r| r.members.contains(&me.0))
            {
                return (403, json!({"errcode": "M_FORBIDDEN"}));
            }
            let id = append(state, room, &me.0, kind, body.clone());
            (200, json!({"event_id": id}))
        }
        ("PUT", ["rooms", room, "redact", event, _txn]) => {
            if !state
                .rooms
                .get(*room)
                .is_some_and(|r| r.members.contains(&me.0))
            {
                return (403, json!({"errcode": "M_FORBIDDEN"}));
            }
            state.next_event += 1;
            let id = format!("$event{}", state.next_event);
            state
                .redactions
                .entry(room.to_string())
                .or_default()
                .push(event.to_string());
            (200, json!({"event_id": id}))
        }
        ("GET", ["rooms", room, "joined_members"]) => match state.rooms.get(*room) {
            Some(r) => {
                let joined: serde_json::Map<String, Value> =
                    r.members.iter().map(|m| (m.clone(), json!({}))).collect();
                (200, json!({"joined": joined}))
            }
            None => (404, json!({"errcode": "M_NOT_FOUND"})),
        },
        ("GET", ["rooms", room, "event", event]) => {
            let found = state.rooms.get(*room).and_then(|r| {
                r.timeline
                    .iter()
                    .find(|e| e["event_id"].as_str() == Some(*event))
                    .cloned()
            });
            match found {
                Some(event) => (200, event),
                None => (404, json!({"errcode": "M_NOT_FOUND"})),
            }
        }
        // Edits of an event, newest first (`dir=b`), as the relations API
        // gives them: by the cleartext relation, encrypted ones too.
        (
            "GET",
            [
                "",
                "_matrix",
                "client",
                "v1",
                "rooms",
                room,
                "relations",
                event,
                "m.replace",
            ],
        ) => match state.rooms.get(*room) {
            Some(r) => {
                let chunk: Vec<Value> = r
                    .timeline
                    .iter()
                    .rev()
                    .filter(|e| {
                        e.pointer("/content/m.relates_to/rel_type")
                            .and_then(|v| v.as_str())
                            == Some("m.replace")
                            && e.pointer("/content/m.relates_to/event_id")
                                .and_then(|v| v.as_str())
                                == Some(*event)
                    })
                    .cloned()
                    .collect();
                (200, json!({"chunk": chunk}))
            }
            None => (404, json!({"errcode": "M_NOT_FOUND"})),
        },
        ("GET", ["rooms", room, "state", "m.room.encryption"]) => match state.rooms.get(*room) {
            Some(r) if r.encrypted => (200, json!({"algorithm": "m.megolm.v1.aes-sha2"})),
            _ => (404, json!({"errcode": "M_NOT_FOUND"})),
        },
        ("POST", ["rooms", room, "join"]) | ("POST", ["join", room]) => {
            if let Some(r) = state.rooms.get_mut(*room) {
                r.members.insert(me.0.clone());
                (200, json!({"room_id": room}))
            } else {
                (404, json!({"errcode": "M_NOT_FOUND"}))
            }
        }
        _ => (
            404,
            json!({"errcode": "M_UNRECOGNIZED", "error": format!("{method} {}", seg.join("/"))}),
        ),
    }
}

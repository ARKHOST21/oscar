//! A fake Slack for tests: the Web API (auth.test, apps.connections.open,
//! chat.postMessage/update/delete/postEphemeral, reactions, the external
//! file upload, file downloads with the bot token, rate limits) on one
//! port and Socket Mode (hello, envelopes, acknowledgements, disconnect) on
//! another.

#![allow(dead_code)]

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::{self, Message};

pub const BOT_USER: &str = "UBOT";
pub const BOT_ID: &str = "BBOT";

/// A message the bot posted, with its edits applied.
#[derive(Debug, Clone)]
pub struct Posted {
    pub ts: String,
    pub channel: String,
    pub thread_ts: Option<String>,
    pub text: String,
    pub blocks: Value,
    pub edits: Vec<String>,
    /// The request as sent (`unfurl_links`, ...).
    pub body: Value,
}

impl Posted {
    /// `(label, value)` of every button.
    pub fn buttons(&self) -> Vec<(String, String)> {
        self.blocks
            .as_array()
            .map(|blocks| {
                blocks
                    .iter()
                    .filter(|b| b["type"] == "actions")
                    .flat_map(|b| b["elements"].as_array().cloned().unwrap_or_default())
                    .map(|e| {
                        (
                            e["text"]["text"].as_str().unwrap_or("").to_string(),
                            e["value"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

enum Out {
    Text(String),
    Close,
}

#[derive(Default)]
struct State {
    bot_token: String,
    app_token: String,
    ws_url: String,
    api: String,
    outbox: Option<mpsc::Sender<Out>>,
    connections: usize,
    /// Connections the client closed itself.
    closed_by_client: usize,
    /// users.info calls, by user.
    lookups: Vec<String>,
    opens: usize,
    /// Envelope ids sent, and those acknowledged.
    sent: Vec<String>,
    acked: Vec<String>,
    next_ts: u64,
    next_envelope: u64,
    posted: Vec<Posted>,
    ephemeral: Vec<Value>,
    reactions: Vec<(String, String, String, bool)>,
    deleted: Vec<String>,
    /// Files to download: path → bytes, and the Authorization headers seen.
    files: HashMap<String, Vec<u8>>,
    downloads: Vec<(String, Option<String>)>,
    /// Uploads: file id → (name, bytes, the upload request's Authorization).
    uploads: HashMap<String, (String, Vec<u8>, Option<String>)>,
    /// Completed uploads: (file id, channel, thread).
    shared: Vec<(String, String, Option<String>)>,
    /// Answer the next N postMessage calls with 429.
    rate_limited: usize,
    /// Every Web API call: (method, the Authorization header).
    calls: Vec<(String, Option<String>)>,
}

#[derive(Clone)]
pub struct FakeSlack {
    /// Web API base, e.g. `http://127.0.0.1:1234/api`.
    pub api: String,
    /// Socket Mode URL, `ws://127.0.0.1:5678/link`.
    pub socket: String,
    state: Arc<Mutex<State>>,
}

impl FakeSlack {
    pub fn start(bot_token: &str, app_token: &str) -> Self {
        let rest = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}/api", rest.local_addr().unwrap());
        let socket = format!("ws://{}/link", ws.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State {
            bot_token: bot_token.into(),
            app_token: app_token.into(),
            ws_url: socket.clone(),
            api: api.clone(),
            next_ts: 1_700_000_000,
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in rest.incoming() {
                let Ok(stream) = stream else { break };
                let shared = shared.clone();
                std::thread::spawn(move || serve_rest(stream, &shared));
            }
        });
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in ws.incoming() {
                let Ok(stream) = stream else { break };
                let shared = shared.clone();
                std::thread::spawn(move || serve_socket(stream, &shared));
            }
        });
        Self { api, socket, state }
    }

    fn next_ts(&self) -> String {
        let mut s = self.state.lock().unwrap();
        s.next_ts += 1;
        format!("{}.000100", s.next_ts)
    }

    /// Send an envelope on the live connection; its id.
    pub fn envelope(&self, kind: &str, payload: Value) -> String {
        let mut s = self.state.lock().unwrap();
        s.next_envelope += 1;
        let id = format!("env-{}", s.next_envelope);
        let text = json!({"envelope_id": id, "type": kind, "payload": payload}).to_string();
        s.sent.push(id.clone());
        if let Some(out) = &s.outbox {
            let _ = out.send(Out::Text(text));
        }
        id
    }

    /// A message from `user` in `channel` (`D…`: a direct message), at the
    /// top or in `thread`; its ts.
    pub fn message(&self, channel: &str, user: &str, text: &str, thread: Option<&str>) -> String {
        self.message_with(channel, user, text, thread, json!({}))
    }

    pub fn message_with(
        &self,
        channel: &str,
        user: &str,
        text: &str,
        thread: Option<&str>,
        extra: Value,
    ) -> String {
        let ts = self.next_ts();
        let mut event = json!({
            "type": "message", "channel": channel, "user": user, "text": text, "ts": ts,
            "channel_type": if channel.starts_with('D') { "im" } else { "channel" },
        });
        if let Some(thread) = thread {
            event["thread_ts"] = thread.into();
        }
        if let (Some(e), Some(x)) = (event.as_object_mut(), extra.as_object()) {
            for (k, v) in x {
                e.insert(k.clone(), v.clone());
            }
        }
        let mention = text.contains(&format!("<@{BOT_USER}>"));
        self.envelope(
            "events_api",
            json!({"type": "event_callback", "event": event.clone()}),
        );
        // Slack sends a mention twice: as a message and as app_mention.
        if mention && !channel.starts_with('D') {
            let mut again = event;
            again["type"] = "app_mention".into();
            if let Some(e) = again.as_object_mut() {
                e.remove("channel_type");
            }
            self.envelope(
                "events_api",
                json!({"type": "event_callback", "event": again}),
            );
        }
        ts
    }

    /// A press on a button under one of the bot's messages.
    pub fn press(&self, user: &str, message: &Posted, value: &str) {
        let mut container = json!({
            "type": "message", "message_ts": message.ts, "channel_id": message.channel,
        });
        if let Some(thread) = &message.thread_ts {
            container["thread_ts"] = thread.clone().into();
        }
        self.envelope(
            "interactive",
            json!({
                "type": "block_actions",
                "user": {"id": user},
                "channel": {"id": message.channel},
                "container": container,
                "message": {"ts": message.ts, "text": message.text},
                "actions": [{"action_id": "oscar-0", "value": value, "type": "button"}],
            }),
        );
    }

    /// Ask the client to reconnect.
    /// A `disconnect` on the live connection, which stays open (Slack
    /// closes it about ten seconds later): the client should open the next
    /// one and close this one itself.
    pub fn warn_disconnect(&self, reason: &str) {
        if let Some(out) = &self.state.lock().unwrap().outbox {
            let _ = out.send(Out::Text(
                json!({"type": "disconnect", "reason": reason}).to_string(),
            ));
        }
    }

    pub fn closed_by_client(&self) -> usize {
        self.state.lock().unwrap().closed_by_client
    }

    /// The users looked up with users.info, in order.
    pub fn lookups(&self) -> Vec<String> {
        self.state.lock().unwrap().lookups.clone()
    }

    pub fn disconnect(&self, reason: &str) {
        if let Some(out) = self.state.lock().unwrap().outbox.take() {
            let _ = out.send(Out::Text(
                json!({"type": "disconnect", "reason": reason}).to_string(),
            ));
            let _ = out.send(Out::Close);
        }
    }

    pub fn add_file(&self, path: &str, bytes: &[u8]) -> String {
        self.state
            .lock()
            .unwrap()
            .files
            .insert(path.into(), bytes.to_vec());
        format!("{}/files/{path}", self.api.trim_end_matches("/api"))
    }

    pub fn rate_limit_next(&self, times: usize) {
        self.state.lock().unwrap().rate_limited = times;
    }

    pub fn posted(&self) -> Vec<Posted> {
        self.state.lock().unwrap().posted.clone()
    }

    pub fn posted_in(&self, channel: &str, thread: Option<&str>) -> Vec<Posted> {
        self.posted()
            .into_iter()
            .filter(|p| p.channel == channel && p.thread_ts.as_deref() == thread)
            .collect()
    }

    pub fn ephemeral(&self) -> Vec<Value> {
        self.state.lock().unwrap().ephemeral.clone()
    }

    pub fn reactions(&self) -> Vec<(String, String, String, bool)> {
        self.state.lock().unwrap().reactions.clone()
    }

    pub fn downloads(&self) -> Vec<(String, Option<String>)> {
        self.state.lock().unwrap().downloads.clone()
    }

    pub fn uploads(&self) -> HashMap<String, (String, Vec<u8>, Option<String>)> {
        self.state.lock().unwrap().uploads.clone()
    }

    pub fn shared(&self) -> Vec<(String, String, Option<String>)> {
        self.state.lock().unwrap().shared.clone()
    }

    pub fn connections(&self) -> usize {
        self.state.lock().unwrap().connections
    }

    pub fn calls(&self) -> Vec<(String, Option<String>)> {
        self.state.lock().unwrap().calls.clone()
    }

    /// Envelopes sent that were never acknowledged.
    pub fn unacked(&self) -> Vec<String> {
        let s = self.state.lock().unwrap();
        s.sent
            .iter()
            .filter(|id| !s.acked.contains(id))
            .cloned()
            .collect()
    }

    pub fn wait_until(
        &self,
        what: &str,
        timeout: Duration,
        log: &dyn Fn() -> String,
        done: impl Fn(&FakeSlack) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            assert!(Instant::now() < deadline, "no {what}; log:\n{}", log());
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

fn serve_socket(stream: TcpStream, state: &Arc<Mutex<State>>) {
    let Ok(mut ws) = tungstenite::accept(stream) else {
        return;
    };
    let _ = ws
        .get_mut()
        .set_read_timeout(Some(Duration::from_millis(20)));
    let (tx, rx) = mpsc::channel::<Out>();
    {
        let mut s = state.lock().unwrap();
        s.connections += 1;
        s.outbox = Some(tx);
    }
    let hello = json!({"type": "hello", "num_connections": 1});
    if ws.send(Message::Text(hello.to_string().into())).is_err() {
        return;
    }
    loop {
        while let Ok(out) = rx.try_recv() {
            match out {
                Out::Text(text) => {
                    if ws.send(Message::Text(text.into())).is_err() {
                        return;
                    }
                }
                Out::Close => {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return;
                }
            }
        }
        let text = match ws.read() {
            Ok(Message::Text(text)) => text.to_string(),
            Ok(Message::Close(_)) => {
                state.lock().unwrap().closed_by_client += 1;
                return;
            }
            Ok(_) => continue,
            Err(tungstenite::Error::Io(e))
                if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                continue;
            }
            Err(_) => return,
        };
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        if let Some(id) = value["envelope_id"].as_str() {
            state.lock().unwrap().acked.push(id.to_string());
        }
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &str, headers: &[(&str, String)]) {
    let reason = match status {
        200 => "OK",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body.as_bytes());
}

/// Method, path, headers (names lower-cased), body.
type Request = (String, String, Vec<(String, String)>, Vec<u8>);

fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 65536];
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..p]).to_string();
            let headers: Vec<(String, String)> = head
                .lines()
                .skip(1)
                .filter_map(|l| l.split_once(':'))
                .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                .collect();
            let len: usize = headers
                .iter()
                .find(|(k, _)| k == "content-length")
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            while buf.len() < p + 4 + len {
                let n = stream.read(&mut tmp).ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let mut first = head.lines().next().unwrap_or("").split_whitespace();
            let method = first.next().unwrap_or("").to_string();
            let path = first.next().unwrap_or("").to_string();
            return Some((method, path, headers, buf[p + 4..].to_vec()));
        }
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        if bytes[i] == b'%'
            && i + 3 <= bytes.len()
            && let Ok(b) = u8::from_str_radix(&text[i + 1..i + 3], 16)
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

/// A JSON or form body as one JSON object.
fn fields(headers: &[(String, String)], body: &[u8]) -> Value {
    let kind = headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    if kind.starts_with("application/json") {
        return serde_json::from_slice(body).unwrap_or(Value::Null);
    }
    let text = String::from_utf8_lossy(body);
    let mut out = serde_json::Map::new();
    for pair in text.split('&').filter(|p| !p.is_empty()) {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(k), Value::String(percent_decode(v)));
    }
    Value::Object(out)
}

fn ok(stream: &mut TcpStream, extra: Value) {
    let mut body = json!({"ok": true});
    if let (Some(b), Some(x)) = (body.as_object_mut(), extra.as_object()) {
        for (k, v) in x {
            b.insert(k.clone(), v.clone());
        }
    }
    respond(stream, 200, &body.to_string(), &[]);
}

fn refuse(stream: &mut TcpStream, error: &str) {
    respond(
        stream,
        200,
        &json!({"ok": false, "error": error}).to_string(),
        &[],
    );
}

fn serve_rest(mut stream: TcpStream, state: &Arc<Mutex<State>>) {
    let Some((method, path, headers, body)) = read_request(&mut stream) else {
        return;
    };
    let auth = headers
        .iter()
        .find(|(k, _)| k == "authorization")
        .map(|(_, v)| v.clone());
    if let Some(file) = path.strip_prefix("/files/") {
        let mut s = state.lock().unwrap();
        s.downloads.push((file.to_string(), auth.clone()));
        let allowed = auth.as_deref() == Some(&format!("Bearer {}", s.bot_token));
        let bytes = s.files.get(file).cloned();
        drop(s);
        match (allowed, bytes) {
            (true, Some(b)) => {
                // An HTML file is served as what it is.
                let kind = if file.ends_with(".html") {
                    "text/html; charset=utf-8"
                } else {
                    "application/octet-stream"
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    b.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&b);
            }
            // Slack's answer to a request it does not authorise: its
            // sign-in page.
            (false, _) => {
                let page = "<html>sign in</html>";
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    page.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(page.as_bytes());
            }
            (true, None) => respond(&mut stream, 404, "{}", &[]),
        }
        return;
    }
    if let Some(id) = path.strip_prefix("/upload/") {
        let mut s = state.lock().unwrap();
        if let Some(entry) = s.uploads.get_mut(id) {
            entry.1 = body.clone();
            entry.2 = auth.clone();
        }
        drop(s);
        respond(&mut stream, 200, "OK - 0", &[]);
        return;
    }
    let Some(api_method) = path.strip_prefix("/api/") else {
        return respond(&mut stream, 404, "{}", &[]);
    };
    if method != "POST" {
        return respond(&mut stream, 404, "{}", &[]);
    }
    let api_method = api_method.split('?').next().unwrap_or("").to_string();
    let input = fields(&headers, &body);
    let (bot, app) = {
        let mut s = state.lock().unwrap();
        s.calls.push((api_method.clone(), auth.clone()));
        (
            format!("Bearer {}", s.bot_token),
            format!("Bearer {}", s.app_token),
        )
    };
    if api_method == "apps.connections.open" {
        if auth.as_deref() == Some(bot.as_str()) {
            return refuse(&mut stream, "not_allowed_token_type");
        }
        if auth.as_deref() != Some(app.as_str()) {
            return refuse(&mut stream, "invalid_auth");
        }
        let mut s = state.lock().unwrap();
        s.opens += 1;
        let url = s.ws_url.clone();
        drop(s);
        return ok(&mut stream, json!({"url": url}));
    }
    if auth.as_deref() != Some(bot.as_str()) {
        return refuse(&mut stream, "invalid_auth");
    }
    match api_method.as_str() {
        // Display names: `name-<user>`; users starting with `UX` are unknown.
        "users.info" => {
            let user = input["user"].as_str().unwrap_or("").to_string();
            state.lock().unwrap().lookups.push(user.clone());
            if user.starts_with("UX") {
                return refuse(&mut stream, "user_not_found");
            }
            ok(
                &mut stream,
                json!({"user": {"id": user, "name": format!("handle-{user}"),
                                "profile": {"display_name": format!("name-{user}"), "real_name": "Real"}}}),
            )
        }
        "auth.test" => ok(
            &mut stream,
            json!({"user_id": BOT_USER, "bot_id": BOT_ID, "user": "oscar", "team": "Test Team",
                   "team_id": "T1", "url": "https://test.slack.example/"}),
        ),
        "chat.postMessage" => {
            let mut s = state.lock().unwrap();
            if s.rate_limited > 0 {
                s.rate_limited -= 1;
                drop(s);
                return respond(
                    &mut stream,
                    429,
                    r#"{"ok":false,"error":"ratelimited"}"#,
                    &[("Retry-After", "1".into())],
                );
            }
            let Some(channel) = input["channel"].as_str() else {
                drop(s);
                return refuse(&mut stream, "channel_not_found");
            };
            if input["text"].as_str().is_none_or(str::is_empty) && input["blocks"].is_null() {
                drop(s);
                return refuse(&mut stream, "no_text");
            }
            s.next_ts += 1;
            let ts = format!("{}.000200", s.next_ts);
            s.posted.push(Posted {
                ts: ts.clone(),
                channel: channel.to_string(),
                thread_ts: input["thread_ts"].as_str().map(str::to_string),
                text: input["text"].as_str().unwrap_or("").to_string(),
                blocks: input["blocks"].clone(),
                edits: Vec::new(),
                body: input.clone(),
            });
            drop(s);
            ok(&mut stream, json!({"channel": channel, "ts": ts}));
        }
        "chat.update" => {
            let mut s = state.lock().unwrap();
            let (channel, ts) = (
                input["channel"].as_str().unwrap_or(""),
                input["ts"].as_str().unwrap_or(""),
            );
            match s
                .posted
                .iter_mut()
                .find(|p| p.channel == channel && p.ts == ts)
            {
                Some(p) => {
                    let text = input["text"].as_str().unwrap_or("").to_string();
                    p.edits.push(text.clone());
                    p.text = text;
                    if !input["blocks"].is_null() {
                        p.blocks = input["blocks"].clone();
                    }
                    drop(s);
                    ok(&mut stream, json!({"channel": channel, "ts": ts}));
                }
                None => {
                    drop(s);
                    refuse(&mut stream, "message_not_found");
                }
            }
        }
        "chat.delete" => {
            let ts = input["ts"].as_str().unwrap_or("").to_string();
            state.lock().unwrap().deleted.push(ts);
            ok(&mut stream, json!({}));
        }
        "chat.postEphemeral" => {
            state.lock().unwrap().ephemeral.push(input.clone());
            ok(&mut stream, json!({"message_ts": "1.1"}));
        }
        "reactions.add" | "reactions.remove" => {
            state.lock().unwrap().reactions.push((
                input["channel"].as_str().unwrap_or("").to_string(),
                input["timestamp"].as_str().unwrap_or("").to_string(),
                input["name"].as_str().unwrap_or("").to_string(),
                api_method == "reactions.add",
            ));
            ok(&mut stream, json!({}));
        }
        "files.getUploadURLExternal" => {
            let mut s = state.lock().unwrap();
            s.next_ts += 1;
            let id = format!("F{}", s.next_ts);
            let name = input["filename"].as_str().unwrap_or("").to_string();
            s.uploads.insert(id.clone(), (name, Vec::new(), None));
            let url = format!("{}/upload/{id}", s.api.trim_end_matches("/api"));
            drop(s);
            ok(&mut stream, json!({"upload_url": url, "file_id": id}));
        }
        "files.completeUploadExternal" => {
            let files: Value =
                serde_json::from_str(input["files"].as_str().unwrap_or("[]")).unwrap_or_default();
            let id = files[0]["id"].as_str().unwrap_or("").to_string();
            let mut s = state.lock().unwrap();
            if !s.uploads.contains_key(&id) {
                drop(s);
                return refuse(&mut stream, "file_not_found");
            }
            s.shared.push((
                id,
                input["channel_id"].as_str().unwrap_or("").to_string(),
                input["thread_ts"].as_str().map(str::to_string),
            ));
            drop(s);
            ok(&mut stream, json!({"files": files}));
        }
        _ => refuse(&mut stream, "unknown_method"),
    }
}

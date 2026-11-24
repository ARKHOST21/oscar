//! A fake Discord for tests: REST v10 (messages, edits, deletes,
//! reactions, threads, channel history, typing, channels, the application,
//! interaction callbacks and webhooks, rate limits) on one port and the
//! Gateway (hello, identify, heartbeat and ACK, dispatch, resume with
//! replay, reconnect, invalid session, close codes) on another.

#![allow(dead_code)]

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::{self, Message, protocol::CloseFrame};

pub const BOT_ID: &str = "900";
pub const APP_ID: &str = "901";

/// A message the bot created, with its edits applied.
#[derive(Debug, Clone)]
pub struct Posted {
    pub id: String,
    pub channel: String,
    pub content: String,
    pub components: Value,
    pub flags: u64,
    pub allowed_mentions: Value,
    pub edits: Vec<String>,
    /// The `flags` of each edit (0 when none was sent).
    pub edit_flags: Vec<u64>,
    /// When the server accepted it.
    pub at: Instant,
    /// Files uploaded with it: (file name, content type, bytes).
    pub files: Vec<(String, String, Vec<u8>)>,
    /// The message it replies to (`message_reference`), if any.
    pub reference: Value,
}

impl Posted {
    /// `(label, custom_id)` of every button.
    pub fn buttons(&self) -> Vec<(String, String)> {
        self.components
            .as_array()
            .map(|rows| {
                rows.iter()
                    .flat_map(|r| r["components"].as_array().cloned().unwrap_or_default())
                    .map(|b| {
                        (
                            b["label"].as_str().unwrap_or("").to_string(),
                            b["custom_id"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

enum Out {
    Text(String),
    Close(u16),
}

#[derive(Default)]
struct State {
    token: String,
    gateway_url: String,
    heartbeat_ms: u64,
    /// Close identify with 4014 when the privileged intent is asked for.
    refuse_message_content: bool,
    /// Answer the next resume with an invalid session.
    refuse_resume: bool,
    /// Session id → (seq, payload) of every dispatch, for replay.
    sessions: HashMap<String, Vec<(u64, Value)>>,
    current: Option<String>,
    seq: u64,
    outbox: Option<mpsc::Sender<Out>>,
    identifies: Vec<Value>,
    resumes: Vec<Value>,
    heartbeats: usize,
    connections: usize,

    next_id: u64,
    posted: Vec<Posted>,
    typing: Vec<String>,
    callbacks: Vec<(String, Value)>,
    /// Interaction token → the message whose button was pressed.
    pressed: HashMap<String, String>,
    webhook_edits: Vec<(String, Value)>,
    followups: Vec<(String, Value)>,
    channels: HashMap<String, Value>,
    files: HashMap<String, Vec<u8>>,
    /// Slash commands registered: (server, or `None` for global; the
    /// commands).
    registered: Vec<(Option<String>, Value)>,
    /// Interaction token → the channel a slash command was used in.
    slash_channels: HashMap<String, String>,
    /// Answer the next N message creates with 429.
    rate_limited: usize,
    /// Threads started from messages: (channel, message, name).
    threads: Vec<(String, String, String)>,
    /// Messages the bot deleted.
    deleted: Vec<String>,
    /// Reactions the bot added: (channel, message, emoji).
    reactions: Vec<(String, String, String)>,
    /// Earlier messages per channel, oldest first (history backfill).
    history: HashMap<String, Vec<Value>>,
    /// The application's flags (privileged intents switched on).
    app_flags: u64,
    /// Report an empty bucket (reset after this many seconds) on creates.
    bucket_reset: Option<f64>,
    unauthorized: usize,
}

#[derive(Clone)]
pub struct FakeDiscord {
    /// REST base, e.g. `http://127.0.0.1:1234/api/v10`.
    pub api: String,
    /// Gateway URL, `ws://127.0.0.1:5678`.
    pub gateway: String,
    state: Arc<Mutex<State>>,
}

impl FakeDiscord {
    pub fn start(token: &str) -> Self {
        let rest = TcpListener::bind("127.0.0.1:0").unwrap();
        let ws = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = format!("http://{}/api/v10", rest.local_addr().unwrap());
        let gateway = format!("ws://{}", ws.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State {
            token: token.into(),
            gateway_url: gateway.clone(),
            heartbeat_ms: 300,
            next_id: 5000,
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
                std::thread::spawn(move || serve_gateway(stream, &shared));
            }
        });
        Self {
            api,
            gateway,
            state,
        }
    }

    pub fn refuse_message_content(&self) {
        self.state.lock().unwrap().refuse_message_content = true;
    }

    pub fn refuse_next_resume(&self) {
        self.state.lock().unwrap().refuse_resume = true;
    }

    pub fn rate_limit_next(&self, times: usize) {
        self.state.lock().unwrap().rate_limited = times;
    }

    pub fn empty_bucket(&self, reset_after: f64) {
        self.state.lock().unwrap().bucket_reset = Some(reset_after);
    }

    pub fn add_channel(&self, id: &str, info: Value) {
        self.state.lock().unwrap().channels.insert(id.into(), info);
    }

    /// Earlier messages in `channel`, oldest first, as Discord would list
    /// them.
    pub fn add_history(&self, channel: &str, messages: Vec<Value>) {
        self.state
            .lock()
            .unwrap()
            .history
            .insert(channel.into(), messages);
    }

    /// The application's flags (1 << 19: Message Content intent on).
    pub fn set_app_flags(&self, flags: u64) {
        self.state.lock().unwrap().app_flags = flags;
    }

    pub fn threads(&self) -> Vec<(String, String, String)> {
        self.state.lock().unwrap().threads.clone()
    }

    pub fn deleted(&self) -> Vec<String> {
        self.state.lock().unwrap().deleted.clone()
    }

    pub fn reactions(&self) -> Vec<(String, String, String)> {
        self.state.lock().unwrap().reactions.clone()
    }

    pub fn add_file(&self, path: &str, bytes: &[u8]) -> String {
        self.state
            .lock()
            .unwrap()
            .files
            .insert(path.into(), bytes.to_vec());
        format!("{}/files/{path}", self.api.trim_end_matches("/api/v10"))
    }

    /// Send a dispatch on the live connection (stored for replay either
    /// way, as Discord does while a session can be resumed).
    pub fn dispatch(&self, kind: &str, data: Value) -> u64 {
        let mut s = self.state.lock().unwrap();
        s.seq += 1;
        let seq = s.seq;
        let payload = json!({"op": 0, "t": kind, "s": seq, "d": data});
        if let Some(session) = s.current.clone() {
            s.sessions
                .entry(session)
                .or_default()
                .push((seq, payload.clone()));
        }
        if let Some(out) = &s.outbox {
            let _ = out.send(Out::Text(payload.to_string()));
        }
        seq
    }

    /// A message from `author` in `channel` (`guild` None: a DM).
    pub fn message(
        &self,
        id: &str,
        channel: &str,
        guild: Option<&str>,
        author: &str,
        content: &str,
    ) {
        let mentions: Vec<Value> = if content.contains(&format!("<@{BOT_ID}>")) {
            vec![json!({"id": BOT_ID})]
        } else {
            vec![]
        };
        self.dispatch(
            "MESSAGE_CREATE",
            json!({
                "id": id, "channel_id": channel, "guild_id": guild, "type": 0,
                "author": {"id": author, "username": format!("user{author}")},
                "content": content, "mentions": mentions, "attachments": [],
            }),
        );
    }

    /// [`FakeDiscord::message`] with more fields (`member` with roles, a
    /// bot `author`, a `message_reference`...).
    pub fn message_with(
        &self,
        id: &str,
        channel: &str,
        guild: Option<&str>,
        author: &str,
        content: &str,
        extra: Value,
    ) {
        let mentions: Vec<Value> = if content.contains(&format!("<@{BOT_ID}>")) {
            vec![json!({"id": BOT_ID})]
        } else {
            vec![]
        };
        let mut data = json!({
            "id": id, "channel_id": channel, "guild_id": guild, "type": 0,
            "author": {"id": author, "username": format!("user{author}")},
            "content": content, "mentions": mentions, "attachments": [],
        });
        if let (Some(d), Some(e)) = (data.as_object_mut(), extra.as_object()) {
            for (k, v) in e {
                d.insert(k.clone(), v.clone());
            }
        }
        self.dispatch("MESSAGE_CREATE", data);
    }

    /// A press on a button under one of the bot's messages.
    pub fn press(&self, user: &str, message: &Posted, custom_id: &str, in_guild: bool) -> String {
        let id = {
            let mut s = self.state.lock().unwrap();
            s.next_id += 1;
            s.next_id.to_string()
        };
        let token = format!("itoken-{id}");
        self.state
            .lock()
            .unwrap()
            .pressed
            .insert(token.clone(), message.id.clone());
        let mut interaction = json!({
            "id": id, "application_id": APP_ID, "type": 3, "token": token,
            "channel_id": message.channel,
            "message": {"id": message.id, "content": message.content},
            "data": {"custom_id": custom_id, "component_type": 2},
        });
        if in_guild {
            interaction["guild_id"] = "30".into();
            interaction["member"] = json!({"user": {"id": user}});
        } else {
            interaction["user"] = json!({"id": user});
        }
        self.dispatch("INTERACTION_CREATE", interaction);
        token
    }

    /// A slash command `/name text` from `user` in `channel` (`guild` None:
    /// a DM). Returns the interaction token.
    pub fn slash(
        &self,
        user: &str,
        channel: &str,
        guild: Option<&str>,
        name: &str,
        text: &str,
    ) -> String {
        let id = {
            let mut s = self.state.lock().unwrap();
            s.next_id += 1;
            s.next_id.to_string()
        };
        let token = format!("stoken-{id}");
        self.state
            .lock()
            .unwrap()
            .slash_channels
            .insert(token.clone(), channel.to_string());
        let options = if text.is_empty() {
            json!([])
        } else {
            json!([{"name": "text", "type": 3, "value": text}])
        };
        let mut interaction = json!({
            "id": id, "application_id": APP_ID, "type": 2, "token": token,
            "channel_id": channel,
            "data": {"id": "cmd-1", "name": name, "type": 1, "options": options},
        });
        match guild {
            Some(g) => {
                interaction["guild_id"] = g.into();
                interaction["member"] = json!({"user": {"id": user}});
            }
            None => interaction["user"] = json!({"id": user}),
        }
        self.dispatch("INTERACTION_CREATE", interaction);
        token
    }

    /// Slash command registrations, in order.
    pub fn registered(&self) -> Vec<(Option<String>, Value)> {
        self.state.lock().unwrap().registered.clone()
    }

    /// Ask the client to reconnect (op 7).
    pub fn reconnect(&self) {
        if let Some(out) = &self.state.lock().unwrap().outbox {
            let _ = out.send(Out::Text(json!({"op": 7, "d": null}).to_string()));
        }
    }

    /// Close the live connection with `code`.
    pub fn close(&self, code: u16) {
        if let Some(out) = self.state.lock().unwrap().outbox.take() {
            let _ = out.send(Out::Close(code));
        }
    }

    pub fn posted(&self) -> Vec<Posted> {
        self.state.lock().unwrap().posted.clone()
    }

    pub fn posted_in(&self, channel: &str) -> Vec<Posted> {
        self.posted()
            .into_iter()
            .filter(|p| p.channel == channel)
            .collect()
    }

    pub fn identifies(&self) -> Vec<Value> {
        self.state.lock().unwrap().identifies.clone()
    }

    pub fn resumes(&self) -> Vec<Value> {
        self.state.lock().unwrap().resumes.clone()
    }

    pub fn heartbeats(&self) -> usize {
        self.state.lock().unwrap().heartbeats
    }

    pub fn connections(&self) -> usize {
        self.state.lock().unwrap().connections
    }

    pub fn callbacks(&self) -> Vec<(String, Value)> {
        self.state.lock().unwrap().callbacks.clone()
    }

    pub fn webhook_edits(&self) -> Vec<(String, Value)> {
        self.state.lock().unwrap().webhook_edits.clone()
    }

    pub fn followups(&self) -> Vec<(String, Value)> {
        self.state.lock().unwrap().followups.clone()
    }

    pub fn typing(&self) -> Vec<String> {
        self.state.lock().unwrap().typing.clone()
    }

    pub fn wait_until(
        &self,
        what: &str,
        timeout: Duration,
        log: &dyn Fn() -> String,
        done: impl Fn(&FakeDiscord) -> bool,
    ) {
        let deadline = Instant::now() + timeout;
        while !done(self) {
            assert!(Instant::now() < deadline, "no {what}; log:\n{}", log());
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

fn serve_gateway(stream: TcpStream, state: &Arc<Mutex<State>>) {
    let Ok(mut ws) = tungstenite::accept(stream) else {
        return;
    };
    let _ = ws
        .get_mut()
        .set_read_timeout(Some(Duration::from_millis(20)));
    let (tx, rx) = mpsc::channel::<Out>();
    let interval = {
        let mut s = state.lock().unwrap();
        s.connections += 1;
        s.outbox = Some(tx.clone());
        s.heartbeat_ms
    };
    let hello = json!({"op": 10, "d": {"heartbeat_interval": interval}});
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
                Out::Close(code) => {
                    let _ = ws.close(Some(CloseFrame {
                        code: code.into(),
                        reason: "".into(),
                    }));
                    let _ = ws.flush();
                    return;
                }
            }
        }
        let text = match ws.read() {
            Ok(Message::Text(text)) => text.to_string(),
            Ok(Message::Close(_)) => return,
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
        match value["op"].as_u64() {
            Some(1) => {
                state.lock().unwrap().heartbeats += 1;
                let _ = tx.send(Out::Text(json!({"op": 11}).to_string()));
            }
            Some(2) => {
                let mut s = state.lock().unwrap();
                s.identifies.push(value["d"].clone());
                if value["d"]["token"].as_str() != Some(s.token.as_str()) {
                    let _ = tx.send(Out::Close(4004));
                    continue;
                }
                let intents = value["d"]["intents"].as_u64().unwrap_or(0);
                if s.refuse_message_content && intents & (1 << 15) != 0 {
                    let _ = tx.send(Out::Close(4014));
                    continue;
                }
                let session = format!("session-{}", s.identifies.len());
                s.current = Some(session.clone());
                s.seq += 1;
                let seq = s.seq;
                let ready = json!({"op": 0, "t": "READY", "s": seq, "d": {
                    "v": 10, "session_id": session, "resume_gateway_url": s.gateway_url,
                    "user": {"id": BOT_ID, "username": "oscar", "bot": true},
                    "guilds": [], "application": {"id": APP_ID},
                }});
                s.sessions.insert(session, Vec::new());
                let _ = tx.send(Out::Text(ready.to_string()));
            }
            Some(6) => {
                let mut s = state.lock().unwrap();
                s.resumes.push(value["d"].clone());
                let session = value["d"]["session_id"].as_str().unwrap_or("").to_string();
                let from = value["d"]["seq"].as_u64().unwrap_or(0);
                let known = s.sessions.contains_key(&session);
                if s.refuse_resume
                    || !known
                    || value["d"]["token"].as_str() != Some(s.token.as_str())
                {
                    s.refuse_resume = false;
                    let _ = tx.send(Out::Text(json!({"op": 9, "d": false}).to_string()));
                    continue;
                }
                s.current = Some(session.clone());
                for (seq, payload) in s.sessions[&session].clone() {
                    if seq > from {
                        let _ = tx.send(Out::Text(payload.to_string()));
                    }
                }
                s.seq += 1;
                let resumed = json!({"op": 0, "t": "RESUMED", "s": s.seq, "d": {}});
                let _ = tx.send(Out::Text(resumed.to_string()));
            }
            _ => {}
        }
    }
}

fn respond(stream: &mut TcpStream, status: u16, body: &str, headers: &[(&str, String)]) {
    let reason = match status {
        200 => "OK",
        204 => "No Content",
        401 => "Unauthorized",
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

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    (from..=haystack.len().saturating_sub(needle.len()))
        .find(|&i| haystack[i..].starts_with(needle))
}

/// The parts of a `multipart/form-data` body: (name, file name, content
/// type, bytes).
type Part = (String, Option<String>, String, Vec<u8>);

fn multipart(content_type: &str, body: &[u8]) -> Vec<Part> {
    let Some(boundary) = content_type.split("boundary=").nth(1) else {
        return Vec::new();
    };
    let delimiter = format!("--{}", boundary.trim_matches('"'));
    let delimiter = delimiter.as_bytes();
    let mut parts = Vec::new();
    let Some(first) = find(body, delimiter, 0) else {
        return parts;
    };
    let mut at = first + delimiter.len();
    while let Some(next) = find(body, delimiter, at) {
        let chunk = &body[at..next];
        let chunk = chunk.strip_prefix(b"\r\n").unwrap_or(chunk);
        let chunk = chunk.strip_suffix(b"\r\n").unwrap_or(chunk);
        if let Some(split) = find(chunk, b"\r\n\r\n", 0) {
            let head = String::from_utf8_lossy(&chunk[..split]).to_string();
            let (mut name, mut filename, mut kind) = (String::new(), None, String::new());
            for line in head.lines() {
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("content-type:") {
                    kind = line[13..].trim().to_string();
                }
                if lower.starts_with("content-disposition:") {
                    for field in line.split(';').map(str::trim) {
                        if let Some(v) = field.strip_prefix("name=") {
                            name = v.trim_matches('"').to_string();
                        }
                        if let Some(v) = field.strip_prefix("filename=") {
                            filename = Some(v.trim_matches('"').to_string());
                        }
                    }
                }
            }
            parts.push((name, filename, kind, chunk[split + 4..].to_vec()));
        }
        at = next + delimiter.len();
    }
    parts
}

/// `%F0%9F%91%80` → 👀.
fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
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

fn serve_rest(mut stream: TcpStream, state: &Arc<Mutex<State>>) {
    let Some((method, path, headers, body)) = read_request(&mut stream) else {
        return;
    };
    if let Some(file) = path.strip_prefix("/files/") {
        let bytes = state.lock().unwrap().files.get(file).cloned();
        match bytes {
            Some(b) => {
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    b.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&b);
            }
            None => respond(&mut stream, 404, "{}", &[]),
        }
        return;
    }
    let Some(path) = path.strip_prefix("/api/v10") else {
        return respond(&mut stream, 404, "{}", &[]);
    };
    let content_type = headers
        .iter()
        .find(|(k, _)| k == "content-type")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    // An upload: the message is `payload_json`, the files are the others.
    let parts = if content_type.starts_with("multipart/form-data") {
        multipart(&content_type, &body)
    } else {
        Vec::new()
    };
    let params: Value = match parts.iter().find(|p| p.0 == "payload_json") {
        Some(payload) => serde_json::from_slice(&payload.3).unwrap_or(json!({})),
        None => serde_json::from_slice(&body).unwrap_or(json!({})),
    };
    let files: Vec<(String, String, Vec<u8>)> = parts
        .iter()
        .filter_map(|(_, name, kind, bytes)| name.clone().map(|n| (n, kind.clone(), bytes.clone())))
        .collect();
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let segments: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let open = matches!(segments.first(), Some(&"interactions") | Some(&"webhooks"));
    if !open {
        let token = state.lock().unwrap().token.clone();
        let auth = headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.clone());
        if auth != Some(format!("Bot {token}")) {
            state.lock().unwrap().unauthorized += 1;
            return respond(
                &mut stream,
                401,
                r#"{"message": "401: Unauthorized", "code": 0}"#,
                &[],
            );
        }
    }
    match (method.as_str(), segments.as_slice()) {
        ("GET", ["users", "@me"]) => respond(
            &mut stream,
            200,
            &json!({"id": BOT_ID, "username": "oscar", "bot": true}).to_string(),
            &[],
        ),
        ("GET", ["gateway", "bot"]) => {
            let url = state.lock().unwrap().gateway_url.clone();
            respond(
                &mut stream,
                200,
                &json!({"url": url, "shards": 1, "session_start_limit": {"total": 1000, "remaining": 999}}).to_string(),
                &[],
            )
        }
        ("POST", ["channels", channel, "messages"]) => {
            let mut s = state.lock().unwrap();
            // A forum (or media) channel takes posts, not messages.
            if matches!(
                s.channels.get(*channel).and_then(|c| c["type"].as_u64()),
                Some(15 | 16)
            ) {
                drop(s);
                return respond(
                    &mut stream,
                    400,
                    r#"{"message": "Cannot send messages in this type of channel", "code": 50008}"#,
                    &[],
                );
            }
            if s.rate_limited > 0 {
                s.rate_limited -= 1;
                drop(s);
                return respond(
                    &mut stream,
                    429,
                    r#"{"message": "You are being rate limited.", "retry_after": 0.4, "global": false}"#,
                    &[("Retry-After", "1".into())],
                );
            }
            s.next_id += 1;
            let id = s.next_id.to_string();
            s.posted.push(Posted {
                id: id.clone(),
                channel: channel.to_string(),
                content: params["content"].as_str().unwrap_or("").to_string(),
                components: params["components"].clone(),
                flags: params["flags"].as_u64().unwrap_or(0),
                allowed_mentions: params["allowed_mentions"].clone(),
                edits: Vec::new(),
                edit_flags: Vec::new(),
                at: Instant::now(),
                files,
                reference: params["message_reference"].clone(),
            });
            let mut extra = vec![("X-RateLimit-Limit", "5".to_string())];
            match s.bucket_reset {
                Some(after) => {
                    extra.push(("X-RateLimit-Remaining", "0".into()));
                    extra.push(("X-RateLimit-Reset-After", format!("{after}")));
                }
                None => extra.push(("X-RateLimit-Remaining", "4".into())),
            }
            drop(s);
            respond(
                &mut stream,
                200,
                &json!({"id": id, "channel_id": channel}).to_string(),
                &extra,
            )
        }
        ("PATCH", ["channels", _channel, "messages", message]) => {
            let mut s = state.lock().unwrap();
            if let Some(p) = s.posted.iter_mut().find(|p| p.id == *message) {
                if let Some(content) = params["content"].as_str() {
                    p.content = content.to_string();
                    p.edits.push(content.to_string());
                }
                p.edit_flags.push(params["flags"].as_u64().unwrap_or(0));
                if params.get("components").is_some() {
                    p.components = params["components"].clone();
                }
            }
            drop(s);
            respond(&mut stream, 200, &json!({"id": message}).to_string(), &[])
        }
        // A forum post: a thread of its own with its first message.
        ("POST", ["channels", forum, "threads"]) => {
            let name = params["name"].as_str().unwrap_or("").to_string();
            let mut s = state.lock().unwrap();
            s.next_id += 1;
            let id = s.next_id.to_string();
            s.threads
                .push((forum.to_string(), id.clone(), name.clone()));
            s.channels.insert(
                id.clone(),
                json!({"id": id, "type": 11, "parent_id": forum, "owner_id": BOT_ID, "name": name}),
            );
            let message = &params["message"];
            s.posted.push(Posted {
                id: id.clone(),
                channel: id.clone(),
                content: message["content"].as_str().unwrap_or("").to_string(),
                components: message["components"].clone(),
                flags: message["flags"].as_u64().unwrap_or(0),
                allowed_mentions: message["allowed_mentions"].clone(),
                edits: Vec::new(),
                edit_flags: Vec::new(),
                at: Instant::now(),
                // A post may open with a file (multipart, like a message).
                files,
                reference: message["message_reference"].clone(),
            });
            drop(s);
            respond(
                &mut stream,
                201,
                &json!({"id": id, "type": 11, "parent_id": forum}).to_string(),
                &[],
            )
        }
        ("POST", ["channels", channel, "messages", message, "threads"]) => {
            let name = params["name"].as_str().unwrap_or("").to_string();
            let mut s = state.lock().unwrap();
            s.threads
                .push((channel.to_string(), message.to_string(), name.clone()));
            // A thread started from a message takes the message's id.
            s.channels.insert(
                message.to_string(),
                json!({"id": message, "type": 11, "parent_id": channel,
                       "owner_id": BOT_ID, "name": name}),
            );
            drop(s);
            respond(
                &mut stream,
                201,
                &json!({"id": message, "type": 11, "parent_id": channel}).to_string(),
                &[],
            )
        }
        ("GET", ["channels", channel, "messages"]) => {
            let limit: usize = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("limit="))
                .and_then(|v| v.parse().ok())
                .unwrap_or(50);
            let mut found = state
                .lock()
                .unwrap()
                .history
                .get(*channel)
                .cloned()
                .unwrap_or_default();
            found.reverse();
            found.truncate(limit);
            respond(&mut stream, 200, &Value::Array(found).to_string(), &[])
        }
        ("DELETE", ["channels", _channel, "messages", message]) => {
            state.lock().unwrap().deleted.push(message.to_string());
            respond(&mut stream, 204, "", &[])
        }
        (
            "PUT",
            [
                "channels",
                channel,
                "messages",
                message,
                "reactions",
                emoji,
                "@me",
            ],
        ) => {
            state.lock().unwrap().reactions.push((
                channel.to_string(),
                message.to_string(),
                percent_decode(emoji),
            ));
            respond(&mut stream, 204, "", &[])
        }
        (
            "DELETE",
            [
                "channels",
                _channel,
                "messages",
                _message,
                "reactions",
                _emoji,
                "@me",
            ],
        ) => respond(&mut stream, 204, "", &[]),
        ("GET", ["applications", "@me"]) => {
            let flags = state.lock().unwrap().app_flags;
            respond(
                &mut stream,
                200,
                &json!({"id": APP_ID, "name": "oscar", "flags": flags}).to_string(),
                &[],
            )
        }
        ("POST", ["channels", channel, "typing"]) => {
            state.lock().unwrap().typing.push(channel.to_string());
            respond(&mut stream, 204, "", &[])
        }
        ("GET", ["channels", channel]) => {
            let info = state.lock().unwrap().channels.get(*channel).cloned();
            match info {
                Some(info) => respond(&mut stream, 200, &info.to_string(), &[]),
                None => respond(
                    &mut stream,
                    200,
                    &json!({"id": channel, "type": 0}).to_string(),
                    &[],
                ),
            }
        }
        ("POST", ["interactions", _id, token, "callback"]) => {
            state
                .lock()
                .unwrap()
                .callbacks
                .push((token.to_string(), params));
            respond(&mut stream, 204, "", &[])
        }
        ("PUT", ["applications", _app, "commands"]) => {
            state
                .lock()
                .unwrap()
                .registered
                .push((None, params.clone()));
            respond(&mut stream, 200, &params.to_string(), &[])
        }
        ("PUT", ["applications", _app, "guilds", guild, "commands"]) => {
            state
                .lock()
                .unwrap()
                .registered
                .push((Some(guild.to_string()), params.clone()));
            respond(&mut stream, 200, &params.to_string(), &[])
        }
        ("PATCH", ["webhooks", _app, token, "messages", "@original"]) => {
            let mut s = state.lock().unwrap();
            s.webhook_edits.push((token.to_string(), params.clone()));
            // A slash command's answer: the first edit makes the message.
            if !s.pressed.contains_key(*token)
                && let Some(channel) = s.slash_channels.get(*token).cloned()
            {
                s.next_id += 1;
                let id = s.next_id.to_string();
                s.posted.push(Posted {
                    id: id.clone(),
                    channel,
                    content: String::new(),
                    components: Value::Null,
                    flags: 0,
                    allowed_mentions: params["allowed_mentions"].clone(),
                    edits: Vec::new(),
                    edit_flags: Vec::new(),
                    at: Instant::now(),
                    files: Vec::new(),
                    reference: Value::Null,
                });
                s.pressed.insert(token.to_string(), id);
            }
            // The original is the message the pressed button sits on.
            let original = s.pressed.get(*token).cloned();
            if let Some(id) = &original
                && let Some(p) = s.posted.iter_mut().find(|p| p.id == *id)
            {
                if let Some(content) = params["content"].as_str() {
                    p.content = content.to_string();
                    p.edits.push(content.to_string());
                }
                if params.get("components").is_some() {
                    p.components = params["components"].clone();
                }
            }
            drop(s);
            let body = match original {
                Some(id) => json!({"id": id}).to_string(),
                None => "{}".to_string(),
            };
            respond(&mut stream, 200, &body, &[])
        }
        ("POST", ["webhooks", _app, token]) => {
            state
                .lock()
                .unwrap()
                .followups
                .push((token.to_string(), params));
            respond(&mut stream, 200, "{}", &[])
        }
        _ => respond(&mut stream, 404, r#"{"message": "404: Not Found"}"#, &[]),
    }
}

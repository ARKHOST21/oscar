//! A fake Telegram Bot API for tests: updates go in with `push_*`, and what
//! the bot sends (messages, edits, callback answers, chat actions, the
//! command menu, uploaded photos, voice notes and documents, albums) is
//! recorded. `getUpdates` holds the poll briefly like the real server and
//! treats `offset` as confirmation, as Telegram does.

#![allow(dead_code)]

use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A message the bot sent, with its edits applied.
#[derive(Debug, Clone)]
pub struct Sent {
    pub chat: i64,
    pub thread: Option<i64>,
    pub id: i64,
    /// The current text (after edits), as sent (HTML when `html`).
    pub text: String,
    pub html: bool,
    /// The inline keyboard, if the message still has one.
    pub markup: Option<Value>,
    pub silent: bool,
    /// Every text it was edited to, in order.
    pub edits: Vec<String>,
}

impl Sent {
    /// `(label, callback_data)` of every button.
    pub fn buttons(&self) -> Vec<(String, String)> {
        self.markup
            .as_ref()
            .and_then(|m| m["inline_keyboard"].as_array())
            .map(|rows| {
                rows.iter()
                    .flat_map(|row| row.as_array().cloned().unwrap_or_default())
                    .map(|b| {
                        (
                            b["text"].as_str().unwrap_or("").to_string(),
                            b["callback_data"].as_str().unwrap_or("").to_string(),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// A file the bot uploaded (`sendPhoto`, `sendVoice`, `sendDocument`, ...).
#[derive(Debug, Clone)]
pub struct SentFile {
    pub method: String,
    pub chat: i64,
    /// The form field the file came in (`photo`, `voice`, `document`, ...).
    pub field: String,
    pub name: String,
    pub mime: String,
    pub bytes: Vec<u8>,
    pub id: i64,
}

#[derive(Default)]
struct State {
    token: String,
    bot_id: i64,
    bot_username: String,
    updates: Vec<Value>,
    next_update: i64,
    next_message: i64,
    /// Highest offset a `getUpdates` confirmed.
    confirmed: i64,
    calls: Vec<(String, Value)>,
    sent: Vec<Sent>,
    files_sent: Vec<SentFile>,
    files: HashMap<String, (String, Vec<u8>)>,
    /// Refuse `sendPhoto` (as Telegram does for odd dimensions).
    refuse_photos: bool,
    /// Answer the next N `sendMessage` calls with flood control (429).
    flood: usize,
    /// Answer the next N `sendMessage` calls with a proxy's HTML page for
    /// a 502, in front of the Bot API.
    bad_gateway: usize,
    /// `parse_mode: HTML` texts containing this are refused as unparsable.
    refuse_html: Option<String>,
    /// Private chats whose user turned topics on.
    private_topics: Vec<i64>,
}

#[derive(Clone)]
pub struct FakeBotApi {
    pub url: String,
    pub bot_id: i64,
    state: Arc<Mutex<State>>,
}

impl FakeBotApi {
    pub fn start(token: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Mutex::new(State {
            token: token.to_string(),
            bot_id: 99,
            bot_username: "oscar_test_bot".into(),
            next_update: 1,
            next_message: 100,
            ..Default::default()
        }));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { break };
                let shared = shared.clone();
                std::thread::spawn(move || serve(stream, &shared));
            }
        });
        Self {
            url,
            bot_id: 99,
            state,
        }
    }

    pub fn username(&self) -> String {
        self.state.lock().unwrap().bot_username.clone()
    }

    /// Queue an update (its `update_id` is assigned) and return the id.
    pub fn push_update(&self, mut update: Value) -> i64 {
        let mut state = self.state.lock().unwrap();
        let id = state.next_update;
        state.next_update += 1;
        update["update_id"] = id.into();
        state.updates.push(update);
        id
    }

    /// A text message from user `from` in `chat` (`private` when the ids
    /// match, else a supergroup). Returns the message id.
    pub fn push_text(&self, chat: i64, from: i64, text: &str) -> i64 {
        self.push_message(chat, from, json!({ "text": text }))
    }

    /// A message with the given fields (`text`, `entities`, `voice`, …).
    pub fn push_message(&self, chat: i64, from: i64, fields: Value) -> i64 {
        let message_id = {
            let mut state = self.state.lock().unwrap();
            state.next_message += 1;
            state.next_message
        };
        let chat_type = if chat == from {
            "private"
        } else {
            "supergroup"
        };
        let mut message = json!({
            "message_id": message_id,
            "date": 1_700_000_000,
            "from": { "id": from, "is_bot": false, "first_name": format!("user{from}"),
                      "username": format!("user{from}") },
            "chat": { "id": chat, "type": chat_type },
        });
        if let (Some(m), Some(f)) = (message.as_object_mut(), fields.as_object()) {
            for (k, v) in f {
                m.insert(k.clone(), v.clone());
            }
        }
        self.push_update(json!({ "message": message }));
        message_id
    }

    /// A press on `button` (its callback data) under the bot's message.
    pub fn press(&self, from: i64, message: &Sent, data: &str) -> String {
        let id = format!("cb-{from}-{}", message.id);
        let chat_type = if message.chat > 0 {
            "private"
        } else {
            "supergroup"
        };
        let mut bot_message = json!({
            "message_id": message.id,
            "from": { "id": self.bot_id, "is_bot": true, "first_name": "Oscar" },
            "chat": { "id": message.chat, "type": chat_type },
            "text": crate_visible(&message.text),
        });
        if let Some(markup) = &message.markup {
            bot_message["reply_markup"] = markup.clone();
        }
        self.push_update(json!({ "callback_query": {
            "id": id,
            "from": { "id": from, "is_bot": false, "first_name": format!("user{from}") },
            "message": bot_message,
            "chat_instance": "ci",
            "data": data,
        }}));
        id
    }

    pub fn add_file(&self, file_id: &str, path: &str, bytes: &[u8]) {
        self.state
            .lock()
            .unwrap()
            .files
            .insert(file_id.into(), (path.into(), bytes.to_vec()));
    }

    pub fn flood(&self, times: usize) {
        self.state.lock().unwrap().flood = times;
    }

    pub fn bad_gateway(&self, times: usize) {
        self.state.lock().unwrap().bad_gateway = times;
    }

    pub fn refuse_html_containing(&self, marker: &str) {
        self.state.lock().unwrap().refuse_html = Some(marker.into());
    }

    pub fn sent(&self) -> Vec<Sent> {
        self.state.lock().unwrap().sent.clone()
    }

    /// Files the bot uploaded, in order.
    pub fn files_sent(&self) -> Vec<SentFile> {
        self.state.lock().unwrap().files_sent.clone()
    }

    pub fn refuse_photos(&self) {
        self.state.lock().unwrap().refuse_photos = true;
    }

    /// The user of the private chat `chat` turns topics on.
    pub fn enable_private_topics(&self, chat: i64) {
        self.state.lock().unwrap().private_topics.push(chat);
    }

    pub fn sent_to(&self, chat: i64) -> Vec<Sent> {
        self.sent().into_iter().filter(|s| s.chat == chat).collect()
    }

    /// Parameters of every call to `method`.
    pub fn calls(&self, method: &str) -> Vec<Value> {
        self.state
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
            .collect()
    }

    pub fn confirmed(&self) -> i64 {
        self.state.lock().unwrap().confirmed
    }

    /// Wait until a sent message matches, or panic with `what` and `log`.
    pub fn wait_sent(
        &self,
        what: &str,
        timeout: Duration,
        log: &dyn Fn() -> String,
        pred: impl Fn(&Sent) -> bool,
    ) -> Sent {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(s) = self.sent().into_iter().find(|s| pred(s)) {
                return s;
            }
            assert!(Instant::now() < deadline, "no {what}; log:\n{}", log());
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

/// HTML as a client shows it: tags dropped, entities decoded.
fn crate_visible(html: &str) -> String {
    let mut out = String::new();
    let mut in_tag = false;
    for c in html.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => in_tag = false,
            c if !in_tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

fn respond(stream: &mut TcpStream, status: u16, body: &[u8], kind: &str) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
}

fn ok(stream: &mut TcpStream, result: Value) {
    let body = json!({ "ok": true, "result": result }).to_string();
    respond(stream, 200, body.as_bytes(), "application/json");
}

fn fail(stream: &mut TcpStream, code: u16, description: &str, extra: Value) {
    let mut body = json!({ "ok": false, "error_code": code, "description": description });
    if let Some(e) = extra.as_object() {
        for (k, v) in e {
            body[k] = v.clone();
        }
    }
    respond(
        stream,
        code,
        body.to_string().as_bytes(),
        "application/json",
    );
}

/// Method, path, body and content type.
fn read_request(stream: &mut TcpStream) -> Option<(String, String, Vec<u8>, String)> {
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
            let len: usize = head
                .lines()
                .find_map(|l| {
                    let lower = l.to_ascii_lowercase();
                    lower
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().to_string())
                })
                .and_then(|v| v.parse().ok())
                .unwrap_or(0);
            while buf.len() < p + 4 + len {
                let n = stream.read(&mut tmp).ok()?;
                if n == 0 {
                    break;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            let kind = head
                .lines()
                .find_map(|l| {
                    let (name, value) = l.split_once(':')?;
                    name.trim()
                        .eq_ignore_ascii_case("content-type")
                        .then(|| value.trim().to_string())
                })
                .unwrap_or_default();
            let mut first = head.lines().next().unwrap_or("").split_whitespace();
            let method = first.next().unwrap_or("").to_string();
            let path = first.next().unwrap_or("").to_string();
            return Some((method, path, buf[p + 4..].to_vec(), kind));
        }
    }
}

/// One part of a `multipart/form-data` body.
struct Part {
    name: String,
    filename: Option<String>,
    kind: Option<String>,
    bytes: Vec<u8>,
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    (from..=haystack.len().saturating_sub(needle.len()))
        .find(|&i| haystack[i..].starts_with(needle))
}

/// The parts of a `multipart/form-data` body.
fn multipart(content_type: &str, body: &[u8]) -> Vec<Part> {
    let Some(boundary) = content_type.split("boundary=").nth(1) else {
        return Vec::new();
    };
    let delimiter = format!("--{}", boundary.trim_matches('"'));
    let delimiter = delimiter.as_bytes();
    let mut parts = Vec::new();
    let mut at = match find(body, delimiter, 0) {
        Some(i) => i + delimiter.len(),
        None => return parts,
    };
    while let Some(next) = find(body, delimiter, at) {
        let chunk = &body[at..next];
        let chunk = chunk.strip_prefix(b"\r\n").unwrap_or(chunk);
        let chunk = chunk.strip_suffix(b"\r\n").unwrap_or(chunk);
        if let Some(split) = find(chunk, b"\r\n\r\n", 0) {
            let head = String::from_utf8_lossy(&chunk[..split]).to_string();
            let mut part = Part {
                name: String::new(),
                filename: None,
                kind: None,
                bytes: chunk[split + 4..].to_vec(),
            };
            for line in head.lines() {
                let lower = line.to_ascii_lowercase();
                if lower.starts_with("content-type:") {
                    part.kind = Some(line[13..].trim().to_string());
                }
                if lower.starts_with("content-disposition:") {
                    for field in line.split(';').map(str::trim) {
                        if let Some(v) = field.strip_prefix("name=") {
                            part.name = v.trim_matches('"').to_string();
                        }
                        if let Some(v) = field.strip_prefix("filename=") {
                            part.filename = Some(v.trim_matches('"').to_string());
                        }
                    }
                }
            }
            parts.push(part);
        }
        at = next + delimiter.len();
    }
    parts
}

fn serve(mut stream: TcpStream, state: &Arc<Mutex<State>>) {
    let Some((method, path, body, kind)) = read_request(&mut stream) else {
        return;
    };
    let token = state.lock().unwrap().token.clone();
    if method == "GET"
        && let Some(rest) = path.strip_prefix("/file/bot")
    {
        let Some((given, file)) = rest.split_once('/') else {
            return respond(&mut stream, 404, b"", "text/plain");
        };
        if given != token {
            return respond(&mut stream, 401, b"", "text/plain");
        }
        let bytes = state
            .lock()
            .unwrap()
            .files
            .values()
            .find(|(p, _)| p == file)
            .map(|(_, b)| b.clone());
        return match bytes {
            Some(b) => respond(&mut stream, 200, &b, "application/octet-stream"),
            None => respond(&mut stream, 404, b"", "text/plain"),
        };
    }
    let Some(rest) = path.strip_prefix("/bot") else {
        return fail(&mut stream, 404, "Not Found", json!({}));
    };
    let Some((given, api_method)) = rest.split_once('/') else {
        return fail(&mut stream, 404, "Not Found", json!({}));
    };
    if given != token {
        return fail(&mut stream, 401, "Unauthorized", json!({}));
    }
    // A file upload: the text fields are the parameters.
    let parts = if kind.starts_with("multipart/form-data") {
        multipart(&kind, &body)
    } else {
        Vec::new()
    };
    let params: Value = if parts.is_empty() {
        serde_json::from_slice(&body).unwrap_or(json!({}))
    } else {
        let mut map = serde_json::Map::new();
        for part in parts.iter().filter(|p| p.filename.is_none()) {
            map.insert(
                part.name.clone(),
                String::from_utf8_lossy(&part.bytes).to_string().into(),
            );
        }
        Value::Object(map)
    };
    state
        .lock()
        .unwrap()
        .calls
        .push((api_method.to_string(), params.clone()));

    match api_method {
        // An album: every file is one message (method `sendMediaGroup`,
        // field `file<n>`), answered with the list of messages.
        "sendMediaGroup" => {
            let mut s = state.lock().unwrap();
            let chat = params["chat_id"]
                .as_str()
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            let media: Value =
                serde_json::from_str(params["media"].as_str().unwrap_or("[]")).unwrap_or_default();
            let count = media.as_array().map(Vec::len).unwrap_or(0);
            if !(2..=10).contains(&count) {
                drop(s);
                return fail(
                    &mut stream,
                    400,
                    "Bad Request: wrong number of media",
                    json!({}),
                );
            }
            let mut out = Vec::new();
            for file in parts.iter().filter(|p| p.filename.is_some()) {
                s.next_message += 1;
                let id = s.next_message;
                s.files_sent.push(SentFile {
                    method: api_method.to_string(),
                    chat,
                    field: file.name.clone(),
                    name: file.filename.clone().unwrap_or_default(),
                    mime: file.kind.clone().unwrap_or_default(),
                    bytes: file.bytes.clone(),
                    id,
                });
                out.push(json!({ "message_id": id, "chat": { "id": chat } }));
            }
            drop(s);
            ok(&mut stream, Value::Array(out));
        }
        "sendPhoto" | "sendVoice" | "sendAudio" | "sendDocument" | "sendAnimation"
        | "sendVideo" => {
            let mut s = state.lock().unwrap();
            if api_method == "sendPhoto" && s.refuse_photos {
                drop(s);
                return fail(
                    &mut stream,
                    400,
                    "Bad Request: PHOTO_INVALID_DIMENSIONS",
                    json!({}),
                );
            }
            let Some(file) = parts.iter().find(|p| p.filename.is_some()) else {
                drop(s);
                return fail(&mut stream, 400, "Bad Request: there is no file", json!({}));
            };
            s.next_message += 1;
            let id = s.next_message;
            let chat = params["chat_id"]
                .as_str()
                .and_then(|c| c.parse().ok())
                .unwrap_or(0);
            s.files_sent.push(SentFile {
                method: api_method.to_string(),
                chat,
                field: file.name.clone(),
                name: file.filename.clone().unwrap_or_default(),
                mime: file.kind.clone().unwrap_or_default(),
                bytes: file.bytes.clone(),
                id,
            });
            drop(s);
            ok(
                &mut stream,
                json!({ "message_id": id, "chat": { "id": chat } }),
            );
        }
        "getMe" => {
            let s = state.lock().unwrap();
            ok(
                &mut stream,
                json!({ "id": s.bot_id, "is_bot": true, "first_name": "Oscar",
                        "username": s.bot_username }),
            );
        }
        "getUpdates" => {
            let offset = params["offset"].as_i64();
            let wait = params["timeout"].as_u64().unwrap_or(0).min(2);
            let deadline = Instant::now() + Duration::from_secs(wait);
            loop {
                {
                    let mut s = state.lock().unwrap();
                    if let Some(offset) = offset {
                        s.updates
                            .retain(|u| u["update_id"].as_i64().unwrap_or(0) >= offset);
                        s.confirmed = s.confirmed.max(offset);
                    }
                    if !s.updates.is_empty() || Instant::now() >= deadline {
                        let updates = s.updates.clone();
                        drop(s);
                        return ok(&mut stream, Value::Array(updates));
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        // Renaming a topic.
        "editForumTopic" => ok(&mut stream, json!(true)),
        // Topics in groups (negative ids) and in private chats whose user
        // turned them on, numbered from 900.
        "createForumTopic" => {
            let chat = params["chat_id"].as_i64().unwrap_or(0);
            let private_ok = state.lock().unwrap().private_topics.contains(&chat);
            if (chat >= 0 && !private_ok) || params["name"].as_str().unwrap_or("").is_empty() {
                return fail(
                    &mut stream,
                    400,
                    "Bad Request: the chat is not a forum",
                    json!({}),
                );
            }
            let mut s = state.lock().unwrap();
            s.next_message += 1;
            let topic = 900 + s.next_message;
            drop(s);
            ok(
                &mut stream,
                json!({ "message_thread_id": topic, "name": params["name"] }),
            );
        }
        "sendMessage" => {
            let mut s = state.lock().unwrap();
            if s.bad_gateway > 0 {
                s.bad_gateway -= 1;
                drop(s);
                let page = "<html>\r\n<head><title>502 Bad Gateway</title></head>\r\n<body>\r\n\
                            <center><h1>502 Bad Gateway</h1></center>\r\n</body>\r\n</html>\r\n";
                return respond(&mut stream, 502, page.as_bytes(), "text/html");
            }
            if s.flood > 0 {
                s.flood -= 1;
                drop(s);
                return fail(
                    &mut stream,
                    429,
                    "Too Many Requests: retry after 1",
                    json!({ "parameters": { "retry_after": 1 } }),
                );
            }
            let text = params["text"].as_str().unwrap_or("").to_string();
            let html = params["parse_mode"] == "HTML";
            if html
                && let Some(marker) = &s.refuse_html
                && text.contains(marker.as_str())
            {
                drop(s);
                return fail(
                    &mut stream,
                    400,
                    "Bad Request: can't parse entities: unexpected end tag",
                    json!({}),
                );
            }
            if text.is_empty() {
                drop(s);
                return fail(
                    &mut stream,
                    400,
                    "Bad Request: message text is empty",
                    json!({}),
                );
            }
            s.next_message += 1;
            let id = s.next_message;
            let chat = params["chat_id"].as_i64().unwrap_or(0);
            s.sent.push(Sent {
                chat,
                thread: params["message_thread_id"].as_i64(),
                id,
                text: text.clone(),
                html,
                markup: params.get("reply_markup").cloned(),
                silent: params["disable_notification"] == true,
                edits: Vec::new(),
            });
            drop(s);
            ok(
                &mut stream,
                json!({ "message_id": id, "chat": { "id": chat }, "text": text }),
            );
        }
        "editMessageText" => {
            let mut s = state.lock().unwrap();
            let id = params["message_id"].as_i64().unwrap_or(0);
            let text = params["text"].as_str().unwrap_or("").to_string();
            let Some(sent) = s.sent.iter_mut().find(|m| m.id == id) else {
                drop(s);
                return fail(
                    &mut stream,
                    400,
                    "Bad Request: message to edit not found",
                    json!({}),
                );
            };
            if sent.text == text && params.get("reply_markup").is_none() == sent.markup.is_none() {
                drop(s);
                return fail(
                    &mut stream,
                    400,
                    "Bad Request: message is not modified",
                    json!({}),
                );
            }
            sent.text = text.clone();
            sent.html = params["parse_mode"] == "HTML";
            sent.markup = params.get("reply_markup").cloned();
            sent.edits.push(text);
            drop(s);
            ok(&mut stream, json!({ "message_id": id }));
        }
        "editMessageReplyMarkup" => {
            let mut s = state.lock().unwrap();
            let id = params["message_id"].as_i64().unwrap_or(0);
            if let Some(sent) = s.sent.iter_mut().find(|m| m.id == id) {
                let markup = params.get("reply_markup").cloned();
                let empty = markup
                    .as_ref()
                    .and_then(|m| m["inline_keyboard"].as_array())
                    .is_none_or(|rows| rows.is_empty());
                sent.markup = if empty { None } else { markup };
            }
            drop(s);
            ok(&mut stream, json!(true));
        }
        "getFile" => {
            let file_id = params["file_id"].as_str().unwrap_or("");
            let found = state.lock().unwrap().files.get(file_id).cloned();
            match found {
                Some((path, bytes)) => ok(
                    &mut stream,
                    json!({ "file_id": file_id, "file_size": bytes.len(), "file_path": path }),
                ),
                None => fail(&mut stream, 400, "Bad Request: invalid file_id", json!({})),
            }
        }
        "getWebhookInfo" => ok(&mut stream, json!({ "url": "", "pending_update_count": 0 })),
        "sendChatAction"
        | "answerCallbackQuery"
        | "setMyCommands"
        | "deleteWebhook"
        | "setWebhook" => ok(&mut stream, json!(true)),
        _ => fail(&mut stream, 404, "Not Found: method not found", json!({})),
    }
}

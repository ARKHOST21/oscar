//! Test support: a fake CDP browser (websocket + `GET /json/version` on one
//! port), a tiny recording HTTP server, and temporary workspaces.

#![allow(dead_code)]

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::tungstenite::Message;

pub const SCREENSHOT_BYTES: &[u8] = b"\x89PNG\r\n\x1a\nFAKE-IMAGE";

/// A temporary directory removed on drop (the test kit's; it retries while
/// a browser still writes there), by its canonical path.
pub struct TempDir(oscar_testkit::TempDir, PathBuf);

impl TempDir {
    pub fn new(tag: &str) -> Self {
        let dir = oscar_testkit::TempDir::new(&format!("browser-test-{tag}"));
        let path = dir.canonicalize().unwrap();
        TempDir(dir, path)
    }

    pub fn path(&self) -> &Path {
        &self.1
    }
}

/// A recorded CDP command.
#[derive(Debug, Clone)]
pub struct Call {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

#[derive(Default)]
struct BrowserState {
    calls: Vec<Call>,
    history: Vec<String>,
    index: usize,
    next_target: u32,
    /// What `Page.captureScreenshot` returns, when not the default bytes.
    screenshot: Option<Vec<u8>>,
}

pub struct FakeCdp {
    pub addr: SocketAddr,
    state: Arc<Mutex<BrowserState>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeCdp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeCdp {
    pub async fn start() -> FakeCdp {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(Mutex::new(BrowserState {
            history: vec!["about:blank".to_string()],
            next_target: 2,
            ..Default::default()
        }));
        let st = state.clone();
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = st.clone();
                tokio::spawn(async move {
                    handle_conn(stream, addr, st).await;
                });
            }
        });
        FakeCdp { addr, state, task }
    }

    pub fn http_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}/devtools/browser/fake", self.addr)
    }

    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    pub fn calls_of(&self, method: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.method == method)
            .collect()
    }

    pub fn methods(&self) -> Vec<String> {
        self.calls().into_iter().map(|c| c.method).collect()
    }

    /// Make `Page.captureScreenshot` return `bytes`.
    pub fn set_screenshot(&self, bytes: Vec<u8>) {
        self.state.lock().unwrap().screenshot = Some(bytes);
    }
}

/// Read until the end of the HTTP headers without consuming them, to decide
/// between a websocket upgrade and a plain HTTP request.
async fn peek_headers(stream: &TcpStream) -> String {
    let mut buf = vec![0u8; 8192];
    let mut last = 0;
    for _ in 0..400 {
        let n = stream.peek(&mut buf).await.unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        if text.contains("\r\n\r\n") || n == buf.len() {
            return text;
        }
        if n == last {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        last = n;
    }
    String::new()
}

async fn handle_conn(mut stream: TcpStream, addr: SocketAddr, state: Arc<Mutex<BrowserState>>) {
    let head = peek_headers(&stream).await;
    if !head.to_ascii_lowercase().contains("upgrade: websocket") {
        let (_, _, _) = read_request(&mut stream).await;
        let body = json!({
            "Browser": "FakeChrome/1.0",
            "Protocol-Version": "1.3",
            // Deliberately "localhost" without the port's real value, as some
            // browsers do; the client must keep the configured host and port.
            "webSocketDebuggerUrl": format!("ws://localhost:1/devtools/browser/fake?port={}", addr.port()),
        })
        .to_string();
        let _ = write_response(&mut stream, 200, &body).await;
        return;
    }
    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else {
        return;
    };
    let (mut sink, mut source) = ws.split();
    // An evaluation that opened a dialog: answered once the dialog is.
    let mut held: Option<(Value, Option<String>, String)> = None;
    while let Some(Ok(msg)) = source.next().await {
        let Message::Text(text) = msg else {
            if matches!(msg, Message::Close(_)) {
                break;
            }
            continue;
        };
        let Ok(req) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        let id = req["id"].clone();
        let method = req["method"].as_str().unwrap_or_default().to_string();
        let params = req.get("params").cloned().unwrap_or(json!({}));
        let session_id = req["sessionId"].as_str().map(str::to_string);
        // `alert('…')`, `confirm('…')`, `prompt('…', 'default')` open a dialog
        // like a real page: the evaluation hangs until the dialog is handled.
        if method == "Runtime.evaluate"
            && let Some((kind, message, default)) =
                dialog_in(params["expression"].as_str().unwrap_or_default())
        {
            state.lock().unwrap().calls.push(Call {
                method: method.clone(),
                params: params.clone(),
                session_id: session_id.clone(),
            });
            let mut ev = json!({"method": "Page.javascriptDialogOpening", "params": {
                "url": "http://93.184.215.14/start", "message": message, "type": kind,
                "hasBrowserHandler": false, "defaultPrompt": default
            }});
            if let Some(sid) = &session_id {
                ev["sessionId"] = json!(sid);
            }
            let _ = sink.send(Message::text(ev.to_string())).await;
            held = Some((id, session_id, kind));
            continue;
        }
        if method == "Page.handleJavaScriptDialog" {
            state.lock().unwrap().calls.push(Call {
                method: method.clone(),
                params: params.clone(),
                session_id: session_id.clone(),
            });
            let mut out = match &held {
                Some(_) => json!({"id": id, "result": {}}),
                None => {
                    json!({"id": id, "error": {"code": -32602, "message": "No dialog is showing"}})
                }
            };
            if let Some(sid) = &session_id {
                out["sessionId"] = json!(sid);
            }
            let _ = sink.send(Message::text(out.to_string())).await;
            if let Some((eval_id, eval_sid, kind)) = held.take() {
                let accept = params["accept"].as_bool().unwrap_or(false);
                let input = params["promptText"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                let mut closed = json!({"method": "Page.javascriptDialogClosed",
                    "params": {"result": accept, "userInput": input}});
                if let Some(sid) = &eval_sid {
                    closed["sessionId"] = json!(sid);
                }
                let _ = sink.send(Message::text(closed.to_string())).await;
                let value = match kind.as_str() {
                    "confirm" => json!({"result": {"type": "boolean", "value": accept}}),
                    "prompt" if accept => json!({"result": {"type": "string", "value": input}}),
                    "prompt" => {
                        json!({"result": {"type": "object", "subtype": "null", "value": null}})
                    }
                    _ => json!({"result": {"type": "undefined"}}),
                };
                let mut reply = json!({"id": eval_id, "result": value});
                if let Some(sid) = &eval_sid {
                    reply["sessionId"] = json!(sid);
                }
                let _ = sink.send(Message::text(reply.to_string())).await;
            }
            continue;
        }
        let (reply, events, close) = respond(&state, &method, &params, session_id.as_deref());
        state.lock().unwrap().calls.push(Call {
            method: method.clone(),
            params,
            session_id: session_id.clone(),
        });
        let mut out = match reply {
            Ok(result) => json!({"id": id, "result": result}),
            Err((code, message)) => json!({"id": id, "error": {"code": code, "message": message}}),
        };
        if let Some(sid) = &session_id {
            out["sessionId"] = json!(sid);
        }
        if sink.send(Message::text(out.to_string())).await.is_err() {
            break;
        }
        for (event, params) in events {
            let mut ev = json!({"method": event, "params": params});
            if let Some(sid) = &session_id {
                ev["sessionId"] = json!(sid);
            }
            let _ = sink.send(Message::text(ev.to_string())).await;
        }
        if close {
            let _ = sink.close().await;
            break;
        }
    }
}

/// `kind('message'[, 'default'])` at the start of an expression: the dialog
/// it opens.
fn dialog_in(expr: &str) -> Option<(String, String, String)> {
    let expr = expr.trim();
    let kind = ["alert", "confirm", "prompt"]
        .into_iter()
        .find(|k| expr.starts_with(&format!("{k}(")))?;
    let quoted: Vec<&str> = expr.split('\'').skip(1).step_by(2).collect();
    Some((
        kind.to_string(),
        quoted.first().copied().unwrap_or_default().to_string(),
        quoted.get(1).copied().unwrap_or_default().to_string(),
    ))
}

type Reply = Result<Value, (i64, String)>;

fn respond(
    state: &Arc<Mutex<BrowserState>>,
    method: &str,
    params: &Value,
    _session: Option<&str>,
) -> (Reply, Vec<(&'static str, Value)>, bool) {
    let mut st = state.lock().unwrap();
    let current = st.history[st.index].clone();
    let ok = |v: Value| (Ok(v), vec![], false);
    match method {
        "Target.setDiscoverTargets" | "Page.enable" | "Target.detachFromTarget" => ok(json!({})),
        "Target.getTargets" => ok(json!({"targetInfos": [
            {"targetId": "T1", "type": "page", "title": "", "url": "about:blank", "attached": false}
        ]})),
        "Target.createTarget" => {
            let id = format!("T{}", st.next_target);
            st.next_target += 1;
            ok(json!({"targetId": id}))
        }
        "Target.attachToTarget" => ok(json!({
            "sessionId": format!("S-{}", params["targetId"].as_str().unwrap_or("?"))
        })),
        "Target.closeTarget" => ok(json!({"success": true})),
        "Page.getFrameTree" => {
            ok(json!({"frameTree": {"frame": {"id": "F1", "loaderId": "L0", "url": current}}}))
        }
        "Page.navigate" => {
            let url = params["url"].as_str().unwrap_or_default().to_string();
            let keep = st.index + 1;
            st.history.truncate(keep);
            st.history.push(url.clone());
            st.index = st.history.len() - 1;
            (
                Ok(json!({"frameId": "F1", "loaderId": format!("L{}", st.index)})),
                vec![
                    (
                        "Page.frameNavigated",
                        json!({"frame": {"id": "F1", "url": url}, "type": "Navigation"}),
                    ),
                    ("Page.loadEventFired", json!({"timestamp": 1.0})),
                ],
                false,
            )
        }
        "Page.getNavigationHistory" => {
            let entries: Vec<Value> = st
                .history
                .iter()
                .enumerate()
                .map(|(i, u)| json!({"id": i, "url": u, "title": "Fake Page"}))
                .collect();
            ok(json!({"currentIndex": st.index, "entries": entries}))
        }
        "Page.navigateToHistoryEntry" => {
            st.index = params["entryId"].as_u64().unwrap_or(0) as usize;
            (
                Ok(json!({})),
                vec![("Page.loadEventFired", json!({"timestamp": 2.0}))],
                false,
            )
        }
        "Runtime.evaluate" => {
            let expr = params["expression"].as_str().unwrap_or_default();
            ok(evaluate(expr, &current))
        }
        "Input.dispatchMouseEvent" | "Input.insertText" | "Input.dispatchKeyEvent" => ok(json!({})),
        "Page.captureScreenshot" => ok(json!({
            "data": base64::engine::general_purpose::STANDARD
                .encode(st.screenshot.as_deref().unwrap_or(SCREENSHOT_BYTES))
        })),
        "Page.getLayoutMetrics" => ok(json!({
            "cssContentSize": {"x": 0, "y": 0, "width": 1280, "height": 3000}
        })),
        "Browser.getVersion" => ok(json!({"product": "FakeChrome/1.0"})),
        "Browser.close" => (Ok(json!({})), vec![], true),
        other => (
            Err((-32601, format!("'{other}' wasn't found"))),
            vec![],
            false,
        ),
    }
}

fn by_value(v: Value) -> Value {
    json!({"result": {"type": if v.is_object() { "object" } else { "string" }, "value": v}})
}

fn evaluate(expr: &str, current: &str) -> Value {
    if expr.starts_with("/*oscar:state*/") {
        return by_value(json!({"url": current, "title": "Fake Page", "readyState": "complete"}));
    }
    if expr.starts_with("/*oscar:snapshot*/") {
        return by_value(json!({
            "url": current, "title": "Fake Page", "text": "Welcome to the fake page",
            "total": 3,
            "items": [
                {"ref": 1, "role": "textbox", "name": "Search", "tag": "input"},
                {"ref": 2, "role": "button", "name": "Go", "tag": "button"},
                {"ref": 3, "role": "link", "name": "About", "tag": "a", "href": "https://example.com/about"}
            ],
            "scroll": {"y": 0, "height": 900, "viewport": 900}
        }));
    }
    if expr.starts_with("/*oscar:locate*/") {
        if expr.contains("\"ref\":99") {
            return by_value(json!({"found": false}));
        }
        return by_value(
            json!({"found": true, "x": 120.5, "y": 64.0, "w": 80, "h": 24, "desc": "button \"Go\""}),
        );
    }
    if expr.starts_with("/*oscar:fill*/") {
        return by_value(json!({"found": true, "kind": "text", "desc": "textbox \"Search\""}));
    }
    if expr.starts_with("/*oscar:filled*/") {
        return by_value(json!({"value": "hello world"}));
    }
    if expr.starts_with("/*oscar:text*/") {
        return by_value(json!({"found": true, "text": "Welcome to the fake page", "length": 24}));
    }
    if expr.starts_with("/*oscar:scroll*/") {
        return by_value(
            json!({"moved": 800, "y": 800, "height": 3000, "viewport": 900, "inner": null}),
        );
    }
    if expr.starts_with("/*oscar:point*/") {
        return by_value(json!({"found": true, "desc": "div <div>"}));
    }
    if expr.trim() == "1 + 1" {
        return json!({"result": {"type": "number", "value": 2, "description": "2"}});
    }
    if expr.contains("throw") {
        return json!({
            "result": {"type": "object", "subtype": "error", "description": "Error: boom"},
            "exceptionDetails": {
                "exceptionId": 1, "text": "Uncaught", "lineNumber": 0, "columnNumber": 6,
                "exception": {"type": "object", "subtype": "error", "className": "Error",
                              "description": "Error: boom\n    at <anonymous>:1:7"}
            }
        });
    }
    json!({"result": {"type": "string", "value": "ok"}})
}

/// A recorded HTTP request.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

/// Read one HTTP/1.1 request: (request line, headers, body).
pub async fn read_request(stream: &mut TcpStream) -> (String, Vec<(String, String)>, String) {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            return (String::new(), vec![], String::new());
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_string();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect();
    let len = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buf[header_end..].to_vec();
    while body.len() < len {
        let n = stream.read(&mut chunk).await.unwrap_or(0);
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    (
        request_line,
        headers,
        String::from_utf8_lossy(&body).to_string(),
    )
}

pub async fn write_response(
    stream: &mut TcpStream,
    status: u16,
    body: &str,
) -> std::io::Result<()> {
    write_typed(stream, status, "application/json", body).await
}

pub async fn write_typed(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &str,
) -> std::io::Result<()> {
    let reason = match status {
        200 => "OK",
        201 => "Created",
        402 => "Payment Required",
        404 => "Not Found",
        _ => "Status",
    };
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

/// An HTTP server that records requests and answers through `handler`.
pub struct FakeHttp {
    pub addr: SocketAddr,
    pub requests: Arc<Mutex<Vec<Request>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeHttp {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FakeHttp {
    pub async fn start<F>(handler: F) -> FakeHttp
    where
        F: Fn(&Request, &[Request]) -> (u16, String) + Send + Sync + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let requests: Arc<Mutex<Vec<Request>>> = Arc::default();
        let handler = Arc::new(handler);
        let reqs = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let reqs = reqs.clone();
                let handler = handler.clone();
                tokio::spawn(async move {
                    let (line, headers, body) = read_request(&mut stream).await;
                    let mut parts = line.split_whitespace();
                    let req = Request {
                        method: parts.next().unwrap_or_default().to_string(),
                        path: parts.next().unwrap_or_default().to_string(),
                        headers,
                        body,
                    };
                    let earlier = reqs.lock().unwrap().clone();
                    let (status, body) = handler(&req, &earlier);
                    reqs.lock().unwrap().push(req);
                    let _ = write_response(&mut stream, status, &body).await;
                });
            }
        });
        FakeHttp {
            addr,
            requests,
            task,
        }
    }

    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

//! The dashboard's HTTP side against a fake backend: sign-in, the cookie
//! and the bearer, CSRF (token and Origin), the Host check, the security
//! headers on every response, body limits, redaction on the way out, every
//! endpoint's routing, and a streamed chat turn with an approval and a
//! question answered over HTTP. Ephemeral ports only.

use async_trait::async_trait;
use futures_util::StreamExt;
use oscar_dashboard::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "test-token-0123456789abcdef";
/// Looks like a provider key: redaction must catch it on the way out.
const LEAK: &str = "sk-proj-abcdefghijklmnopqrstuvwxyz0123456789";

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
}

impl Fake {
    fn note(&self, what: String) -> ApiResult {
        self.calls.lock().unwrap().push(what.clone());
        Ok(json!({"called": what}))
    }
}

#[async_trait]
impl Backend for Fake {
    fn status(&self) -> ApiResult {
        Ok(json!({"version": "test", "leak": LEAK, "nested": {"list": [LEAK]}}))
    }
    fn sessions(&self, limit: usize, archived: bool) -> ApiResult {
        if archived {
            self.note(format!("sessions {limit} archived"))
        } else {
            self.note(format!("sessions {limit}"))
        }
    }
    fn session_action(&self, id: &str, action: &str) -> ApiResult {
        self.note(format!("session {id} {action}"))
    }
    fn search_sessions(&self, query: &str, limit: usize) -> ApiResult {
        self.note(format!("search {query} {limit}"))
    }
    fn transcript(&self, id: &str) -> ApiResult {
        self.note(format!("transcript {id}"))
    }
    fn export(&self, id: &str, format: &str) -> Result<Download, ApiError> {
        Ok(Download {
            filename: format!("s-{id}.{format}\"; evil"),
            mime: "text/markdown".into(),
            body: format!("# {id}\n{LEAK}\n"),
        })
    }
    fn jobs(&self) -> ApiResult {
        self.note("jobs".into())
    }
    fn create_job(&self, spec: &Value) -> ApiResult {
        self.note(format!("create_job {}", spec["schedule"]))
    }
    fn job_action(&self, id: &str, action: &str) -> ApiResult {
        self.note(format!("job {id} {action}"))
    }
    fn board(&self, board: Option<&str>) -> ApiResult {
        self.note(format!("board {board:?}"))
    }
    fn move_card(&self, id: i64, column: &str) -> ApiResult {
        self.note(format!("move {id} {column}"))
    }
    fn skills(&self) -> ApiResult {
        self.note("skills".into())
    }
    fn skill(&self, name: &str) -> ApiResult {
        self.note(format!("skill {name}"))
    }
    fn proposals(&self) -> ApiResult {
        self.note("proposals".into())
    }
    fn proposal(&self, id: &str) -> ApiResult {
        self.note(format!("proposal {id}"))
    }
    fn decide_proposal(&self, id: &str, accept: bool) -> ApiResult {
        self.note(format!("decide {id} {accept}"))
    }
    fn memory(&self) -> ApiResult {
        self.note("memory".into())
    }
    fn edit_memory(&self, scope: &str, edit: &Value) -> ApiResult {
        self.note(format!("memory {scope} {}", edit["action"]))
    }
    fn config(&self) -> ApiResult {
        self.note("config".into())
    }
    fn set_config(&self, key: &str, value: &str) -> ApiResult {
        self.note(format!("set {key}={value}"))
    }
    fn unset_config(&self, key: &str) -> ApiResult {
        self.note(format!("unset {key}"))
    }
    fn set_secret(&self, name: &str, _value: &str) -> ApiResult {
        self.note(format!("secret {name}"))
    }
    fn logs(&self, source: &str, lines: usize) -> ApiResult {
        self.note(format!("logs {source} {lines}"))
    }
    async fn chat(&self, turn: ChatTurn, asker: Asker) -> Result<ChatReply, String> {
        let session = turn.session.unwrap_or_else(|| "dash-new".into());
        asker.send(ChatEvent::Session {
            id: session.clone(),
        });
        asker.send(ChatEvent::Delta {
            text: format!("you said {} and {LEAK}", turn.text),
        });
        let choice = asker
            .approve(ApprovalRequest {
                tool: "bash".into(),
                reason: "changes files".into(),
                detail: "mkdir x".into(),
                dangerous: false,
                scope: Some("mkdir".into()),
            })
            .await;
        let answers = asker
            .clarify(vec![ClarifyQuestion {
                question: "Which?".into(),
                choices: vec!["a".into(), "b".into()],
                multi_select: false,
            }])
            .await;
        Ok(ChatReply {
            session,
            text: format!("choice {choice:?}, answers {answers:?}"),
            usage: json!({"prompt_tokens": 1, "completion_tokens": 2}),
        })
    }
}

struct Server {
    base: String,
    host: String,
    fake: Arc<Fake>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

async fn start() -> Server {
    // Registered like the CLI registers the home's secrets.
    oscar_core::register_secret(LEAK);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake = Arc::new(Fake::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let backend: Arc<dyn Backend> = fake.clone();
    tokio::spawn(async move {
        serve(listener, backend, Options::new(TOKEN), async {
            let _ = stopped.await;
        })
        .await
        .unwrap();
    });
    Server {
        base: format!("http://{addr}"),
        host: addr.to_string(),
        fake,
        _stop: stop,
    }
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// Sign in with the form; (cookie header value, csrf token).
async fn sign_in(s: &Server) -> (String, String) {
    let r = client()
        .post(format!("{}/login", s.base))
        .header("origin", &s.base)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(format!("token={TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    assert_eq!(r.headers()["location"], "/");
    let set = r.headers()["set-cookie"].to_str().unwrap().to_string();
    assert!(
        set.contains("HttpOnly") && set.contains("SameSite=Strict"),
        "{set}"
    );
    assert!(!set.contains(TOKEN), "the cookie is not the token");
    let cookie = set.split(';').next().unwrap().to_string();
    let session: Value = client()
        .get(format!("{}/api/session", s.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    (cookie, session["csrf"].as_str().unwrap().to_string())
}

fn assert_secure(r: &reqwest::Response) {
    let h = r.headers();
    let csp = h["content-security-policy"].to_str().unwrap();
    for part in [
        "default-src 'none'",
        "script-src 'self'",
        "frame-ancestors 'none'",
        "form-action 'self'",
    ] {
        assert!(csp.contains(part), "{csp}");
    }
    assert!(
        !csp.contains("unsafe-inline") && !csp.contains("unsafe-eval"),
        "{csp}"
    );
    assert_eq!(h["x-content-type-options"], "nosniff");
    assert_eq!(h["x-frame-options"], "DENY");
    assert!(h.contains_key("referrer-policy"));
}

#[tokio::test]
async fn everything_but_the_login_page_needs_the_token() {
    let s = start().await;
    let c = client();
    let page = c.get(format!("{}/login", s.base)).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert_secure(&page);
    let html = page.text().await.unwrap();
    assert!(!html.contains("<script>") && html.contains("/assets/login.js"));
    for public in ["/assets/login.js", "/assets/app.css", "/assets/favicon.svg"] {
        let r = c.get(format!("{}{public}", s.base)).send().await.unwrap();
        assert_eq!(r.status(), 200, "{public}");
        assert_secure(&r);
    }
    let root = c.get(format!("{}/", s.base)).send().await.unwrap();
    assert_eq!(root.status(), 303);
    assert_eq!(root.headers()["location"], "/login");
    assert_secure(&root);
    for path in [
        "/api/status",
        "/api/session",
        "/assets/app.js",
        "/api/config",
    ] {
        let r = c.get(format!("{}{path}", s.base)).send().await.unwrap();
        assert!(
            r.status() == 401 || r.status() == 303,
            "{path}: {}",
            r.status()
        );
        assert_secure(&r);
    }
    let wrong = c
        .get(format!("{}/api/status", s.base))
        .bearer_auth("not-the-token")
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), 401);
    let bearer = c
        .get(format!("{}/api/status", s.base))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(bearer.status(), 200);
    assert_secure(&bearer);
    // Wrong token in the form: back to the form, no cookie.
    let r = c
        .post(format!("{}/login", s.base))
        .header("origin", &s.base)
        .body("token=wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["location"], "/login?failed=token");
    assert!(!r.headers().contains_key("set-cookie"));
    // A login form posted from another site is refused.
    let r = c
        .post(format!("{}/login", s.base))
        .header("origin", "http://evil.example")
        .body(format!("token={TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.headers()["location"], "/login?failed=origin");

    let (cookie, csrf) = sign_in(&s).await;
    assert_eq!(csrf.len(), 64);
    let index = c
        .get(format!("{}/", s.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(index.status(), 200);
    assert_secure(&index);
    assert!(!index.text().await.unwrap().contains(TOKEN));
    // Signing out ends the cookie.
    let out = c
        .post(format!("{}/logout", s.base))
        .header("cookie", &cookie)
        .header("origin", &s.base)
        .header("x-csrf-token", &csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(out.status(), 200);
    let after = c
        .get(format!("{}/api/status", s.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(after.status(), 401);
}

#[tokio::test]
async fn state_changes_need_the_csrf_token_and_this_origin() {
    let s = start().await;
    let (cookie, csrf) = sign_in(&s).await;
    let c = client();
    let post = |origin: Option<&str>, token: Option<&str>| {
        let mut r = c
            .post(format!("{}/api/config", s.base))
            .header("cookie", &cookie)
            .json(&json!({"key": "theme", "value": "gruvbox"}));
        if let Some(o) = origin {
            r = r.header("origin", o);
        }
        if let Some(t) = token {
            r = r.header("x-csrf-token", t);
        }
        r.send()
    };
    assert_eq!(post(Some(&s.base), None).await.unwrap().status(), 403);
    assert_eq!(
        post(Some(&s.base), Some("0".repeat(64).as_str()))
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        post(Some("http://evil.example"), Some(&csrf))
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(
        post(None, Some(&csrf)).await.unwrap().status(),
        403,
        "no Origin, no Referer"
    );
    let ok = post(Some(&s.base), Some(&csrf)).await.unwrap();
    assert_eq!(ok.status(), 200);
    assert_secure(&ok);
    // A Referer from this origin stands in for Origin.
    let r = c
        .post(format!("{}/api/config/unset", s.base))
        .header("cookie", &cookie)
        .header("referer", format!("{}/#config", s.base))
        .header("x-csrf-token", &csrf)
        .json(&json!({"key": "theme"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    // A bearer is not an ambient credential: no CSRF token needed.
    let r = c
        .post(format!("{}/api/config/unset", s.base))
        .bearer_auth(TOKEN)
        .json(&json!({"key": "theme"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    // GET changes nothing: state-changing routes are POST only.
    let r = c
        .get(format!("{}/api/jobs/j1/remove", s.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let calls = s.fake.calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec!["set theme=gruvbox", "unset theme", "unset theme"],
        "refused requests never reached the backend"
    );
}

#[tokio::test]
async fn foreign_host_names_and_large_bodies_are_refused() {
    let s = start().await;
    let c = client();
    let r = c
        .get(format!("{}/login", s.base))
        .header("host", "rebound.example:8650")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 421);
    assert_secure(&r);
    let r = c
        .get(format!("{}/api/status", s.base))
        .header("host", "rebound.example")
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 421, "even with the token");
    let localhost = format!("localhost:{}", s.host.rsplit(':').next().unwrap());
    let r = c
        .get(format!("{}/login", s.base))
        .header("host", localhost)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);

    let big = "x".repeat(MAX_BODY + 10);
    let r = c
        .post(format!("{}/api/config", s.base))
        .bearer_auth(TOKEN)
        .header("content-type", "application/json")
        .body(format!("{{\"key\":\"k\",\"value\":\"{big}\"}}"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 413);
    let r = c
        .post(format!("{}/api/config", s.base))
        .bearer_auth(TOKEN)
        .header("content-type", "text/plain")
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 415);
}

#[tokio::test]
async fn secrets_are_redacted_on_the_way_out() {
    let s = start().await;
    let c = client();
    let r = c
        .get(format!("{}/api/status", s.base))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    let body = r.text().await.unwrap();
    assert!(
        !body.contains("abcdefghijklmnopqrstuvwxyz0123456789"),
        "{body}"
    );
    let r = c
        .get(format!("{}/api/sessions/s-1/export?format=md", s.base))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    let disposition = r.headers()["content-disposition"]
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(
        disposition, "attachment; filename=\"s-s-1.mdevil\"",
        "a quote cannot escape"
    );
    let body = r.text().await.unwrap();
    assert!(body.starts_with("# s-1") && !body.contains("abcdefghijklmnopqrstuvwxyz0123456789"));
}

#[tokio::test]
async fn every_endpoint_reaches_its_backend_method() {
    let s = start().await;
    let c = client();
    let gets = [
        ("/api/sessions?limit=7", "sessions 7"),
        ("/api/sessions?limit=7&archived=1", "sessions 7 archived"),
        (
            "/api/sessions/search?q=hello%20world&limit=3",
            "search hello world 3",
        ),
        ("/api/sessions/s-1", "transcript s-1"),
        ("/api/jobs", "jobs"),
        ("/api/kanban?board=main", "board Some(\"main\")"),
        ("/api/skills", "skills"),
        ("/api/skills/pdf", "skill pdf"),
        ("/api/proposals", "proposals"),
        ("/api/proposals/p1", "proposal p1"),
        ("/api/memory", "memory"),
        ("/api/config", "config"),
        ("/api/logs?source=audit&lines=5", "logs audit 5"),
    ];
    for (path, expected) in gets {
        let r = c
            .get(format!("{}{path}", s.base))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{path}");
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["called"], expected, "{path}");
    }
    let posts = [
        (
            "/api/jobs",
            json!({"schedule": "every 2h", "prompt": "x"}),
            "create_job \"every 2h\"",
        ),
        ("/api/jobs/j1/pause", json!({}), "job j1 pause"),
        ("/api/jobs/j1/remove", json!({}), "job j1 remove"),
        (
            "/api/sessions/s-1/archive",
            json!({}),
            "session s-1 archive",
        ),
        ("/api/sessions/s-1/unpin", json!({}), "session s-1 unpin"),
        (
            "/api/kanban/cards/4/move",
            json!({"column": "done"}),
            "move 4 done",
        ),
        ("/api/proposals/p1/accept", json!({}), "decide p1 true"),
        ("/api/proposals/p1/reject", json!({}), "decide p1 false"),
        (
            "/api/memory/user",
            json!({"action": "add", "text": "x"}),
            "memory user \"add\"",
        ),
        (
            "/api/config",
            json!({"key": "theme", "value": "oscar"}),
            "set theme=oscar",
        ),
        ("/api/config/unset", json!({"key": "theme"}), "unset theme"),
        (
            "/api/config/secret",
            json!({"name": "X_API_KEY", "value": "v"}),
            "secret X_API_KEY",
        ),
    ];
    for (path, body, expected) in posts {
        let r = c
            .post(format!("{}{path}", s.base))
            .bearer_auth(TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 200, "{path}");
        let v: Value = r.json().await.unwrap();
        assert_eq!(v["called"], expected, "{path}");
    }
    for (path, status) in [
        ("/api/sessions/search?q=", 400),
        ("/api/nothing", 404),
        ("/api/sessions/bad%20id", 404),
    ] {
        let r = c
            .get(format!("{}{path}", s.base))
            .bearer_auth(TOKEN)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), status, "{path}");
    }
    let r = c
        .post(format!("{}/api/kanban/cards/x/move", s.base))
        .bearer_auth(TOKEN)
        .json(&json!({"column": "done"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn a_chat_turn_streams_and_waits_for_answers_given_over_http() {
    let s = start().await;
    let (cookie, csrf) = sign_in(&s).await;
    let c = client();
    let r = c
        .post(format!("{}/api/chat", s.base))
        .header("cookie", &cookie)
        .header("origin", &s.base)
        .header("x-csrf-token", &csrf)
        .json(&json!({"text": "hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["content-type"], "text/event-stream");
    assert_secure(&r);
    let mut stream = r.bytes_stream();
    let mut buf = String::new();
    let mut events: Vec<(String, Value)> = Vec::new();
    while let Some(chunk) = stream.next().await {
        buf.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
        while let Some(end) = buf.find("\n\n") {
            let frame = buf[..end].to_string();
            buf.drain(..end + 2);
            let name = frame
                .lines()
                .find_map(|l| l.strip_prefix("event: "))
                .unwrap_or("");
            let Some(data) = frame.lines().find_map(|l| l.strip_prefix("data: ")) else {
                continue;
            };
            let data: Value = serde_json::from_str(data).unwrap();
            let answer = |body: Value| {
                c.post(format!("{}/api/chat/answer", s.base))
                    .header("cookie", &cookie)
                    .header("origin", &s.base)
                    .header("x-csrf-token", &csrf)
                    .json(&body)
                    .send()
            };
            match name {
                "approval" => {
                    let id = data["id"].as_str().unwrap();
                    assert_eq!(data["scope"], "mkdir");
                    let bad = answer(json!({"id": id, "choice": "maybe"})).await.unwrap();
                    assert_eq!(bad.status(), 400);
                    let ok = answer(json!({"id": id, "choice": "session"}))
                        .await
                        .unwrap();
                    assert_eq!(ok.status(), 200);
                    let again = answer(json!({"id": id, "choice": "once"})).await.unwrap();
                    assert_eq!(again.status(), 410, "answered already");
                }
                "clarify" => {
                    let id = data["id"].as_str().unwrap();
                    let ok = answer(json!({"id": id, "answers": ["b"]})).await.unwrap();
                    assert_eq!(ok.status(), 200);
                }
                _ => {}
            }
            events.push((name.to_string(), data));
        }
    }
    let names: Vec<&str> = events.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        names,
        [
            "session", "delta", "approval", "resolved", "clarify", "resolved", "done"
        ],
        "{events:?}"
    );
    let delta = events[1].1["text"].as_str().unwrap();
    assert!(
        delta.starts_with("you said hello") && !delta.contains("abcdefghijklmnop"),
        "{delta}"
    );
    let done = &events.last().unwrap().1;
    assert_eq!(done["session"], "dash-new");
    assert_eq!(done["text"], "choice Session, answers Some([Some(\"b\")])");

    // Without the CSRF token a turn cannot start.
    let r = c
        .post(format!("{}/api/chat", s.base))
        .header("cookie", &cookie)
        .header("origin", &s.base)
        .json(&json!({"text": "hello"}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 403);
    let r = c
        .post(format!("{}/api/chat", s.base))
        .bearer_auth(TOKEN)
        .json(&json!({"text": ""}))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

#[tokio::test]
async fn sign_ins_lock_after_repeated_wrong_tokens() {
    let s = start().await;
    let c = client();
    for _ in 0..10 {
        let r = c
            .post(format!("{}/login", s.base))
            .body("token=wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(r.headers()["location"], "/login?failed=token");
    }
    let r = c
        .post(format!("{}/login", s.base))
        .body(format!("token={TOKEN}"))
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.headers()["location"],
        "/login?failed=wait",
        "even the right one, for now"
    );
}

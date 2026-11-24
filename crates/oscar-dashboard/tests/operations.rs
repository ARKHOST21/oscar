//! The operations pages' HTTP side against a fake backend: every new
//! endpoint reaches its method (and only with the session's CSRF token and
//! this origin), sign-in with a user name and password (and the lockout it
//! shares with tokens), the read-only view, and sandboxed plugin pages.
//! Ephemeral ports only.

use async_trait::async_trait;
use oscar_dashboard::*;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const TOKEN: &str = "ops-test-token-0123456789abcdef";
const PASSWORD: &str = "a long dashboard password";

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    read_only: AtomicBool,
}

impl Fake {
    fn note(&self, what: String) -> ApiResult {
        self.calls.lock().unwrap().push(what.clone());
        Ok(json!({"called": what}))
    }
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl Backend for Fake {
    fn analytics(&self, days: u32) -> ApiResult {
        self.note(format!("analytics {days}"))
    }
    fn update_job(&self, id: &str, spec: &Value) -> ApiResult {
        self.note(format!("update_job {id} {}", spec["schedule"]))
    }
    fn job_action(&self, id: &str, action: &str) -> ApiResult {
        self.note(format!("job {id} {action}"))
    }
    fn job_runs(&self, id: &str, limit: usize) -> ApiResult {
        self.note(format!("runs {id} {limit}"))
    }
    fn toggle_skill(&self, name: &str, enabled: bool) -> ApiResult {
        self.note(format!("skill {name} {enabled}"))
    }
    async fn hub_search(&self, query: &str) -> ApiResult {
        self.note(format!("hub_search {query}"))
    }
    async fn hub_preview(&self, source: &str) -> ApiResult {
        self.note(format!("preview {source}"))
    }
    async fn hub_install(&self, source: &str, confirm: &str, force: bool) -> ApiResult {
        self.note(format!("install {source} {confirm} {force}"))
    }
    fn curator(&self) -> ApiResult {
        self.note("curator".into())
    }
    fn mcp(&self) -> ApiResult {
        self.note("mcp".into())
    }
    fn mcp_add(&self, spec: &Value) -> ApiResult {
        self.note(format!("mcp_add {}", spec["name"]))
    }
    fn mcp_action(&self, name: &str, action: &str) -> ApiResult {
        self.note(format!("mcp {name} {action}"))
    }
    async fn mcp_refresh(&self, name: &str) -> ApiResult {
        self.note(format!("mcp_refresh {name}"))
    }
    async fn mcp_login(&self, name: &str) -> ApiResult {
        self.note(format!("mcp_login {name}"))
    }
    fn mcp_login_paste(&self, name: &str, url: &str) -> ApiResult {
        self.note(format!("paste {name} {url}"))
    }
    fn channels(&self) -> ApiResult {
        self.note("channels".into())
    }
    fn set_channel(&self, platform: &str, key: &str, value: &str) -> ApiResult {
        self.note(format!("channel {platform} {key}={value}"))
    }
    fn set_channel_secret(&self, platform: &str, name: &str, _value: &str) -> ApiResult {
        self.note(format!("channel_secret {platform} {name}"))
    }
    fn pairing_action(&self, code: &str, approve: bool, platform: Option<&str>) -> ApiResult {
        self.note(format!("pairing {code} {approve} {platform:?}"))
    }
    fn gateway(&self) -> ApiResult {
        self.note("gateway".into())
    }
    fn gateway_control(&self, verb: &str) -> ApiResult {
        self.note(format!("gateway {verb}"))
    }
    fn hooks(&self) -> ApiResult {
        self.note("hooks".into())
    }
    async fn test_hook(&self, event: &str, tool: &str) -> ApiResult {
        self.note(format!("test_hook {event} {tool}"))
    }
    fn profiles(&self) -> ApiResult {
        self.note("profiles".into())
    }
    fn switch_profile(&self, name: &str, write: bool) -> ApiResult {
        self.note(format!("switch {name} {write}"))
    }
    fn read_only(&self) -> Option<String> {
        self.read_only
            .load(Ordering::SeqCst)
            .then(|| "profile work is shown read-only".to_string())
    }
    fn plugins(&self) -> ApiResult {
        Ok(
            json!({"plugins": [], "pages": [{"plugin": "word-tools", "title": "Words", "file": "index.html"}]}),
        )
    }
    fn plugin_file(&self, plugin: &str, path: &str) -> Result<(String, Vec<u8>), ApiError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("plugin_file {plugin} {path}"));
        match path {
            "index.html" => Ok((
                "text/html; charset=utf-8".into(),
                b"<!doctype html><script src=\"app.js\"></script>".to_vec(),
            )),
            "app.js" => Ok(("text/javascript; charset=utf-8".into(), b"1;".to_vec())),
            _ => Err(ApiError::not_found("no such file")),
        }
    }
}

struct Server {
    base: String,
    fake: Arc<Fake>,
    _stop: tokio::sync::oneshot::Sender<()>,
}

async fn start() -> Server {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let fake = Arc::new(Fake::default());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let backend: Arc<dyn Backend> = fake.clone();
    let mut options = Options::new(TOKEN);
    let mut users = users::Users::default();
    users.set("ana", PASSWORD, false).unwrap();
    options.users = users;
    tokio::spawn(async move {
        serve(listener, backend, options, async {
            let _ = stopped.await;
        })
        .await
        .unwrap();
    });
    Server {
        base: format!("http://{addr}"),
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

/// Sign in with a form body; the cookie, or `None` when refused.
async fn form_sign_in(s: &Server, body: &str) -> (Option<String>, String) {
    let r = client()
        .post(format!("{}/login", s.base))
        .header("origin", &s.base)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 303);
    let location = r.headers()["location"].to_str().unwrap().to_string();
    let cookie = r
        .headers()
        .get("set-cookie")
        .map(|v| v.to_str().unwrap().split(';').next().unwrap().to_string());
    (cookie, location)
}

/// (cookie, csrf) after signing in as the user.
async fn user_session(s: &Server) -> (String, String) {
    let (cookie, location) = form_sign_in(
        s,
        &format!("user=ana&password={}", PASSWORD.replace(' ', "+")),
    )
    .await;
    assert_eq!(location, "/");
    let cookie = cookie.expect("signed in");
    let session: Value = client()
        .get(format!("{}/api/session", s.base))
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(session["user"], "ana", "{session}");
    (cookie, session["csrf"].as_str().unwrap().to_string())
}

async fn get(s: &Server, cookie: &str, path: &str) -> (u16, Value) {
    let r = client()
        .get(format!("{}{path}", s.base))
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

async fn post(
    s: &Server,
    cookie: &str,
    csrf: Option<&str>,
    path: &str,
    body: Value,
) -> (u16, Value) {
    let mut req = client()
        .post(format!("{}{path}", s.base))
        .header("cookie", cookie)
        .header("origin", &s.base)
        .json(&body);
    if let Some(csrf) = csrf {
        req = req.header("x-csrf-token", csrf);
    }
    let r = req.send().await.unwrap();
    let status = r.status().as_u16();
    (status, r.json().await.unwrap_or(Value::Null))
}

#[tokio::test]
async fn every_operations_endpoint_reaches_its_backend_method() {
    let s = start().await;
    let (cookie, csrf) = user_session(&s).await;
    for (path, expect) in [
        ("/api/analytics?days=7", "analytics 7"),
        ("/api/analytics?days=9999", "analytics 365"),
        ("/api/jobs/j1/runs", "runs j1 30"),
        ("/api/hub?q=pdf+tools", "hub_search pdf tools"),
        ("/api/curator", "curator"),
        ("/api/mcp", "mcp"),
        ("/api/channels", "channels"),
        ("/api/gateway", "gateway"),
        ("/api/hooks", "hooks"),
        ("/api/profiles", "profiles"),
    ] {
        let (status, body) = get(&s, &cookie, path).await;
        assert_eq!(status, 200, "{path}: {body}");
        assert_eq!(body["called"], expect, "{path}");
    }
    let posts: Vec<(&str, Value, &str)> = vec![
        (
            "/api/jobs/j1",
            json!({"schedule": "every 2h"}),
            "update_job j1 \"every 2h\"",
        ),
        ("/api/jobs/j1/run", json!({}), "job j1 run"),
        ("/api/skills/pdf/disable", json!({}), "skill pdf false"),
        ("/api/skills/pdf/enable", json!({}), "skill pdf true"),
        (
            "/api/hub/preview",
            json!({"source": "o/r/s"}),
            "preview o/r/s",
        ),
        (
            "/api/hub/install",
            json!({"source": "o/r/s", "confirm": "sha256:x", "force": true}),
            "install o/r/s sha256:x true",
        ),
        ("/api/mcp", json!({"name": "docs"}), "mcp_add \"docs\""),
        ("/api/mcp/docs/disable", json!({}), "mcp docs disable"),
        ("/api/mcp/docs/refresh", json!({}), "mcp_refresh docs"),
        ("/api/mcp/docs/login", json!({}), "mcp_login docs"),
        (
            "/api/mcp/docs/paste",
            json!({"url": "http://127.0.0.1/cb?code=1"}),
            "paste docs http://127.0.0.1/cb?code=1",
        ),
        (
            "/api/channels/telegram",
            json!({"key": "admins", "value": "5"}),
            "channel telegram admins=5",
        ),
        (
            "/api/channels/matrix/secret",
            json!({"name": "MATRIX_ACCESS_TOKEN", "value": "syt_x"}),
            "channel_secret matrix MATRIX_ACCESS_TOKEN",
        ),
        (
            "/api/pairing/AB12-CD34/approve",
            json!({"platform": "telegram"}),
            "pairing AB12-CD34 true Some(\"telegram\")",
        ),
        (
            "/api/pairing/AB12-CD34/deny",
            json!({}),
            "pairing AB12-CD34 false None",
        ),
        ("/api/gateway/restart", json!({}), "gateway restart"),
        (
            "/api/hooks/test",
            json!({"event": "turn_end"}),
            "test_hook turn_end bash",
        ),
        (
            "/api/profiles/switch",
            json!({"name": "work"}),
            "switch work false",
        ),
        (
            "/api/profiles/switch",
            json!({"name": "work", "write": true, "confirm": "work"}),
            "switch work true",
        ),
    ];
    for (path, body, expect) in posts {
        let (status, got) = post(&s, &cookie, Some(&csrf), path, body).await;
        assert_eq!(status, 200, "{path}: {got}");
        assert_eq!(got["called"], expect, "{path}");
    }
    // What the routes refuse before the backend sees anything.
    let refused: Vec<(&str, Value, u16)> = vec![
        (
            "/api/channels/irc",
            json!({"key": "admins", "value": "x"}),
            404,
        ),
        ("/api/gateway/reload", json!({}), 404),
        ("/api/hub/install", json!({"source": "o/r/s"}), 400),
        (
            "/api/profiles/switch",
            json!({"name": "work", "write": true, "confirm": "wrok"}),
            400,
        ),
        ("/api/hooks/test", json!({"event": "bad event"}), 400),
        ("/api/mcp/docs/explode", json!({}), 404),
    ];
    let before = s.fake.calls().len();
    for (path, body, status) in refused {
        let (got, _) = post(&s, &cookie, Some(&csrf), path, body).await;
        assert_eq!(got, status, "{path}");
    }
    assert_eq!(s.fake.calls().len(), before, "none reached the backend");
}

#[tokio::test]
async fn operations_changes_need_the_csrf_token_and_this_origin() {
    let s = start().await;
    let (cookie, csrf) = user_session(&s).await;
    for path in [
        "/api/gateway/stop",
        "/api/channels/matrix/secret",
        "/api/mcp/docs/remove",
        "/api/skills/pdf/disable",
        "/api/profiles/switch",
    ] {
        let (status, _) = post(&s, &cookie, None, path, json!({})).await;
        assert_eq!(status, 403, "{path} without the token");
        let r = client()
            .post(format!("{}{path}", s.base))
            .header("cookie", &cookie)
            .header("origin", "http://evil.example")
            .header("x-csrf-token", &csrf)
            .json(&json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "{path} from another site");
    }
    // Without signing in at all.
    let r = client()
        .get(format!("{}/api/gateway", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 401);
    assert!(s.fake.calls().is_empty(), "{:?}", s.fake.calls());
}

#[tokio::test]
async fn users_sign_in_with_a_password_and_share_the_lockout() {
    let s = start().await;
    let (cookie, location) = form_sign_in(&s, "user=ana&password=wrong+password+here").await;
    assert!(cookie.is_none());
    assert_eq!(location, "/login?failed=user");
    let (cookie, _) = form_sign_in(&s, "user=nobody&password=a+long+dashboard+password").await;
    assert!(cookie.is_none(), "an unknown user is refused");
    let (cookie, _) = form_sign_in(&s, "user=ana&password=").await;
    assert!(cookie.is_none(), "no password");
    // The access token still works, and is not a password.
    let (cookie, _) = form_sign_in(&s, &format!("token={TOKEN}")).await;
    assert!(cookie.is_some());
    let (cookie, _) = form_sign_in(&s, &format!("user=ana&password={TOKEN}")).await;
    assert!(cookie.is_none());
    // Wrong passwords and tokens count together: then even the right one waits.
    for _ in 0..8 {
        let _ = form_sign_in(&s, "token=wrong").await;
    }
    let (cookie, location) = form_sign_in(
        &s,
        &format!("user=ana&password={}", PASSWORD.replace(' ', "+")),
    )
    .await;
    assert!(cookie.is_none());
    assert_eq!(location, "/login?failed=wait");
}

#[tokio::test]
async fn a_read_only_view_refuses_every_change_but_switching_back() {
    let s = start().await;
    let (cookie, csrf) = user_session(&s).await;
    s.fake.read_only.store(true, Ordering::SeqCst);
    let (_, session) = get(&s, &cookie, "/api/session").await;
    assert_eq!(session["read_only"], "profile work is shown read-only");
    for path in [
        "/api/jobs/j1/run",
        "/api/skills/pdf/disable",
        "/api/chat",
        "/api/config",
    ] {
        let (status, body) = post(&s, &cookie, Some(&csrf), path, json!({"text": "hi"})).await;
        assert_eq!(status, 403, "{path}");
        assert_eq!(body["read_only"], true, "{path}");
    }
    let (status, _) = get(&s, &cookie, "/api/hooks").await;
    assert_eq!(status, 200, "reading still works");
    let (status, body) = post(
        &s,
        &cookie,
        Some(&csrf),
        "/api/profiles/switch",
        json!({"name": "default"}),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert!(
        s.fake
            .calls()
            .iter()
            .all(|c| !c.starts_with("job") && !c.starts_with("skill"))
    );
}

#[tokio::test]
async fn plugin_pages_are_served_with_their_key_and_sandboxed() {
    let s = start().await;
    let (cookie, _) = user_session(&s).await;
    let (status, body) = get(&s, &cookie, "/api/plugins").await;
    assert_eq!(status, 200);
    let url = body["pages"][0]["url"].as_str().unwrap().to_string();
    assert!(
        url.starts_with("/plugins/word-tools/") && url.ends_with("/index.html"),
        "{url}"
    );
    // No cookie: the key in the path is what lets a sandboxed page load.
    let r = client()
        .get(format!("{}{url}", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let csp = r.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_string();
    assert!(
        csp.starts_with(CSP) && csp.ends_with("sandbox allow-scripts"),
        "{csp}"
    );
    assert_eq!(r.headers()["x-frame-options"], "DENY");
    assert_eq!(r.headers()["cross-origin-resource-policy"], "cross-origin");
    assert!(r.text().await.unwrap().contains("app.js"));
    let asset = url.replace("index.html", "app.js");
    let r = client()
        .get(format!("{}{asset}", s.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/javascript")
    );
    // A wrong key, hidden files, climbing out: never served.
    let key = url.split('/').nth(3).unwrap().to_string();
    for bad in [
        "/plugins/word-tools/0000000000000000/index.html".to_string(),
        format!("/plugins/word-tools/{key}/.secret"),
        format!("/plugins/word-tools/{key}/../../etc/passwd"),
        format!("/plugins/word-tools/{key}/%2e%2e/x.html"),
        format!("/plugins/Word_Tools/{key}/index.html"),
        format!("/plugins/word-tools/{key}/missing.html"),
        "/plugins/word-tools".to_string(),
    ] {
        let r = client()
            .get(format!("{}{bad}", s.base))
            .send()
            .await
            .unwrap();
        assert!(r.status().is_client_error(), "{bad}: {}", r.status());
    }
    let reached: Vec<String> = s
        .fake
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("plugin_file"))
        .collect();
    assert_eq!(
        reached,
        vec![
            "plugin_file word-tools index.html",
            "plugin_file word-tools app.js",
            "plugin_file word-tools missing.html"
        ]
    );
}

#[test]
fn users_can_stand_in_for_the_key_beyond_loopback() {
    let any: std::net::SocketAddr = "0.0.0.0:8650".parse().unwrap();
    assert!(check_listen_with(&any, None, 0, true).is_err());
    assert!(check_listen_with(&any, None, 1, true).is_ok());
    assert!(
        check_listen_with(&any, None, 1, false).is_err(),
        "still needs --public"
    );
    assert!(
        check_listen_with(&any, Some("short"), 1, true).is_err(),
        "a short key is wrong"
    );
}

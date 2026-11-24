//! OAuth against an in-process fake: protected-resource and authorization
//! server metadata, dynamic client registration, PKCE with the loopback
//! callback (driven by requesting it ourselves), a pasted redirect, the
//! device flow, refresh on expiry and on 401, and the login hint.

mod common;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use common::{Request, Response, lookup, serve, temp_dir};
use oscar_mcp::oauth::{self, Flow, LoginOptions, Notice};
use oscar_mcp::{AuthKind, McpManager, OAuthSettings, ServerConfig};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

#[derive(Default)]
struct Auth {
    base: String,
    with_registration: bool,
    with_device: bool,
    openid_only: bool,
    /// client_id → (secret, redirect URIs)
    clients: HashMap<String, (Option<String>, Vec<String>)>,
    /// code → (challenge, client_id, redirect_uri)
    codes: HashMap<String, (String, String, String)>,
    access: HashSet<String>,
    refresh: HashSet<String>,
    issued: u32,
    device_polls: u32,
    refresh_grants: u32,
    resources: Vec<String>,
    registrations: Vec<Value>,
    /// Simulate another process winning a refresh race: on the next refresh
    /// grant, save this record to disk first, then refuse the spent token.
    race: Option<(std::path::PathBuf, oauth::TokenRecord)>,
}

impl Auth {
    fn issue(&mut self) -> Response {
        self.issued += 1;
        let (at, rt) = (format!("at-{}", self.issued), format!("rt-{}", self.issued));
        self.access.insert(at.clone());
        self.refresh.insert(rt.clone());
        Response::json(
            200,
            json!({
                "access_token": at,
                "refresh_token": rt,
                "token_type": "Bearer",
                "expires_in": 3600,
                "scope": "mcp:tools"
            }),
        )
    }

    fn metadata(&self) -> Value {
        let b = &self.base;
        let mut doc = json!({
            "issuer": format!("{b}/as"),
            "authorization_endpoint": format!("{b}/as/authorize"),
            "token_endpoint": format!("{b}/as/token"),
            "code_challenge_methods_supported": ["S256"],
            "grant_types_supported": ["authorization_code", "refresh_token"],
            "token_endpoint_auth_methods_supported": ["none", "client_secret_post"]
        });
        if self.with_registration {
            doc["registration_endpoint"] = json!(format!("{b}/as/register"));
        }
        if self.with_device {
            doc["device_authorization_endpoint"] = json!(format!("{b}/as/device"));
            doc["grant_types_supported"] =
                json!(["authorization_code", "refresh_token", DEVICE_GRANT]);
        }
        doc
    }

    /// Client authentication at the token and device endpoints.
    fn client_ok(&self, form: &HashMap<String, String>) -> bool {
        let Some(id) = form.get("client_id") else {
            return false;
        };
        match self.clients.get(id) {
            Some((Some(secret), _)) => form.get("client_secret") == Some(secret),
            Some((None, _)) => true,
            None => false,
        }
    }
}

struct Fake {
    base: String,
    state: Arc<Mutex<Auth>>,
}

impl Fake {
    fn config(&self) -> ServerConfig {
        let mut c = ServerConfig::http(format!("{}/mcp", self.base));
        c.auth = Some(AuthKind::Oauth);
        c
    }
}

fn fake(configure: impl FnOnce(&mut Auth)) -> Fake {
    let mut initial = Auth {
        with_registration: true,
        ..Auth::default()
    };
    configure(&mut initial);
    let state = Arc::new(Mutex::new(initial));
    let shared = state.clone();
    let base = serve(move |req| route(&mut shared.lock().unwrap(), req));
    state.lock().unwrap().base = base.clone();
    Fake { base, state }
}

fn route(st: &mut Auth, req: Request) -> Response {
    let b = st.base.clone();
    match (req.method.as_str(), req.path.as_str()) {
        ("POST", "/mcp") => {
            let token = req
                .header("authorization")
                .and_then(|h| h.strip_prefix("Bearer "))
                .unwrap_or("");
            if !st.access.contains(token) {
                return Response::json(401, json!({"error": "invalid_token"})).header(
                    "WWW-Authenticate",
                    &format!(
                        "Bearer error=\"invalid_token\", resource_metadata=\"{b}/.well-known/oauth-protected-resource/mcp\""
                    ),
                );
            }
            let message = req.json();
            if message.get("id").is_none() {
                return Response::empty(202);
            }
            let result = match message["method"].as_str().unwrap_or("") {
                "initialize" => json!({"protocolVersion": "2025-06-18", "capabilities": {}}),
                "tools/list" => {
                    json!({"tools": [{"name": "whoami", "inputSchema": {"type": "object"}}]})
                }
                "tools/call" => {
                    json!({"content": [{"type": "text", "text": format!("hello, holder of {}", &token[..3])}]})
                }
                _ => json!({}),
            };
            Response::json(
                200,
                json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
            )
            .header("Mcp-Session-Id", "s-1")
        }
        ("GET", "/.well-known/oauth-protected-resource/mcp") => Response::json(
            200,
            json!({
                "resource": format!("{b}/mcp"),
                "authorization_servers": [format!("{b}/as")],
                "scopes_supported": ["mcp:tools"]
            }),
        ),
        ("GET", "/.well-known/oauth-authorization-server/as") if !st.openid_only => {
            Response::json(200, st.metadata())
        }
        ("GET", "/.well-known/openid-configuration/as") if st.openid_only => {
            Response::json(200, st.metadata())
        }
        ("POST", "/as/register") if st.with_registration => {
            let body = req.json();
            st.registrations.push(body.clone());
            let id = format!("client-{}", st.clients.len() + 1);
            let uris = body["redirect_uris"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            st.clients.insert(id.clone(), (None, uris));
            Response::json(
                201,
                json!({"client_id": id, "token_endpoint_auth_method": "none"}),
            )
        }
        ("GET", "/as/authorize") => {
            let client = req.q("client_id").unwrap_or("").to_string();
            let redirect = req.q("redirect_uri").unwrap_or("").to_string();
            let known = st
                .clients
                .get(&client)
                .map(|(_, uris)| uris.is_empty() || uris.contains(&redirect))
                .unwrap_or(false);
            if !known
                || req.q("code_challenge_method") != Some("S256")
                || req.q("response_type") != Some("code")
            {
                return Response::text(400, "bad authorization request");
            }
            st.resources
                .push(req.q("resource").unwrap_or("").to_string());
            let code = format!("code-{}", st.codes.len() + 1);
            st.codes.insert(
                code.clone(),
                (
                    req.q("code_challenge").unwrap_or("").to_string(),
                    client,
                    redirect.clone(),
                ),
            );
            let state = req.q("state").unwrap_or("");
            Response::empty(302)
                .header("Location", &format!("{redirect}?code={code}&state={state}"))
        }
        ("POST", "/as/token") => {
            let form = req.form();
            if !st.client_ok(&form) {
                return Response::json(401, json!({"error": "invalid_client"}));
            }
            st.resources
                .push(form.get("resource").cloned().unwrap_or_default());
            match form.get("grant_type").map(String::as_str) {
                Some("authorization_code") => {
                    let Some((challenge, client, redirect)) =
                        form.get("code").and_then(|c| st.codes.remove(c))
                    else {
                        return Response::json(400, json!({"error": "invalid_grant"}));
                    };
                    let verifier = form.get("code_verifier").cloned().unwrap_or_default();
                    let computed = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
                    if computed != challenge
                        || form.get("client_id") != Some(&client)
                        || form.get("redirect_uri") != Some(&redirect)
                    {
                        return Response::json(400, json!({"error": "invalid_grant"}));
                    }
                    st.issue()
                }
                Some("refresh_token") => {
                    let rt = form.get("refresh_token").cloned().unwrap_or_default();
                    if let Some((home, record)) = st.race.take() {
                        st.refresh.remove(&rt);
                        st.access.insert(record.access_token.clone());
                        oauth::save(&home, "svc", &record).unwrap();
                        return Response::json(400, json!({"error": "invalid_grant"}));
                    }
                    if !st.refresh.remove(&rt) {
                        return Response::json(
                            400,
                            json!({"error": "invalid_grant", "error_description": format!("refresh token {rt} is unknown")}),
                        );
                    }
                    st.refresh_grants += 1;
                    st.issue()
                }
                Some(DEVICE_GRANT) => {
                    st.device_polls += 1;
                    if st.device_polls < 2 {
                        return Response::json(400, json!({"error": "authorization_pending"}));
                    }
                    st.issue()
                }
                _ => Response::json(400, json!({"error": "unsupported_grant_type"})),
            }
        }
        ("POST", "/as/device") if st.with_device => {
            if !st.client_ok(&req.form()) {
                return Response::json(401, json!({"error": "invalid_client"}));
            }
            Response::json(
                200,
                json!({
                    "device_code": "dev-code-1",
                    "user_code": "WDJB-MJHT",
                    "verification_uri": format!("{b}/activate"),
                    "expires_in": 60,
                    "interval": 1
                }),
            )
        }
        _ => Response::empty(404),
    }
}

fn notices() -> (
    Arc<dyn Fn(Notice) + Send + Sync>,
    mpsc::UnboundedReceiver<Notice>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    (
        Arc::new(move |n| {
            let _ = tx.send(n);
        }),
        rx,
    )
}

fn browser() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

/// Act as the browser: visit the authorization URL, return where the
/// server sends it back to.
async fn authorize(url: &str) -> String {
    let response = browser().get(url).send().await.unwrap();
    assert_eq!(response.status(), 302, "{}", response.text().await.unwrap());
    response.headers()["location"].to_str().unwrap().to_string()
}

fn query(url: &str, key: &str) -> String {
    reqwest::Url::parse(url)
        .unwrap()
        .query_pairs()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn browser_sign_in_registers_a_client_and_completes_on_the_loopback_callback() {
    let fake = fake(|_| {});
    let home = temp_dir("oauth-browser");
    let (notify, mut rx) = notices();
    let mut options = LoginOptions::new(notify);
    options.flow = Flow::Browser;
    options.timeout = Duration::from_secs(20);
    let (config, h, l) = (fake.config(), home.to_path_buf(), lookup(&[]));
    let login = tokio::spawn(async move { oauth::login("svc", &config, &h, &l, options).await });

    let Some(Notice::OpenUrl { url, redirect_uri }) = rx.recv().await else {
        panic!("expected a URL to open");
    };
    assert!(redirect_uri.starts_with("http://127.0.0.1:") && redirect_uri.ends_with("/callback"));
    assert_eq!(query(&url, "code_challenge_method"), "S256");
    assert_eq!(query(&url, "resource"), format!("{}/mcp", fake.base));
    assert_eq!(query(&url, "scope"), "mcp:tools");
    assert_eq!(query(&url, "client_id"), "client-1");
    assert!(query(&url, "code_challenge").len() >= 43);

    // Browser noise and a forged redirect do not end the wait.
    let callback_base = redirect_uri.trim_end_matches("/callback");
    let noise = browser()
        .get(format!("{callback_base}/favicon.ico"))
        .send()
        .await
        .unwrap();
    assert_eq!(noise.status(), 404);
    let forged = browser()
        .get(format!("{redirect_uri}?code=stolen&state=not-the-state"))
        .send()
        .await
        .unwrap();
    assert_eq!(forged.status(), 400);

    let back = authorize(&url).await;
    assert!(back.starts_with(&redirect_uri), "{back}");
    let page = browser().get(&back).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert!(page.text().await.unwrap().contains("Signed in"));

    let outcome = login.await.unwrap().unwrap();
    assert_eq!(outcome.flow, Flow::Browser);
    assert!(outcome.renewable);
    assert!(!format!("{outcome:?}").contains("at-1"));

    // Registration asked for a public client with this redirect URI.
    let registered = fake.state.lock().unwrap().registrations[0].clone();
    assert_eq!(registered["redirect_uris"], json!([redirect_uri]));
    assert_eq!(registered["token_endpoint_auth_method"], "none");
    assert_eq!(registered["client_name"], "Oscar Agent");

    // Tokens: saved owner-only, and they work for calls.
    let path = oauth::token_path(&home, "svc");
    #[cfg(unix)]
    {
        assert_eq!(mode(&path), 0o600);
        assert_eq!(mode(&oauth::token_dir(&home)), 0o700);
    }
    let record = oauth::load(&home, "svc").unwrap().unwrap();
    assert_eq!(record.access_token, "at-1");
    assert_eq!(record.client.client_id, "client-1");
    assert_eq!(
        oauth::login_state(&home, "svc", &fake.config(), &lookup(&[])),
        oauth::LoginState::Active
    );
    let manager = McpManager::new(BTreeMap::from([("svc".to_string(), fake.config())]))
        .with_home(&home)
        .with_lookup(lookup(&[]));
    let out = manager.call("svc", "whoami", json!({})).await.unwrap();
    assert_eq!(out, "hello, holder of at-");
    // The tool cache was written on that first connect.
    assert!(home.join("mcp/cache/svc.json").exists());
    // Every token request named the resource.
    let resources = fake.state.lock().unwrap().resources.clone();
    assert!(
        resources.iter().all(|r| r == &format!("{}/mcp", fake.base)),
        "{resources:?}"
    );
}

#[tokio::test]
async fn a_pasted_redirect_completes_the_sign_in() {
    let fake = fake(|_| {});
    let home = temp_dir("oauth-paste");
    let (notify, mut rx) = notices();
    let (paste_tx, paste_rx) = mpsc::channel(4);
    let mut options = LoginOptions::new(notify);
    options.flow = Flow::Browser;
    options.paste = Some(paste_rx);
    options.timeout = Duration::from_secs(20);
    let (config, h, l) = (fake.config(), home.to_path_buf(), lookup(&[]));
    let login = tokio::spawn(async move { oauth::login("svc", &config, &h, &l, options).await });

    let Some(Notice::OpenUrl { url, .. }) = rx.recv().await else {
        panic!("expected a URL to open");
    };
    // The browser ran elsewhere: its address bar shows the redirect, which
    // never reached this machine. The user pastes it (after a wrong line).
    let back = authorize(&url).await;
    paste_tx.send("not a url".into()).await.unwrap();
    assert!(matches!(rx.recv().await, Some(Notice::PasteIgnored(_))));
    paste_tx.send(format!("  {back}  ")).await.unwrap();

    let outcome = login.await.unwrap().unwrap();
    assert_eq!(outcome.flow, Flow::Browser);
    assert_eq!(
        oauth::load(&home, "svc").unwrap().unwrap().access_token,
        "at-1"
    );
}

#[tokio::test]
async fn headless_machines_use_the_device_flow_when_offered() {
    let fake = fake(|a| a.with_device = true);
    let home = temp_dir("oauth-device");
    let (notify, mut rx) = notices();
    let mut options = LoginOptions::new(notify);
    options.headless = true;
    options.timeout = Duration::from_secs(20);
    let (config, h, l) = (fake.config(), home.to_path_buf(), lookup(&[]));
    let login = tokio::spawn(async move { oauth::login("svc", &config, &h, &l, options).await });

    let Some(Notice::DeviceCode { uri, code, .. }) = rx.recv().await else {
        panic!("expected a device code");
    };
    assert_eq!(code, "WDJB-MJHT");
    assert_eq!(uri, format!("{}/activate", fake.base));
    let outcome = tokio::time::timeout(Duration::from_secs(15), login)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(outcome.flow, Flow::Device);
    let st = fake.state.lock().unwrap();
    assert_eq!(st.device_polls, 2, "one pending answer, then the tokens");
    assert_eq!(
        st.registrations[0]["grant_types"],
        json!([DEVICE_GRANT, "refresh_token"])
    );
    drop(st);
    assert!(oauth::load(&home, "svc").unwrap().is_some());
}

/// Save a sign-in as `login` would have.
fn seed(fake: &Fake, home: &std::path::Path, access: &str, refresh: Option<&str>, expires_at: i64) {
    {
        let mut st = fake.state.lock().unwrap();
        st.clients.insert("client-pre".into(), (None, vec![]));
        if let Some(rt) = refresh {
            st.refresh.insert(rt.into());
        }
    }
    let record = oauth::TokenRecord {
        version: 1,
        server_url: format!("{}/mcp", fake.base),
        resource: format!("{}/mcp", fake.base),
        issuer: format!("{}/as", fake.base),
        token_endpoint: format!("{}/as/token", fake.base),
        client: oauth::ClientInfo {
            client_id: "client-pre".into(),
            client_secret: None,
            auth_method: "none".into(),
            redirect_uri: None,
            registered: true,
        },
        access_token: access.into(),
        refresh_token: refresh.map(String::from),
        token_type: Some("Bearer".into()),
        expires_at: Some(expires_at),
        scope: None,
        obtained_at: 0,
    };
    oauth::save(home, "svc", &record).unwrap();
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

#[tokio::test]
async fn an_expired_token_is_renewed_before_the_call() {
    let fake = fake(|_| {});
    let home = temp_dir("oauth-expired");
    seed(&fake, &home, "at-old", Some("rt-good"), now() - 10);
    assert_eq!(
        oauth::login_state(&home, "svc", &fake.config(), &lookup(&[])),
        oauth::LoginState::Renewable
    );
    let manager =
        McpManager::new(BTreeMap::from([("svc".to_string(), fake.config())])).with_home(&home);
    let out = manager.call("svc", "whoami", json!({})).await.unwrap();
    assert!(out.starts_with("hello"), "{out}");
    let record = oauth::load(&home, "svc").unwrap().unwrap();
    assert_eq!(record.access_token, "at-1");
    assert_eq!(record.refresh_token.as_deref(), Some("rt-1"), "rotated");
    assert!(record.expires_at.unwrap() > now());
    #[cfg(unix)]
    assert_eq!(mode(&oauth::token_path(&home, "svc")), 0o600);
    assert_eq!(fake.state.lock().unwrap().refresh_grants, 1);
}

#[tokio::test]
async fn a_refused_token_is_renewed_once_and_the_call_retried() {
    let fake = fake(|_| {});
    let home = temp_dir("oauth-401");
    // Not expired on paper, but the server revoked it.
    seed(&fake, &home, "at-revoked", Some("rt-good"), now() + 3600);
    let manager =
        McpManager::new(BTreeMap::from([("svc".to_string(), fake.config())])).with_home(&home);
    let out = manager.call("svc", "whoami", json!({})).await.unwrap();
    assert!(out.starts_with("hello"), "{out}");
    assert_eq!(fake.state.lock().unwrap().refresh_grants, 1);
    assert_eq!(
        oauth::load(&home, "svc").unwrap().unwrap().access_token,
        "at-1"
    );
}

#[tokio::test]
async fn a_renewal_won_by_another_process_is_picked_up_from_disk() {
    let fake = fake(|_| {});
    let home = temp_dir("oauth-race");
    seed(&fake, &home, "at-old", Some("rt-shared"), now() - 10);
    let mut theirs = oauth::load(&home, "svc").unwrap().unwrap();
    theirs.access_token = "at-theirs".into();
    theirs.refresh_token = Some("rt-theirs".into());
    theirs.expires_at = Some(now() + 3600);
    fake.state.lock().unwrap().race = Some((home.to_path_buf(), theirs));

    let manager =
        McpManager::new(BTreeMap::from([("svc".to_string(), fake.config())])).with_home(&home);
    let out = manager.call("svc", "whoami", json!({})).await.unwrap();
    assert_eq!(out, "hello, holder of at-");
    let record = oauth::load(&home, "svc").unwrap().unwrap();
    assert_eq!(record.access_token, "at-theirs");
    assert_eq!(record.refresh_token.as_deref(), Some("rt-theirs"));
}

#[tokio::test]
async fn without_a_usable_sign_in_calls_say_to_run_login() {
    let fake = fake(|_| {});
    let home = temp_dir("oauth-missing");
    let manager =
        McpManager::new(BTreeMap::from([("svc".to_string(), fake.config())])).with_home(&home);
    let err = manager
        .call("svc", "whoami", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("oscar mcp login svc"), "{err}");

    // A refresh token the server no longer accepts: same hint, and neither
    // token nor the server's description (which quotes it) is shown.
    seed(&fake, &home, "at-old", None, now() - 10);
    let mut record = oauth::load(&home, "svc").unwrap().unwrap();
    record.refresh_token = Some("rt-unknown-123".into());
    oauth::save(&home, "svc", &record).unwrap();
    let err = manager
        .call("svc", "whoami", json!({}))
        .await
        .unwrap_err()
        .to_string();
    assert!(err.contains("oscar mcp login svc"), "{err}");
    assert!(
        !err.contains("rt-unknown-123") && !err.contains("at-old"),
        "{err}"
    );
    assert_eq!(
        oauth::login_state(&home, "svc", &fake.config(), &lookup(&[])),
        oauth::LoginState::Renewable
    );

    // A sign-in saved for another URL is never sent elsewhere.
    let mut moved = fake.config();
    moved.url = Some(format!("{}/other", fake.base));
    assert_eq!(
        oauth::login_state(&home, "svc", &moved, &lookup(&[])),
        oauth::LoginState::OtherUrl
    );
}

#[tokio::test]
async fn servers_without_registration_need_a_configured_client() {
    let fake = fake(|a| a.with_registration = false);
    let home = temp_dir("oauth-client-id");
    let (notify, _rx) = notices();
    let err = oauth::login("svc", &fake.config(), &home, &lookup(&[]), {
        let mut o = LoginOptions::new(notify);
        o.flow = Flow::Browser;
        o
    })
    .await
    .unwrap_err();
    assert!(err.contains("oauth.client_id"), "{err}");

    // With a pre-registered confidential client, referenced from mcp.json.
    fake.state
        .lock()
        .unwrap()
        .clients
        .insert("my-app".into(), (Some("app-secret-42".into()), vec![]));
    let mut config = fake.config();
    config.oauth = Some(OAuthSettings {
        client_id: Some("${APP_ID}".into()),
        client_secret: Some("${APP_SECRET}".into()),
        ..OAuthSettings::default()
    });
    let l = lookup(&[("APP_ID", "my-app"), ("APP_SECRET", "app-secret-42")]);
    let (notify, mut rx) = notices();
    let mut options = LoginOptions::new(notify);
    options.flow = Flow::Browser;
    options.timeout = Duration::from_secs(20);
    let (c, h, l2) = (config.clone(), home.to_path_buf(), l.clone());
    let login = tokio::spawn(async move { oauth::login("svc", &c, &h, &l2, options).await });
    let Some(Notice::OpenUrl { url, .. }) = rx.recv().await else {
        panic!("expected a URL to open");
    };
    assert_eq!(query(&url, "client_id"), "my-app");
    let back = authorize(&url).await;
    browser().get(&back).send().await.unwrap();
    login.await.unwrap().unwrap();

    // The configured secret is used, never saved.
    let saved = std::fs::read_to_string(oauth::token_path(&home, "svc")).unwrap();
    assert!(!saved.contains("app-secret-42"));
    // Renewal resolves it again.
    let mut record = oauth::load(&home, "svc").unwrap().unwrap();
    record.expires_at = Some(now() - 10);
    oauth::save(&home, "svc", &record).unwrap();
    let manager = McpManager::new(BTreeMap::from([("svc".to_string(), config)]))
        .with_home(&home)
        .with_lookup(l);
    assert!(manager.call("svc", "whoami", json!({})).await.is_ok());
    assert_eq!(fake.state.lock().unwrap().refresh_grants, 1);
}

#[tokio::test]
async fn discovery_falls_back_to_openid_and_to_legacy_endpoints() {
    let fake = fake(|a| {
        a.openid_only = true;
        a.with_device = true;
    });
    let http = reqwest::Client::new();
    let meta = oauth::discover(&http, &format!("{}/mcp", fake.base))
        .await
        .unwrap();
    assert_eq!(meta.issuer, format!("{}/as", fake.base));
    assert_eq!(meta.token_endpoint, format!("{}/as/token", fake.base));
    assert_eq!(meta.scope.as_deref(), Some("mcp:tools"));
    assert!(meta.offers_device_flow());

    // No metadata at all: the endpoints sit at the server's origin.
    let bare = serve(|_| Response::empty(404));
    let meta = oauth::discover(&http, &format!("{bare}/mcp"))
        .await
        .unwrap();
    assert_eq!(meta.token_endpoint, format!("{bare}/token"));
    assert_eq!(
        meta.authorization_endpoint,
        Some(format!("{bare}/authorize"))
    );

    // Remote endpoints must use https.
    assert!(
        oauth::discover(&http, "http://mcp.example.com/mcp")
            .await
            .unwrap_err()
            .contains("https")
    );
}

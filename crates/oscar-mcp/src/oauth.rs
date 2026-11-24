//! OAuth 2.1 sign-in for remote MCP servers.
//!
//! `oscar mcp login <server>` is the only entry point that talks to a human:
//! it discovers the authorization server (protected-resource metadata, then
//! RFC 8414 metadata with an OpenID fallback), obtains a client (dynamic
//! registration, or the configured `client_id`), and runs either the PKCE
//! authorization-code flow with a loopback callback or the device flow.
//!
//! Tokens live in `$OSCAR_HOME/mcp/tokens/<server>.json`, created owner-only
//! before the first byte is written. At call time [`StoredToken`] hands out
//! the access token and renews it with the refresh token when it has expired
//! or the server refused it. It never starts a sign-in: without a usable
//! token the call fails and says to run `oscar mcp login <server>`.
//!
//! Tokens, codes, verifiers and client secrets are never printed or logged,
//! and server error descriptions are not echoed (they may quote them).

#![forbid(unsafe_code)]

use crate::config::{Lookup, OAuthSettings, ServerConfig, expand, file_stem};
use crate::http::{Bearer, describe};
use crate::{McpError, fsutil};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

pub const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
const RECORD_VERSION: u32 = 1;
/// Renew this long before the recorded expiry.
const EXPIRY_SKEW_SECS: i64 = 60;

// ---------------------------------------------------------------------------
// Token store

/// The OAuth client Oscar signed in as. Not `Debug`: may hold a secret.
#[derive(Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    pub client_id: String,
    /// Issued by dynamic registration. A configured secret is never stored;
    /// it is resolved from its `${NAME}` reference when needed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// `none`, `client_secret_post` or `client_secret_basic`.
    pub auth_method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// Obtained through dynamic registration (reusable for the same issuer).
    #[serde(default)]
    pub registered: bool,
}

/// A saved sign-in. Not `Debug`: holds tokens.
#[derive(Clone, Serialize, Deserialize)]
pub struct TokenRecord {
    pub version: u32,
    /// The MCP endpoint the sign-in is for; a token is only sent there.
    pub server_url: String,
    /// The resource indicator (RFC 8707) sent with token requests.
    pub resource: String,
    pub issuer: String,
    pub token_endpoint: String,
    pub client: ClientInfo,
    pub access_token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_type: Option<String>,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    pub obtained_at: i64,
}

impl TokenRecord {
    pub fn expired(&self, now: i64) -> bool {
        self.expires_at
            .map(|at| now + EXPIRY_SKEW_SECS >= at)
            .unwrap_or(false)
    }
}

pub fn token_dir(home: &Path) -> PathBuf {
    home.join("mcp").join("tokens")
}

pub fn token_path(home: &Path, server: &str) -> PathBuf {
    token_dir(home).join(format!("{}.json", file_stem(server)))
}

pub fn load(home: &Path, server: &str) -> Result<Option<TokenRecord>, String> {
    let path = token_path(home, server);
    match std::fs::read_to_string(&path) {
        Ok(text) => serde_json::from_str::<TokenRecord>(&text)
            .map(Some)
            .map_err(|_| format!("{} is not a valid token file", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub fn save(home: &Path, server: &str, record: &TokenRecord) -> Result<(), String> {
    let dir = token_dir(home);
    fsutil::private_dir(&home.join("mcp")).map_err(|e| format!("{}: {e}", dir.display()))?;
    fsutil::private_dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let text = serde_json::to_string_pretty(record).map_err(|e| e.to_string())?;
    let path = token_path(home, server);
    fsutil::write_private(&path, text.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn remove(home: &Path, server: &str) -> std::io::Result<bool> {
    match std::fs::remove_file(token_path(home, server)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// What the token store holds for one server, for `list` and `doctor`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginState {
    /// No sign-in saved.
    Missing,
    /// A token that has not expired.
    Active,
    /// Expired, but renewable with the refresh token.
    Renewable,
    /// Expired and not renewable.
    Expired,
    /// Saved for a different URL than the one configured now.
    OtherUrl,
    /// The token file could not be read.
    Unreadable,
}

impl LoginState {
    pub fn usable(self) -> bool {
        matches!(self, LoginState::Active | LoginState::Renewable)
    }
}

pub fn login_state(
    home: &Path,
    server: &str,
    config: &ServerConfig,
    lookup: &Lookup,
) -> LoginState {
    let record = match load(home, server) {
        Ok(Some(r)) => r,
        Ok(None) => return LoginState::Missing,
        Err(_) => return LoginState::Unreadable,
    };
    let lookup = &config.scoped_lookup(server, lookup);
    if let Ok(url) = config.resolved_url(lookup)
        && url != record.server_url
    {
        return LoginState::OtherUrl;
    }
    if !record.expired(now()) {
        LoginState::Active
    } else if record.refresh_token.is_some() {
        LoginState::Renewable
    } else {
        LoginState::Expired
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp()
}

// ---------------------------------------------------------------------------
// Call-time tokens

/// Hands out the saved access token for one server, renewing it with the
/// refresh token when needed. Never starts an interactive sign-in.
pub struct StoredToken {
    server: String,
    home: PathBuf,
    server_url: String,
    settings: OAuthSettings,
    lookup: Lookup,
    /// Held while reading or renewing; remembers the token handed out last.
    last: tokio::sync::Mutex<Option<String>>,
}

impl StoredToken {
    pub fn new(
        server: &str,
        home: &Path,
        server_url: &str,
        settings: OAuthSettings,
        lookup: Lookup,
    ) -> Self {
        Self {
            server: server.to_string(),
            home: home.to_path_buf(),
            server_url: server_url.to_string(),
            settings,
            lookup,
            last: tokio::sync::Mutex::new(None),
        }
    }

    /// The saved sign-in, if it is for this server's URL.
    fn read(&self) -> Result<TokenRecord, McpError> {
        let record = load(&self.home, &self.server)
            .map_err(|e| McpError::Transport {
                server: self.server.clone(),
                message: e,
            })?
            .ok_or_else(|| self.login_required("not signed in"))?;
        if record.server_url != self.server_url {
            return Err(self.login_required("the saved sign-in is for a different URL"));
        }
        Ok(record)
    }

    fn login_required(&self, reason: &str) -> McpError {
        McpError::LoginRequired {
            server: self.server.clone(),
            reason: reason.to_string(),
        }
    }
}

#[async_trait::async_trait]
impl Bearer for StoredToken {
    async fn token(&self, renew: bool) -> Result<String, McpError> {
        let mut last = self.last.lock().await;
        let record = self.read()?;
        // Another Oscar process may have renewed the token since we handed
        // out the one the server just refused: use the newer one.
        let newer = last.as_deref() != Some(record.access_token.as_str());
        if (!renew || newer) && !record.expired(now()) {
            *last = Some(record.access_token.clone());
            return Ok(record.access_token);
        }
        let Some(refresh_token) = record.refresh_token.clone() else {
            return Err(self.login_required(if renew {
                "the server refused the saved token"
            } else {
                "the saved token has expired"
            }));
        };
        let secret = configured_secret(&self.settings, &self.lookup)
            .map_err(|e| McpError::Config {
                server: self.server.clone(),
                message: e,
            })?
            .or_else(|| record.client.client_secret.clone());
        let http =
            crate::http::client(Duration::from_secs(30)).map_err(|e| McpError::Transport {
                server: self.server.clone(),
                message: e,
            })?;
        let form = vec![
            ("grant_type".to_string(), "refresh_token".to_string()),
            ("refresh_token".to_string(), refresh_token.clone()),
            ("resource".to_string(), record.resource.clone()),
        ];
        match token_request(
            &http,
            &record.token_endpoint,
            form,
            &record.client,
            secret.as_deref(),
        )
        .await
        {
            Ok(tokens) => {
                let mut updated = record.clone();
                updated.access_token = tokens.access_token.clone();
                // Servers that do not rotate refresh tokens omit a new one.
                updated.refresh_token = tokens.refresh_token.or(Some(refresh_token));
                updated.expires_at = tokens.expires_at;
                if tokens.token_type.is_some() {
                    updated.token_type = tokens.token_type;
                }
                if tokens.scope.is_some() {
                    updated.scope = tokens.scope;
                }
                updated.obtained_at = now();
                save(&self.home, &self.server, &updated).map_err(|e| McpError::Transport {
                    server: self.server.clone(),
                    message: e,
                })?;
                *last = Some(tokens.access_token.clone());
                Ok(tokens.access_token)
            }
            Err(TokenError::Rejected(_)) => {
                // A rotating refresh token may have been spent by another
                // process meanwhile: its result is on disk.
                if let Ok(current) = self.read()
                    && current.refresh_token.as_deref() != Some(refresh_token.as_str())
                    && !current.expired(now())
                {
                    *last = Some(current.access_token.clone());
                    return Ok(current.access_token);
                }
                Err(self.login_required("the server would not renew the sign-in"))
            }
            Err(TokenError::Failed(message)) => Err(McpError::Transport {
                server: self.server.clone(),
                message: format!("renewing the sign-in failed: {message}"),
            }),
        }
    }
}

fn configured_secret(settings: &OAuthSettings, lookup: &Lookup) -> Result<Option<String>, String> {
    settings
        .client_secret
        .as_deref()
        .map(|t| {
            expand(t, lookup)
                .map_err(|var| format!("oauth.client_secret uses ${{{var}}}, but {var} is not set"))
        })
        .transpose()
}

// ---------------------------------------------------------------------------
// Token endpoint

struct Tokens {
    access_token: String,
    refresh_token: Option<String>,
    token_type: Option<String>,
    expires_at: Option<i64>,
    scope: Option<String>,
}

enum TokenError {
    /// The server answered with an OAuth error (the code, never the description).
    Rejected(String),
    /// Network trouble or a malformed answer.
    Failed(String),
}

impl TokenError {
    fn text(self) -> String {
        match self {
            TokenError::Rejected(code) => format!("the server refused: {code}"),
            TokenError::Failed(message) => message,
        }
    }
}

/// An OAuth `error` code that is safe to show: a short lowercase word.
fn error_code(body: &Value) -> Option<String> {
    let code = body.get("error")?.as_str()?;
    (code.len() <= 40
        && !code.is_empty()
        && code
            .chars()
            .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-'))
    .then(|| code.to_string())
}

/// Add client authentication to a token-style request.
fn client_auth(
    request: reqwest::RequestBuilder,
    form: &mut Vec<(String, String)>,
    client: &ClientInfo,
    secret: Option<&str>,
) -> reqwest::RequestBuilder {
    match (client.auth_method.as_str(), secret) {
        ("client_secret_basic", Some(secret)) => {
            let id = form_encode(&client.client_id);
            let secret = form_encode(secret);
            request.basic_auth(id, Some(secret))
        }
        ("none", _) | (_, None) => {
            form.push(("client_id".into(), client.client_id.clone()));
            request
        }
        (_, Some(secret)) => {
            form.push(("client_id".into(), client.client_id.clone()));
            form.push(("client_secret".into(), secret.to_string()));
            request
        }
    }
}

fn form_encode(value: &str) -> String {
    let mut url = Url::parse("http://x/").expect("static url");
    url.query_pairs_mut().append_pair("v", value);
    url.query()
        .unwrap_or("")
        .trim_start_matches("v=")
        .to_string()
}

async fn token_request(
    http: &reqwest::Client,
    endpoint: &str,
    mut form: Vec<(String, String)>,
    client: &ClientInfo,
    secret: Option<&str>,
) -> Result<Tokens, TokenError> {
    let request = http.post(endpoint).header("Accept", "application/json");
    let request = client_auth(request, &mut form, client, secret);
    let response = request
        .form(&form)
        .send()
        .await
        .map_err(|e| TokenError::Failed(describe(e)))?;
    let status = response.status();
    let body: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(match error_code(&body) {
            Some(code) => TokenError::Rejected(code),
            None => TokenError::Failed(format!("token endpoint answered HTTP {status}")),
        });
    }
    parse_tokens(&body)
        .ok_or_else(|| TokenError::Failed("the token answer has no access token".into()))
}

fn parse_tokens(body: &Value) -> Option<Tokens> {
    let access_token = body.get("access_token")?.as_str()?.to_string();
    if access_token.is_empty() {
        return None;
    }
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from)
    };
    let expires_in = match body.get("expires_in") {
        Some(Value::Number(n)) => n.as_i64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    };
    Some(Tokens {
        access_token,
        refresh_token: text("refresh_token"),
        token_type: text("token_type"),
        expires_at: expires_in.filter(|s| *s > 0).map(|s| now() + s),
        scope: text("scope"),
    })
}

// ---------------------------------------------------------------------------
// Discovery

/// Where and how a server signs in.
#[derive(Debug, Clone)]
pub struct Metadata {
    pub resource: String,
    pub issuer: String,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: String,
    pub registration_endpoint: Option<String>,
    pub device_authorization_endpoint: Option<String>,
    /// Scope the server suggests (challenge, then advertised scopes).
    pub scope: Option<String>,
    pub grant_types: Option<Vec<String>>,
    pub auth_methods: Option<Vec<String>>,
}

impl Metadata {
    pub fn offers_device_flow(&self) -> bool {
        self.device_authorization_endpoint.is_some()
            && self
                .grant_types
                .as_ref()
                .map(|g| g.iter().any(|t| t == DEVICE_GRANT))
                .unwrap_or(true)
    }
}

fn is_loopback(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some("127.0.0.1") | Some("localhost") | Some("[::1]") | Some("::1")
    )
}

/// OAuth endpoints must use https, except on this machine.
fn check_secure(label: &str, raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|e| format!("{label} is not a valid URL: {e}"))?;
    match url.scheme() {
        "https" => Ok(url),
        "http" if is_loopback(&url) => Ok(url),
        _ => Err(format!("{label} must use https ({raw})")),
    }
}

fn origin(url: &Url) -> String {
    url.origin().ascii_serialization()
}

fn strings(value: Option<&Value>) -> Option<Vec<String>> {
    value.and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(String::from)
            .collect()
    })
}

/// `key="value"` (or `key=value`) from a `WWW-Authenticate` header.
fn challenge_param(header: &str, key: &str) -> Option<String> {
    let mut search = header;
    while let Some(pos) = search.find(key) {
        let before_ok = pos == 0 || matches!(search.as_bytes()[pos - 1], b' ' | b',' | b'\t');
        let rest = &search[pos + key.len()..];
        if before_ok && let Some(rest) = rest.trim_start().strip_prefix('=') {
            let rest = rest.trim_start();
            if let Some(quoted) = rest.strip_prefix('"') {
                return quoted.find('"').map(|end| quoted[..end].to_string());
            }
            let end = rest.find([',', ' ']).unwrap_or(rest.len());
            return Some(rest[..end].to_string());
        }
        search = &search[pos + key.len()..];
    }
    None
}

async fn get_json(http: &reqwest::Client, url: &str) -> Option<Value> {
    let response = http
        .get(url)
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let value: Value = response.json().await.ok()?;
    value.is_object().then_some(value)
}

/// RFC 8414 and OpenID discovery URLs for an issuer.
fn metadata_urls(issuer: &Url) -> Vec<String> {
    let base = origin(issuer);
    let path = issuer.path().trim_end_matches('/');
    if path.is_empty() {
        vec![
            format!("{base}/.well-known/oauth-authorization-server"),
            format!("{base}/.well-known/openid-configuration"),
        ]
    } else {
        vec![
            format!("{base}/.well-known/oauth-authorization-server{path}"),
            format!("{base}/.well-known/openid-configuration{path}"),
            format!("{base}{path}/.well-known/openid-configuration"),
        ]
    }
}

/// Find the authorization server for an MCP endpoint.
pub async fn discover(http: &reqwest::Client, server_url: &str) -> Result<Metadata, String> {
    let server = check_secure("the server url", server_url)?;
    let server_origin = origin(&server);

    // An unauthenticated request usually earns a 401 whose challenge points
    // at the protected-resource metadata (and may suggest a scope).
    let mut hint = None;
    let mut challenge_scope = None;
    if let Ok(response) = http
        .post(server.clone())
        .header("Accept", "application/json, text/event-stream")
        .header("Content-Type", "application/json")
        .body(initialize_probe().to_string())
        .send()
        .await
        && response.status() == reqwest::StatusCode::UNAUTHORIZED
    {
        for value in response.headers().get_all("www-authenticate") {
            if let Ok(text) = value.to_str() {
                hint = hint.or_else(|| challenge_param(text, "resource_metadata"));
                challenge_scope = challenge_scope.or_else(|| challenge_param(text, "scope"));
            }
        }
    }

    let mut candidates = Vec::new();
    if let Some(hint) = hint
        && let Ok(url) = check_secure("the resource metadata url", &hint)
    {
        candidates.push(url.to_string());
    }
    let path = server.path().trim_end_matches('/');
    if !path.is_empty() {
        candidates.push(format!(
            "{server_origin}/.well-known/oauth-protected-resource{path}"
        ));
    }
    candidates.push(format!(
        "{server_origin}/.well-known/oauth-protected-resource"
    ));

    let mut resource_doc = None;
    for url in candidates {
        if let Some(doc) = get_json(http, &url).await
            && strings(doc.get("authorization_servers")).is_some_and(|s| !s.is_empty())
        {
            resource_doc = Some(doc);
            break;
        }
    }

    let mut resource = {
        let mut url = server.clone();
        url.set_fragment(None);
        url.to_string()
    };
    let mut issuers = vec![server_origin.clone()];
    let mut advertised_scope = None;
    if let Some(doc) = &resource_doc {
        if let Some(named) = doc.get("resource").and_then(Value::as_str) {
            let named_url =
                Url::parse(named).map_err(|_| "the resource metadata names an invalid resource")?;
            if origin(&named_url) != server_origin {
                return Err(format!(
                    "the resource metadata is for {named}, not for {server_url}"
                ));
            }
            resource = named.to_string();
        }
        issuers = strings(doc.get("authorization_servers")).unwrap_or_default();
        advertised_scope = strings(doc.get("scopes_supported"))
            .filter(|s| !s.is_empty())
            .map(|s| s.join(" "));
    }
    let scope = challenge_scope.or(advertised_scope);

    for issuer in &issuers {
        let issuer_url = check_secure("the authorization server", issuer)?;
        for url in metadata_urls(&issuer_url) {
            let Some(doc) = get_json(http, &url).await else {
                continue;
            };
            let named = doc.get("issuer").and_then(Value::as_str).unwrap_or("");
            if named.trim_end_matches('/') != issuer.trim_end_matches('/') {
                return Err(format!(
                    "the authorization server metadata at {url} names issuer {named}, expected \
                     {issuer}"
                ));
            }
            if let Some(methods) = strings(doc.get("code_challenge_methods_supported"))
                && !methods.iter().any(|m| m == "S256")
            {
                return Err("the authorization server does not support PKCE (S256)".into());
            }
            let endpoint = |key: &str| -> Result<Option<String>, String> {
                match doc.get(key).and_then(Value::as_str) {
                    Some(raw) => check_secure(key, raw).map(|u| Some(u.to_string())),
                    None => Ok(None),
                }
            };
            let token_endpoint = endpoint("token_endpoint")?
                .ok_or("the authorization server metadata has no token_endpoint")?;
            return Ok(Metadata {
                resource,
                issuer: named.to_string(),
                authorization_endpoint: endpoint("authorization_endpoint")?,
                token_endpoint,
                registration_endpoint: endpoint("registration_endpoint")?,
                device_authorization_endpoint: endpoint("device_authorization_endpoint")?,
                scope,
                grant_types: strings(doc.get("grant_types_supported")),
                auth_methods: strings(doc.get("token_endpoint_auth_methods_supported")),
            });
        }
    }

    if resource_doc.is_none() {
        // Servers from before protected-resource metadata keep the
        // endpoints at their own origin.
        return Ok(Metadata {
            resource,
            issuer: server_origin.clone(),
            authorization_endpoint: Some(format!("{server_origin}/authorize")),
            token_endpoint: format!("{server_origin}/token"),
            registration_endpoint: Some(format!("{server_origin}/register")),
            device_authorization_endpoint: None,
            scope,
            grant_types: None,
            auth_methods: None,
        });
    }
    Err(format!(
        "no authorization server metadata found for {}",
        issuers.join(", ")
    ))
}

fn initialize_probe() -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 0,
        "method": "initialize",
        "params": crate::initialize_params(false),
    })
}

// ---------------------------------------------------------------------------
// Sign-in

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flow {
    /// The device flow when the server offers it and this machine has no
    /// browser; the browser flow otherwise.
    Auto,
    Browser,
    Device,
}

/// What the human has to do, rendered by the CLI.
#[derive(Debug, Clone)]
pub enum Notice {
    /// Open `url`; the browser then returns to `redirect_uri` (or the user
    /// pastes the address it ended on).
    OpenUrl { url: String, redirect_uri: String },
    /// Enter `code` at `uri` on any device.
    DeviceCode {
        uri: String,
        code: String,
        complete: Option<String>,
    },
    /// A pasted line was not a usable redirect.
    PasteIgnored(String),
}

pub struct LoginOptions {
    pub flow: Flow,
    /// This machine has no usable browser (decides [`Flow::Auto`]).
    pub headless: bool,
    /// How long to wait for the human.
    pub timeout: Duration,
    /// Lines pasted by the user (redirect URLs); the first valid one or the
    /// loopback callback, whichever comes first, wins.
    pub paste: Option<mpsc::Receiver<String>>,
    pub notify: Arc<dyn Fn(Notice) + Send + Sync>,
    /// Lower bound on the device-flow polling interval.
    pub min_poll: Duration,
}

impl LoginOptions {
    pub fn new(notify: Arc<dyn Fn(Notice) + Send + Sync>) -> Self {
        Self {
            flow: Flow::Auto,
            headless: false,
            timeout: Duration::from_secs(300),
            paste: None,
            notify,
            min_poll: Duration::from_secs(1),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoginOutcome {
    pub flow: Flow,
    pub scope: Option<String>,
    pub expires_at: Option<i64>,
    pub renewable: bool,
}

/// Sign in to `server` and save the tokens. Interactive: only for
/// `oscar mcp login`.
pub async fn login(
    server: &str,
    config: &ServerConfig,
    home: &Path,
    lookup: &Lookup,
    mut options: LoginOptions,
) -> Result<LoginOutcome, String> {
    if !config.is_oauth() {
        return Err(format!(
            "'{server}' does not sign in with OAuth (set \"auth\": \"oauth\" in mcp.json)"
        ));
    }
    if let Some(why) = config.foreign_variable(server) {
        return Err(format!("'{server}': {why}"));
    }
    let lookup = &config.scoped_lookup(server, lookup);
    let server_url = config.resolved_url(lookup)?;
    let http = crate::http::client(Duration::from_secs(30))?;
    let meta = discover(&http, &server_url).await?;
    let settings = config.oauth.clone().unwrap_or_default();
    let scope = settings.scope.clone().or_else(|| meta.scope.clone());
    let configured_id = settings
        .client_id
        .as_deref()
        .map(|t| {
            expand(t, lookup)
                .map_err(|var| format!("oauth.client_id uses ${{{var}}}, but {var} is not set"))
        })
        .transpose()?;
    let secret = configured_secret(&settings, lookup)?;
    let previous = load(home, server).ok().flatten();

    let flow = match options.flow {
        Flow::Device if !meta.offers_device_flow() => {
            return Err(format!("'{server}' does not offer device sign-in"));
        }
        Flow::Auto
            if meta.offers_device_flow()
                && (options.headless || meta.authorization_endpoint.is_none()) =>
        {
            Flow::Device
        }
        Flow::Device => Flow::Device,
        _ => Flow::Browser,
    };

    let (client, tokens) = match flow {
        Flow::Device => {
            let client = match &configured_id {
                Some(id) => configured_client(id, secret.is_some(), &meta, None),
                None => match &meta.registration_endpoint {
                    Some(endpoint) => register(&http, endpoint, None, scope.as_deref()).await?,
                    None => return Err(no_registration(server)),
                },
            };
            let tokens = device_flow(
                &http,
                &meta,
                &client,
                secret.as_deref(),
                scope.as_deref(),
                &options,
            )
            .await?;
            (client, tokens)
        }
        _ => {
            let Some(authorize) = meta.authorization_endpoint.clone() else {
                return Err(format!("'{server}' advertises no authorization endpoint"));
            };
            // A registered client is bound to its redirect URI: reuse its port.
            let reusable = previous.as_ref().and_then(|p| {
                (configured_id.is_none()
                    && p.client.registered
                    && p.issuer.trim_end_matches('/') == meta.issuer.trim_end_matches('/'))
                .then(|| p.client.clone())
            });
            let (listener, redirect_uri, callback_path) =
                callback_listener(&settings, reusable.as_ref()).await?;
            let client = match (&configured_id, reusable) {
                (Some(id), _) => {
                    configured_client(id, secret.is_some(), &meta, Some(&redirect_uri))
                }
                (None, Some(previous))
                    if previous.redirect_uri.as_deref() == Some(&redirect_uri) =>
                {
                    previous
                }
                (None, _) => match &meta.registration_endpoint {
                    Some(endpoint) => {
                        register(&http, endpoint, Some(&redirect_uri), scope.as_deref()).await?
                    }
                    None => return Err(no_registration(server)),
                },
            };
            let pkce = Pkce::new()?;
            let state = random_token(16)?;
            let mut url = check_secure("the authorization endpoint", &authorize)?;
            {
                let mut query = url.query_pairs_mut();
                query
                    .append_pair("response_type", "code")
                    .append_pair("client_id", &client.client_id)
                    .append_pair("redirect_uri", &redirect_uri)
                    .append_pair("code_challenge", &pkce.challenge)
                    .append_pair("code_challenge_method", "S256")
                    .append_pair("state", &state)
                    .append_pair("resource", &meta.resource);
                if let Some(scope) = &scope {
                    query.append_pair("scope", scope);
                }
            }
            (options.notify)(Notice::OpenUrl {
                url: url.to_string(),
                redirect_uri: redirect_uri.clone(),
            });
            let code = wait_for_code(
                listener,
                &callback_path,
                &state,
                options.paste.take(),
                options.notify.clone(),
                options.timeout,
            )
            .await?;
            let form = vec![
                ("grant_type".to_string(), "authorization_code".to_string()),
                ("code".to_string(), code),
                ("redirect_uri".to_string(), redirect_uri.clone()),
                ("code_verifier".to_string(), pkce.verifier.clone()),
                ("resource".to_string(), meta.resource.clone()),
            ];
            let tokens = token_request(
                &http,
                &meta.token_endpoint,
                form,
                &client,
                secret.as_deref(),
            )
            .await
            .map_err(|e| format!("exchanging the code failed: {}", e.text()))?;
            (client, tokens)
        }
    };

    let record = TokenRecord {
        version: RECORD_VERSION,
        server_url,
        resource: meta.resource.clone(),
        issuer: meta.issuer.clone(),
        token_endpoint: meta.token_endpoint.clone(),
        client: ClientInfo {
            // A configured secret is resolved again when needed, never saved.
            client_secret: if configured_id.is_some() {
                None
            } else {
                client.client_secret.clone()
            },
            ..client
        },
        access_token: tokens.access_token,
        refresh_token: tokens.refresh_token,
        token_type: tokens.token_type,
        expires_at: tokens.expires_at,
        scope: tokens.scope.or(scope),
        obtained_at: now(),
    };
    save(home, server, &record)?;
    Ok(LoginOutcome {
        flow,
        scope: record.scope.clone(),
        expires_at: record.expires_at,
        renewable: record.refresh_token.is_some(),
    })
}

fn no_registration(server: &str) -> String {
    format!(
        "'{server}' does not support dynamic client registration: register an OAuth client with \
         the provider, then set oauth.client_id (and oauth.client_secret as a ${{NAME}} \
         reference) for '{server}' in mcp.json"
    )
}

fn configured_client(
    id: &str,
    has_secret: bool,
    meta: &Metadata,
    redirect_uri: Option<&str>,
) -> ClientInfo {
    let auth_method = if !has_secret {
        "none"
    } else if meta
        .auth_methods
        .as_ref()
        .is_some_and(|m| m.iter().any(|x| x == "client_secret_post"))
        || meta.auth_methods.is_none()
    {
        "client_secret_post"
    } else {
        "client_secret_basic"
    };
    ClientInfo {
        client_id: id.to_string(),
        client_secret: None,
        auth_method: auth_method.into(),
        redirect_uri: redirect_uri.map(String::from),
        registered: false,
    }
}

/// Dynamic client registration (RFC 7591).
async fn register(
    http: &reqwest::Client,
    endpoint: &str,
    redirect_uri: Option<&str>,
    scope: Option<&str>,
) -> Result<ClientInfo, String> {
    let mut body = json!({
        "client_name": "Oscar Agent",
        "token_endpoint_auth_method": "none",
    });
    match redirect_uri {
        Some(uri) => {
            body["redirect_uris"] = json!([uri]);
            body["grant_types"] = json!(["authorization_code", "refresh_token"]);
            body["response_types"] = json!(["code"]);
        }
        None => {
            body["grant_types"] = json!([DEVICE_GRANT, "refresh_token"]);
            body["response_types"] = json!([]);
        }
    }
    if let Some(scope) = scope {
        body["scope"] = json!(scope);
    }
    let response = http
        .post(endpoint)
        .header("Accept", "application/json")
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("client registration failed: {}", describe(e)))?;
    let status = response.status();
    let answer: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(match error_code(&answer) {
            Some(code) => format!("client registration was refused: {code}"),
            None => format!("client registration failed: HTTP {status}"),
        });
    }
    let client_id = answer
        .get("client_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("client registration returned no client_id")?
        .to_string();
    let client_secret = answer
        .get("client_secret")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut auth_method = answer
        .get("token_endpoint_auth_method")
        .and_then(Value::as_str)
        .unwrap_or(if client_secret.is_some() {
            "client_secret_basic"
        } else {
            "none"
        })
        .to_string();
    if client_secret.is_some() && auth_method == "none" {
        auth_method = "client_secret_post".into();
    }
    Ok(ClientInfo {
        client_id,
        client_secret,
        auth_method,
        redirect_uri: redirect_uri.map(String::from),
        registered: true,
    })
}

struct Pkce {
    verifier: String,
    challenge: String,
}

impl Pkce {
    fn new() -> Result<Self, String> {
        let verifier = random_token(32)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        Ok(Self {
            verifier,
            challenge,
        })
    }
}

fn random_token(bytes: usize) -> Result<String, String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| format!("no secure random numbers: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(&buf))
}

/// Bind the loopback callback. Returns (listener, redirect URI, path).
async fn callback_listener(
    settings: &OAuthSettings,
    reusable: Option<&ClientInfo>,
) -> Result<(TcpListener, String, String), String> {
    if let Some(fixed) = &settings.redirect_uri {
        let url = Url::parse(fixed).map_err(|e| format!("oauth.redirect_uri is not valid: {e}"))?;
        let port = url
            .port()
            .filter(|_| url.scheme() == "http" && is_loopback(&url));
        let Some(port) = port else {
            return Err(
                "oauth.redirect_uri must be http://127.0.0.1:<port>/... or http://localhost:<port>/..."
                    .into(),
            );
        };
        let listener = TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|e| format!("cannot listen on port {port} for the sign-in callback: {e}"))?;
        return Ok((listener, fixed.clone(), url.path().to_string()));
    }
    let previous_port = reusable
        .and_then(|c| c.redirect_uri.as_deref())
        .and_then(|u| Url::parse(u).ok())
        .filter(is_loopback)
        .and_then(|u| u.port());
    let listener = match (settings.redirect_port, previous_port) {
        (Some(port), _) => TcpListener::bind(("127.0.0.1", port))
            .await
            .map_err(|e| format!("cannot listen on port {port} for the sign-in callback: {e}"))?,
        (None, Some(port)) => match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(listener) => listener,
            // Taken: a new port means registering a new client.
            Err(_) => TcpListener::bind(("127.0.0.1", 0))
                .await
                .map_err(|e| format!("cannot listen for the sign-in callback: {e}"))?,
        },
        (None, None) => TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|e| format!("cannot listen for the sign-in callback: {e}"))?,
    };
    let port = listener
        .local_addr()
        .map_err(|e| format!("cannot listen for the sign-in callback: {e}"))?
        .port();
    Ok((
        listener,
        format!("http://127.0.0.1:{port}/callback"),
        "/callback".into(),
    ))
}

/// Parameters of a redirect, from a request target, a full URL or a bare
/// query string.
fn redirect_params(text: &str) -> Vec<(String, String)> {
    let text = text.trim();
    let query = match text.split_once('?') {
        Some((_, q)) => q,
        None => text,
    };
    let query = query.split('#').next().unwrap_or("");
    Url::parse(&format!("http://x/?{query}"))
        .map(|u| u.query_pairs().into_owned().collect())
        .unwrap_or_default()
}

enum Redirect {
    Code(String),
    Error(String),
    WrongState,
    Nothing,
}

fn classify(params: &[(String, String)], state: &str) -> Redirect {
    let get = |k: &str| {
        params
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
    };
    let (code, error) = (get("code"), get("error"));
    if code.is_none() && error.is_none() {
        return Redirect::Nothing;
    }
    if get("state").as_deref() != Some(state) {
        return Redirect::WrongState;
    }
    match (code, error) {
        (_, Some(error)) => {
            let shown: String = error
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                .take(40)
                .collect();
            Redirect::Error(shown)
        }
        (Some(code), None) => Redirect::Code(code),
        (None, None) => Redirect::Nothing,
    }
}

async fn wait_for_code(
    listener: TcpListener,
    path: &str,
    state: &str,
    paste: Option<mpsc::Receiver<String>>,
    notify: Arc<dyn Fn(Notice) + Send + Sync>,
    timeout: Duration,
) -> Result<String, String> {
    let (tx, mut rx) = mpsc::channel::<Result<String, String>>(4);
    let server = tokio::spawn(serve_callback(
        listener,
        path.to_string(),
        state.to_string(),
        tx.clone(),
    ));
    let reader =
        paste.map(|lines| tokio::spawn(read_pasted(lines, state.to_string(), tx.clone(), notify)));
    drop(tx);
    let outcome = tokio::time::timeout(timeout, rx.recv()).await;
    server.abort();
    if let Some(reader) = reader {
        reader.abort();
    }
    match outcome {
        Ok(Some(result)) => result,
        Ok(None) => Err("the sign-in callback stopped unexpectedly".into()),
        Err(_) => Err(format!(
            "no sign-in arrived within {} seconds; run the login again",
            timeout.as_secs()
        )),
    }
}

async fn read_pasted(
    mut lines: mpsc::Receiver<String>,
    state: String,
    tx: mpsc::Sender<Result<String, String>>,
    notify: Arc<dyn Fn(Notice) + Send + Sync>,
) {
    while let Some(line) = lines.recv().await {
        if line.trim().is_empty() {
            continue;
        }
        match classify(&redirect_params(&line), &state) {
            Redirect::Code(code) => {
                let _ = tx.send(Ok(code)).await;
                return;
            }
            Redirect::Error(error) => {
                let _ = tx
                    .send(Err(format!("the server refused the sign-in: {error}")))
                    .await;
                return;
            }
            Redirect::WrongState => (notify)(Notice::PasteIgnored(
                "that address belongs to a different sign-in attempt".into(),
            )),
            Redirect::Nothing => (notify)(Notice::PasteIgnored(
                "that is not the address the browser was sent back to (no code= in it)".into(),
            )),
        }
    }
}

async fn serve_callback(
    listener: TcpListener,
    path: String,
    state: String,
    tx: mpsc::Sender<Result<String, String>>,
) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (path, state, tx) = (path.clone(), state.clone(), tx.clone());
        // One task per connection: an idle browser pre-connect must not
        // hold up the real redirect.
        tokio::spawn(async move {
            let _ = handle_callback(stream, &path, &state, &tx).await;
        });
    }
}

async fn handle_callback(
    mut stream: tokio::net::TcpStream,
    path: &str,
    state: &str,
    tx: &mpsc::Sender<Result<String, String>>,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    let mut buf = [0u8; 2048];
    let read = async {
        loop {
            let n = stream.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            head.extend_from_slice(&buf[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 16 * 1024 {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    };
    if tokio::time::timeout(Duration::from_secs(30), read)
        .await
        .is_err()
    {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&head);
    let target = text
        .lines()
        .next()
        .and_then(|line| {
            let mut parts = line.split_whitespace();
            (parts.next() == Some("GET")).then(|| parts.next())?
        })
        .unwrap_or("");
    let target_path = target.split(['?', '#']).next().unwrap_or("");
    let (status, page, result) = if target_path != path {
        ("404 Not Found", "Not found.".to_string(), None)
    } else {
        match classify(&redirect_params(target), state) {
            Redirect::Nothing => ("404 Not Found", "Not found.".to_string(), None),
            Redirect::WrongState => (
                "400 Bad Request",
                "This sign-in link does not belong to the login that is waiting.".to_string(),
                None,
            ),
            Redirect::Error(error) => (
                "200 OK",
                format!("Sign-in failed ({error}). You can close this tab."),
                Some(Err(format!("the server refused the sign-in: {error}"))),
            ),
            Redirect::Code(code) => (
                "200 OK",
                "Signed in. You can close this tab and return to the terminal.".to_string(),
                Some(Ok(code)),
            ),
        }
    };
    let body = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Oscar</title></head>\
         <body><p>{page}</p></body></html>"
    );
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    if let Some(result) = result {
        let _ = tx.send(result).await;
    }
    Ok(())
}

/// The device authorization grant (RFC 8628).
async fn device_flow(
    http: &reqwest::Client,
    meta: &Metadata,
    client: &ClientInfo,
    secret: Option<&str>,
    scope: Option<&str>,
    options: &LoginOptions,
) -> Result<Tokens, String> {
    let endpoint = meta
        .device_authorization_endpoint
        .as_deref()
        .ok_or("the server offers no device sign-in")?;
    let mut form = vec![("resource".to_string(), meta.resource.clone())];
    if let Some(scope) = scope {
        form.push(("scope".to_string(), scope.to_string()));
    }
    let request = http.post(endpoint).header("Accept", "application/json");
    let request = client_auth(request, &mut form, client, secret);
    let response = request
        .form(&form)
        .send()
        .await
        .map_err(|e| format!("device sign-in failed: {}", describe(e)))?;
    let status = response.status();
    let answer: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        return Err(match error_code(&answer) {
            Some(code) => format!("device sign-in was refused: {code}"),
            None => format!("device sign-in failed: HTTP {status}"),
        });
    }
    let text = |key: &str| answer.get(key).and_then(Value::as_str).map(String::from);
    let device_code = text("device_code").ok_or("the device answer has no device_code")?;
    let user_code = text("user_code").ok_or("the device answer has no user_code")?;
    let uri = text("verification_uri")
        .or_else(|| text("verification_url"))
        .ok_or("the device answer has no verification_uri")?;
    let seconds = |key: &str| match answer.get(key) {
        Some(Value::Number(n)) => n.as_u64(),
        Some(Value::String(s)) => s.parse().ok(),
        _ => None,
    };
    let expires_in = Duration::from_secs(seconds("expires_in").unwrap_or(600).max(1));
    let mut interval = Duration::from_secs(seconds("interval").unwrap_or(5)).max(options.min_poll);
    (options.notify)(Notice::DeviceCode {
        uri,
        code: user_code,
        complete: text("verification_uri_complete"),
    });

    let deadline = tokio::time::Instant::now() + expires_in.min(options.timeout);
    loop {
        if tokio::time::Instant::now() + interval > deadline {
            return Err("the device code expired before the sign-in was approved".into());
        }
        tokio::time::sleep(interval).await;
        let mut form = vec![
            ("grant_type".to_string(), DEVICE_GRANT.to_string()),
            ("device_code".to_string(), device_code.clone()),
            ("resource".to_string(), meta.resource.clone()),
        ];
        let request = http
            .post(&meta.token_endpoint)
            .header("Accept", "application/json");
        let request = client_auth(request, &mut form, client, secret);
        let response = match request.form(&form).send().await {
            Ok(r) => r,
            Err(e) if e.is_timeout() => {
                interval *= 2;
                continue;
            }
            Err(e) => return Err(format!("device sign-in failed: {}", describe(e))),
        };
        let status = response.status();
        let body: Value = response.json().await.unwrap_or(Value::Null);
        if status.is_success() {
            return parse_tokens(&body)
                .ok_or_else(|| "the token answer has no access token".into());
        }
        match error_code(&body).as_deref() {
            Some("authorization_pending") => continue,
            Some("slow_down") => interval += Duration::from_secs(5),
            Some("access_denied") => return Err("the sign-in was declined".into()),
            Some("expired_token") => {
                return Err("the device code expired; run the login again".into());
            }
            Some(code) => return Err(format!("device sign-in failed: {code}")),
            None => return Err(format!("device sign-in failed: HTTP {status}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_challenge_parameters() {
        let header = r#"Bearer error="invalid_token", resource_metadata="https://x/.well-known/oauth-protected-resource/mcp", scope="read write""#;
        assert_eq!(
            challenge_param(header, "resource_metadata").as_deref(),
            Some("https://x/.well-known/oauth-protected-resource/mcp")
        );
        assert_eq!(
            challenge_param(header, "scope").as_deref(),
            Some("read write")
        );
        assert_eq!(challenge_param("Bearer realm=x", "scope"), None);
    }

    #[test]
    fn metadata_urls_follow_rfc8414_and_openid() {
        let urls = metadata_urls(&Url::parse("https://as.example/tenant1").unwrap());
        assert_eq!(
            urls,
            vec![
                "https://as.example/.well-known/oauth-authorization-server/tenant1",
                "https://as.example/.well-known/openid-configuration/tenant1",
                "https://as.example/tenant1/.well-known/openid-configuration",
            ]
        );
        let urls = metadata_urls(&Url::parse("https://as.example/").unwrap());
        assert_eq!(
            urls[0],
            "https://as.example/.well-known/oauth-authorization-server"
        );
    }

    #[test]
    fn pkce_challenge_is_the_s256_of_the_verifier() {
        let p = Pkce::new().unwrap();
        assert!(p.verifier.len() >= 43);
        let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(p.verifier.as_bytes()));
        assert_eq!(p.challenge, expected);
        assert_ne!(Pkce::new().unwrap().verifier, p.verifier);
    }

    #[test]
    fn pasted_redirects_are_checked_against_the_state() {
        let pasted = "http://127.0.0.1:5000/callback?code=abc&state=s1";
        assert!(
            matches!(classify(&redirect_params(pasted), "s1"), Redirect::Code(c) if c == "abc")
        );
        assert!(matches!(
            classify(&redirect_params(pasted), "s2"),
            Redirect::WrongState
        ));
        assert!(matches!(
            classify(&redirect_params("?code=abc&state=s1"), "s1"),
            Redirect::Code(_)
        ));
        assert!(matches!(
            classify(&redirect_params("hello"), "s1"),
            Redirect::Nothing
        ));
        assert!(matches!(
            classify(&redirect_params("error=access_denied&state=s1"), "s1"),
            Redirect::Error(e) if e == "access_denied"
        ));
    }

    #[test]
    fn only_safe_error_codes_are_shown() {
        assert_eq!(
            error_code(&json!({"error": "invalid_grant", "error_description": "token abc"})),
            Some("invalid_grant".into())
        );
        assert_eq!(error_code(&json!({"error": "Bad token: abc123"})), None);
    }

    #[test]
    fn secure_endpoints_only() {
        assert!(check_secure("x", "https://a.example/t").is_ok());
        assert!(check_secure("x", "http://127.0.0.1:9/t").is_ok());
        assert!(check_secure("x", "http://a.example/t").is_err());
    }
}

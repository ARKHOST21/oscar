//! The Slack Web API: JSON (or form) POSTs with the bot token, `ok: false`
//! turned into errors, and rate limits respected (a 429 waits its
//! `Retry-After`, then tries again). Socket Mode's `apps.connections.open`
//! is the one call made with the app-level token.

use oscar_core::Secret;
use serde_json::{Value, json};
use std::time::Duration;

pub const DEFAULT_API: &str = "https://slack.com/api";

const USER_AGENT: &str = concat!(
    "Oscar-Agent/",
    env!("CARGO_PKG_VERSION"),
    " (+https://gitlab.com/ArkHost/oscar-agent)"
);

/// How often a rate-limited call is tried in all.
const TRIES: usize = 4;

/// Slack's error codes for a token it does not take.
const AUTH_ERRORS: [&str; 7] = [
    "invalid_auth",
    "not_authed",
    "account_inactive",
    "token_revoked",
    "token_expired",
    "not_allowed_token_type",
    "missing_scope",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlackError {
    Missing(&'static str),
    /// A setting that cannot be used (a bot token where the app token
    /// belongs).
    Setting(String),
    Http(String),
    /// An HTTP status other than 200.
    Status {
        status: u16,
        message: String,
    },
    /// `ok: false`, with Slack's error code (and the scope it wanted, for
    /// `missing_scope`).
    Api(String),
    Decode(String),
}

impl std::fmt::Display for SlackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(name) => write!(f, "{name} is not set"),
            Self::Setting(why) => f.write_str(why),
            Self::Http(e) => write!(f, "slack: {e}"),
            Self::Status { status, message } => write!(f, "slack returned {status}: {message}"),
            Self::Api(code) => write!(f, "slack refused the request: {code}"),
            Self::Decode(e) => write!(f, "slack: unexpected response: {e}"),
        }
    }
}

impl std::error::Error for SlackError {}

impl SlackError {
    /// The token was refused, or lacks what the call needs: retrying
    /// cannot help.
    pub fn is_unauthorized(&self) -> bool {
        match self {
            Self::Api(code) => AUTH_ERRORS
                .iter()
                .any(|e| code == e || code.starts_with(&format!("{e} "))),
            Self::Status { status, .. } => matches!(status, 401 | 403),
            _ => false,
        }
    }

    /// Network trouble or Slack having a bad moment: worth trying again.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::Http(_) => true,
            Self::Status { status, .. } => *status >= 500 || *status == 429,
            Self::Api(code) => matches!(
                code.as_str(),
                "ratelimited"
                    | "internal_error"
                    | "fatal_error"
                    | "service_unavailable"
                    | "request_timeout"
            ),
            _ => false,
        }
    }

    /// Slack's error code, when it answered with one.
    pub fn code(&self) -> Option<&str> {
        match self {
            Self::Api(code) => Some(code.split(' ').next().unwrap_or(code)),
            _ => None,
        }
    }
}

/// The bot as `auth.test` names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotUser {
    /// The bot user's id (`U…`): what a mention of it carries.
    pub user_id: String,
    /// The bot's id (`B…`): what its own messages carry as `bot_id`.
    pub bot_id: Option<String>,
    /// The bot user's name.
    pub name: String,
    /// The workspace's name.
    pub team: String,
}

/// What a POST carries.
enum Body<'a> {
    Json(&'a Value),
    Form(&'a [(&'a str, String)]),
}

pub struct SlackApi {
    base: String,
    bot: Secret,
    /// The app-level token (`xapp-…`) Socket Mode connects with.
    app: Option<Secret>,
    http: reqwest::Client,
    /// `SLACK_PROXY`, for the Socket Mode websocket too.
    proxy: Option<Secret>,
}

impl SlackApi {
    pub fn new(base: impl Into<String>, bot_token: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            bot: Secret::new(bot_token.into().trim()),
            app: None,
            http: oscar_net::client(),
            proxy: None,
        }
    }

    /// The app-level token Socket Mode connects with.
    pub fn with_app_token(mut self, token: impl Into<String>) -> Self {
        let token = token.into();
        self.app = Some(Secret::new(token.trim()));
        self
    }

    /// `SLACK_BOT_TOKEN` (required), `SLACK_APP_TOKEN` (for Socket Mode),
    /// `SLACK_API_URL` (default: Slack's Web API) and `SLACK_PROXY`, through
    /// `get`. A token of the wrong kind is refused here, with what to use.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Result<Self, SlackError> {
        let bot = get("SLACK_BOT_TOKEN").ok_or(SlackError::Missing("SLACK_BOT_TOKEN"))?;
        if bot.trim().starts_with("xapp-") {
            return Err(SlackError::Setting(
                "SLACK_BOT_TOKEN holds an app-level token (xapp-…): the bot token is the \
                 xoxb-… one under OAuth & Permissions; the xapp-… token goes in SLACK_APP_TOKEN"
                    .into(),
            ));
        }
        let base = get("SLACK_API_URL").unwrap_or_else(|| DEFAULT_API.to_string());
        let mut api = Self::new(base, bot);
        if let Some(app) = get("SLACK_APP_TOKEN") {
            if app.trim().starts_with("xox") {
                return Err(SlackError::Setting(
                    "SLACK_APP_TOKEN holds a bot or user token (xox…-…): Socket Mode needs the \
                     app-level token (xapp-…) from Basic Information, App-Level Tokens, with \
                     the connections:write scope"
                        .into(),
                ));
            }
            api = api.with_app_token(app);
        }
        match get("SLACK_PROXY") {
            Some(proxy) => api.with_proxy(&proxy),
            None => Ok(api),
        }
    }

    /// Web API calls and the Socket Mode websocket through `proxy`
    /// (`http://`, `https://` for API calls only, `socks5://`,
    /// `socks5h://`). The URL never shows up in an error.
    pub fn with_proxy(mut self, proxy: &str) -> Result<Self, SlackError> {
        oscar_gateway::check_proxy_url(proxy)
            .map_err(|why| SlackError::Setting(format!("SLACK_PROXY: {why}")))?;
        let all = reqwest::Proxy::all(proxy.trim())
            .map_err(|_| SlackError::Setting("SLACK_PROXY is not a usable proxy URL".into()))?;
        self.http = oscar_net::builder()
            .proxy(all)
            .build()
            .map_err(|_| SlackError::Setting("SLACK_PROXY could not be set up".into()))?;
        self.proxy = Some(Secret::new(proxy.trim()));
        Ok(self)
    }

    /// The proxy the websocket goes through, if any.
    pub(crate) fn proxy(&self) -> Option<&Secret> {
        self.proxy.as_ref()
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn has_app_token(&self) -> bool {
        self.app.is_some()
    }

    /// `text` without either token, then with key-shaped strings redacted.
    pub(crate) fn scrub(&self, text: &str) -> String {
        let mut text = text.to_string();
        for token in std::iter::once(&self.bot).chain(self.app.as_ref()) {
            let token = token.expose();
            if !token.is_empty() {
                text = text.replace(token, "<token>");
            }
        }
        oscar_core::redact(&text)
    }

    fn http_err(&self, e: reqwest::Error) -> SlackError {
        SlackError::Http(self.scrub(&e.without_url().to_string()))
    }

    /// POST `method` with `token`; a 429 waits `Retry-After` (at most a
    /// minute) and tries again, up to [`TRIES`] times in all.
    async fn post(
        &self,
        method: &str,
        token: &Secret,
        body: Body<'_>,
    ) -> Result<Value, SlackError> {
        let url = format!("{}/{method}", self.base);
        let mut tries = 0;
        loop {
            tries += 1;
            let request = self
                .http
                .post(&url)
                .header("User-Agent", USER_AGENT)
                .bearer_auth(token.expose())
                .timeout(Duration::from_secs(30));
            let request = match &body {
                Body::Json(value) => request
                    .header("Content-Type", "application/json; charset=utf-8")
                    .body(value.to_string()),
                Body::Form(fields) => request.form(fields),
            };
            let response = request.send().await.map_err(|e| self.http_err(e))?;
            let status = response.status().as_u16();
            if status == 429 && tries < TRIES {
                let wait = response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .unwrap_or(1)
                    .clamp(1, 60);
                tokio::time::sleep(Duration::from_secs(wait)).await;
                continue;
            }
            let text = response.text().await.map_err(|e| self.http_err(e))?;
            if status != 200 {
                return Err(SlackError::Status {
                    status,
                    message: self.scrub(&text.chars().take(200).collect::<String>()),
                });
            }
            let value: Value = serde_json::from_str(&text)
                .map_err(|e| SlackError::Decode(format!("{method}: {e}")))?;
            if value["ok"].as_bool() != Some(true) {
                let code = value["error"].as_str().unwrap_or("unknown_error");
                let code = match value["needed"].as_str() {
                    Some(scope) if code == "missing_scope" => format!("{code} (needs {scope})"),
                    _ => code.to_string(),
                };
                return Err(SlackError::Api(self.scrub(&code)));
            }
            return Ok(value);
        }
    }

    /// A Web API method with a JSON body, as the bot.
    pub async fn call(&self, method: &str, body: &Value) -> Result<Value, SlackError> {
        self.post(method, &self.bot, Body::Json(body)).await
    }

    /// A Web API method with a form body, as the bot (the methods that take
    /// no JSON: `files.*`).
    pub async fn call_form(
        &self,
        method: &str,
        form: &[(&str, String)],
    ) -> Result<Value, SlackError> {
        self.post(method, &self.bot, Body::Form(form)).await
    }

    /// Who the bot token belongs to.
    pub async fn auth_test(&self) -> Result<BotUser, SlackError> {
        let value = self.call_form("auth.test", &[]).await?;
        let user_id = value["user_id"]
            .as_str()
            .ok_or_else(|| SlackError::Decode("auth.test: no user_id".into()))?
            .to_string();
        Ok(BotUser {
            user_id,
            bot_id: value["bot_id"].as_str().map(str::to_string),
            name: value["user"].as_str().unwrap_or("oscar").to_string(),
            team: value["team"].as_str().unwrap_or_default().to_string(),
        })
    }

    /// `user`'s display name (`users.info`, scope `users:read`): the
    /// profile's display name, else the real name, else the user name.
    pub async fn user_name(&self, user: &str) -> Result<Option<String>, SlackError> {
        let value = self
            .call_form("users.info", &[("user", user.to_string())])
            .await?;
        let found = &value["user"];
        let profile = &found["profile"];
        Ok([
            &profile["display_name"],
            &profile["real_name"],
            &found["real_name"],
            &found["name"],
        ]
        .into_iter()
        .find_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()))
        .map(str::to_string))
    }

    /// A fresh Socket Mode websocket URL (`apps.connections.open`, with the
    /// app-level token).
    pub async fn open_connection(&self) -> Result<String, SlackError> {
        let app = self
            .app
            .as_ref()
            .ok_or(SlackError::Missing("SLACK_APP_TOKEN"))?;
        let value = self
            .post("apps.connections.open", app, Body::Form(&[]))
            .await?;
        value["url"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| SlackError::Decode("apps.connections.open: no url".into()))
    }

    /// `chat.postMessage`; the new message's `ts`.
    pub async fn post_message(&self, body: &Value) -> Result<String, SlackError> {
        let value = self.call("chat.postMessage", body).await?;
        Ok(value["ts"].as_str().unwrap_or_default().to_string())
    }

    /// `chat.update` of the message `ts` in `channel` with `body`'s fields.
    pub async fn update(&self, channel: &str, ts: &str, body: &Value) -> Result<(), SlackError> {
        let mut body = body.clone();
        body["channel"] = channel.into();
        body["ts"] = ts.into();
        self.call("chat.update", &body).await.map(|_| ())
    }

    pub async fn delete(&self, channel: &str, ts: &str) -> Result<(), SlackError> {
        self.call("chat.delete", &json!({ "channel": channel, "ts": ts }))
            .await
            .map(|_| ())
    }

    /// A message only `user` sees, in `channel` (in `thread_ts` when set).
    pub async fn ephemeral(
        &self,
        channel: &str,
        user: &str,
        text: &str,
        thread_ts: Option<&str>,
    ) -> Result<(), SlackError> {
        let mut body = json!({ "channel": channel, "user": user, "text": text });
        if let Some(thread) = thread_ts {
            body["thread_ts"] = thread.into();
        }
        self.call("chat.postEphemeral", &body).await.map(|_| ())
    }

    /// Add (or remove) the bot's reaction `name` on a message. One that is
    /// already there (or already gone) is not an error.
    pub async fn reaction(
        &self,
        channel: &str,
        ts: &str,
        name: &str,
        add: bool,
    ) -> Result<(), SlackError> {
        let method = if add {
            "reactions.add"
        } else {
            "reactions.remove"
        };
        let body = json!({ "channel": channel, "timestamp": ts, "name": name });
        match self.call(method, &body).await {
            Ok(_) => Ok(()),
            Err(e) if matches!(e.code(), Some("already_reacted" | "no_reaction")) => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Upload `bytes` as `name` and share it in `channel` (in `thread_ts`
    /// when set): `files.getUploadURLExternal`, the bytes to the URL it
    /// gives (without the token), then `files.completeUploadExternal`.
    /// The file's id.
    pub async fn upload(
        &self,
        channel: &str,
        thread_ts: Option<&str>,
        name: &str,
        bytes: &[u8],
    ) -> Result<String, SlackError> {
        let ticket = self
            .call_form(
                "files.getUploadURLExternal",
                &[
                    ("filename", name.to_string()),
                    ("length", bytes.len().to_string()),
                ],
            )
            .await?;
        let (Some(url), Some(file)) = (ticket["upload_url"].as_str(), ticket["file_id"].as_str())
        else {
            return Err(SlackError::Decode(
                "files.getUploadURLExternal: no upload_url".into(),
            ));
        };
        if !url.starts_with("https://") && !url.starts_with(&self.base_origin()) {
            return Err(SlackError::Decode(
                "files.getUploadURLExternal: the upload URL is not https".into(),
            ));
        }
        let response = self
            .http
            .post(url)
            .header("User-Agent", USER_AGENT)
            .header("Content-Type", "application/octet-stream")
            .timeout(Duration::from_secs(300))
            .body(bytes.to_vec())
            .send()
            .await
            .map_err(|e| self.http_err(e))?;
        if !response.status().is_success() {
            return Err(SlackError::Status {
                status: response.status().as_u16(),
                message: "the file upload failed".into(),
            });
        }
        let files = json!([{ "id": file, "title": name }]).to_string();
        let mut form = vec![("files", files), ("channel_id", channel.to_string())];
        if let Some(thread) = thread_ts {
            form.push(("thread_ts", thread.to_string()));
        }
        self.call_form("files.completeUploadExternal", &form)
            .await?;
        Ok(file.to_string())
    }

    /// `scheme://host[:port]` of the API base (the fake Slack in tests
    /// serves uploads over plain HTTP on its own host).
    fn base_origin(&self) -> String {
        let (scheme, rest) = self.base.split_once("://").unwrap_or(("https", &self.base));
        let host = rest.split('/').next().unwrap_or("");
        format!("{scheme}://{host}/")
    }

    /// A file's bytes (`url_private_download`), with the bot token, up to
    /// `limit` bytes. The caller checks the URL is Slack's. `html`: the file
    /// is an HTML page itself (its declared type), so an HTML answer is the
    /// file, not Slack's sign-in page.
    pub async fn download(&self, url: &str, limit: u64, html: bool) -> Result<Vec<u8>, SlackError> {
        let mut response = self
            .http
            .get(url)
            .header("User-Agent", USER_AGENT)
            .bearer_auth(self.bot.expose())
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(|e| self.http_err(e))?;
        if !response.status().is_success() {
            return Err(SlackError::Status {
                status: response.status().as_u16(),
                message: "file download failed".into(),
            });
        }
        // Slack answers a request it does not authorise with its sign-in
        // page, not an error.
        if !html
            && response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.starts_with("text/html"))
        {
            return Err(SlackError::Status {
                status: 403,
                message: "file download refused (add the files:read scope)".into(),
            });
        }
        if response.content_length().is_some_and(|len| len > limit) {
            return Err(SlackError::Decode(format!(
                "the file is larger than {limit} bytes"
            )));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| self.http_err(e))? {
            bytes.extend_from_slice(&chunk);
            if bytes.len() as u64 > limit {
                return Err(SlackError::Decode(format!(
                    "the file is larger than {limit} bytes"
                )));
            }
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn tokens_of_the_wrong_kind_are_refused_with_what_to_use() {
        let err = SlackApi::from_lookup(&lookup(&[])).err().unwrap();
        assert_eq!(err, SlackError::Missing("SLACK_BOT_TOKEN"));
        // Fake tokens, split so code scanners don't take the fake for a real token.
        let swapped = lookup(&[("SLACK_BOT_TOKEN", concat!("xap", "p-1-A1-1-abc"))]);
        let err = SlackApi::from_lookup(&swapped).err().unwrap().to_string();
        assert!(err.contains("SLACK_APP_TOKEN"), "{err}");
        let swapped = lookup(&[
            ("SLACK_BOT_TOKEN", concat!("xox", "b-1-2-abc")),
            ("SLACK_APP_TOKEN", concat!("xox", "b-1-2-abc")),
        ]);
        let err = SlackApi::from_lookup(&swapped).err().unwrap().to_string();
        assert!(err.contains("connections:write"), "{err}");
        let good = lookup(&[
            ("SLACK_BOT_TOKEN", concat!("xox", "b-1-2-abc")),
            ("SLACK_APP_TOKEN", concat!("xap", "p-1-A1-1-abc")),
            ("SLACK_API_URL", "http://127.0.0.1:9/api/"),
        ]);
        let api = SlackApi::from_lookup(&good).unwrap();
        assert!(api.has_app_token());
        assert_eq!(api.base(), "http://127.0.0.1:9/api");
        assert_eq!(api.base_origin(), "http://127.0.0.1:9/");
    }

    #[test]
    fn errors_never_carry_the_tokens() {
        // Fake tokens, split so code scanners don't take the fake for a real token.
        let bot = concat!("xox", "b-111-222-secretsecret");
        let app = concat!("xap", "p-1-A1-333-appsecretappsecret");
        let api = SlackApi::new(DEFAULT_API, bot).with_app_token(app);
        let text = api.scrub(&format!("bad {bot} and {app}"));
        assert!(!text.contains("secretsecret"), "{text}");
        assert!(!text.contains("appsecret"), "{text}");
    }

    #[test]
    fn auth_errors_are_told_from_passing_trouble() {
        assert!(SlackError::Api("invalid_auth".into()).is_unauthorized());
        assert!(SlackError::Api("missing_scope (needs chat:write)".into()).is_unauthorized());
        assert!(!SlackError::Api("channel_not_found".into()).is_unauthorized());
        assert!(SlackError::Api("ratelimited".into()).is_transient());
        assert!(SlackError::Http("reset".into()).is_transient());
        assert_eq!(
            SlackError::Api("missing_scope (needs chat:write)".into()).code(),
            Some("missing_scope")
        );
    }
}

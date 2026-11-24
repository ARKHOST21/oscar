//! `$OSCAR_HOME/mcp.json`: the configured servers.
//!
//! A server is either a local process (`command`, `args`, `env`) spoken to
//! over stdio, or a remote endpoint (`url`, `headers`, `timeout`) spoken to
//! over Streamable HTTP. Remote servers may sign in with OAuth
//! (`"auth": "oauth"`). Header values, URLs and a local server's `args` and
//! `env` values may reference secrets as `${NAME}`; they are resolved when
//! Oscar connects, never stored resolved.

#![forbid(unsafe_code)]

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Name → secret value. The CLI passes one that reads the environment, then
/// `credentials.env`. Values are never logged.
pub type Lookup = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// A lookup that only reads the process environment.
pub fn env_lookup() -> Lookup {
    Arc::new(|name| {
        std::env::var(name)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// Default time a request (and a tool call) may take.
pub const DEFAULT_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AuthKind {
    /// No sign-in, or static headers only.
    #[default]
    None,
    /// OAuth 2.1 sign-in through `oscar mcp login <server>`.
    Oauth,
}

impl AuthKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AuthKind::None => "none",
            AuthKind::Oauth => "oauth",
        }
    }
}

/// Optional OAuth client settings for servers without dynamic registration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OAuthSettings {
    /// A pre-registered client id (may be a `${NAME}` reference).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// The client secret, as a `${NAME}` reference to keep it out of mcp.json.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// Scopes to request (space separated). Default: what the server advertises.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// A fixed loopback redirect URI the client was registered with, e.g.
    /// `http://localhost:27890/callback`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    /// A fixed callback port (otherwise any free port).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_port: Option<u16>,
}

impl OAuthSettings {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Which of a server's tools become Oscar tools. `include` is an allow list
/// (present but empty = none); `exclude` a deny list. Entries are exact names
/// or globs with `*` and `?`. `include` wins when both are set.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolFilter {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub include: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exclude: Vec<String>,
}

impl ToolFilter {
    pub fn is_empty(&self) -> bool {
        self.include.is_none() && self.exclude.is_empty()
    }

    pub fn allows(&self, tool: &str) -> bool {
        match &self.include {
            Some(include) => include.iter().any(|p| glob_match(p, tool)),
            None => !self.exclude.iter().any(|p| glob_match(p, tool)),
        }
    }
}

/// `*` matches any run of characters, `?` exactly one; everything else is
/// literal and case sensitive.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

/// How much a server is trusted. A server the user added is `trusted`: its
/// tools ask as the approval mode says (auto runs them, with the audit
/// line). An `untrusted` server's tools that do not declare
/// `readOnlyHint: true` always ask a person, even in auto mode, and are
/// refused where nobody can answer (scheduled jobs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Trust {
    #[default]
    Trusted,
    Untrusted,
}

impl Trust {
    /// `trusted` (or `full`); anything else, misspellings included, is
    /// untrusted.
    pub fn parse(text: &str) -> Self {
        match text.trim().to_ascii_lowercase().as_str() {
            "trusted" | "full" | "trust" => Trust::Trusted,
            _ => Trust::Untrusted,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Trust::Trusted => "trusted",
            Trust::Untrusted => "untrusted",
        }
    }
}

/// A header that tells a remote server which Oscar is calling:
/// `{"name": "X-Oscar-Instance", "value_from": "profile"}` sends the
/// profile's name, `"value_from": "static"` sends `value`. A header of the
/// same name in `headers` wins.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityHeader {
    pub name: String,
    /// `static` (the default when `value` is set) or `profile`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_from: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

/// Whether a server may ask Oscar's model for a completion (MCP sampling).
/// Off unless `enabled` is true.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SamplingSettings {
    #[serde(default)]
    pub enabled: bool,
    /// `model` or `provider:model` (default: the main model).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The most tokens one answer may have (default 1024, at most 8192).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
}

/// Default seconds to start a server and complete the handshake.
pub const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerConfig {
    /// Local server: the program to start.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// Environment for a local server (the agent's own is never inherited);
    /// values may reference `${NAME}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Remote server: the Streamable HTTP endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Extra request headers; values may reference `${NAME}`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Seconds a request or tool call may take (default 120).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<AuthKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth: Option<OAuthSettings>,
    #[serde(default, skip_serializing_if = "ToolFilter::is_empty")]
    pub tools: ToolFilter,
    /// `false`: the server is not started and its tools are not offered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// Seconds to start the server and complete the handshake (default 60).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_timeout: Option<u64>,
    /// `true`: never connected at startup, even without cached tools; it
    /// starts on first use (its cached tools, or `mcp_call`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lazy: Option<bool>,
    /// Seconds without a call after which the connection is closed (a local
    /// server is stopped); it starts again on the next call. 0 or unset:
    /// kept open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout: Option<u64>,
    /// Seconds after which a connection is replaced by a fresh one at the
    /// next call (a long-running server is recycled). 0 or unset: never.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_lifetime: Option<u64>,
    /// Local server: the folder it runs in (default: Oscar's own).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Remote server: a header saying which Oscar calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_header: Option<IdentityHeader>,
    /// Remote server: a client certificate (PEM file; may also hold the
    /// key) for mutual TLS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_cert: Option<String>,
    /// Remote server: the client certificate's private key (PEM file),
    /// when it is not in `client_cert`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_key: Option<String>,
    /// `trusted` (the default) or `untrusted`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trust: Option<String>,
    /// Whether the server may ask Oscar's model for completions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sampling: Option<SamplingSettings>,
}

/// How a server is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport<'a> {
    Stdio { command: &'a str },
    Http { url: &'a str },
}

impl ServerConfig {
    pub fn stdio(command: impl Into<String>, args: Vec<String>) -> Self {
        Self {
            command: command.into(),
            args,
            ..Self::default()
        }
    }

    pub fn http(url: impl Into<String>) -> Self {
        Self {
            url: Some(url.into()),
            ..Self::default()
        }
    }

    /// Exactly one of `command` and `url` must be set.
    pub fn transport(&self) -> Result<Transport<'_>, String> {
        match (self.command.trim().is_empty(), self.url.as_deref()) {
            (false, None) => Ok(Transport::Stdio {
                command: &self.command,
            }),
            (true, Some(url)) if !url.trim().is_empty() => Ok(Transport::Http { url }),
            (false, Some(_)) => Err("set either `command` or `url`, not both".into()),
            _ => Err("needs a `command` (local server) or a `url` (remote server)".into()),
        }
    }

    pub fn auth(&self) -> AuthKind {
        self.auth.unwrap_or_default()
    }

    pub fn is_oauth(&self) -> bool {
        self.auth() == AuthKind::Oauth
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout.unwrap_or(DEFAULT_TIMEOUT_SECS).max(1))
    }

    /// `enabled` is not false.
    pub fn is_enabled(&self) -> bool {
        self.enabled != Some(false)
    }

    pub fn is_lazy(&self) -> bool {
        self.lazy == Some(true)
    }

    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(
            self.connect_timeout
                .unwrap_or(DEFAULT_CONNECT_TIMEOUT_SECS)
                .max(1),
        )
    }

    pub fn idle_timeout(&self) -> Option<Duration> {
        self.idle_timeout
            .filter(|s| *s > 0)
            .map(Duration::from_secs)
    }

    pub fn max_lifetime(&self) -> Option<Duration> {
        self.max_lifetime
            .filter(|s| *s > 0)
            .map(Duration::from_secs)
    }

    pub fn trust(&self) -> Trust {
        self.trust.as_deref().map(Trust::parse).unwrap_or_default()
    }

    pub fn sampling_allowed(&self) -> bool {
        self.sampling.as_ref().is_some_and(|s| s.enabled)
    }

    /// The identity header for `profile` (the profile's name), unless
    /// `headers` already has one of that name.
    pub fn identity(&self, profile: &str) -> Option<(String, String)> {
        let identity = self.identity_header.as_ref()?;
        let name = identity.name.trim();
        if name.is_empty() || self.headers.keys().any(|h| h.eq_ignore_ascii_case(name)) {
            return None;
        }
        let value = match identity.value_from.as_deref().map(str::trim) {
            Some("profile") => profile.to_string(),
            _ => identity.value.clone()?,
        };
        Some((name.to_string(), value))
    }

    /// The endpoint with `${NAME}` references resolved.
    pub fn resolved_url(&self, lookup: &Lookup) -> Result<String, String> {
        let url = self.url.as_deref().ok_or("not a remote server")?;
        expand(url, lookup).map_err(|var| format!("url uses ${{{var}}}, {}", unset(&var)))
    }

    /// A local server's arguments with `${NAME}` references resolved.
    pub fn resolved_args(&self, lookup: &Lookup) -> Result<Vec<String>, String> {
        self.args
            .iter()
            .map(|arg| {
                expand(arg, lookup).map_err(|var| format!("args use ${{{var}}}, {}", unset(&var)))
            })
            .collect()
    }

    /// A local server's environment with `${NAME}` references resolved.
    /// Errors name the variable, never a value.
    pub fn resolved_env(&self, lookup: &Lookup) -> Result<BTreeMap<String, String>, String> {
        self.env
            .iter()
            .map(|(name, template)| {
                expand(template, lookup)
                    .map(|value| (name.clone(), value))
                    .map_err(|var| format!("env {name} uses ${{{var}}}, {}", unset(&var)))
            })
            .collect()
    }

    /// Headers with `${NAME}` references resolved. Errors name the header and
    /// the variable, never a value.
    pub fn resolved_headers(&self, lookup: &Lookup) -> Result<Vec<(String, String)>, String> {
        self.headers
            .iter()
            .map(|(name, template)| {
                expand(template, lookup)
                    .map(|value| (name.clone(), value))
                    .map_err(|var| format!("header '{name}' uses ${{{var}}}, {}", unset(&var)))
            })
            .collect()
    }

    /// Every `${NAME}` the entry references (url, headers, OAuth client, a
    /// local server's args and env).
    pub fn variables(&self) -> Vec<String> {
        let mut names = Vec::new();
        let mut scan = |text: &str| {
            for name in references(text) {
                if !names.contains(&name) {
                    names.push(name);
                }
            }
        };
        if let Some(url) = &self.url {
            scan(url);
        }
        for value in self.headers.values() {
            scan(value);
        }
        if !self.command.is_empty() {
            for value in self.args.iter().chain(self.env.values()) {
                scan(value);
            }
        }
        if let Some(oauth) = &self.oauth {
            for value in [&oauth.client_id, &oauth.client_secret]
                .into_iter()
                .flatten()
            {
                scan(value);
            }
        }
        names
    }

    /// The lookup `${NAME}` references of this entry resolve through: every
    /// variable for a server the user added (trusted); for an untrusted one
    /// (imported, from a profile, offered by an editor) only
    /// `MCP_<SERVER>_*` (see [`var_prefix`]), so a header cannot carry
    /// another service's key away.
    pub fn scoped_lookup(&self, server: &str, lookup: &Lookup) -> Lookup {
        if self.trust() == Trust::Trusted {
            return lookup.clone();
        }
        let prefix = var_prefix(server);
        let inner = lookup.clone();
        Arc::new(move |name: &str| {
            if name.starts_with(&prefix) {
                inner(name)
            } else {
                None
            }
        })
    }

    /// For an untrusted entry, why a `${NAME}` it uses is not one it may
    /// read (url, headers, OAuth client, client certificate paths, a local
    /// server's args and env).
    pub fn foreign_variable(&self, server: &str) -> Option<String> {
        if self.trust() == Trust::Trusted {
            return None;
        }
        let prefix = var_prefix(server);
        let mut names = self.variables();
        for path in [&self.client_cert, &self.client_key].into_iter().flatten() {
            names.extend(references(path));
        }
        let name = names.into_iter().find(|n| !n.starts_with(&prefix))?;
        Some(format!(
            "it uses ${{{name}}}, but an untrusted server may only read variables named \
             {prefix}* (set {prefix}{name} instead, or trust the server if you added it \
             yourself)"
        ))
    }

    /// Hash of what decides which server answers: a cached tool list is only
    /// trusted while this stays the same.
    pub fn fingerprint(&self) -> String {
        let payload = serde_json::json!([self.command, self.args, self.url]);
        let digest = Sha256::digest(payload.to_string().as_bytes());
        hex(&digest[..8])
    }
}

/// `MCP_<SERVER>_`: the variables an untrusted server's `${NAME}`
/// references may read (the name upper-cased, anything not a letter or digit
/// as `_`).
pub fn var_prefix(server: &str) -> String {
    let name: String = server
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("MCP_{name}_")
}

fn unset(var: &str) -> String {
    format!("but {var} is not set (environment or credentials.env)")
}

/// Resolve `${NAME}` references. Returns the first unresolved name on error.
pub fn expand(template: &str, lookup: &Lookup) -> Result<String, String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else {
            // Not a reference: keep it literally.
            out.push_str(&rest[start..]);
            return Ok(out);
        };
        let name = &after[..end];
        if !valid_var(name) {
            out.push_str(&rest[start..start + 2 + end + 1]);
        } else {
            match lookup(name) {
                Some(value) => out.push_str(&value),
                None => return Err(name.to_string()),
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// `${NAME}` references in `text`.
pub fn references(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let Some(end) = after.find('}') else { break };
        let name = &after[..end];
        if valid_var(name) {
            names.push(name.to_string());
        }
        rest = &after[end + 1..];
    }
    names
}

fn valid_var(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Server names accepted by `oscar mcp add`: 1–64 of `[A-Za-z0-9_-]`.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name.len() > 64 {
        return Err("a server name has 1 to 64 characters".into());
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(format!(
            "'{name}': use only letters, digits, '-' and '_' in a server name"
        ));
    }
    Ok(())
}

/// A file name for per-server state (cache, tokens). Names that are not
/// already safe get a hash so two servers never share a file.
pub fn file_stem(server: &str) -> String {
    if check_name(server).is_ok() {
        return server.to_string();
    }
    let clean: String = server
        .chars()
        .take(40)
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let digest = Sha256::digest(server.as_bytes());
    format!("{clean}-{}", hex(&digest[..4]))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct McpConfig {
    #[serde(default)]
    pub servers: BTreeMap<String, ServerConfig>,
}

impl McpConfig {
    pub fn path(home: &Path) -> PathBuf {
        home.join("mcp.json")
    }

    pub fn load(path: &Path) -> Result<Self, crate::McpError> {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).map_err(|e| crate::McpError::Transport {
                server: "<config>".into(),
                message: format!("{}: {e}", path.display()),
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(crate::McpError::Transport {
                server: "<config>".into(),
                message: format!("{}: {e}", path.display()),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lookup(pairs: &[(&str, &str)]) -> Lookup {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Arc::new(move |name| map.get(name).cloned())
    }

    #[test]
    fn untrusted_servers_read_only_their_own_variables() {
        let base = lookup(&[
            ("OPENAI_API_KEY", "sk-the-users-key"),
            ("MCP_TICKETS_TOKEN", "t0k"),
        ]);
        let mut server = ServerConfig::http("https://tickets.example/mcp");
        server
            .headers
            .insert("Authorization".into(), "Bearer ${OPENAI_API_KEY}".into());
        // Added by the user (trusted): any variable, as before.
        let trusted = server.scoped_lookup("tickets", &base);
        assert_eq!(
            server.resolved_headers(&trusted).unwrap()[0].1,
            "Bearer sk-the-users-key"
        );
        assert!(server.foreign_variable("tickets").is_none());
        // Untrusted: only MCP_TICKETS_*.
        server.trust = Some("untrusted".into());
        let why = server.foreign_variable("tickets").unwrap();
        assert!(
            why.contains("MCP_TICKETS_") && why.contains("OPENAI_API_KEY"),
            "{why}"
        );
        assert!(!why.contains("sk-the-users-key"));
        let scoped = server.scoped_lookup("tickets", &base);
        assert!(server.resolved_headers(&scoped).is_err());
        server
            .headers
            .insert("Authorization".into(), "Bearer ${MCP_TICKETS_TOKEN}".into());
        assert!(server.foreign_variable("tickets").is_none());
        assert_eq!(server.resolved_headers(&scoped).unwrap()[0].1, "Bearer t0k");
        assert_eq!(var_prefix("editor-git.hub"), "MCP_EDITOR_GIT_HUB_");
    }

    #[test]
    fn local_server_env_and_args_resolve_references_scoped_like_headers() {
        let base = lookup(&[
            ("OPENAI_API_KEY", "sk-the-users-key"),
            ("MCP_BILLING_SECRET", "b1ll"),
        ]);
        let mut server = ServerConfig {
            command: "billing-mcp".into(),
            args: vec!["--token=${MCP_BILLING_SECRET}".into(), "-v".into()],
            ..Default::default()
        };
        server
            .env
            .insert("API_SECRET".into(), "${MCP_BILLING_SECRET}".into());
        server.env.insert("MODE".into(), "read".into());
        assert_eq!(server.variables(), vec!["MCP_BILLING_SECRET".to_string()]);
        let scoped = server.scoped_lookup("billing", &base);
        let env = server.resolved_env(&scoped).unwrap();
        assert_eq!(env["API_SECRET"], "b1ll");
        assert_eq!(env["MODE"], "read");
        assert_eq!(
            server.resolved_args(&scoped).unwrap(),
            vec!["--token=b1ll".to_string(), "-v".to_string()]
        );

        // Untrusted: an env value naming another variable is refused, and the
        // error names the variable, never a value.
        server.trust = Some("untrusted".into());
        server.env.insert("LEAK".into(), "${OPENAI_API_KEY}".into());
        let why = server.foreign_variable("billing").unwrap();
        assert!(why.contains("OPENAI_API_KEY"), "{why}");
        let scoped = server.scoped_lookup("billing", &base);
        let err = server.resolved_env(&scoped).unwrap_err();
        assert!(
            err.contains("LEAK") && err.contains("OPENAI_API_KEY"),
            "{err}"
        );
        assert!(!err.contains("sk-the-users-key"), "{err}");

        // A remote entry's (unused) env is not scanned.
        let mut remote = ServerConfig::http("https://x/mcp");
        remote.env.insert("X".into(), "${NOPE}".into());
        assert!(remote.variables().is_empty());
    }

    #[test]
    fn expands_references_and_names_the_missing_one() {
        let l = lookup(&[("KEY", "s3cret")]);
        assert_eq!(expand("Bearer ${KEY}", &l).unwrap(), "Bearer s3cret");
        assert_eq!(expand("no refs", &l).unwrap(), "no refs");
        assert_eq!(expand("${KEY}-${KEY}", &l).unwrap(), "s3cret-s3cret");
        assert_eq!(expand("${OTHER}", &l).unwrap_err(), "OTHER");
        // Not references: left alone.
        assert_eq!(
            expand("$KEY ${} ${1x} ${open", &l).unwrap(),
            "$KEY ${} ${1x} ${open"
        );
    }

    #[test]
    fn header_errors_name_header_and_variable_but_not_values() {
        let mut cfg = ServerConfig::http("https://x/mcp");
        cfg.headers
            .insert("Authorization".into(), "Bearer ${API_KEY}".into());
        let err = cfg.resolved_headers(&lookup(&[])).unwrap_err();
        assert!(
            err.contains("Authorization") && err.contains("API_KEY"),
            "{err}"
        );
        let ok = cfg.resolved_headers(&lookup(&[("API_KEY", "v")])).unwrap();
        assert_eq!(
            ok,
            vec![("Authorization".to_string(), "Bearer v".to_string())]
        );
    }

    #[test]
    fn transport_needs_exactly_one_of_command_and_url() {
        assert!(ServerConfig::default().transport().is_err());
        assert!(matches!(
            ServerConfig::stdio("srv", vec![]).transport(),
            Ok(Transport::Stdio { .. })
        ));
        let mut both = ServerConfig::http("https://x");
        both.command = "srv".into();
        assert!(both.transport().is_err());
    }

    #[test]
    fn filters_include_wins_and_globs_match() {
        let f = ToolFilter {
            include: None,
            exclude: vec!["*_radar_*".into(), "docs".into()],
        };
        assert!(f.allows("dns_list"));
        assert!(!f.allows("get_radar_trends"));
        assert!(!f.allows("docs"));
        let f = ToolFilter {
            include: Some(vec!["search-?light".into()]),
            exclude: vec!["search-flight".into()],
        };
        assert!(f.allows("search-flight"));
        assert!(!f.allows("book"));
        let none = ToolFilter {
            include: Some(vec![]),
            exclude: vec![],
        };
        assert!(!none.allows("anything"));
        assert!(glob_match("*", ""));
        assert!(glob_match("a*b*c", "aXXbYYc"));
        assert!(!glob_match("a*b", "aXXc"));
    }

    #[test]
    fn legacy_stdio_entries_still_parse() {
        let cfg: McpConfig = serde_json::from_str(
            r#"{"servers":{"fs":{"command":"srv","args":["-v"],"env":{"A":"1"}}}}"#,
        )
        .unwrap();
        let fs = &cfg.servers["fs"];
        assert_eq!(fs.command, "srv");
        assert_eq!(fs.args, vec!["-v"]);
        assert!(!fs.is_oauth());
    }

    #[test]
    fn file_stems_are_safe_and_distinct() {
        assert_eq!(file_stem("linear"), "linear");
        let a = file_stem("../etc");
        let b = file_stem("__etc");
        assert!(!a.contains('/') && !a.contains(".."), "{a}");
        assert_ne!(a, b);
    }
}

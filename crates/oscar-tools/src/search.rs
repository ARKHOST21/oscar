//! `web_search`: titles, URLs and snippets from a search backend.
//!
//! Every backend is optional. Which one answers is decided like this:
//!
//! 1. `OSCAR_WEB_BACKEND` (config `web_backend`) names one: exactly that
//!    backend is used, and an unusable choice is reported, never replaced.
//! 2. Otherwise the first keyed backend that is configured, in the order of
//!    [`Backend::KEYED`].
//! 3. Otherwise the keyless tier: public free endpoints (Exa, then Parallel)
//!    that need no account. `OSCAR_WEB_KEYLESS=off` (config `web_keyless`)
//!    turns it off, and then search is simply not available.
//!
//! DuckDuckGo needs no key either, but it is used only when chosen
//! (`web_backend = "duckduckgo"`): its results page is HTML meant for people,
//! so it is read as published, and a page without results (or a challenge)
//! is reported, never worked around. It is not part of the automatic keyless
//! tier, so a query never goes to it without that choice.
//!
//! A keyed backend's failure is returned as is: the query was meant for that
//! vendor and is not re-sent to another one. The keyless tier moves on to the
//! next vendor when one fails, since free tiers rate-limit.
//!
//! Keys are read from the lookup the CLI provides (environment, then
//! `credentials.env`). They are never part of an error message.

#![forbid(unsafe_code)]

use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::{Value, json};
use std::time::Duration;

const DEFAULT_LIMIT: usize = 5;
const MAX_LIMIT: usize = 20;
const SNIPPET_CHARS: usize = 400;
const TIMEOUT: Duration = Duration::from_secs(30);

pub const KEYLESS_EXA_URL: &str = "https://mcp.exa.ai/mcp";
pub const KEYLESS_PARALLEL_URL: &str = "https://search.parallel.ai/mcp";
/// DuckDuckGo's HTML results page (the `/html/` path is added).
pub const DUCKDUCKGO_URL: &str = "https://html.duckduckgo.com";

/// A search backend Oscar can talk to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Tavily,
    Exa,
    Parallel,
    Firecrawl,
    Brave,
    Searxng,
    /// Perplexity's Search API (`PERPLEXITY_API_KEY`).
    Perplexity,
    /// DuckDuckGo's HTML results page: no key, only when chosen.
    DuckDuckGo,
    /// The free public tier; see the module docs.
    Keyless,
}

impl Backend {
    /// Keyed backends in auto-detection order.
    pub const KEYED: [Backend; 7] = [
        Backend::Tavily,
        Backend::Exa,
        Backend::Parallel,
        Backend::Firecrawl,
        Backend::Brave,
        Backend::Searxng,
        Backend::Perplexity,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Tavily => "tavily",
            Self::Exa => "exa",
            Self::Parallel => "parallel",
            Self::Firecrawl => "firecrawl",
            Self::Brave => "brave",
            Self::Searxng => "searxng",
            Self::Perplexity => "perplexity",
            Self::DuckDuckGo => "duckduckgo",
            Self::Keyless => "keyless",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "tavily" => Some(Self::Tavily),
            "exa" => Some(Self::Exa),
            "parallel" => Some(Self::Parallel),
            "firecrawl" => Some(Self::Firecrawl),
            "brave" | "brave-free" | "brave_free" => Some(Self::Brave),
            "searxng" => Some(Self::Searxng),
            "perplexity" => Some(Self::Perplexity),
            "duckduckgo" | "ddg" | "duck-duck-go" => Some(Self::DuckDuckGo),
            "keyless" | "free" => Some(Self::Keyless),
            _ => None,
        }
    }

    /// The variable that makes a keyed backend usable.
    pub fn enabled_by(self) -> &'static str {
        match self {
            Self::Tavily => "TAVILY_API_KEY",
            Self::Exa => "EXA_API_KEY",
            Self::Parallel => "PARALLEL_API_KEY",
            Self::Firecrawl => "FIRECRAWL_API_KEY or FIRECRAWL_API_URL",
            Self::Brave => "BRAVE_SEARCH_API_KEY",
            Self::Searxng => "SEARXNG_URL",
            Self::Perplexity => "PERPLEXITY_API_KEY",
            Self::DuckDuckGo => "nothing (chosen with web_backend = \"duckduckgo\")",
            Self::Keyless => "nothing (on unless OSCAR_WEB_KEYLESS=off)",
        }
    }

    pub fn ids() -> String {
        let mut ids: Vec<&str> = Self::KEYED.iter().map(|b| b.id()).collect();
        ids.push(Self::DuckDuckGo.id());
        ids.push(Self::Keyless.id());
        ids.join(", ")
    }
}

/// Everything `web_search` needs, resolved once.
#[derive(Clone, Default)]
pub struct SearchConfig {
    /// The raw `web_backend` choice, if any.
    pub backend: Option<String>,
    pub keyless: bool,
    pub tavily_key: Option<String>,
    pub exa_key: Option<String>,
    pub parallel_key: Option<String>,
    pub firecrawl_key: Option<String>,
    pub firecrawl_url: Option<String>,
    pub brave_key: Option<String>,
    pub searxng_url: Option<String>,
    pub perplexity_key: Option<String>,
    pub tavily_base: String,
    pub exa_base: String,
    pub parallel_base: String,
    pub brave_base: String,
    pub perplexity_base: String,
    pub duckduckgo_base: String,
    pub keyless_exa_url: String,
    pub keyless_parallel_url: String,
}

impl std::fmt::Debug for SearchConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Keys are summarised as set/unset; never printed.
        let set = |v: &Option<String>| if v.is_some() { "set" } else { "unset" };
        f.debug_struct("SearchConfig")
            .field("backend", &self.backend)
            .field("keyless", &self.keyless)
            .field("tavily_key", &set(&self.tavily_key))
            .field("exa_key", &set(&self.exa_key))
            .field("parallel_key", &set(&self.parallel_key))
            .field("firecrawl_key", &set(&self.firecrawl_key))
            .field("firecrawl_url", &self.firecrawl_url)
            .field("brave_key", &set(&self.brave_key))
            .field("searxng_url", &self.searxng_url)
            .field("perplexity_key", &set(&self.perplexity_key))
            .finish()
    }
}

fn non_empty(v: Option<String>) -> Option<String> {
    v.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// `on`/`off` style switch; anything unrecognised keeps the default.
pub fn switch(value: Option<String>, default: bool) -> bool {
    match value.as_deref().map(|v| v.trim().to_ascii_lowercase()) {
        Some(v) if matches!(v.as_str(), "on" | "true" | "yes" | "1") => true,
        Some(v) if matches!(v.as_str(), "off" | "false" | "no" | "0") => false,
        _ => default,
    }
}

impl SearchConfig {
    /// `get` looks a name up (the CLI: environment, then `credentials.env`,
    /// then the matching `config.toml` key).
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let v = |name: &str| non_empty(get(name));
        let base = |name: &str, default: &str| {
            v(name)
                .unwrap_or_else(|| default.to_string())
                .trim_end_matches('/')
                .to_string()
        };
        Self {
            backend: v("OSCAR_WEB_BACKEND"),
            keyless: switch(v("OSCAR_WEB_KEYLESS"), true),
            tavily_key: v("TAVILY_API_KEY"),
            exa_key: v("EXA_API_KEY"),
            parallel_key: v("PARALLEL_API_KEY"),
            firecrawl_key: v("FIRECRAWL_API_KEY"),
            firecrawl_url: v("FIRECRAWL_API_URL").map(|u| u.trim_end_matches('/').to_string()),
            brave_key: v("BRAVE_SEARCH_API_KEY"),
            searxng_url: v("SEARXNG_URL").map(|u| u.trim_end_matches('/').to_string()),
            perplexity_key: v("PERPLEXITY_API_KEY"),
            tavily_base: base("TAVILY_BASE_URL", "https://api.tavily.com"),
            exa_base: base("EXA_BASE_URL", "https://api.exa.ai"),
            parallel_base: base("PARALLEL_BASE_URL", "https://api.parallel.ai"),
            brave_base: base(
                "BRAVE_SEARCH_BASE_URL",
                "https://api.search.brave.com/res/v1/web/search",
            ),
            perplexity_base: base("PERPLEXITY_BASE_URL", "https://api.perplexity.ai"),
            duckduckgo_base: base("DUCKDUCKGO_BASE_URL", DUCKDUCKGO_URL),
            keyless_exa_url: base("OSCAR_KEYLESS_EXA_URL", KEYLESS_EXA_URL),
            keyless_parallel_url: base("OSCAR_KEYLESS_PARALLEL_URL", KEYLESS_PARALLEL_URL),
        }
    }

    pub fn configured(&self, backend: Backend) -> bool {
        match backend {
            Backend::Tavily => self.tavily_key.is_some(),
            Backend::Exa => self.exa_key.is_some(),
            Backend::Parallel => self.parallel_key.is_some(),
            Backend::Firecrawl => self.firecrawl_key.is_some() || self.firecrawl_url.is_some(),
            Backend::Brave => self.brave_key.is_some(),
            Backend::Searxng => self.searxng_url.is_some(),
            Backend::Perplexity => self.perplexity_key.is_some(),
            // Nothing to configure: usable whenever it is chosen.
            Backend::DuckDuckGo => true,
            Backend::Keyless => self.keyless,
        }
    }
}

/// Which backend a search would use, decided without any network I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    Use(Backend),
    Unavailable { reason: String, hint: String },
}

pub fn plan(cfg: &SearchConfig) -> Plan {
    if let Some(raw) = &cfg.backend {
        let Some(backend) = Backend::parse(raw) else {
            return Plan::Unavailable {
                reason: format!("web_backend '{raw}' is not a search backend"),
                hint: format!("choose one of: {}", Backend::ids()),
            };
        };
        if cfg.configured(backend) {
            return Plan::Use(backend);
        }
        return Plan::Unavailable {
            reason: format!("web_backend is {} but it is not configured", backend.id()),
            hint: if backend == Backend::Keyless {
                "set OSCAR_WEB_KEYLESS=on (config web_keyless) or choose a keyed backend".into()
            } else {
                format!(
                    "set {} (credentials.env or the environment)",
                    backend.enabled_by()
                )
            },
        };
    }
    if let Some(backend) = Backend::KEYED.into_iter().find(|b| cfg.configured(*b)) {
        return Plan::Use(backend);
    }
    if cfg.keyless {
        return Plan::Use(Backend::Keyless);
    }
    Plan::Unavailable {
        reason: "no search backend is configured and the keyless tier is off".into(),
        hint: "set a provider key (e.g. TAVILY_API_KEY, BRAVE_SEARCH_API_KEY, SEARXNG_URL) \
               or turn the keyless tier back on (web_keyless = \"on\")"
            .into(),
    }
}

/// One search hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

fn clean(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max {
        collapsed
    } else {
        let mut cut: String = collapsed.chars().take(max).collect();
        cut.push('…');
        cut
    }
}

fn hit(title: &str, url: &str, snippet: &str) -> Option<Hit> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    Some(Hit {
        title: clean(title, 200),
        url: url.to_string(),
        snippet: clean(snippet, SNIPPET_CHARS),
    })
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn joined(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// Rows under `results` (or another array key) mapped to hits.
fn rows(data: &Value, key: &str, snippet: impl Fn(&Value) -> String) -> Vec<Hit> {
    data.get(key)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|r| hit(str_of(r, "title"), str_of(r, "url"), &snippet(r)))
                .collect()
        })
        .unwrap_or_default()
}

/// The text payload of an MCP `tools/call` reply, plain JSON or SSE framed.
pub fn mcp_text(body: &str) -> Result<String, String> {
    let mut envelopes: Vec<Value> = Vec::new();
    if let Ok(v) = serde_json::from_str::<Value>(body.trim()) {
        envelopes.push(v);
    } else {
        for line in body.lines() {
            if let Some(data) = line.strip_prefix("data:")
                && let Ok(v) = serde_json::from_str::<Value>(data.trim())
            {
                envelopes.push(v);
            }
        }
    }
    if envelopes.is_empty() {
        return Err("unrecognised MCP response".into());
    }
    for envelope in envelopes {
        if let Some(error) = envelope.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown error");
            return Err(format!("MCP error: {}", clean(message, 300)));
        }
        let Some(result) = envelope.get("result") else {
            continue;
        };
        let text: Vec<&str> = result
            .get("content")
            .and_then(Value::as_array)
            .map(|parts| {
                parts
                    .iter()
                    .filter(|p| p.get("type").and_then(Value::as_str).unwrap_or("text") == "text")
                    .filter_map(|p| p.get("text").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();
        let text = text.join("\n");
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(format!("tool error: {}", clean(&text, 300)));
        }
        return Ok(text);
    }
    Err("MCP response had no result".into())
}

/// Exa's keyless reply: `---`-separated blocks of `Title:`/`URL:`/`Highlights:`.
pub fn parse_exa_text(text: &str, limit: usize) -> Vec<Hit> {
    const LABELS: [&str; 5] = ["Title:", "URL:", "Highlights:", "Published:", "Author:"];
    let mut hits = Vec::new();
    for block in text.split("\n---\n") {
        let (mut title, mut url) = (String::new(), String::new());
        let mut highlights: Vec<&str> = Vec::new();
        let mut in_highlights = false;
        for line in block.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("Title:") {
                title = rest.trim().to_string();
            } else if let Some(rest) = line.strip_prefix("URL:") {
                url = rest.trim().to_string();
            } else if in_highlights
                && !line.is_empty()
                && !LABELS.iter().any(|l| line.starts_with(l))
            {
                highlights.push(line);
            }
            if LABELS.iter().any(|l| line.starts_with(l)) {
                in_highlights = line.starts_with("Highlights:");
            }
        }
        if let Some(h) = hit(&title, &url, &highlights.join(" ")) {
            hits.push(h);
        }
        if hits.len() >= limit {
            break;
        }
    }
    hits
}

/// The text of an HTML fragment: tags dropped, the common entities decoded,
/// whitespace collapsed.
fn html_text(fragment: &str) -> String {
    let mut out = String::with_capacity(fragment.len());
    let mut in_tag = false;
    for c in fragment.chars() {
        match c {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if in_tag => {}
            c => out.push(c),
        }
    }
    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&amp;", "&");
    decoded.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The value of attribute `name` in an HTML start tag (`<a … name="v" …>`).
fn attribute(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let start = tag.find(&needle)? + needle.len();
    let end = tag[start..].find('"')? + start;
    Some(tag[start..end].replace("&amp;", "&"))
}

/// A result link as DuckDuckGo writes it: its redirect
/// (`//duckduckgo.com/l/?uddg=<target>&…`) unwrapped to the target; a
/// direct http(s) link as is; anything else is not a result.
fn duckduckgo_target(href: &str) -> Option<String> {
    let absolute = if href.starts_with("//") {
        format!("https:{href}")
    } else {
        href.to_string()
    };
    let url = reqwest::Url::parse(&absolute).ok()?;
    if let Some((_, target)) = url.query_pairs().find(|(k, _)| k == "uddg") {
        let target = target.to_string();
        return (target.starts_with("http://") || target.starts_with("https://")).then_some(target);
    }
    let host = url.host_str().unwrap_or("");
    let own = host == "duckduckgo.com" || host.ends_with(".duckduckgo.com");
    (matches!(url.scheme(), "http" | "https") && !own).then_some(absolute)
}

/// Hits from DuckDuckGo's HTML results page. Ads are skipped. A page that
/// says there are no results gives none; a page that is not a results page
/// at all (a challenge, an error) is an error: it is reported, never worked
/// around.
pub fn parse_duckduckgo(html: &str, limit: usize) -> Result<Vec<Hit>, String> {
    const LINK: &str = "class=\"result__a\"";
    let mut hits = Vec::new();
    let starts: Vec<usize> = html.match_indices(LINK).map(|(at, _)| at).collect();
    for (n, &at) in starts.iter().enumerate() {
        // An ad: the result's container, just before its link, says so.
        let before = &html[..at];
        let container = before
            .rfind("<div class=\"result")
            .map(|from| &before[from..])
            .unwrap_or("");
        if container.contains("result--ad") {
            continue;
        }
        // The `<a` this class belongs to, up to the end of its start tag.
        let Some(open) = before.rfind("<a") else {
            continue;
        };
        let end = starts.get(n + 1).copied().unwrap_or(html.len());
        let block = &html[open..end];
        let Some(tag_end) = block.find('>') else {
            continue;
        };
        let Some(url) = attribute(&block[..tag_end], "href").and_then(|h| duckduckgo_target(&h))
        else {
            continue;
        };
        let rest = &block[tag_end + 1..];
        let title = rest
            .find("</a>")
            .map(|close| html_text(&rest[..close]))
            .unwrap_or_default();
        let snippet = rest
            .find("class=\"result__snippet\"")
            .and_then(|from| {
                let after = &rest[from..];
                let body = after.find('>')? + 1;
                let close = after[body..]
                    .find("</a>")
                    .or_else(|| after[body..].find("</div>"))?;
                Some(html_text(&after[body..body + close]))
            })
            .unwrap_or_default();
        if let Some(h) = hit(&title, &url, &snippet) {
            hits.push(h);
        }
        if hits.len() >= limit {
            break;
        }
    }
    if starts.is_empty() {
        let lower = html.to_ascii_lowercase();
        if lower.contains("class=\"no-results\"") || lower.contains("no results.") {
            return Ok(Vec::new());
        }
        return Err(
            "DuckDuckGo did not answer with a results page (it may be asking to check that a \
             person is searching); try again later or choose another web_backend"
                .into(),
        );
    }
    Ok(hits)
}

/// Rate-limit correlation id for Parallel's free tier: random per process,
/// never persisted, carries nothing about the user.
fn session_id() -> &'static str {
    static ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for byte in format!("{nanos}-{}", std::process::id()).bytes() {
            hash ^= byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        format!("{hash:016x}")
    })
}

pub struct WebSearch {
    cfg: SearchConfig,
    client: reqwest::Client,
}

impl WebSearch {
    pub fn new(cfg: SearchConfig) -> Self {
        let client = oscar_net::builder()
            .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
            .timeout(TIMEOUT)
            .build()
            .unwrap_or_default();
        Self { cfg, client }
    }

    pub fn config(&self) -> &SearchConfig {
        &self.cfg
    }

    /// Run a search. Returns the backend label that answered and the hits.
    pub async fn search(&self, query: &str, limit: usize) -> Result<(String, Vec<Hit>), String> {
        let limit = limit.clamp(1, MAX_LIMIT);
        match plan(&self.cfg) {
            Plan::Unavailable { reason, hint } => Err(format!("{reason}; {hint}")),
            Plan::Use(Backend::Keyless) => self.keyless(query, limit).await,
            Plan::Use(Backend::DuckDuckGo) => self
                .duckduckgo(query, limit)
                .await
                .map(|hits| (Backend::DuckDuckGo.id().to_string(), hits))
                .map_err(|e| format!("duckduckgo: {e}")),
            Plan::Use(backend) => {
                let hits = self
                    .keyed(backend, query, limit)
                    .await
                    .map_err(|e| format!("{}: {e}", backend.id()))?;
                Ok((backend.id().to_string(), hits))
            }
        }
    }

    async fn keyless(&self, query: &str, limit: usize) -> Result<(String, Vec<Hit>), String> {
        let mut failures = Vec::new();
        match self.keyless_exa(query, limit).await {
            Ok(hits) => return Ok(("exa (keyless)".into(), hits)),
            Err(e) => failures.push(format!("exa: {e}")),
        }
        match self.keyless_parallel(query, limit).await {
            Ok(hits) => return Ok(("parallel (keyless)".into(), hits)),
            Err(e) => failures.push(format!("parallel: {e}")),
        }
        Err(format!(
            "every keyless search endpoint failed ({}); configure a keyed backend for reliable search",
            failures.join("; ")
        ))
    }

    async fn mcp_call(&self, url: &str, tool: &str, arguments: Value) -> Result<String, String> {
        let payload = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": tool, "arguments": arguments}
        });
        let response = self
            .client
            .post(url)
            .header("Accept", "application/json, text/event-stream")
            .json(&payload)
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let body = response.text().await.map_err(transport)?;
        if !status.is_success() {
            return Err(format!("HTTP {status}: {}", clean(&body, 200)));
        }
        mcp_text(&body)
    }

    async fn keyless_exa(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let text = self
            .mcp_call(
                &self.cfg.keyless_exa_url,
                "web_search_exa",
                json!({"query": query, "numResults": limit}),
            )
            .await?;
        Ok(parse_exa_text(&text, limit))
    }

    async fn keyless_parallel(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let text = self
            .mcp_call(
                &self.cfg.keyless_parallel_url,
                "web_search",
                json!({"objective": query, "search_queries": [query], "session_id": session_id()}),
            )
            .await?;
        let data: Value =
            serde_json::from_str(&text).map_err(|e| format!("unexpected payload: {e}"))?;
        let mut hits = rows(&data, "results", |r| joined(r, "excerpts"));
        hits.truncate(limit);
        Ok(hits)
    }

    /// DuckDuckGo's HTML page, read as published (see the module docs).
    async fn duckduckgo(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let response = self
            .client
            .get(format!("{}/html/", self.cfg.duckduckgo_base))
            .query(&[("q", query)])
            .header("Accept", "text/html")
            .send()
            .await
            .map_err(transport)?;
        let status = response.status();
        let body = response.text().await.map_err(transport)?;
        if !status.is_success() {
            return Err(match status.as_u16() {
                429 => format!("HTTP {status}: rate limited"),
                _ => format!("HTTP {status}"),
            });
        }
        parse_duckduckgo(&body, limit)
    }

    async fn keyed(&self, backend: Backend, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let cfg = &self.cfg;
        let secret = |v: &Option<String>| v.clone().unwrap_or_default();
        let request = match backend {
            Backend::Tavily => self
                .client
                .post(format!("{}/search", cfg.tavily_base))
                .bearer_auth(secret(&cfg.tavily_key))
                .json(&json!({"query": query, "max_results": limit, "search_depth": "basic"})),
            Backend::Exa => self
                .client
                .post(format!("{}/search", cfg.exa_base))
                .header("x-api-key", secret(&cfg.exa_key))
                .json(
                    &json!({"query": query, "numResults": limit, "contents": {"highlights": true}}),
                ),
            Backend::Parallel => self
                .client
                .post(format!("{}/v1beta/search", cfg.parallel_base))
                .header("x-api-key", secret(&cfg.parallel_key))
                .json(
                    &json!({"objective": query, "search_queries": [query], "max_results": limit}),
                ),
            Backend::Firecrawl => {
                let base = cfg
                    .firecrawl_url
                    .clone()
                    .unwrap_or_else(|| "https://api.firecrawl.dev".into());
                let mut request = self
                    .client
                    .post(format!("{base}/v2/search"))
                    .json(&json!({"query": query, "limit": limit}));
                if let Some(key) = &cfg.firecrawl_key {
                    request = request.bearer_auth(key);
                }
                request
            }
            Backend::Brave => self
                .client
                .get(&cfg.brave_base)
                .query(&[("q", query), ("count", &limit.to_string())])
                .header("X-Subscription-Token", secret(&cfg.brave_key))
                .header("Accept", "application/json"),
            Backend::Searxng => self
                .client
                .get(format!("{}/search", secret(&cfg.searxng_url)))
                .query(&[("q", query), ("format", "json"), ("pageno", "1")])
                .header("Accept", "application/json"),
            Backend::Perplexity => self
                .client
                .post(format!("{}/search", cfg.perplexity_base))
                .bearer_auth(secret(&cfg.perplexity_key))
                .json(&json!({"query": query, "max_results": limit})),
            Backend::Keyless | Backend::DuckDuckGo => {
                unreachable!("handled by keyless() and duckduckgo()")
            }
        };
        let response = request.send().await.map_err(transport)?;
        let status = response.status();
        let body = response.text().await.map_err(transport)?;
        if !status.is_success() {
            return Err(match status.as_u16() {
                401 | 403 => format!("HTTP {status}: the key was refused"),
                429 => format!("HTTP {status}: rate limited"),
                _ => format!("HTTP {status}: {}", clean(&body, 200)),
            });
        }
        let data: Value =
            serde_json::from_str(&body).map_err(|e| format!("unexpected payload: {e}"))?;
        let mut hits = match backend {
            Backend::Tavily => rows(&data, "results", |r| str_of(r, "content").into()),
            Backend::Exa => rows(&data, "results", |r| {
                let h = joined(r, "highlights");
                if h.is_empty() {
                    str_of(r, "text").into()
                } else {
                    h
                }
            }),
            Backend::Parallel => rows(&data, "results", |r| joined(r, "excerpts")),
            Backend::Firecrawl => {
                let inner = data.get("data").unwrap_or(&data);
                let mut hits = rows(inner, "web", |r| str_of(r, "description").into());
                if hits.is_empty() {
                    hits = rows(&data, "data", |r| str_of(r, "description").into());
                }
                hits
            }
            Backend::Brave => rows(data.get("web").unwrap_or(&Value::Null), "results", |r| {
                str_of(r, "description").into()
            }),
            Backend::Searxng => rows(&data, "results", |r| str_of(r, "content").into()),
            Backend::Perplexity => rows(&data, "results", |r| str_of(r, "snippet").into()),
            Backend::Keyless | Backend::DuckDuckGo => Vec::new(),
        };
        hits.truncate(limit);
        Ok(hits)
    }
}

fn transport(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "request timed out".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else {
        // reqwest errors carry the URL, never headers; keys travel in headers.
        format!("request failed: {}", e.without_url())
    }
}

/// The tool's text output.
pub fn render(backend: &str, query: &str, hits: &[Hit]) -> String {
    if hits.is_empty() {
        return format!("No results for \"{query}\" (via {backend}).");
    }
    let mut out = format!("Results for \"{query}\" (via {backend}):\n");
    for (i, h) in hits.iter().enumerate() {
        let title = if h.title.is_empty() { &h.url } else { &h.title };
        out.push_str(&format!("\n{}. {title}\n   {}\n", i + 1, h.url));
        if !h.snippet.is_empty() {
            out.push_str(&format!("   {}\n", h.snippet));
        }
    }
    out.push_str("\nRead a page with web_fetch.");
    out
}

#[async_trait::async_trait]
impl Tool for WebSearch {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "web_search".into(),
            description: "Search the web: returns titles, URLs and snippets (5 by default). \
                          Read pages with web_fetch. Operators such as site:example.com, \
                          \"exact phrase\" and -term work when the backend supports them."
                .into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "What to search for."},
                    "limit": {"type": "integer", "minimum": 1, "maximum": MAX_LIMIT, "default": DEFAULT_LIMIT,
                              "description": "How many results to return."}
                },
                "required": ["query"],
                "additionalProperties": false
            }),
            // The query leaves the machine, like a web_fetch URL does.
            needs_approval: true,
        }
    }

    /// Only reads: runs alongside other reads of the same reply.
    fn parallel_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let query = args
            .get("query")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .ok_or_else(|| ToolError::InvalidArgs {
                tool: "web_search".into(),
                message: "missing 'query'".into(),
            })?;
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_LIMIT);
        match self.search(query, limit).await {
            Ok((backend, hits)) => Ok(ToolOutput::ok(render(&backend, query, &hits))),
            Err(e) => Ok(ToolOutput::error(e)),
        }
    }
}

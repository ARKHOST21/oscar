//! `web_fetch` through Firecrawl (`web_fetch_backend`).
//!
//! Firecrawl loads a page (in a browser of its own when it needs one) and
//! answers with its main content as markdown. It may be the hosted API
//! (`FIRECRAWL_API_KEY`) or one the owner runs (`FIRECRAWL_API_URL`, often
//! on this machine). This module is only the API call and the choice of
//! backend; the address checks that keep a self-hosted Firecrawl from
//! becoming a way into this machine or the local network are `web_fetch`'s
//! (see `web.rs`): the URL is checked before it is handed over, and where
//! Firecrawl says it read the page is checked after, with the text dropped
//! when that address may not be reached or is not reported.
//!
//! Firecrawl's own address may be anything the owner configured, loopback
//! included: that is the point of running one. The key is sent only when
//! it is set, never shows in an error, and is never forwarded on a
//! redirect (the API call follows none).

#![forbid(unsafe_code)]

use futures_util::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;

/// Firecrawl's hosted API.
pub const HOSTED_URL: &str = "https://api.firecrawl.dev";

/// A Firecrawl to read pages through.
#[derive(Clone, PartialEq, Eq)]
pub struct Firecrawl {
    /// The API base, without a trailing slash.
    base: String,
    key: Option<String>,
}

impl std::fmt::Debug for Firecrawl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The key is summarised, never printed.
        f.debug_struct("Firecrawl")
            .field("base", &self.shown())
            .field("key", &if self.key.is_some() { "set" } else { "unset" })
            .finish()
    }
}

/// A scrape as Firecrawl reported it. Nothing here has been checked yet.
#[derive(Debug, Clone, Default)]
pub struct Scraped {
    pub markdown: String,
    /// `metadata.url`: the address the page was read from, after the
    /// redirects Firecrawl followed. `None`: not reported.
    pub final_url: Option<String>,
    /// Other addresses the answer gives for the page (`metadata.sourceURL`).
    pub other_urls: Vec<String>,
    /// `metadata.statusCode`: what the page answered.
    pub status: Option<u64>,
}

impl Firecrawl {
    /// `base` (no trailing slash needed) with an optional key.
    pub fn new(base: &str, key: Option<String>) -> Self {
        Self {
            base: base.trim().trim_end_matches('/').to_string(),
            key: key.filter(|k| !k.trim().is_empty()),
        }
    }

    pub fn base(&self) -> &str {
        &self.base
    }

    pub fn has_key(&self) -> bool {
        self.key.is_some()
    }

    pub fn hosted(&self) -> bool {
        self.base == HOSTED_URL
    }

    /// The base as shown to people: scheme, host and port only (no
    /// credentials, no path).
    pub fn shown(&self) -> String {
        match reqwest::Url::parse(&self.base) {
            Ok(url) => {
                let host = url.host_str().unwrap_or("?");
                match url.port() {
                    Some(port) => format!("{}://{host}:{port}", url.scheme()),
                    None => format!("{}://{host}", url.scheme()),
                }
            }
            Err(_) => "(not a URL)".into(),
        }
    }

    /// `POST {base}/v2/scrape` for `url`: its main content as markdown, and
    /// where Firecrawl says it read it. `max_bytes` caps the answer.
    /// Errors are short, never carry the key, and mean Firecrawl did not do
    /// the job (unreachable, an error answer, an answer that is not one).
    pub async fn scrape(
        &self,
        url: &str,
        timeout: Duration,
        max_bytes: usize,
    ) -> Result<Scraped, String> {
        let client = oscar_net::builder()
            .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
            .timeout(timeout)
            // A redirect would carry the key somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| format!("client: {}", e.without_url()))?;
        let mut request = client
            .post(format!("{}/v2/scrape", self.base))
            .json(&json!({"url": url, "formats": ["markdown"], "onlyMainContent": true}));
        if let Some(key) = &self.key {
            request = request.bearer_auth(key);
        }
        let response = request.send().await.map_err(transport)?;
        let status = response.status();
        let body = read_capped(response, max_bytes).await?;
        let data: Option<Value> = serde_json::from_slice(&body).ok();
        // Firecrawl's own words are passed on only when they are about the
        // request (the key, credits, the rate, the request itself). A
        // failed scrape's message may describe what happened at the page,
        // or at an address a redirect led to that was never checked (a
        // port that refused, say), so it is not repeated.
        let said = || {
            data.as_ref()
                .and_then(|d| d.get("error"))
                .and_then(Value::as_str)
                .map(|e| clean(e, 200))
                .filter(|e| !e.is_empty())
        };
        if !status.is_success() {
            let reason = match status.as_u16() {
                401 | 403 if self.key.is_some() => "the key was refused",
                401 | 403 => "it wants a key (FIRECRAWL_API_KEY)",
                402 => "no credits left",
                429 => "rate limited",
                400 => "it refused the request",
                404 => "no /v2/scrape there (a Firecrawl with the v2 API?)",
                408 => "the scrape timed out",
                _ => "the scrape failed",
            };
            return Err(match status.as_u16() {
                400..=403 | 429 => match said() {
                    Some(said) => format!("HTTP {status}: {reason} ({said})"),
                    None => format!("HTTP {status}: {reason}"),
                },
                _ => format!("HTTP {status}: {reason}"),
            });
        }
        let data = data.ok_or_else(|| "its answer is not JSON".to_string())?;
        if data.get("success").and_then(Value::as_bool) == Some(false) {
            return Err("it answered that the scrape failed".into());
        }
        let page = data
            .get("data")
            .filter(|d| d.is_object())
            .ok_or_else(|| "its answer has no page".to_string())?;
        let meta = page.get("metadata").unwrap_or(&Value::Null);
        let text_of = |v: Option<&Value>| {
            v.and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        let final_url = text_of(meta.get("url"));
        let other_urls = ["sourceURL", "source_url"]
            .iter()
            .filter_map(|k| text_of(meta.get(*k)))
            .filter(|u| Some(u) != final_url.as_ref())
            .collect();
        Ok(Scraped {
            markdown: page
                .get("markdown")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
            final_url,
            other_urls,
            status: meta
                .get("statusCode")
                .or_else(|| meta.get("status_code"))
                .and_then(Value::as_u64),
        })
    }
}

/// The body, at most `max` bytes.
async fn read_capped(response: reqwest::Response, max: usize) -> Result<Vec<u8>, String> {
    if let Some(len) = response.content_length()
        && len as usize > max
    {
        return Err(format!("its answer is {len} bytes; the cap is {max}"));
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(transport)?;
        if body.len() + chunk.len() > max {
            return Err(format!("its answer exceeded {max} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn transport(e: reqwest::Error) -> String {
    if e.is_timeout() {
        "request timed out".into()
    } else if e.is_connect() {
        "connection failed".into()
    } else {
        // reqwest errors carry the URL, never headers; the key travels in a
        // header. The URL is left out too.
        format!("request failed: {}", e.without_url())
    }
}

/// One line, at most `max` characters.
fn clean(text: &str, max: usize) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = line.chars().take(max).collect();
    if line.chars().count() > max {
        out.push('…');
    }
    out
}

/// Who reads pages for `web_fetch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FetchBackend {
    /// Oscar's own fetcher (the SSRF-guarded GET in `web.rs`).
    Builtin,
    Firecrawl(Firecrawl),
}

/// `web_fetch_backend` as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Choice {
    /// Unset or `auto`: Firecrawl when it is configured, else built-in.
    Auto,
    Builtin,
    Firecrawl,
    /// Not a backend (from the environment; `oscar config set` refuses it):
    /// treated as `auto`.
    Unknown(String),
}

impl Choice {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "" | "auto" => Self::Auto,
            "builtin" | "built-in" => Self::Builtin,
            "firecrawl" => Self::Firecrawl,
            _ => Self::Unknown(value.trim().to_string()),
        }
    }
}

/// The values `web_fetch_backend` takes.
pub const CHOICES: [&str; 3] = ["auto", "builtin", "firecrawl"];

/// `web_fetch_backend` resolved, without any network I/O.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchPlan {
    pub backend: FetchBackend,
    pub choice: Choice,
    /// Why Firecrawl was chosen but cannot be used (nothing to reach it
    /// by, or not a URL): the built-in fetcher reads pages, and each result
    /// says so ([`FetchPlan::note`]).
    pub problem: Option<String>,
}

impl Default for FetchPlan {
    fn default() -> Self {
        Self::builtin()
    }
}

impl FetchPlan {
    /// The built-in fetcher, as chosen by nobody (what `WebFetch::new` uses).
    pub fn builtin() -> Self {
        Self {
            backend: FetchBackend::Builtin,
            choice: Choice::Auto,
            problem: None,
        }
    }

    /// `get` looks a name up (the CLI: environment, then `credentials.env`,
    /// then `config.toml`): `OSCAR_WEB_FETCH_BACKEND`, `FIRECRAWL_API_URL`,
    /// `FIRECRAWL_API_KEY`.
    pub fn from_lookup(get: &dyn Fn(&str) -> Option<String>) -> Self {
        let v = |name: &str| {
            get(name)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        };
        let choice = v("OSCAR_WEB_FETCH_BACKEND")
            .map(|raw| Choice::parse(&raw))
            .unwrap_or(Choice::Auto);
        let url = v("FIRECRAWL_API_URL");
        let key = v("FIRECRAWL_API_KEY");
        let configured = url.is_some() || key.is_some();
        let wants_firecrawl = match choice {
            Choice::Builtin => false,
            Choice::Firecrawl => true,
            Choice::Auto | Choice::Unknown(_) => configured,
        };
        let builtin = |problem: Option<&str>| Self {
            backend: FetchBackend::Builtin,
            choice: choice.clone(),
            problem: problem.map(String::from),
        };
        if !wants_firecrawl {
            return builtin(None);
        }
        if !configured {
            return builtin(Some(
                "web_fetch_backend = firecrawl, but neither FIRECRAWL_API_URL nor \
                 FIRECRAWL_API_KEY is set",
            ));
        }
        let base = url.unwrap_or_else(|| HOSTED_URL.to_string());
        let usable = reqwest::Url::parse(&base)
            .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
        if !usable {
            return builtin(Some("FIRECRAWL_API_URL is not an http(s) URL"));
        }
        Self {
            backend: FetchBackend::Firecrawl(Firecrawl::new(&base, key)),
            choice: choice.clone(),
            problem: None,
        }
    }

    pub fn firecrawl(&self) -> Option<&Firecrawl> {
        match &self.backend {
            FetchBackend::Firecrawl(f) => Some(f),
            FetchBackend::Builtin => None,
        }
    }

    /// The line each `web_fetch` result starts with when Firecrawl was
    /// chosen but cannot be used.
    pub fn note(&self) -> Option<String> {
        self.problem
            .as_ref()
            .map(|why| format!("{why}: read with the built-in fetcher"))
    }

    /// The `doctor` text: which backend reads pages, and why.
    pub fn describe(&self) -> String {
        let firecrawl_vars = |f: &Firecrawl| match (f.hosted(), f.has_key()) {
            (true, _) => "FIRECRAWL_API_KEY",
            (false, false) => "FIRECRAWL_API_URL",
            (false, true) => "FIRECRAWL_API_URL and FIRECRAWL_API_KEY",
        };
        let by = |found: &str| match &self.choice {
            Choice::Auto => format!(" ({found} found)"),
            Choice::Builtin | Choice::Firecrawl => " (web_fetch_backend)".to_string(),
            Choice::Unknown(raw) => format!(
                " (web_fetch_backend = \"{}\" is not a backend, so auto: {found} found)",
                raw.chars().take(40).collect::<String>()
            ),
        };
        match (&self.backend, &self.problem) {
            (FetchBackend::Firecrawl(f), _) => {
                let at = if f.hosted() {
                    "the hosted API".to_string()
                } else {
                    f.shown()
                };
                format!(
                    "backend firecrawl at {at}{}, the built-in fetcher when it fails",
                    by(firecrawl_vars(f))
                )
            }
            (FetchBackend::Builtin, Some(why)) => format!("backend builtin ({why})"),
            (FetchBackend::Builtin, None) => match &self.choice {
                Choice::Auto => "backend builtin".to_string(),
                Choice::Builtin | Choice::Firecrawl => {
                    "backend builtin (web_fetch_backend)".to_string()
                }
                Choice::Unknown(raw) => format!(
                    "backend builtin (web_fetch_backend = \"{}\" is not a backend, so auto)",
                    raw.chars().take(40).collect::<String>()
                ),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_key_never_shows_in_debug_or_doctor_text() {
        let f = Firecrawl::new(
            "https://user:pw@fc.example:8443/base/",
            Some("fc-secret".into()),
        );
        let debug = format!("{f:?}");
        assert!(
            !debug.contains("fc-secret") && !debug.contains("pw"),
            "{debug}"
        );
        assert_eq!(f.shown(), "https://fc.example:8443");
        let plan = FetchPlan {
            backend: FetchBackend::Firecrawl(f),
            choice: Choice::Auto,
            problem: None,
        };
        let text = plan.describe();
        assert!(
            !text.contains("fc-secret") && !text.contains("pw@"),
            "{text}"
        );
    }

    #[test]
    fn clean_keeps_one_short_line() {
        assert_eq!(clean("a\n  b\tc", 10), "a b c");
        assert_eq!(clean("abcdef", 3), "abc…");
    }
}

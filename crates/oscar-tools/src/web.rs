//! Web fetch with an SSRF guard.
//!
//! A fetch tool that can reach `127.0.0.1`, `169.254.169.254`, or `10.0.0.0/8`
//! turns the model into a confused deputy. So: resolve the host ourselves,
//! reject non-public addresses, and **pin the connection to the address we
//! validated** — otherwise DNS rebinding makes the check decorative.
//!
//! Redirects are followed manually, re-validating each hop, for the same reason.
//!
//! Two opt-ins, both off unless the CLI turns them on:
//! - addresses on this machine and the local network
//!   ([`AddressPolicy::PrivateNetworks`], `web_fetch_allow_private`):
//!   loopback, RFC 1918, CGNAT and IPv6 unique-local ranges. Link-local
//!   addresses (where cloud metadata services answer, 169.254.169.254) and
//!   unspecified, multicast and reserved ranges stay refused;
//! - `render: true` through a [`Renderer`] (the browser tool, with its own
//!   navigation policy and the website blocklist), after the same checks
//!   on the URL as a direct fetch.
//!
//! Pages may also be read through Firecrawl (`web_fetch_backend`, see
//! `firecrawl.rs`). A self-hosted Firecrawl runs on the owner's machine and
//! reaches what it reaches, so it is handed only URLs that pass the checks
//! of a direct fetch, and where it says it read the page (after its own
//! redirects) is checked the same way: the text is dropped when that
//! address may not be reached, or when Firecrawl does not say. When
//! Firecrawl fails, the built-in fetcher tries once, and the result says so.

#![forbid(unsafe_code)]

use futures_util::StreamExt;
use oscar_core::{Tool, ToolContext, ToolOutput, ToolSpec};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;

const MAX_BYTES: usize = 2 * 1024 * 1024;
/// PDFs and office documents are bigger than pages; their text is not.
const MAX_DOCUMENT_BYTES: usize = 20 * 1024 * 1024;
const MAX_CHARS: usize = 60_000;
const MAX_REDIRECTS: usize = 3;
/// URLs one call may fetch, and how many at a time.
pub const MAX_URLS: usize = 8;
const PARALLEL: usize = 4;
/// Each page of a multi-URL call gets an equal share of the output, but at
/// least this much.
const MIN_SHARE: usize = 12_000;
const MAX_TOTAL_CHARS: usize = 100_000;
/// One request (one redirect hop, or one Firecrawl call).
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// Which addresses a fetch may reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressPolicy {
    /// Public addresses only (the default).
    Public,
    /// Public addresses, this machine and the local network (loopback,
    /// RFC 1918, CGNAT, IPv6 unique-local); never link-local (cloud
    /// metadata), unspecified, multicast or reserved ranges.
    PrivateNetworks,
    /// Anything (tests against local fake servers only).
    Any,
}

impl AddressPolicy {
    fn from_flag(allow_private: bool) -> Self {
        if allow_private {
            Self::Any
        } else {
            Self::Public
        }
    }

    /// Whether `ip` may be reached.
    pub fn allows(self, ip: IpAddr) -> bool {
        match self {
            Self::Any => true,
            Self::Public => is_public(ip),
            Self::PrivateNetworks => is_public(ip) || is_private_network(ip),
        }
    }
}

/// Loads a page in a real browser and returns its text (`render: true`).
/// The CLI implements it with the browser tool, whose navigation policy and
/// website blocklist apply.
#[async_trait::async_trait]
pub trait Renderer: Send + Sync {
    async fn render(&self, url: &str, max_chars: usize) -> Result<String, String>;

    /// [`Renderer::render`], with the addresses the page was at while it
    /// was read (after redirects and scripts). `web_fetch` checks each like
    /// the first address and drops the text when one fails: a redirect to
    /// this machine or to cloud metadata is not read. The default reports
    /// none.
    async fn render_page(&self, url: &str, max_chars: usize) -> Result<Rendered, String> {
        Ok(Rendered {
            text: self.render(url, max_chars).await?,
            landed: Vec::new(),
        })
    }
}

/// A rendered page: its text and where the browser was while reading it.
#[derive(Debug, Clone, Default)]
pub struct Rendered {
    pub text: String,
    /// The page's address after loading (and after reading, when it
    /// changed), as the browser reports it.
    pub landed: Vec<String>,
}

pub struct WebFetch {
    allow_private: bool,
    /// `web_fetch_allow_private`: this machine and the local network too.
    private_networks: bool,
    /// `render: true` goes here; `None`: rendering is off.
    renderer: Option<std::sync::Arc<dyn Renderer>>,
    /// Who extracts document text; `None`: the process-wide default.
    extractor: Option<std::sync::Arc<dyn crate::documents::Extractor>>,
    /// Sites not visited; `None`: the process's `website_blocklist`.
    blocklist: Option<oscar_core::website::Blocklist>,
    /// Who reads pages (`web_fetch_backend`); built-in unless set.
    plan: crate::firecrawl::FetchPlan,
}

impl Default for WebFetch {
    fn default() -> Self {
        Self::new()
    }
}

impl WebFetch {
    pub fn new() -> Self {
        Self {
            allow_private: false,
            private_networks: false,
            renderer: None,
            extractor: None,
            blocklist: None,
            plan: crate::firecrawl::FetchPlan::builtin(),
        }
    }

    /// `web_fetch_backend`: read pages through Firecrawl when the plan says
    /// so (built-in otherwise).
    pub fn with_backend(mut self, plan: crate::firecrawl::FetchPlan) -> Self {
        self.plan = plan;
        self
    }

    /// `web_fetch_allow_private`: also reach this machine and the local
    /// network (see [`AddressPolicy::PrivateNetworks`]).
    pub fn with_private_networks(mut self, on: bool) -> Self {
        self.private_networks = on;
        self
    }

    /// `web_fetch_render`: honour `render: true` with this renderer.
    pub fn with_renderer(mut self, renderer: std::sync::Arc<dyn Renderer>) -> Self {
        self.renderer = Some(renderer);
        self
    }

    fn policy(&self) -> AddressPolicy {
        if self.allow_private {
            AddressPolicy::Any
        } else if self.private_networks {
            AddressPolicy::PrivateNetworks
        } else {
            AddressPolicy::Public
        }
    }

    fn blocklist(&self) -> oscar_core::website::Blocklist {
        self.blocklist
            .clone()
            .unwrap_or_else(oscar_core::website::Blocklist::process_default)
    }

    /// `url` loaded in the browser, after the checks a direct fetch makes
    /// on it (scheme, website blocklist, address).
    async fn render(
        &self,
        renderer: &dyn Renderer,
        raw: &str,
        max_chars: usize,
    ) -> Result<String, String> {
        check_url(raw, self.policy(), &self.blocklist()).await?;
        let rendered = renderer.render_page(raw, max_chars).await?;
        // The browser follows redirects itself: where it ended up is
        // checked too, and its text dropped when that may not be reached.
        for landed in &rendered.landed {
            if landed.trim().eq_ignore_ascii_case("about:blank") {
                continue;
            }
            if let Err(why) = check_url(landed, self.policy(), &self.blocklist()).await {
                return Err(format!(
                    "the page went on to {landed} (a redirect or a script), which web_fetch may \
                     not reach; its text is not returned: {why}"
                ));
            }
        }
        let text = rendered.text;
        let mut out: String = text.chars().take(max_chars).collect();
        if text.chars().count() > max_chars {
            out.push_str("\n… [truncated]");
        }
        Ok(format!("[rendered in a browser]\n{out}"))
    }

    /// One URL: through `renderer` when given, else through Firecrawl when
    /// that is the backend (documents, by name, are fetched directly: Oscar
    /// reads them itself).
    async fn fetch_one(
        &self,
        raw: &str,
        max_chars: usize,
        renderer: Option<&dyn Renderer>,
    ) -> Result<String, String> {
        let document = crate::documents::DocKind::from_name(raw).is_some();
        match (renderer, self.plan.firecrawl()) {
            (Some(renderer), _) if !document => self.render(renderer, raw, max_chars).await,
            (None, Some(firecrawl)) if !document => {
                self.via_firecrawl(firecrawl, raw, max_chars).await
            }
            _ => self.fetch(raw, max_chars).await,
        }
    }

    /// `url` read through Firecrawl. It is checked like a direct fetch
    /// first, and nothing is sent when it fails; then where Firecrawl says
    /// it read the page is checked the same way, and the text is dropped
    /// when that address may not be reached or is not reported (Firecrawl
    /// follows redirects itself, and a self-hosted one reaches this machine
    /// and the local network). When Firecrawl does not do the job, the
    /// built-in fetcher tries once.
    async fn via_firecrawl(
        &self,
        firecrawl: &crate::firecrawl::Firecrawl,
        raw: &str,
        max_chars: usize,
    ) -> Result<String, String> {
        let policy = self.policy();
        let blocklist = self.blocklist();
        check_url(raw, policy, &blocklist).await?;
        // What was checked is what is sent: the URL as parsed, so Firecrawl
        // cannot read a different host out of the same text.
        let url = reqwest::Url::parse(raw)
            .map_err(|e| format!("invalid URL: {e}"))?
            .to_string();
        let failed = match firecrawl.scrape(&url, FETCH_TIMEOUT, 2 * MAX_BYTES).await {
            Ok(page) => {
                check_scraped(&page, policy, &blocklist).await?;
                if let Some(status) = page.status.filter(|s| *s >= 400) {
                    return Err(format!("HTTP {status} (as Firecrawl reports it)"));
                }
                if !page.markdown.trim().is_empty() {
                    return Ok(format!(
                        "[read with Firecrawl]\n{}",
                        clip(page.markdown.trim(), max_chars)
                    ));
                }
                "no text in its answer".to_string()
            }
            Err(why) => why,
        };
        match self.fetch(raw, max_chars).await {
            Ok(text) => Ok(format!(
                "[Firecrawl failed ({failed}); read with the built-in fetcher]\n{text}"
            )),
            Err(e) => Err(format!(
                "Firecrawl failed ({failed}), and so did the built-in fetcher: {e}"
            )),
        }
    }

    /// Refuse these sites instead of the process's `website_blocklist`.
    pub fn with_blocklist(mut self, blocklist: oscar_core::website::Blocklist) -> Self {
        self.blocklist = Some(blocklist);
        self
    }

    /// Test-only escape hatch. The CLI never sets this.
    pub fn allow_private(mut self, allow: bool) -> Self {
        self.allow_private = allow;
        self
    }

    /// Extract documents with this instead of the process-wide default.
    pub fn with_extractor(
        mut self,
        extractor: std::sync::Arc<dyn crate::documents::Extractor>,
    ) -> Self {
        self.extractor = Some(extractor);
        self
    }

    async fn fetch(&self, raw: &str, max_chars: usize) -> Result<String, String> {
        // Pages and text get the page cap; documents (by type or by name)
        // the larger one.
        let named_document = crate::documents::DocKind::from_name(raw).is_some();
        let cap = move |content_type: &str| {
            if named_document
                || crate::documents::DocKind::from_mime(content_type).is_some()
                || content_type.contains("octet-stream")
            {
                MAX_DOCUMENT_BYTES
            } else {
                MAX_BYTES
            }
        };
        let fetched = fetch_bytes_policy(raw, self.policy(), &cap, self.blocklist.as_ref()).await?;
        let path = reqwest::Url::parse(raw)
            .map(|u| u.path().to_string())
            .unwrap_or_default();
        let kind = crate::documents::DocKind::detect(&fetched.content_type, &path, &fetched.body);
        let out = match kind {
            Some(kind) => {
                let extractor = self
                    .extractor
                    .clone()
                    .unwrap_or_else(crate::documents::default_extractor);
                let label = kind.name().to_uppercase();
                let text = extractor
                    .extract(kind, fetched.body)
                    .await
                    .map_err(|e| format!("{label} document: {e}"))?;
                format!("[{label} document, text extracted]\n{text}")
            }
            None if fetched.body.len() > MAX_BYTES => {
                return Err(format!(
                    "response is {} bytes and not a document Oscar can read; the cap for pages is {MAX_BYTES}",
                    fetched.body.len()
                ));
            }
            None if looks_binary(&fetched.body) => {
                return Err(format!(
                    "the response is binary ({}, {} bytes); web_fetch reads pages, text, PDF and office documents",
                    if fetched.content_type.is_empty() {
                        "no content type"
                    } else {
                        fetched.content_type.as_str()
                    },
                    fetched.body.len()
                ));
            }
            None => {
                let text = String::from_utf8_lossy(&fetched.body);
                if fetched.content_type.contains("html") {
                    html_to_text(&text)
                } else {
                    text.to_string()
                }
            }
        };
        let mut out: String = out.chars().take(max_chars).collect();
        if out.chars().count() >= max_chars {
            out.push_str("\n… [truncated]");
        }
        Ok(out)
    }
}

/// At most `max_chars` of `text`, marked when cut.
fn clip(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push_str("\n… [truncated]");
    }
    out
}

/// `text` for a message: at most `max` characters.
fn shorten(text: &str, max: usize) -> String {
    let mut out: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        out.push('…');
    }
    out
}

/// A NUL near the start: not text.
fn looks_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(4096).any(|b| *b == 0)
}

/// A body fetched through the SSRF guard.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub body: Vec<u8>,
    pub content_type: String,
}

/// GET `raw` (http/https only) with the guard described at the top of this
/// file: public addresses only (unless `allow_private`), the connection
/// pinned to the validated address, redirects re-validated hop by hop, and
/// at most `max_bytes` read.
pub async fn fetch_bytes(
    raw: &str,
    allow_private: bool,
    max_bytes: usize,
) -> Result<Fetched, String> {
    fetch_bytes_capped(raw, allow_private, &|_| max_bytes).await
}

/// [`fetch_bytes`], with the size cap chosen by the response's content type
/// (documents may be larger than pages).
pub async fn fetch_bytes_capped(
    raw: &str,
    allow_private: bool,
    cap_for: &(dyn Fn(&str) -> usize + Send + Sync),
) -> Result<Fetched, String> {
    fetch_bytes_with(raw, allow_private, cap_for, None).await
}

/// [`fetch_bytes_capped`] refusing the sites of `blocklist` (the process's
/// `website_blocklist` when `None`), at the first address and at every
/// redirect.
pub async fn fetch_bytes_with(
    raw: &str,
    allow_private: bool,
    cap_for: &(dyn Fn(&str) -> usize + Send + Sync),
    blocklist: Option<&oscar_core::website::Blocklist>,
) -> Result<Fetched, String> {
    fetch_bytes_policy(
        raw,
        AddressPolicy::from_flag(allow_private),
        cap_for,
        blocklist,
    )
    .await
}

/// Whether `raw` may be fetched at all, without fetching it: an http(s)
/// URL whose host the website blocklist allows and whose addresses
/// `policy` allows. (Redirects are checked as they come, by the fetch.)
pub async fn check_url(
    raw: &str,
    policy: AddressPolicy,
    blocklist: &oscar_core::website::Blocklist,
) -> Result<(), String> {
    let url = reqwest::Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;
    match url.scheme() {
        "http" | "https" => {}
        other => {
            return Err(format!(
                "scheme '{other}' is not allowed; only http and https"
            ));
        }
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL has no host".to_string())?
        .to_string();
    if let Some(rule) = blocklist.blocking(&host) {
        return Err(oscar_core::website::blocked_message(&host, rule));
    }
    let port = url.port_or_known_default().unwrap_or(443);
    validate_host(&host, port, policy).await.map(|_| ())
}

/// Whether the text of a page Firecrawl read may be returned: where it
/// says it read the page (`metadata.url`, after the redirects it followed,
/// and any other address it gives for it) must pass [`check_url`] like the
/// URL asked for. An answer that does not say where is refused: nothing
/// vouches for it.
pub async fn check_scraped(
    page: &crate::firecrawl::Scraped,
    policy: AddressPolicy,
    blocklist: &oscar_core::website::Blocklist,
) -> Result<(), String> {
    let Some(final_url) = page.final_url.as_deref() else {
        return Err(
            "Firecrawl did not say which address it read the page from; its text is not \
             returned"
                .into(),
        );
    };
    for landed in std::iter::once(final_url).chain(page.other_urls.iter().map(String::as_str)) {
        if let Err(why) = check_url(landed, policy, blocklist).await {
            return Err(format!(
                "Firecrawl read the page at {} (after a redirect), which web_fetch may not \
                 reach; its text is not returned: {why}",
                shorten(landed, 200)
            ));
        }
    }
    Ok(())
}

/// [`fetch_bytes_with`] with an explicit [`AddressPolicy`].
pub async fn fetch_bytes_policy(
    raw: &str,
    policy: AddressPolicy,
    cap_for: &(dyn Fn(&str) -> usize + Send + Sync),
    blocklist: Option<&oscar_core::website::Blocklist>,
) -> Result<Fetched, String> {
    let configured;
    let blocklist = match blocklist {
        Some(list) => list,
        None => {
            configured = oscar_core::website::Blocklist::process_default();
            &configured
        }
    };
    let mut url = reqwest::Url::parse(raw).map_err(|e| format!("invalid URL: {e}"))?;

    for _ in 0..=MAX_REDIRECTS {
        match url.scheme() {
            "http" | "https" => {}
            other => {
                return Err(format!(
                    "scheme '{other}' is not allowed; only http and https"
                ));
            }
        }

        let host = url
            .host_str()
            .ok_or_else(|| "URL has no host".to_string())?
            .to_string();
        if let Some(rule) = blocklist.blocking(&host) {
            return Err(oscar_core::website::blocked_message(&host, rule));
        }
        let port = url.port_or_known_default().unwrap_or(443);
        let addr = validate_host(&host, port, policy).await?;

        let client = oscar_net::builder()
            // Some APIs (GitHub's among them) refuse requests without one.
            .user_agent(concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION")))
            .timeout(FETCH_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .resolve(&host, addr)
            .build()
            .map_err(|e| format!("client: {e}"))?;

        let response = client.get(url.clone()).send().await.map_err(|e| {
            if e.is_timeout() {
                "request timed out".to_string()
            } else if e.is_connect() {
                "connection failed".to_string()
            } else {
                format!("request failed: {e}")
            }
        })?;

        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "redirect without Location".to_string())?;
            url = url
                .join(location)
                .map_err(|e| format!("bad redirect target: {e}"))?;
            continue;
        }

        let status = response.status();
        if !status.is_success() {
            return Err(format!("HTTP {status}"));
        }

        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        let max_bytes = cap_for(&content_type);

        if let Some(len) = response.content_length()
            && len as usize > max_bytes
        {
            return Err(format!("response is {len} bytes; the cap is {max_bytes}"));
        }

        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("read failed: {e}"))?;
            if body.len() + chunk.len() > max_bytes {
                return Err(format!("response exceeded {max_bytes} bytes; aborted"));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(Fetched { body, content_type });
    }

    Err(format!("more than {MAX_REDIRECTS} redirects"))
}

async fn validate_host(host: &str, port: u16, policy: AddressPolicy) -> Result<SocketAddr, String> {
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let addrs: Vec<SocketAddr> = if let Ok(ip) = host.parse::<IpAddr>() {
        vec![SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((host, port))
            .await
            .map_err(|e| format!("DNS for {host}: {e}"))?
            .collect()
    };
    let Some(first) = addrs.first().copied() else {
        return Err(format!("no addresses for {host}"));
    };
    for addr in &addrs {
        if !policy.allows(addr.ip()) {
            return Err(match policy {
                AddressPolicy::PrivateNetworks => format!(
                    "refusing to fetch {host}: {} is neither public nor on this machine or the \
                     local network (link-local and reserved addresses stay refused)",
                    addr.ip()
                ),
                _ => format!(
                    "refusing to fetch {host}: {} is not a public address",
                    addr.ip()
                ),
            });
        }
    }
    Ok(first)
}

/// Cloud metadata services, never reached whatever the policy allows:
/// link-local IPv4 (169.254.169.254 and its range), AWS's IPv6 endpoint
/// (fd00:ec2::254, inside unique-local), Alibaba Cloud's (100.100.100.200,
/// inside CGNAT) and Azure's platform endpoint (168.63.129.16), also as
/// IPv4-mapped IPv6.
pub fn is_metadata(ip: IpAddr) -> bool {
    fn v4(ip: Ipv4Addr) -> bool {
        ip.is_link_local()
            || ip == Ipv4Addr::new(100, 100, 100, 200)
            || ip == Ipv4Addr::new(168, 63, 129, 16)
    }
    match ip {
        IpAddr::V4(ip) => v4(ip),
        IpAddr::V6(ip) => match ip.to_ipv4_mapped() {
            Some(mapped) => v4(mapped),
            None => ip == Ipv6Addr::new(0xfd00, 0x0ec2, 0, 0, 0, 0, 0, 0x0254),
        },
    }
}

/// This machine or the local network: loopback, RFC 1918, CGNAT
/// (100.64.0.0/10) and IPv6 unique-local, and those as IPv4-mapped IPv6.
/// Never link-local (169.254.0.0/16, where cloud metadata answers, and
/// fe80::/10), the other metadata addresses ([`is_metadata`]), unspecified,
/// multicast, broadcast or reserved ranges.
pub fn is_private_network(ip: IpAddr) -> bool {
    if is_metadata(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => is_private_network_v4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => is_private_network_v4(v4),
            None => v6.is_loopback() || v6.is_unique_local(),
        },
    }
}

fn is_private_network_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    ip.is_private() || ip.is_loopback() || (o[0] == 100 && (64..=127).contains(&o[1]))
}

pub fn is_public(ip: IpAddr) -> bool {
    if is_metadata(ip) {
        return false;
    }
    match ip {
        IpAddr::V4(v4) => is_public_v4(v4),
        IpAddr::V6(v6) => is_public_v6(v6),
    }
}

fn is_public_v4(ip: Ipv4Addr) -> bool {
    let o = ip.octets();
    !(ip.is_private()
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || ip.is_multicast()
        || o[0] == 0
        // CGNAT 100.64.0.0/10
        || (o[0] == 100 && (64..=127).contains(&o[1]))
        // 198.18.0.0/15 benchmarking
        || (o[0] == 198 && (o[1] == 18 || o[1] == 19)))
}

fn is_public_v6(ip: Ipv6Addr) -> bool {
    let seg = ip.segments();
    !(ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        // IPv4-mapped: judge the embedded v4.
        || (seg[0] == 0
            && seg[1] == 0
            && seg[2] == 0
            && seg[3] == 0
            && seg[4] == 0
            && seg[5] == 0xffff
            && !is_public_v4(Ipv4Addr::new(
                (seg[6] >> 8) as u8,
                seg[6] as u8,
                (seg[7] >> 8) as u8,
                seg[7] as u8,
            ))))
}

/// Very small HTML-to-text: drop script/style, drop tags, decode the handful of
/// entities that matter, collapse whitespace. Not a parser; good enough to read.
pub fn html_to_text(html: &str) -> String {
    let mut cleaned = String::with_capacity(html.len());
    let lower = html.to_ascii_lowercase();
    let mut i = 0usize;
    while i < html.len() {
        if lower[i..].starts_with("<script")
            && let Some(end) = lower[i..].find("</script>")
        {
            i += end + "</script>".len();
            continue;
        }
        if lower[i..].starts_with("<style")
            && let Some(end) = lower[i..].find("</style>")
        {
            i += end + "</style>".len();
            continue;
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        cleaned.push(ch);
        i += ch.len_utf8();
    }

    let mut out = String::with_capacity(cleaned.len());
    let mut in_tag = false;
    let mut last_blank = false;
    for ch in cleaned.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => {
                in_tag = false;
                out.push(' ');
            }
            _ if in_tag => {}
            '\n' | '\r' | '\t' => out.push(' '),
            c => out.push(c),
        }
    }

    let decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");

    let mut result = String::with_capacity(decoded.len());
    for line in decoded.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            if !last_blank && !result.is_empty() {
                result.push('\n');
            }
            last_blank = true;
            continue;
        }
        last_blank = false;
        result.push_str(&line);
        result.push('\n');
    }
    result.trim().to_string()
}

#[async_trait::async_trait]
impl Tool for WebFetch {
    fn spec(&self) -> ToolSpec {
        let reach = match self.policy() {
            AddressPolicy::Public => "Private and link-local addresses are refused.",
            _ => {
                "Addresses on this machine and the local network are allowed; link-local ones \
                 are refused."
            }
        };
        let render = if self.renderer.is_some() {
            "true: load the page in a real browser first, for pages that build their text \
             with JavaScript (slower; one page at a time)"
        } else {
            "browser rendering is off here (web_fetch_render); pages are fetched directly"
        };
        let backend = if self.plan.firecrawl().is_some() {
            " Pages are read through Firecrawl here (their main content, as markdown)."
        } else {
            ""
        };
        ToolSpec {
            name: "web_fetch".into(),
            description: format!(
                "Fetch public http(s) URLs and return readable text: web pages, plain text, and \
                 the text of PDF, Word (docx), PowerPoint (pptx), Excel (xlsx) and OpenDocument \
                 files. `url` for one page, or `urls` for up to 8 fetched in parallel. {reach} \
                 Caps: 2 MiB per page (20 MiB per document), 60k characters.{backend}"
            ),
            parameters: serde_json::json!({
                "type":"object",
                "properties":{
                    "url":{"type":"string","description":"one URL"},
                    "urls":{"type":"array","items":{"type":"string"},"description":"several URLs (at most 8), fetched in parallel"},
                    "render":{"type":"boolean","description":render}
                },
                "additionalProperties":false
            }),
            // A GET is an exfiltration channel (`?q=<data>`) and bypasses the
            // jail's network namespace, so it is a gated action.
            needs_approval: true,
        }
    }

    /// Only reads: runs alongside other reads of the same reply.
    fn parallel_safe(&self, _args: &serde_json::Value) -> bool {
        true
    }

    async fn run(
        &self,
        args: serde_json::Value,
        _ctx: &ToolContext,
    ) -> Result<ToolOutput, oscar_core::ToolError> {
        let invalid = |message: &str| oscar_core::ToolError::InvalidArgs {
            tool: "web_fetch".into(),
            message: message.into(),
        };
        let mut urls: Vec<String> = Vec::new();
        if let Some(url) = args.get("url").and_then(|v| v.as_str()) {
            urls.push(url.trim().to_string());
        }
        if let Some(list) = args.get("urls").and_then(|v| v.as_array()) {
            for item in list {
                let url = item
                    .as_str()
                    .ok_or_else(|| invalid("'urls' holds strings"))?
                    .trim()
                    .to_string();
                if !urls.contains(&url) {
                    urls.push(url);
                }
            }
        }
        urls.retain(|u| !u.is_empty());
        if urls.is_empty() {
            return Err(invalid("give 'url' or 'urls'"));
        }
        if urls.len() > MAX_URLS {
            return Err(invalid(&format!(
                "at most {MAX_URLS} URLs per call (got {})",
                urls.len()
            )));
        }
        let render_asked = args.get("render").and_then(|v| v.as_bool()) == Some(true);
        let renderer = self.renderer.as_deref().filter(|_| render_asked);
        // Asked for a browser that is not there: said, then fetched as usual.
        let mut note = String::new();
        if render_asked && renderer.is_none() {
            note.push_str(
                "[render is off here (web_fetch_render = on and a browser turn it on); fetched \
                 directly]\n",
            );
        }
        // A backend chosen but not usable: said with every result.
        if let Some(why) = self.plan.note() {
            note.push_str(&format!("[{why}]\n"));
        }
        let note = note.as_str();
        if urls.len() == 1 {
            return Ok(match self.fetch_one(&urls[0], MAX_CHARS, renderer).await {
                Ok(text) => ToolOutput::ok(format!("{note}{text}")),
                Err(e) => ToolOutput::error(format!("{note}{e}")),
            });
        }
        // Several: in parallel (a few at a time; one at a time in the
        // browser), reported in the order given.
        let share = (MAX_TOTAL_CHARS / urls.len()).clamp(MIN_SHARE, MAX_CHARS);
        let results: Vec<Result<String, String>> = futures_util::stream::iter(
            urls.clone()
                .into_iter()
                .map(|url| async move { self.fetch_one(&url, share, renderer).await }),
        )
        .buffered(if renderer.is_some() { 1 } else { PARALLEL })
        .collect()
        .await;
        let failures = results.iter().filter(|r| r.is_err()).count();
        let mut out = note.to_string();
        for (url, result) in urls.iter().zip(results) {
            out.push_str(&format!("=== {url} ===\n"));
            match result {
                Ok(text) => out.push_str(&text),
                Err(e) => out.push_str(&format!("[failed: {e}]")),
            }
            out.push_str("\n\n");
        }
        let out = out.trim_end().to_string();
        Ok(if failures == urls.len() {
            ToolOutput::error(out)
        } else {
            ToolOutput::ok(out)
        })
    }
}

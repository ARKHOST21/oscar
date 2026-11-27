//! `oscar update`: install a newer release, verified, only when asked.
//!
//! By default releases are announced by a signed manifest on the website
//! (`update_manifest`, by default `https://oscar-agent.com/latest.json`;
//! the format is in docs/operations.md, "Release channel"):
//!
//! 1. Download `latest.json` and `latest.json.minisig` and verify the
//!    signature with the public key built into this binary
//!    (`release/oscar-release.pub`) before anything in the manifest is read.
//!    The signed comment must name the manifest and its date
//!    (`oscar latest.json <date> …`); a manifest older than one this home
//!    already accepted is refused, so an old signed manifest cannot be
//!    replayed. A build with the placeholder key refuses to go on.
//! 2. Take the entry of the channel: `stable` (the default) or `beta` (the
//!    newer of beta and stable) — `update_channel`, `--channel`. An entry
//!    older than the running version is not installed unless
//!    `--allow-downgrade`.
//! 3. Download the archive for this machine from the URL the manifest gives
//!    (any host, HTTPS only) and check its size and SHA-256 against the
//!    signed manifest, which is the authority.
//! 4. Unpack `oscar`, check it runs and reports the new version, keep the
//!    current binary as `.oscar.previous` beside it, and rename the new one
//!    into place (atomic). `--rollback` swaps them back.
//! 5. If the gateway runs as a service, offer to restart it (`--restart`
//!    restarts without asking).
//!
//! `--tag` installs a release the manifest names, or an older one from the
//! public repository (`update_releases`), verified by the signed
//! `SHA256SUMS` attached to that release.
//!
//! `update_source = forge` keeps the old route, a Gitea/Forgejo forge's
//! release API (`update_url`, `update_repo`): there a token for a private
//! repository (`OSCAR_UPDATE_TOKEN`) is sent only to the forge's own origin.
//! No token is ever sent to the manifest host or a download host. HTTPS is
//! required except on loopback. `--from-source [DIR]` instead pulls a git
//! checkout, builds it with cargo and installs the result the same way.

use crate::connectors::Lookup;
use anyhow::{Context, Result, anyhow, bail};
use sha2::Digest;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// The signed release manifest (the default source).
pub const DEFAULT_MANIFEST: &str = "https://oscar-agent.com/latest.json";
/// The public repository the release files are attached to.
pub const DEFAULT_RELEASES: &str = "https://gitlab.com/ArkHost/oscar-agent";
/// The forge of `update_source = forge` (the old route, opt-in only).
pub const DEFAULT_API: &str = "https://git.arkhost.cloud/api/v1";
pub const DEFAULT_REPO: &str = "ArkHost/OscarAgent";
pub const SUMS: &str = "SHA256SUMS";
pub const SUMS_SIG: &str = "SHA256SUMS.minisig";
/// The manifest's file name, as its signed comment names it.
pub const MANIFEST: &str = "latest.json";
/// The manifest format this binary reads.
pub const MANIFEST_SCHEMA: u64 = 1;
/// Where a home remembers the date of the newest manifest it accepted.
pub const MANIFEST_SEEN: &str = "update-manifest.seen";

/// The release signing public key (minisign format), fixed at build time.
const PUBLIC_KEY: &str = include_str!("../../../release/oscar-release.pub");

/// The most a release archive may weigh.
const MAX_ASSET: usize = 200 * 1024 * 1024;
const MAX_SMALL: usize = 1024 * 1024;

#[derive(clap::Args, Debug)]
pub(crate) struct UpdateArgs {
    /// Only say whether a newer release exists; change nothing.
    #[arg(long)]
    check: bool,
    /// Put back the binary the last update replaced (and run again to undo).
    #[arg(long, conflicts_with_all = ["check", "from_source", "tag"])]
    rollback: bool,
    /// Restart the gateway service afterwards without asking.
    #[arg(long)]
    restart: bool,
    /// stable (releases) or beta (pre-releases too). Default: update_channel
    /// in config.toml, else stable.
    #[arg(long, value_parser = ["stable", "beta"])]
    channel: Option<String>,
    /// Install this release (a tag such as v0.2.0), older ones included.
    #[arg(long, value_name = "TAG")]
    tag: Option<String>,
    /// Install the channel's release even when it is older than this one
    /// (going back from beta to stable, for example).
    #[arg(long, conflicts_with_all = ["rollback", "from_source"])]
    allow_downgrade: bool,
    /// Install without asking (needed without a terminal).
    #[arg(long, short)]
    yes: bool,
    /// Build from a git checkout instead: `git pull`, `cargo build
    /// --release`, install. DIR defaults to the checkout this binary was
    /// built from.
    #[arg(long, value_name = "DIR", num_args = 0..=1, default_missing_value = "")]
    from_source: Option<PathBuf>,
    /// The binary to replace (default: the running one).
    #[arg(long, hide = true, value_name = "PATH")]
    binary: Option<PathBuf>,
}

// ---- versions ----

/// A release version: `1.2.3`, `v1.2.3-beta.1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let text = text.split('+').next()?;
        let (core, pre) = match text.split_once('-') {
            Some((c, p)) => (c, p.split('.').map(str::to_string).collect()),
            None => (text, Vec::new()),
        };
        let mut parts = core.split('.');
        let mut out = [0u64; 3];
        for slot in &mut out {
            *slot = parts.next()?.parse().ok()?;
        }
        if parts.next().is_some() {
            return None;
        }
        Some(Self { core: out, pre })
    }

    fn is_pre(&self) -> bool {
        !self.pre.is_empty()
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.core;
        write!(f, "{a}.{b}.{c}")?;
        if self.is_pre() {
            write!(f, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering;
        match self.core.cmp(&other.core) {
            Ordering::Equal => {}
            o => return o,
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => return Ordering::Equal,
            (true, false) => return Ordering::Greater,
            (false, true) => return Ordering::Less,
            _ => {}
        }
        for (a, b) in self.pre.iter().zip(&other.pre) {
            let o = match (a.parse::<u64>(), b.parse::<u64>()) {
                (Ok(x), Ok(y)) => x.cmp(&y),
                (Ok(_), Err(_)) => Ordering::Less,
                (Err(_), Ok(_)) => Ordering::Greater,
                _ => a.cmp(b),
            };
            if o != Ordering::Equal {
                return o;
            }
        }
        self.pre.len().cmp(&other.pre.len())
    }
}

pub(crate) fn current_version() -> Version {
    Version::parse(env!("CARGO_PKG_VERSION")).unwrap_or(Version {
        core: [0, 0, 0],
        pre: Vec::new(),
    })
}

/// A tag usable in a URL path: `v` and a version, nothing else.
fn safe_tag(tag: &str) -> bool {
    tag.starts_with('v')
        && Version::parse(tag).is_some()
        && tag
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
}

// ---- downloading ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Channel {
    Stable,
    Beta,
}

fn is_loopback(url: &reqwest::Url) -> bool {
    match url.host_str() {
        Some("localhost") => true,
        Some(host) => host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback()),
        None => false,
    }
}

/// HTTPS, or plain HTTP to this machine (tests, a local mirror).
fn allowed_scheme(url: &reqwest::Url) -> bool {
    url.scheme() == "https" || (url.scheme() == "http" && is_loopback(url))
}

/// A client that follows no redirects by itself (see [`fetch`]).
fn http_client() -> Result<reqwest::Client> {
    Ok(oscar_net::builder()
        .user_agent(format!("Oscar-Agent/{}", env!("CARGO_PKG_VERSION")))
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(300))
        .build()?)
}

fn too_large(url: &reqwest::Url, limit: usize) -> anyhow::Error {
    if limit >= 1_048_576 {
        anyhow!("{}: larger than {} MB", shown(url), limit / 1_048_576)
    } else {
        anyhow!("{}: larger than {limit} bytes", shown(url))
    }
}

/// GET `url`, following up to five redirects by hand (each hop must be
/// HTTPS, or HTTP on loopback), at most `limit` bytes. `token` is sent only
/// to URLs on the origin of the URL it comes with; `forge_hints` adds the
/// token hints a forge's 401/403/404 deserve.
async fn fetch(
    client: &reqwest::Client,
    url: &str,
    limit: usize,
    token: Option<(&oscar_core::Secret, &reqwest::Url)>,
    forge_hints: bool,
) -> Result<Vec<u8>> {
    let mut url = reqwest::Url::parse(url).map_err(|e| anyhow!("{url}: {e}"))?;
    for _ in 0..6 {
        if !allowed_scheme(&url) {
            bail!(
                "refusing to download over {}: {}",
                url.scheme(),
                shown(&url)
            );
        }
        let mut request = client.get(url.clone());
        if let Some((token, home)) = token
            && url.origin() == home.origin()
        {
            request = request.header("Authorization", format!("token {}", token.expose()));
        }
        let mut response = request
            .send()
            .await
            .map_err(|e| anyhow!("{}: {}", shown(&url), oscar_core::redact(&e.to_string())))?;
        let status = response.status();
        if status.is_redirection() {
            let next = response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| anyhow!("{}: redirect without a location", shown(&url)))?;
            url = url.join(next)?;
            continue;
        }
        if !status.is_success() {
            let hint = match status.as_u16() {
                401 | 403 | 404 if forge_hints && token.is_none() => {
                    " (a private repository needs OSCAR_UPDATE_TOKEN in credentials.env)"
                }
                401 | 403 if forge_hints => " (check OSCAR_UPDATE_TOKEN)",
                _ => "",
            };
            bail!("{}: HTTP {status}{hint}", shown(&url));
        }
        if response.content_length().is_some_and(|n| n > limit as u64) {
            return Err(too_large(&url, limit));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            if body.len() + chunk.len() > limit {
                return Err(too_large(&url, limit));
            }
            body.extend_from_slice(&chunk);
        }
        return Ok(body);
    }
    bail!("{}: too many redirects", shown(&url))
}

/// A URL for messages: no query string (it could carry a token).
fn shown(url: &reqwest::Url) -> String {
    let mut u = url.clone();
    u.set_query(None);
    let _ = u.set_password(None);
    u.to_string()
}

/// `value` as a URL `key` may hold: HTTPS, or HTTP on loopback.
fn source_url(key: &str, value: &str) -> Result<reqwest::Url> {
    let url = reqwest::Url::parse(value.trim()).map_err(|e| anyhow!("{key} {value}: {e}"))?;
    if !allowed_scheme(&url) {
        bail!("{key} must use https:// (got {})", shown(&url));
    }
    Ok(url)
}

// ---- the release manifest ----

/// Where the manifest and the release files are.
pub(crate) struct ManifestSource {
    manifest: reqwest::Url,
    releases: String,
    /// The file remembering the newest manifest date accepted (none: no
    /// memory, as in some tests).
    seen: Option<PathBuf>,
    client: reqwest::Client,
}

impl ManifestSource {
    pub fn new(manifest: &str, releases: &str, seen: Option<PathBuf>) -> Result<Self> {
        let manifest = source_url("update_manifest", manifest)?;
        let releases = releases.trim().trim_end_matches('/').to_string();
        source_url("update_releases", &releases)?;
        Ok(Self {
            manifest,
            releases,
            seen,
            client: http_client()?,
        })
    }

    /// From config.toml and the environment. No token is read: the
    /// manifest and the downloads are public.
    pub fn from_lookup(lookup: &Lookup) -> Result<Self> {
        let manifest = lookup
            .get("OSCAR_UPDATE_MANIFEST")
            .unwrap_or_else(|| DEFAULT_MANIFEST.to_string());
        let releases = lookup
            .get("OSCAR_UPDATE_RELEASES")
            .unwrap_or_else(|| DEFAULT_RELEASES.to_string());
        Self::new(
            &manifest,
            &releases,
            Some(lookup.home().join(MANIFEST_SEEN)),
        )
    }

    /// `latest.json.minisig` beside the manifest.
    fn signature_url(&self) -> String {
        let mut url = self.manifest.clone();
        url.set_path(&format!("{}.minisig", self.manifest.path()));
        url.to_string()
    }

    /// A file attached to release `tag` in the public repository (GitLab's
    /// permanent release-asset link).
    fn release_file(&self, tag: &str, file: &str) -> String {
        format!("{}/-/releases/{tag}/downloads/{file}", self.releases)
    }

    async fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>> {
        fetch(&self.client, url, limit, None, false).await
    }

    /// The date of the newest manifest accepted before, if remembered.
    fn seen_date(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.seen.as_ref()?).ok()?;
        let date = text.trim();
        is_date(date).then(|| date.to_string())
    }

    /// Remember `date` when it is the newest yet (best effort).
    fn remember(&self, date: &str) {
        let Some(path) = &self.seen else { return };
        if self.seen_date().is_some_and(|seen| seen.as_str() >= date) {
            return;
        }
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        if std::fs::write(&tmp, format!("{date}\n")).is_ok() && std::fs::rename(&tmp, path).is_err()
        {
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ`, the one date form the manifest uses (so dates
/// compare as text).
pub(crate) fn is_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 20
        && b.iter().enumerate().all(|(i, c)| match i {
            4 | 7 => *c == b'-',
            10 => *c == b'T',
            13 | 16 => *c == b':',
            19 => *c == b'Z',
            _ => c.is_ascii_digit(),
        })
}

/// Check that `sig` is a signature of the manifest `bytes` by `key` and
/// that its signed comment names the manifest: `oscar latest.json <date>
/// …`. Returns the signed date. Runs before anything reads `bytes`.
pub(crate) fn verify_manifest(
    key: &minisign_verify::PublicKey,
    bytes: &[u8],
    sig: &[u8],
) -> Result<String> {
    let sig = std::str::from_utf8(sig).map_err(|_| anyhow!("{MANIFEST}.minisig is not text"))?;
    let signature = minisign_verify::Signature::decode(sig)
        .map_err(|e| anyhow!("{MANIFEST}.minisig is not a minisign signature: {e}"))?;
    key.verify(bytes, &signature, true).map_err(|e| {
        anyhow!(
            "the signature of the release manifest ({MANIFEST}) does not verify: {e}; nothing \
             was read from it and nothing was changed"
        )
    })?;
    let comment = signature.trusted_comment();
    let words: Vec<&str> = comment.split_whitespace().collect();
    match words.as_slice() {
        ["oscar", "latest.json", date, ..] if is_date(date) => Ok(date.to_string()),
        _ => bail!(
            "{MANIFEST}.minisig is signed for something else (its signed comment is `{comment}`), \
             not a release manifest (`oscar {MANIFEST} <date> …`)"
        ),
    }
}

/// One file of a release in the manifest.
#[derive(Debug, Clone)]
pub(crate) struct Download {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

/// A channel's entry in the manifest.
#[derive(Debug, Clone)]
pub(crate) struct Offer {
    pub tag: String,
    pub version: Version,
    pub notes_url: Option<String>,
    pub min_from: Option<Version>,
    /// By target triple.
    pub assets: BTreeMap<String, Download>,
}

/// A verified manifest.
#[derive(Debug, Clone)]
pub(crate) struct Manifest {
    /// The signed date.
    pub date: String,
    pub stable: Option<Offer>,
    pub beta: Option<Offer>,
}

impl Manifest {
    /// The entry `channel` installs: stable's, or the newer of beta's and
    /// stable's.
    pub fn offer(&self, channel: Channel) -> Option<&Offer> {
        match channel {
            Channel::Stable => self.stable.as_ref(),
            Channel::Beta => match (&self.beta, &self.stable) {
                (Some(b), Some(s)) => Some(if s.version > b.version { s } else { b }),
                (b, s) => b.as_ref().or(s.as_ref()),
            },
        }
    }

    /// The entry for `tag` (or its version), if the manifest names it.
    pub fn tagged(&self, tag: &str) -> Option<&Offer> {
        let wanted = Version::parse(tag);
        [&self.stable, &self.beta]
            .into_iter()
            .flatten()
            .find(|o| o.tag == tag || Some(&o.version) == wanted.as_ref())
    }
}

/// Read a manifest whose signature (dated `signed_date`) was verified.
pub(crate) fn parse_manifest(bytes: &[u8], signed_date: &str) -> Result<Manifest> {
    use serde_json::Value;
    let value: Value = serde_json::from_slice(bytes).context("the release manifest is not JSON")?;
    let schema = value
        .get("schema")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow!("the release manifest has no schema number"))?;
    if schema != MANIFEST_SCHEMA {
        bail!(
            "the release manifest has format {schema}, and this oscar reads format \
             {MANIFEST_SCHEMA}: install a newer oscar with install.sh"
        );
    }
    if value.get("name").and_then(Value::as_str) != Some("oscar") {
        bail!("the release manifest is not Oscar's (its name is not \"oscar\")");
    }
    if let Some(date) = value.get("date")
        && date.as_str() != Some(signed_date)
    {
        bail!("the release manifest's date is not the one its signature names ({signed_date})");
    }
    let channels = value
        .get("channels")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("the release manifest has no channels"))?;
    let offer = |name: &str| -> Result<Option<Offer>> {
        match channels.get(name) {
            None | Some(Value::Null) => Ok(None),
            Some(entry) => parse_offer(name, entry).map(Some),
        }
    };
    Ok(Manifest {
        date: signed_date.to_string(),
        stable: offer("stable")?,
        beta: offer("beta")?,
    })
}

fn parse_offer(channel: &str, entry: &serde_json::Value) -> Result<Offer> {
    use serde_json::Value;
    let bad = |what: String| anyhow!("the {channel} entry of the release manifest {what}");
    let text = |v: &Value, key: &str| {
        v.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let raw = text(entry, "version").ok_or_else(|| bad("has no version".into()))?;
    let version = Version::parse(&raw).ok_or_else(|| bad(format!("has a bad version `{raw}`")))?;
    let tag = text(entry, "tag").unwrap_or_else(|| format!("v{version}"));
    if !safe_tag(&tag) || Version::parse(&tag).as_ref() != Some(&version) {
        return Err(bad(format!(
            "has tag `{tag}`, not one for version {version}"
        )));
    }
    let min_from = match text(entry, "min_from") {
        Some(m) => {
            Some(Version::parse(&m).ok_or_else(|| bad(format!("has a bad min_from `{m}`")))?)
        }
        None => None,
    };
    let mut assets = BTreeMap::new();
    for (target, asset) in entry
        .get("assets")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
    {
        let url = text(asset, "url").ok_or_else(|| bad(format!("has no URL for {target}")))?;
        let sha256 = text(asset, "sha256")
            .map(|h| h.to_ascii_lowercase())
            .filter(|h| h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit()))
            .ok_or_else(|| bad(format!("has no SHA-256 for {target}")))?;
        let size = asset
            .get("size")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .ok_or_else(|| bad(format!("has no size for {target}")))?;
        assets.insert(target.clone(), Download { url, sha256, size });
    }
    Ok(Offer {
        tag,
        version,
        notes_url: text(entry, "notes_url"),
        min_from,
        assets,
    })
}

// ---- the forge (update_source = forge) ----

/// A Gitea/Forgejo forge's releases (the old route, opt-in).
pub(crate) struct Forge {
    api: reqwest::Url,
    repo: String,
    token: Option<oscar_core::Secret>,
    client: reqwest::Client,
}

impl Forge {
    pub fn new(api: &str, repo: &str, token: Option<oscar_core::Secret>) -> Result<Self> {
        let mut api = api.trim().trim_end_matches('/').to_string();
        if !api.ends_with("/api/v1") {
            api.push_str("/api/v1");
        }
        let api = reqwest::Url::parse(&format!("{api}/"))
            .map_err(|e| anyhow!("update_url {api}: {e}"))?;
        if !allowed_scheme(&api) {
            bail!("update_url must use https:// (got {api})");
        }
        if crate::config_cmd::validate("update_repo", repo).is_err() {
            bail!("update_repo must be owner/repo (got `{repo}`)");
        }
        Ok(Self {
            api,
            repo: repo.to_string(),
            token,
            // Redirects are followed by hand, so the token never leaves the
            // forge's origin.
            client: http_client()?,
        })
    }

    /// From config.toml, credentials.env and the environment.
    pub fn from_lookup(lookup: &Lookup) -> Result<Self> {
        let api = lookup
            .get("OSCAR_UPDATE_URL")
            .unwrap_or_else(|| DEFAULT_API.to_string());
        let repo = lookup
            .get("OSCAR_UPDATE_REPO")
            .unwrap_or_else(|| DEFAULT_REPO.to_string());
        let token = lookup
            .get("OSCAR_UPDATE_TOKEN")
            .map(oscar_core::Secret::new);
        Self::new(&api, &repo, token)
    }

    /// GET `url` (following up to five redirects), at most `limit` bytes.
    /// The token goes only to URLs on the forge's own origin.
    pub async fn get(&self, url: &str, limit: usize) -> Result<Vec<u8>> {
        let token = self.token.as_ref().map(|t| (t, &self.api));
        fetch(&self.client, url, limit, token, true).await
    }

    /// Every published release (newest first, as the forge lists them).
    pub async fn releases(&self) -> Result<Vec<Release>> {
        let url = self
            .api
            .join(&format!("repos/{}/releases?limit=50", self.repo))?;
        let body = self.get(url.as_str(), 16 * MAX_SMALL).await?;
        let value: serde_json::Value =
            serde_json::from_slice(&body).context("the forge's release list is not JSON")?;
        let list = value
            .as_array()
            .ok_or_else(|| anyhow!("the forge's release list is not a list"))?;
        Ok(list.iter().filter_map(Release::from_json).collect())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Asset {
    pub name: String,
    pub url: String,
}

#[derive(Debug, Clone)]
pub(crate) struct Release {
    pub tag: String,
    pub version: Version,
    pub prerelease: bool,
    pub draft: bool,
    pub page: String,
    pub assets: Vec<Asset>,
}

impl Release {
    fn from_json(v: &serde_json::Value) -> Option<Self> {
        let tag = v.get("tag_name")?.as_str()?.to_string();
        let version = Version::parse(&tag)?;
        let assets = v
            .get("assets")
            .and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        Some(Asset {
                            name: x.get("name")?.as_str()?.to_string(),
                            url: x.get("browser_download_url")?.as_str()?.to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            tag,
            prerelease: v
                .get("prerelease")
                .and_then(|x| x.as_bool())
                .unwrap_or(false)
                || version.is_pre(),
            draft: v.get("draft").and_then(|x| x.as_bool()).unwrap_or(false),
            page: v
                .get("html_url")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string(),
            version,
            assets,
        })
    }

    fn asset(&self, name: &str) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == name)
    }
}

/// The newest release of `channel`, or the one tagged `tag`.
pub(crate) fn pick(releases: &[Release], channel: Channel, tag: Option<&str>) -> Option<Release> {
    let published = releases.iter().filter(|r| !r.draft);
    if let Some(tag) = tag {
        let wanted = Version::parse(tag);
        return published
            .clone()
            .find(|r| r.tag == tag || Some(&r.version) == wanted.as_ref())
            .cloned();
    }
    published
        .filter(|r| channel == Channel::Beta || !r.prerelease)
        .max_by(|a, b| a.version.cmp(&b.version))
        .cloned()
}

/// The release target of this machine, as the archives name it.
pub(crate) fn target() -> Result<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("linux", "x86_64") => Ok("x86_64-unknown-linux-musl"),
        ("linux", "aarch64") => Ok("aarch64-unknown-linux-musl"),
        (os, arch) => bail!(
            "there are no prebuilt binaries for {arch}-{os}; build from source with \
             `oscar update --from-source`"
        ),
    }
}

pub(crate) fn asset_name(tag: &str, target: &str) -> String {
    format!("oscar-{tag}-{target}.tar.gz")
}

// ---- verification ----

/// The built-in release key, or `None` while it is the placeholder.
pub(crate) fn built_in_key() -> Option<minisign_verify::PublicKey> {
    if PUBLIC_KEY.contains("PLACEHOLDER") {
        return None;
    }
    minisign_verify::PublicKey::decode(PUBLIC_KEY.trim()).ok()
}

/// Check that `sig` is a signature of `sums` by `key`, and that its signed
/// comment names `tag` (so an old signed list cannot pass for a new release).
pub(crate) fn verify_sums(
    key: &minisign_verify::PublicKey,
    sums: &[u8],
    sig: &[u8],
    tag: &str,
) -> Result<()> {
    let sig = std::str::from_utf8(sig).map_err(|_| anyhow!("{SUMS_SIG} is not text"))?;
    let signature = minisign_verify::Signature::decode(sig)
        .map_err(|e| anyhow!("{SUMS_SIG} is not a minisign signature: {e}"))?;
    // Legacy (non-prehashed) signatures are fine for a small file.
    key.verify(sums, &signature, true)
        .map_err(|e| anyhow!("the signature of {SUMS} does not verify: {e}"))?;
    let comment = signature.trusted_comment();
    if !comment.split_whitespace().any(|w| w == tag) {
        bail!(
            "{SUMS} is signed for another release (its signed comment is `{comment}`), not {tag}"
        );
    }
    Ok(())
}

/// The SHA-256 the signed list gives for `name`.
pub(crate) fn expected_hash(sums: &[u8], name: &str) -> Result<String> {
    let text = std::str::from_utf8(sums).map_err(|_| anyhow!("{SUMS} is not text"))?;
    for line in text.lines() {
        let mut parts = line.split_whitespace();
        let (Some(hash), Some(file)) = (parts.next(), parts.next()) else {
            continue;
        };
        let file = file.trim_start_matches('*');
        if file == name && hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok(hash.to_ascii_lowercase());
        }
    }
    bail!("{SUMS} has no entry for {name}")
}

fn sha256_hex(bytes: &[u8]) -> String {
    sha2::Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The `oscar` binary inside a release archive.
pub(crate) fn unpack_binary(archive: &[u8]) -> Result<Vec<u8>> {
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive));
    for entry in tar.entries().context("the release archive is damaged")? {
        let mut entry = entry?;
        let is_oscar = entry.path()?.file_name().is_some_and(|n| n == "oscar");
        if is_oscar && entry.header().entry_type().is_file() {
            let mut bytes = Vec::new();
            entry
                .by_ref()
                .take(MAX_ASSET as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_ASSET {
                bail!("the binary in the release archive is too large");
            }
            return Ok(bytes);
        }
    }
    bail!("the release archive has no `oscar` binary")
}
// ---- installing ----

/// `.oscar.previous` beside `binary`.
pub(crate) fn previous_of(binary: &Path) -> PathBuf {
    let name = binary
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("oscar");
    binary.with_file_name(format!(".{name}.previous"))
}

/// What `binary --version` prints (first line), within 30 seconds.
pub(crate) fn version_of(binary: &Path) -> Result<String> {
    // A file just written can be "busy" for a moment when another thread of
    // this process forks while it is still open for writing (ETXTBSY): wait
    // and try again rather than call a good binary broken.
    const ETXTBSY: i32 = 26;
    let mut tries = 0;
    let mut child = loop {
        match std::process::Command::new(binary)
            .arg("--version")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Err(e) if e.raw_os_error() == Some(ETXTBSY) && tries < 20 => {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            other => break other.with_context(|| format!("could not run {}", binary.display()))?,
        }
    };
    let started = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            break;
        }
        if started.elapsed() > std::time::Duration::from_secs(30) {
            let _ = child.kill();
            let _ = child.wait();
            bail!("{} --version did not finish", binary.display());
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        bail!("{} --version failed ({})", binary.display(), out.status);
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_string())
}

/// A hard link of `from` at `to` (a copy where links are not possible).
fn link_or_copy(from: &Path, to: &Path) -> Result<()> {
    let _ = std::fs::remove_file(to);
    if std::fs::hard_link(from, to).is_err() {
        std::fs::copy(from, to).with_context(|| format!("copy {}", from.display()))?;
    }
    Ok(())
}

/// Put `bytes` in place of `binary` atomically, keeping the current one as
/// `.oscar.previous`. The new binary must run and report `expected` (when
/// given) before anything is replaced.
pub(crate) fn install_binary(
    binary: &Path,
    bytes: &[u8],
    expected: Option<&str>,
) -> Result<String> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let dir = binary
        .parent()
        .ok_or_else(|| anyhow!("{} has no folder", binary.display()))?;
    let name = binary
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("oscar");
    let fresh = dir.join(format!(".{name}.new-{}", std::process::id()));
    let _ = std::fs::remove_file(&fresh);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&fresh)
        .map_err(|e| {
            anyhow!(
                "cannot write to {}: {e} (run with the rights to change {}, or reinstall)",
                dir.display(),
                binary.display()
            )
        })?;
    let written = file
        .write_all(bytes)
        .and_then(|_| file.sync_all())
        .and_then(|_| std::fs::set_permissions(&fresh, std::fs::Permissions::from_mode(0o755)));
    drop(file);
    if let Err(e) = written {
        let _ = std::fs::remove_file(&fresh);
        bail!("write {}: {e}", fresh.display());
    }
    let reported = match version_of(&fresh) {
        Ok(v) => v,
        Err(e) => {
            let _ = std::fs::remove_file(&fresh);
            bail!("the new binary does not run on this machine: {e}");
        }
    };
    if let Some(expected) = expected
        && !reported
            .split_whitespace()
            .any(|w| w.trim_start_matches('v') == expected)
    {
        let _ = std::fs::remove_file(&fresh);
        bail!("the new binary reports `{reported}`, not version {expected}; nothing was changed");
    }
    if binary.exists() {
        let previous = previous_of(binary);
        let keep = dir.join(format!(".{name}.keep-{}", std::process::id()));
        if let Err(e) = link_or_copy(binary, &keep).and_then(|_| {
            std::fs::rename(&keep, &previous)
                .with_context(|| format!("keep {}", previous.display()))
        }) {
            let _ = std::fs::remove_file(&fresh);
            let _ = std::fs::remove_file(&keep);
            return Err(e);
        }
    }
    if let Err(e) = std::fs::rename(&fresh, binary) {
        let _ = std::fs::remove_file(&fresh);
        bail!("replace {}: {e}", binary.display());
    }
    Ok(reported)
}

/// Swap `binary` and `.oscar.previous`. Returns what each reports now:
/// (the restored one, the one set aside).
pub(crate) fn swap_previous(binary: &Path) -> Result<(String, String)> {
    let previous = previous_of(binary);
    if !previous.is_file() {
        bail!(
            "there is no previous binary to go back to ({} does not exist); it is kept by `oscar \
             update`",
            previous.display()
        );
    }
    let back = version_of(&previous).unwrap_or_else(|_| "an unknown version".into());
    let now = version_of(binary).unwrap_or_else(|_| "an unknown version".into());
    let name = binary
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("oscar");
    let swap = binary.with_file_name(format!(".{name}.swap-{}", std::process::id()));
    link_or_copy(binary, &swap)?;
    std::fs::rename(&previous, binary).with_context(|| format!("restore {}", binary.display()))?;
    std::fs::rename(&swap, &previous).with_context(|| format!("keep {}", previous.display()))?;
    Ok((back, now))
}

// ---- the command ----

fn channel_of(args: &UpdateArgs, lookup: &Lookup) -> Result<Channel> {
    let raw = args
        .channel
        .clone()
        .or_else(|| lookup.get("OSCAR_UPDATE_CHANNEL"))
        .unwrap_or_else(|| "stable".into());
    match raw.trim().to_ascii_lowercase().as_str() {
        "stable" => Ok(Channel::Stable),
        "beta" => Ok(Channel::Beta),
        other => bail!("update_channel must be stable or beta (got `{other}`)"),
    }
}

fn binary_of(args: &UpdateArgs) -> Result<PathBuf> {
    match &args.binary {
        Some(b) => Ok(b.clone()),
        None => std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .context("where is this oscar binary?"),
    }
}

fn agreed(question: &str, yes: bool) -> Result<bool> {
    if yes {
        return Ok(true);
    }
    if !crate::setup::terminal() {
        bail!("{question} — confirm with --yes (there is no terminal to ask on)");
    }
    crate::setup::confirm(question, true)
}

/// After a new binary is in place: restart the gateway service when asked
/// (or when the user agrees), and say what else still runs the old one.
fn after_install(home: &Path, restart: bool) -> Result<()> {
    if let Some((_, scope)) = crate::service::installed(home) {
        let unit = crate::service::unit(home);
        let go = restart
            || (crate::setup::terminal()
                && crate::setup::confirm(
                    &format!("Restart the gateway service ({unit}) so it runs the new binary?"),
                    true,
                )?);
        if go {
            crate::service::restart(home, scope)?;
            println!("restarted {unit}");
        } else {
            println!(
                "the gateway service still runs the old binary until it restarts: `systemctl{} \
                 restart {unit}`",
                scope.flag()
            );
        }
    }
    // Other profiles' services run the same binary.
    if let Some(user_home) = crate::profile_cmd::user_home() {
        let mut others = Vec::new();
        let root = crate::profile_cmd::root(&user_home);
        let mut homes = vec![root.clone()];
        if let Ok(entries) = std::fs::read_dir(root.join("profiles")) {
            homes.extend(entries.flatten().map(|e| e.path()));
        }
        for other in homes {
            if other != home && crate::service::installed(&other).is_some() {
                others.push(crate::service::unit(&other));
            }
        }
        if !others.is_empty() {
            println!(
                "also running this binary as services (restart them too): {}",
                others.join(", ")
            );
        }
    }
    for (pid, what) in crate::ops::running_gateways(home) {
        println!("note: `oscar {what}` (pid {pid}) still runs the old binary until it restarts");
    }
    Ok(())
}

/// The whole update against `forge` (`update_source = forge`), verified
/// with `key`, replacing `binary`. Separate from [`run`] so tests can bring
/// their own forge and key.
pub(crate) async fn update_from_forge(
    forge: &Forge,
    key: Option<&minisign_verify::PublicKey>,
    binary: &Path,
    channel: Channel,
    tag: Option<&str>,
    check: bool,
    yes: bool,
) -> Result<Option<String>> {
    let releases = forge.releases().await?;
    let current = current_version();
    let Some(release) = pick(&releases, channel, tag) else {
        match tag {
            Some(t) => bail!("there is no release {t}"),
            None => {
                println!(
                    "no {} release published yet (you have {current})",
                    if channel == Channel::Beta {
                        "beta"
                    } else {
                        "stable"
                    }
                );
                return Ok(None);
            }
        }
    };
    if tag.is_none() && release.version <= current {
        println!(
            "oscar {current} is up to date (newest {}: {})",
            channel_name(channel),
            release.tag
        );
        return Ok(None);
    }
    if check {
        println!(
            "oscar {} is available (you have {current}){}; install it with `oscar update`",
            release.version,
            if release.page.is_empty() {
                String::new()
            } else {
                format!(" — {}", release.page)
            }
        );
        return Ok(None);
    }
    let key = key.ok_or_else(|| {
        anyhow!(
            "this build has no release signing key (release/oscar-release.pub is a placeholder), \
             so a download cannot be verified; nothing was changed. Build from source with \
             `oscar update --from-source`, or install a release build."
        )
    })?;
    let target = target()?;
    let name = asset_name(&release.tag, target);
    let asset = release
        .asset(&name)
        .ok_or_else(|| anyhow!("release {} has no {name}", release.tag))?;
    let sums_asset = release
        .asset(SUMS)
        .ok_or_else(|| anyhow!("release {} has no {SUMS}", release.tag))?;
    let sig_asset = release.asset(SUMS_SIG).ok_or_else(|| {
        anyhow!(
            "release {} has no {SUMS_SIG}; it cannot be verified",
            release.tag
        )
    })?;
    if !agreed(
        &format!(
            "Install oscar {} over {current} ({})?",
            release.version,
            binary.display()
        ),
        yes,
    )? {
        println!("nothing was changed");
        return Ok(None);
    }
    println!("downloading {} ...", release.tag);
    let sums = forge.get(&sums_asset.url, MAX_SMALL).await?;
    let sig = forge.get(&sig_asset.url, MAX_SMALL).await?;
    verify_sums(key, &sums, &sig, &release.tag)?;
    let expected = expected_hash(&sums, &name)?;
    let archive = forge.get(&asset.url, MAX_ASSET).await?;
    let actual = sha256_hex(&archive);
    if actual != expected {
        bail!(
            "{name}: SHA-256 {actual} does not match the signed {SUMS} ({expected}); nothing was changed"
        );
    }
    println!("verified: signature of {SUMS} and SHA-256 of {name}");
    let bytes = unpack_binary(&archive)?;
    let version = release.version.to_string();
    let reported = install_binary(binary, &bytes, Some(&version))?;
    println!(
        "installed {reported} at {} (the previous binary is kept as {}; `oscar update --rollback` \
         puts it back)",
        binary.display(),
        previous_of(binary).display()
    );
    Ok(Some(version))
}

/// What one `oscar update` run asks for.
#[derive(Debug, Clone)]
pub(crate) struct Request {
    pub channel: Channel,
    pub tag: Option<String>,
    pub check: bool,
    pub yes: bool,
    pub allow_downgrade: bool,
}

fn no_key() -> anyhow::Error {
    anyhow!(
        "this build has no release signing key (release/oscar-release.pub is a placeholder), so \
         the release manifest and its downloads cannot be verified; nothing was changed. Build \
         from source with `oscar update --from-source`, or install a release build."
    )
}

/// The whole update from the signed manifest of `source`, verified with
/// `key`, replacing `binary`; what a terminal would see goes to `out`.
/// Separate from [`run`] so tests can bring their own servers and key.
pub(crate) async fn update_from_manifest(
    source: &ManifestSource,
    key: Option<&minisign_verify::PublicKey>,
    binary: &Path,
    request: &Request,
    out: &mut (dyn Write + Send),
) -> Result<Option<String>> {
    // Nothing is fetched without a key to check it with.
    let key = key.ok_or_else(no_key)?;
    let bytes = source.get(source.manifest.as_str(), MAX_SMALL).await?;
    let sig = source.get(&source.signature_url(), MAX_SMALL).await?;
    // The signature first: nothing in the manifest is read before it passes.
    let date = verify_manifest(key, &bytes, &sig)?;
    if let Some(seen) = source.seen_date()
        && date < seen
    {
        bail!(
            "the release manifest is dated {date}, older than one this oscar already accepted \
             ({seen}): an old signed manifest is being served again; nothing was changed"
        );
    }
    let manifest = parse_manifest(&bytes, &date)?;
    source.remember(&date);
    let current = current_version();
    let channel = channel_name(request.channel);
    let offer = match request.tag.as_deref() {
        Some(tag) => match manifest.tagged(tag) {
            Some(offer) => offer,
            // An older release: from the public repository.
            None => return update_from_release_files(source, key, binary, tag, request, out).await,
        },
        None => match manifest.offer(request.channel) {
            Some(offer) => offer,
            None => {
                writeln!(
                    out,
                    "no {channel} release published yet (you have {current})"
                )?;
                return Ok(None);
            }
        },
    };
    let downgrade = offer.version < current;
    if request.tag.is_none() {
        if offer.version == current {
            writeln!(
                out,
                "oscar {current} is up to date (newest {channel}: {})",
                offer.tag
            )?;
            return Ok(None);
        }
        if downgrade && !request.allow_downgrade {
            writeln!(
                out,
                "the {channel} channel offers oscar {}, older than this one ({current}); not \
                 installing it (an old manifest served again, or a build newer than the \
                 channel). `oscar update --allow-downgrade` installs it anyway",
                offer.version
            )?;
            return Ok(None);
        }
    }
    let blocked = offer.min_from.as_ref().filter(|min| current < **min);
    if request.check {
        let notes = offer
            .notes_url
            .as_deref()
            .map(|u| format!(" — {u}"))
            .unwrap_or_default();
        let how = match (blocked, request.tag.is_some(), downgrade) {
            (Some(min), _, _) => format!(
                "it updates only from {min} or newer: run `oscar update --tag v{min}` first"
            ),
            (None, true, _) => format!("install it with `oscar update --tag {}`", offer.tag),
            (None, false, true) => "install it with `oscar update --allow-downgrade`".to_string(),
            (None, false, false) => "install it with `oscar update`".to_string(),
        };
        writeln!(
            out,
            "oscar {} is available (you have {current}){notes}; {how}",
            offer.version
        )?;
        return Ok(None);
    }
    if let Some(min) = blocked {
        bail!(
            "oscar {} updates only from {min} or newer, and this is {current}: run `oscar update \
             --tag v{min}` first, then `oscar update` again (or reinstall with install.sh); \
             nothing was changed",
            offer.version
        );
    }
    let target = target()?;
    let name = asset_name(&offer.tag, target);
    let asset = offer
        .assets
        .get(target)
        .ok_or_else(|| anyhow!("release {} has no binary for {target}", offer.tag))?;
    let url = reqwest::Url::parse(&asset.url)
        .map_err(|e| anyhow!("the manifest's URL for {name} is not a URL: {e}"))?;
    if !allowed_scheme(&url) {
        bail!(
            "refusing to download over {}: {} (the manifest must give an https:// URL)",
            url.scheme(),
            shown(&url)
        );
    }
    let size = usize::try_from(asset.size)
        .ok()
        .filter(|n| *n <= MAX_ASSET)
        .ok_or_else(|| anyhow!("{name} is larger than {} MB", MAX_ASSET / 1_048_576))?;
    if !agreed(
        &format!(
            "Install oscar {} over {current} ({})?",
            offer.version,
            binary.display()
        ),
        request.yes,
    )? {
        writeln!(out, "nothing was changed")?;
        return Ok(None);
    }
    writeln!(out, "downloading {} ...", offer.tag)?;
    let archive = source.get(url.as_str(), size).await?;
    if archive.len() != size {
        bail!(
            "{name}: {} bytes, not the {size} the signed manifest gives; nothing was changed",
            archive.len()
        );
    }
    let actual = sha256_hex(&archive);
    if actual != asset.sha256 {
        bail!(
            "{name}: SHA-256 {actual} does not match the signed manifest ({}); nothing was changed",
            asset.sha256
        );
    }
    writeln!(
        out,
        "verified: signature of {MANIFEST} (dated {}) and size and SHA-256 of {name}",
        manifest.date
    )?;
    let bytes = unpack_binary(&archive)?;
    let version = offer.version.to_string();
    let reported = install_binary(binary, &bytes, Some(&version))?;
    writeln!(
        out,
        "installed {reported} at {} (the previous binary is kept as {}; `oscar update --rollback` \
         puts it back)",
        binary.display(),
        previous_of(binary).display()
    )?;
    Ok(Some(version))
}

/// Release `tag`, which the manifest no longer names, from the public
/// repository: its signed `SHA256SUMS` (the signed comment must name the
/// tag) and the archive it lists.
async fn update_from_release_files(
    source: &ManifestSource,
    key: &minisign_verify::PublicKey,
    binary: &Path,
    tag: &str,
    request: &Request,
    out: &mut (dyn Write + Send),
) -> Result<Option<String>> {
    let tag = if tag.starts_with('v') {
        tag.to_string()
    } else {
        format!("v{tag}")
    };
    let version = Version::parse(&tag)
        .filter(|_| safe_tag(&tag))
        .ok_or_else(|| anyhow!("`{tag}` is not a release tag (such as v0.2.0)"))?;
    let current = current_version();
    let target = target()?;
    let name = asset_name(&tag, target);
    let sums = source
        .get(&source.release_file(&tag, SUMS), MAX_SMALL)
        .await
        .with_context(|| {
            format!(
                "release {tag} is not in the release manifest, so its {SUMS} was asked of {}",
                source.releases
            )
        })?;
    let sig = source
        .get(&source.release_file(&tag, SUMS_SIG), MAX_SMALL)
        .await
        .with_context(|| format!("release {tag} has no {SUMS_SIG}; it cannot be verified"))?;
    verify_sums(key, &sums, &sig, &tag)?;
    let expected = expected_hash(&sums, &name)?;
    if request.check {
        writeln!(
            out,
            "oscar {version} is available (you have {current}) — {}/-/releases/{tag}; install it \
             with `oscar update --tag {tag}`",
            source.releases
        )?;
        return Ok(None);
    }
    if !agreed(
        &format!(
            "Install oscar {version} over {current} ({})?",
            binary.display()
        ),
        request.yes,
    )? {
        writeln!(out, "nothing was changed")?;
        return Ok(None);
    }
    writeln!(out, "downloading {tag} ...")?;
    let archive = source
        .get(&source.release_file(&tag, &name), MAX_ASSET)
        .await?;
    let actual = sha256_hex(&archive);
    if actual != expected {
        bail!(
            "{name}: SHA-256 {actual} does not match the signed {SUMS} ({expected}); nothing was \
             changed"
        );
    }
    writeln!(out, "verified: signature of {SUMS} and SHA-256 of {name}")?;
    let bytes = unpack_binary(&archive)?;
    let version = version.to_string();
    let reported = install_binary(binary, &bytes, Some(&version))?;
    writeln!(
        out,
        "installed {reported} at {} (the previous binary is kept as {}; `oscar update --rollback` \
         puts it back)",
        binary.display(),
        previous_of(binary).display()
    )?;
    Ok(Some(version))
}

/// Where `oscar update` gets releases from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// The signed manifest (the default).
    Manifest,
    /// A forge's release API (`update_source = forge`, the old route).
    Forge,
}

pub(crate) fn source_of(lookup: &Lookup) -> Result<Source> {
    match lookup
        .get("OSCAR_UPDATE_SOURCE")
        .map(|s| s.trim().to_ascii_lowercase())
        .as_deref()
    {
        None | Some("manifest") => Ok(Source::Manifest),
        Some("forge") => Ok(Source::Forge),
        Some(other) => bail!("update_source must be manifest or forge (got `{other}`)"),
    }
}
fn channel_name(channel: Channel) -> &'static str {
    match channel {
        Channel::Stable => "stable",
        Channel::Beta => "beta",
    }
}

/// The checkout this binary was built from, if it still is one.
fn default_checkout() -> Option<PathBuf> {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.parent()?.parent()?.to_path_buf();
    (root.join(".git").exists() && root.join("crates/oscar-cli").is_dir()).then_some(root)
}

fn from_source(dir: Option<PathBuf>, binary: &Path, yes: bool) -> Result<bool> {
    let dir = match dir.filter(|d| !d.as_os_str().is_empty()) {
        Some(d) => d,
        None => default_checkout().ok_or_else(|| {
            anyhow!("no source checkout known; pass --from-source DIR (a clone of Oscar)")
        })?,
    };
    if !dir.join("crates/oscar-cli/Cargo.toml").is_file() {
        bail!("{} is not an Oscar source checkout", dir.display());
    }
    if !agreed(
        &format!(
            "Pull and build Oscar in {} and install it over {}?",
            dir.display(),
            binary.display()
        ),
        yes,
    )? {
        println!("nothing was changed");
        return Ok(false);
    }
    let run = |program: &str, args: &[&str]| -> Result<()> {
        eprintln!("$ {program} {}", args.join(" "));
        let status = std::process::Command::new(program)
            .args(args)
            .current_dir(&dir)
            .status()
            .with_context(|| format!("could not run {program}"))?;
        if !status.success() {
            bail!(
                "`{program} {}` failed ({status}); nothing was installed",
                args.join(" ")
            );
        }
        Ok(())
    };
    run("git", &["pull", "--ff-only"])?;
    run(
        "cargo",
        &["build", "--release", "--locked", "-p", "oscar-cli"],
    )?;
    let target_dir = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .map(|t| if t.is_absolute() { t } else { dir.join(t) })
        .unwrap_or_else(|| dir.join("target"));
    let built = target_dir.join("release").join("oscar");
    let bytes = std::fs::read(&built).with_context(|| format!("read {}", built.display()))?;
    let reported = install_binary(binary, &bytes, None)?;
    println!(
        "installed {reported} at {} (the previous binary is kept as {})",
        binary.display(),
        previous_of(binary).display()
    );
    Ok(true)
}

pub(crate) async fn run(home: &Path, args: UpdateArgs) -> Result<()> {
    let binary = binary_of(&args)?;
    // A package manager's binary is that manager's to update (or roll
    // back): writing over it would fight the package (a binary given with
    // --binary is the user's own choice).
    if args.binary.is_none()
        && let Some(owner) = crate::packaged::owner(&binary)
    {
        let note = format!(
            "Oscar here ({}) was installed as {}, so that package manager updates it: {}.",
            binary.display(),
            owner.describe(),
            owner.update_hint()
        );
        if args.check {
            println!("{note}");
            return Ok(());
        }
        bail!("{note} `oscar update` would overwrite a file the package owns.");
    }
    if args.rollback {
        let previous = previous_of(&binary);
        if !previous.is_file() {
            bail!(
                "there is no previous binary to go back to ({} does not exist)",
                previous.display()
            );
        }
        let back = version_of(&previous).unwrap_or_else(|_| "?".into());
        if !agreed(
            &format!("Put back {back} at {}?", binary.display()),
            args.yes,
        )? {
            println!("nothing was changed");
            return Ok(());
        }
        let (back, now) = swap_previous(&binary)?;
        println!(
            "rolled back to {back}; {now} is kept as {} (`oscar update --rollback` again undoes this)",
            previous.display()
        );
        return after_install(home, args.restart);
    }
    if args.from_source.is_some() {
        if from_source(args.from_source.clone(), &binary, args.yes)? {
            after_install(home, args.restart)?;
        }
        return Ok(());
    }
    let lookup = Lookup::load(home);
    let channel = channel_of(&args, &lookup)?;
    let key = built_in_key();
    let installed = match source_of(&lookup)? {
        Source::Manifest => {
            if lookup.get("OSCAR_UPDATE_URL").is_some() || lookup.get("OSCAR_UPDATE_REPO").is_some()
            {
                eprintln!(
                    "note: update_url/update_repo name a forge, but update_source is not `forge`, \
                     so the signed release manifest is used (update_source = forge keeps the forge)"
                );
            }
            let source = ManifestSource::from_lookup(&lookup)?;
            let request = Request {
                channel,
                tag: args.tag.clone(),
                check: args.check,
                yes: args.yes,
                allow_downgrade: args.allow_downgrade,
            };
            update_from_manifest(
                &source,
                key.as_ref(),
                &binary,
                &request,
                &mut std::io::stdout(),
            )
            .await?
        }
        Source::Forge => {
            let forge = Forge::from_lookup(&lookup)?;
            update_from_forge(
                &forge,
                key.as_ref(),
                &binary,
                channel,
                args.tag.as_deref(),
                args.check,
                args.yes,
            )
            .await?
        }
    };
    if installed.is_some() {
        after_install(home, args.restart)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::io::Write;
    use std::sync::{Arc, Mutex};

    #[test]
    fn versions_order_like_semver() {
        let v = |s: &str| Version::parse(s).unwrap();
        assert!(v("v1.0.0") > v("0.9.9"));
        assert!(v("1.0.0") > v("1.0.0-beta.2"));
        assert!(v("1.0.0-beta.10") > v("1.0.0-beta.2"));
        assert!(v("1.0.0-beta") > v("1.0.0-alpha.1"));
        assert!(v("1.0.0-beta.1") > v("1.0.0-beta"));
        assert_eq!(v("v0.2.0").to_string(), "0.2.0");
        assert!(Version::parse("1.2").is_none());
        assert!(Version::parse("latest").is_none());
    }

    fn release(tag: &str, pre: bool, draft: bool) -> Release {
        Release {
            tag: tag.into(),
            version: Version::parse(tag).unwrap(),
            prerelease: pre,
            draft,
            page: String::new(),
            assets: Vec::new(),
        }
    }

    #[test]
    fn channels_pick_the_newest_they_allow() {
        let all = vec![
            release("v0.3.0-beta.1", true, false),
            release("v0.2.1", false, false),
            release("v0.4.0", false, true),
            release("v0.2.0", false, false),
        ];
        assert_eq!(pick(&all, Channel::Stable, None).unwrap().tag, "v0.2.1");
        assert_eq!(
            pick(&all, Channel::Beta, None).unwrap().tag,
            "v0.3.0-beta.1"
        );
        assert_eq!(
            pick(&all, Channel::Stable, Some("v0.2.0")).unwrap().tag,
            "v0.2.0"
        );
        assert!(
            pick(&all, Channel::Stable, Some("v0.4.0")).is_none(),
            "drafts never"
        );
    }

    #[test]
    fn the_placeholder_key_is_no_key() {
        if PUBLIC_KEY.contains("PLACEHOLDER") {
            assert!(built_in_key().is_none());
        } else {
            assert!(
                built_in_key().is_some(),
                "release/oscar-release.pub does not decode"
            );
        }
    }

    #[test]
    fn sums_lines_are_found() {
        let h = "a".repeat(64);
        let sums = format!("{h}  oscar-v1-x.tar.gz\n{}  *other\n", "b".repeat(64));
        assert_eq!(
            expected_hash(sums.as_bytes(), "oscar-v1-x.tar.gz").unwrap(),
            h
        );
        assert_eq!(
            expected_hash(sums.as_bytes(), "other").unwrap(),
            "b".repeat(64)
        );
        assert!(expected_hash(sums.as_bytes(), "missing").is_err());
    }

    // ---- a signed fake release on a fake forge ----

    /// A minisign key pair from a fixed seed: (public key file, signer).
    pub(crate) fn test_key() -> (String, ed25519_dalek::SigningKey) {
        use base64::Engine as _;
        let signing = ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]);
        let mut public = b"Ed".to_vec();
        public.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        public.extend_from_slice(signing.verifying_key().as_bytes());
        let file = format!(
            "untrusted comment: test key\n{}\n",
            base64::engine::general_purpose::STANDARD.encode(&public)
        );
        (file, signing)
    }

    /// A legacy minisign signature of `data` with `comment` trusted.
    pub(crate) fn sign(signing: &ed25519_dalek::SigningKey, data: &[u8], comment: &str) -> String {
        use base64::Engine as _;
        use ed25519_dalek::Signer;
        let sig = signing.sign(data).to_bytes();
        let mut first = b"Ed".to_vec();
        first.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        first.extend_from_slice(&sig);
        let mut global = sig.to_vec();
        global.extend_from_slice(comment.as_bytes());
        let global = signing.sign(&global).to_bytes();
        let b64 = base64::engine::general_purpose::STANDARD;
        format!(
            "untrusted comment: signature\n{}\ntrusted comment: {comment}\n{}\n",
            b64.encode(&first),
            b64.encode(global)
        )
    }

    /// A release archive holding `oscar` (a script reporting `version`).
    pub(crate) fn archive(version: &str) -> Vec<u8> {
        let script = format!("#!/bin/sh\necho \"oscar {version}\"\n");
        let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let mut tar = tar::Builder::new(gz);
        let mut h = tar::Header::new_gnu();
        h.set_size(script.len() as u64);
        h.set_mode(0o755);
        h.set_entry_type(tar::EntryType::Regular);
        tar.append_data(&mut h, "oscar", script.as_bytes()).unwrap();
        tar.into_inner().unwrap().finish().unwrap()
    }

    type Seen = Arc<Mutex<Vec<(String, Option<String>)>>>;
    type Routes = BTreeMap<String, (u16, Vec<(String, String)>, Vec<u8>)>;

    /// A tiny HTTP server: `routes(base)` maps path → (status, headers,
    /// body). Records each request's path and Authorization header.
    fn serve(routes: impl FnOnce(&str) -> Routes) -> (String, Seen) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let routes = routes(&base);
        let seen: Seen = Arc::default();
        let log = seen.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                let mut buf = Vec::new();
                let mut tmp = [0u8; 4096];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let head = String::from_utf8_lossy(&buf).to_string();
                let path = head.split_whitespace().nth(1).unwrap_or("/").to_string();
                let auth = head.lines().find_map(|l| {
                    l.to_ascii_lowercase()
                        .starts_with("authorization:")
                        .then(|| l[14..].trim().to_string())
                });
                log.lock().unwrap().push((path.clone(), auth));
                let (status, headers, body) =
                    routes
                        .get(&path)
                        .cloned()
                        .unwrap_or((404, Vec::new(), b"not found".to_vec()));
                let mut out = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n",
                    body.len()
                );
                for (k, v) in headers {
                    out.push_str(&format!("{k}: {v}\r\n"));
                }
                out.push_str("\r\n");
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        (base, seen)
    }

    struct Fake {
        forge: String,
        forge_seen: Seen,
        cdn_seen: Seen,
        key: minisign_verify::PublicKey,
    }

    /// A forge with release `tag` whose archive is served (by redirect)
    /// from a second origin. `tamper` changes the archive after signing;
    /// `comment` is the signed comment.
    fn fake(tag: &str, version: &str, tamper: bool, comment: &str) -> Fake {
        let (pubfile, signing) = test_key();
        let key = minisign_verify::PublicKey::decode(&pubfile).unwrap();
        let name = asset_name(tag, target().unwrap());
        let mut tarball = archive(version);
        let sums = format!("{}  {name}\n", sha256_hex(&tarball));
        let sig = sign(&signing, sums.as_bytes(), comment);
        if tamper {
            tarball = archive("6.6.6");
        }
        let file = format!("/files/{name}");
        let (cdn, cdn_seen) = serve(|_| BTreeMap::from([(file, (200, Vec::new(), tarball))]));
        let (forge, forge_seen) = serve(|forge| {
            let releases = serde_json::json!([
                {"tag_name": tag, "prerelease": false, "draft": false,
                 "html_url": format!("{forge}/r/{tag}"),
                 "assets": [
                    {"name": name, "browser_download_url": format!("{forge}/dl/{name}")},
                    {"name": SUMS, "browser_download_url": format!("{forge}/dl/{SUMS}")},
                    {"name": SUMS_SIG, "browser_download_url": format!("{forge}/dl/{SUMS_SIG}")}
                 ]},
                {"tag_name": "v0.0.0-old", "prerelease": true, "draft": false, "assets": []}
            ]);
            BTreeMap::from([
                (
                    "/api/v1/repos/o/r/releases?limit=50".to_string(),
                    (200, Vec::new(), releases.to_string().into_bytes()),
                ),
                (format!("/dl/{SUMS}"), (200, Vec::new(), sums.into_bytes())),
                (
                    format!("/dl/{SUMS_SIG}"),
                    (200, Vec::new(), sig.into_bytes()),
                ),
                (
                    format!("/dl/{name}"),
                    (
                        302,
                        vec![("Location".to_string(), format!("{cdn}/files/{name}"))],
                        Vec::new(),
                    ),
                ),
            ])
        });
        Fake {
            forge,
            forge_seen,
            cdn_seen,
            key,
        }
    }

    fn temp(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("update-{tag}"))
    }

    /// The binary to replace: a script that reports version 0.0.0.
    fn old_binary(dir: &Path) -> PathBuf {
        let path = dir.join("oscar");
        oscar_testkit::write_executable(&path, "#!/bin/sh\necho \"oscar 0.0.0\"\n");
        path
    }

    #[tokio::test]
    async fn a_signed_release_is_verified_installed_and_rolled_back() {
        let tag = "v99.0.0";
        let f = fake(tag, "99.0.0", false, &format!("oscar {tag}"));
        let dir = temp("ok");
        let binary = old_binary(&dir);
        let forge = Forge::new(
            &f.forge,
            "o/r",
            Some(oscar_core::Secret::new("forge-token-1234")),
        )
        .unwrap();
        // --check changes nothing.
        let none = update_from_forge(
            &forge,
            Some(&f.key),
            &binary,
            Channel::Stable,
            None,
            true,
            true,
        )
        .await
        .unwrap();
        assert!(none.is_none());
        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");

        let done = update_from_forge(
            &forge,
            Some(&f.key),
            &binary,
            Channel::Stable,
            None,
            false,
            true,
        )
        .await
        .unwrap();
        assert_eq!(done.as_deref(), Some("99.0.0"));
        assert_eq!(version_of(&binary).unwrap(), "oscar 99.0.0");
        assert_eq!(version_of(&previous_of(&binary)).unwrap(), "oscar 0.0.0");

        // The token went to the forge, never to the other origin.
        let forge_seen = f.forge_seen.lock().unwrap().clone();
        assert!(
            forge_seen
                .iter()
                .all(|(_, a)| a.as_deref() == Some("token forge-token-1234"))
        );
        let cdn_seen = f.cdn_seen.lock().unwrap().clone();
        assert!(!cdn_seen.is_empty(), "the archive came from the redirect");
        assert!(cdn_seen.iter().all(|(_, a)| a.is_none()), "{cdn_seen:?}");

        // Roll back, and forward again.
        let (back, now) = swap_previous(&binary).unwrap();
        assert_eq!(
            (back.as_str(), now.as_str()),
            ("oscar 0.0.0", "oscar 99.0.0")
        );
        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");
        swap_previous(&binary).unwrap();
        assert_eq!(version_of(&binary).unwrap(), "oscar 99.0.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn tampering_a_wrong_signer_or_an_old_signature_changes_nothing() {
        let tag = "v99.0.0";
        // The archive was swapped after signing.
        let f = fake(tag, "99.0.0", true, &format!("oscar {tag}"));
        let dir = temp("bad");
        let binary = old_binary(&dir);
        let forge = Forge::new(&f.forge, "o/r", None).unwrap();
        let err = update_from_forge(
            &forge,
            Some(&f.key),
            &binary,
            Channel::Stable,
            None,
            false,
            true,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("does not match"), "{err}");
        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");
        assert!(!previous_of(&binary).exists());

        // Signed for another release.
        let f = fake(tag, "99.0.0", false, "oscar v1.0.0");
        let forge = Forge::new(&f.forge, "o/r", None).unwrap();
        let err = update_from_forge(
            &forge,
            Some(&f.key),
            &binary,
            Channel::Stable,
            None,
            false,
            true,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("another release"), "{err}");

        // Another key.
        let other = ed25519_dalek::SigningKey::from_bytes(&[9u8; 32]);
        let mut public = b"Ed".to_vec();
        public.extend_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        public.extend_from_slice(other.verifying_key().as_bytes());
        use base64::Engine as _;
        let wrong = minisign_verify::PublicKey::from_base64(
            &base64::engine::general_purpose::STANDARD.encode(&public),
        )
        .unwrap();
        let f = fake(tag, "99.0.0", false, &format!("oscar {tag}"));
        let forge = Forge::new(&f.forge, "o/r", None).unwrap();
        let err = update_from_forge(
            &forge,
            Some(&wrong),
            &binary,
            Channel::Stable,
            None,
            false,
            true,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("does not verify"), "{err}");

        // No key at all (the placeholder): refused before downloading.
        let f = fake(tag, "99.0.0", false, &format!("oscar {tag}"));
        let forge = Forge::new(&f.forge, "o/r", None).unwrap();
        let err = update_from_forge(&forge, None, &binary, Channel::Stable, None, false, true)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("no release signing key"), "{err}");
        assert!(
            !f.forge_seen
                .lock()
                .unwrap()
                .iter()
                .any(|(p, _)| p.starts_with("/dl/")),
            "nothing downloaded"
        );
        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_binary_reporting_another_version_is_not_installed() {
        let tag = "v99.0.0";
        // Signed correctly, but the binary inside says 98.
        let f = fake(tag, "98.0.0", false, &format!("oscar {tag}"));
        let dir = temp("mismatch");
        let binary = old_binary(&dir);
        let forge = Forge::new(&f.forge, "o/r", None).unwrap();
        let err = update_from_forge(
            &forge,
            Some(&f.key),
            &binary,
            Channel::Stable,
            None,
            false,
            true,
        )
        .await
        .unwrap_err()
        .to_string();
        assert!(err.contains("not version 99.0.0"), "{err}");
        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1, "no temporary files left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_http_is_refused_off_loopback() {
        assert!(Forge::new("http://forge.example", "o/r", None).is_err());
        assert!(Forge::new("http://127.0.0.1:9", "o/r", None).is_ok());
        assert!(Forge::new("https://forge.example", "o/r", None).is_ok());
        assert!(Forge::new("https://forge.example", "../x", None).is_err());
    }

    // ---- a signed manifest on a fake website ----

    const DATE: &str = "2026-11-20T10:00:00Z";

    /// What the fake website, repository and CDN serve.
    struct Plan {
        /// (tag, the version the binary inside reports).
        stable: Option<(&'static str, &'static str)>,
        beta: Option<(&'static str, &'static str)>,
        /// A release only in the repository (signed SHA256SUMS), not in the
        /// manifest.
        older: Option<(&'static str, &'static str)>,
        date: &'static str,
        /// The signed comment (default: `oscar latest.json <date> …`).
        comment: Option<String>,
        /// The signing key's seed (7 is the test key the checks trust).
        seed: u8,
        /// Change a byte of each archive after signing.
        flip_byte: bool,
        /// The manifest gives a size one byte too large.
        size_off_by_one: bool,
        min_from: Option<&'static str>,
        /// Serve these bytes as the manifest (signed as they are).
        manifest_bytes: Option<Vec<u8>>,
        /// Where the manifest says the archives are (default: the fake
        /// repository).
        asset_base: Option<String>,
    }

    impl Default for Plan {
        fn default() -> Self {
            Self {
                stable: Some(("v99.0.0", "99.0.0")),
                beta: None,
                older: None,
                date: DATE,
                comment: None,
                seed: 7,
                flip_byte: false,
                size_off_by_one: false,
                min_from: None,
                manifest_bytes: None,
                asset_base: None,
            }
        }
    }

    struct Site {
        /// The website's base URL (serves latest.json and its signature).
        site: String,
        /// The public repository (`update_releases`).
        repo: String,
        site_seen: Seen,
        repo_seen: Seen,
        cdn_seen: Seen,
        key: minisign_verify::PublicKey,
    }

    impl Site {
        fn source(&self, seen: Option<PathBuf>) -> ManifestSource {
            ManifestSource::new(&format!("{}/latest.json", self.site), &self.repo, seen).unwrap()
        }

        /// Whether anything but the manifest and its signature was asked for.
        fn downloaded(&self) -> bool {
            !self.repo_seen.lock().unwrap().is_empty() || !self.cdn_seen.lock().unwrap().is_empty()
        }
    }

    /// The website (latest.json + .minisig), the public repository (release
    /// downloads, redirected to a CDN) and the CDN.
    fn site(plan: Plan) -> Site {
        let target = target().unwrap();
        let (pubfile, signing) = test_key();
        let key = minisign_verify::PublicKey::decode(&pubfile).unwrap();
        let releases: Vec<(&str, &str)> = [plan.stable, plan.beta, plan.older]
            .into_iter()
            .flatten()
            .collect();
        let mut signed: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        let mut served: BTreeMap<String, Vec<u8>> = BTreeMap::new();
        for (tag, version) in &releases {
            let name = asset_name(tag, target);
            let bytes = archive(version);
            let mut changed = bytes.clone();
            if plan.flip_byte {
                let mid = changed.len() / 2;
                changed[mid] ^= 1;
            }
            signed.insert(name.clone(), bytes);
            served.insert(name, changed);
        }
        let (cdn, cdn_seen) = serve(move |_| {
            served
                .into_iter()
                .map(|(name, body)| (format!("/files/{name}"), (200, Vec::new(), body)))
                .collect()
        });
        let older = plan.older.map(|(tag, _)| {
            let name = asset_name(tag, target);
            let sums = format!("{}  {name}\n", sha256_hex(&signed[&name]));
            let sig = sign(&signing, sums.as_bytes(), &format!("oscar {tag}"));
            (tag, sums, sig)
        });
        let names: Vec<(String, String)> = releases
            .iter()
            .map(|(tag, _)| (tag.to_string(), asset_name(tag, target)))
            .collect();
        let (repo, repo_seen) = serve(move |_| {
            let mut routes = Routes::new();
            for (tag, name) in names {
                routes.insert(
                    format!("/o/r/-/releases/{tag}/downloads/{name}"),
                    (
                        302,
                        vec![("Location".to_string(), format!("{cdn}/files/{name}"))],
                        Vec::new(),
                    ),
                );
            }
            if let Some((tag, sums, sig)) = older {
                let at = format!("/o/r/-/releases/{tag}/downloads");
                routes.insert(format!("{at}/{SUMS}"), (200, Vec::new(), sums.into_bytes()));
                routes.insert(
                    format!("{at}/{SUMS_SIG}"),
                    (200, Vec::new(), sig.into_bytes()),
                );
            }
            routes
        });
        let repo = format!("{repo}/o/r");
        let asset_base = plan.asset_base.clone().unwrap_or_else(|| repo.clone());
        let entry = |tag: &str| {
            let name = asset_name(tag, target);
            let bytes = &signed[&name];
            let mut assets = serde_json::Map::new();
            assets.insert(
                target.to_string(),
                serde_json::json!({
                    "url": format!("{asset_base}/-/releases/{tag}/downloads/{name}"),
                    "sha256": sha256_hex(bytes),
                    "size": bytes.len() + usize::from(plan.size_off_by_one),
                }),
            );
            serde_json::json!({
                "version": tag.trim_start_matches('v'),
                "tag": tag,
                "date": plan.date,
                "notes_url": format!("{repo}/-/releases/{tag}"),
                "min_from": plan.min_from,
                "assets": assets,
            })
        };
        let manifest = plan.manifest_bytes.clone().unwrap_or_else(|| {
            let mut channels = serde_json::Map::new();
            if let Some((tag, _)) = plan.stable {
                channels.insert("stable".into(), entry(tag));
            }
            if let Some((tag, _)) = plan.beta {
                channels.insert("beta".into(), entry(tag));
            }
            serde_json::to_vec_pretty(&serde_json::json!({
                "schema": 1, "name": "oscar", "date": plan.date, "channels": channels,
            }))
            .unwrap()
        });
        let comment = plan
            .comment
            .clone()
            .unwrap_or_else(|| format!("oscar latest.json {} stable beta", plan.date));
        let signer = ed25519_dalek::SigningKey::from_bytes(&[plan.seed; 32]);
        let sig = sign(&signer, &manifest, &comment);
        let (site, site_seen) = serve(move |_| {
            Routes::from([
                ("/latest.json".to_string(), (200, Vec::new(), manifest)),
                (
                    "/latest.json.minisig".to_string(),
                    (200, Vec::new(), sig.into_bytes()),
                ),
            ])
        });
        Site {
            site,
            repo,
            site_seen,
            repo_seen,
            cdn_seen,
            key,
        }
    }

    fn ask(channel: Channel, check: bool) -> Request {
        Request {
            channel,
            tag: None,
            check,
            yes: true,
            allow_downgrade: false,
        }
    }

    /// `update_from_manifest`, with what it printed.
    async fn from_manifest(
        source: &ManifestSource,
        key: Option<&minisign_verify::PublicKey>,
        binary: &Path,
        request: &Request,
    ) -> (Result<Option<String>>, String) {
        let mut out = Vec::new();
        let result = update_from_manifest(source, key, binary, request, &mut out).await;
        (result, String::from_utf8_lossy(&out).to_string())
    }

    #[tokio::test]
    async fn a_signed_manifest_is_verified_installed_and_rolled_back() {
        use std::os::unix::fs::PermissionsExt;
        let s = site(Plan::default());
        let dir = temp("manifest-ok");
        let binary = old_binary(&dir);
        // The source as `oscar update` builds it: config.toml names the
        // manifest; credentials.env holds a forge token that must not travel.
        let home = dir.join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("config.toml"),
            format!(
                "update_manifest = \"{}/latest.json\"\nupdate_releases = \"{}\"\n",
                s.site, s.repo
            ),
        )
        .unwrap();
        let credentials = home.join("credentials.env");
        std::fs::write(&credentials, "OSCAR_UPDATE_TOKEN=forge-token-1234\n").unwrap();
        std::fs::set_permissions(&credentials, std::fs::Permissions::from_mode(0o600)).unwrap();
        let lookup = Lookup::load(&home);
        assert_eq!(source_of(&lookup).unwrap(), Source::Manifest);
        let source = ManifestSource::from_lookup(&lookup).unwrap();

        // --check: what is there, and nothing downloaded or changed.
        let (result, out) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Stable, true)).await;
        assert!(result.unwrap().is_none());
        assert!(
            out.contains(&format!(
                "oscar 99.0.0 is available (you have {}) — {}/-/releases/v99.0.0; install it \
                 with `oscar update`",
                current_version(),
                s.repo
            )),
            "{out}"
        );
        assert!(!s.downloaded(), "--check downloads no archive");
        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");

        let (result, out) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Stable, false)).await;
        assert_eq!(result.unwrap().as_deref(), Some("99.0.0"), "{out}");
        assert!(
            out.contains(&format!(
                "verified: signature of latest.json (dated {DATE}) and size and SHA-256"
            )),
            "{out}"
        );
        assert_eq!(version_of(&binary).unwrap(), "oscar 99.0.0");
        assert_eq!(version_of(&previous_of(&binary)).unwrap(), "oscar 0.0.0");
        // The newest manifest date is remembered in the home.
        assert_eq!(
            std::fs::read_to_string(home.join(MANIFEST_SEEN))
                .unwrap()
                .trim(),
            DATE
        );

        // No token went anywhere: website, repository, CDN.
        for (who, seen) in [
            ("website", &s.site_seen),
            ("repository", &s.repo_seen),
            ("cdn", &s.cdn_seen),
        ] {
            let seen = seen.lock().unwrap().clone();
            assert!(!seen.is_empty(), "{who} was asked");
            assert!(seen.iter().all(|(_, a)| a.is_none()), "{who}: {seen:?}");
        }

        // Roll back, and forward again.
        let (back, now) = swap_previous(&binary).unwrap();
        assert_eq!(
            (back.as_str(), now.as_str()),
            ("oscar 0.0.0", "oscar 99.0.0")
        );
        swap_previous(&binary).unwrap();
        assert_eq!(version_of(&binary).unwrap(), "oscar 99.0.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_manifest_signature_is_checked_before_anything_reads_it() {
        let dir = temp("manifest-sig");
        let binary = old_binary(&dir);
        let install = ask(Channel::Stable, false);

        // Another key, over bytes that are not even JSON: the signature is
        // what fails.
        let s = site(Plan {
            seed: 9,
            manifest_bytes: Some(b"this is not JSON {".to_vec()),
            ..Default::default()
        });
        let (result, _) = from_manifest(&s.source(None), Some(&s.key), &binary, &install).await;
        let err = result.unwrap_err().to_string();
        assert!(err.contains("does not verify"), "{err}");
        assert!(err.contains("nothing was read from it"), "{err}");
        assert!(!err.contains("JSON"), "{err}");
        assert!(!s.downloaded());

        // Another key over a good manifest.
        let s = site(Plan {
            seed: 9,
            ..Default::default()
        });
        let (result, _) = from_manifest(&s.source(None), Some(&s.key), &binary, &install).await;
        assert!(result.unwrap_err().to_string().contains("does not verify"));
        assert!(!s.downloaded());

        // The right key over the same garbage: only now is it read.
        let s = site(Plan {
            manifest_bytes: Some(b"this is not JSON {".to_vec()),
            ..Default::default()
        });
        let (result, _) = from_manifest(&s.source(None), Some(&s.key), &binary, &install).await;
        assert!(result.unwrap_err().to_string().contains("not JSON"));

        // Signed, but for something else (a release's SHA256SUMS comment).
        let s = site(Plan {
            comment: Some("oscar v99.0.0".into()),
            ..Default::default()
        });
        let (result, _) = from_manifest(&s.source(None), Some(&s.key), &binary, &install).await;
        let err = result.unwrap_err().to_string();
        assert!(err.contains("signed for something else"), "{err}");
        assert!(!s.downloaded());

        // No key at all (the placeholder): nothing is even fetched.
        let s = site(Plan::default());
        let (result, _) = from_manifest(&s.source(None), None, &binary, &install).await;
        let err = result.unwrap_err().to_string();
        assert!(err.contains("no release signing key"), "{err}");
        assert!(s.site_seen.lock().unwrap().is_empty(), "nothing fetched");

        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");
        assert!(!previous_of(&binary).exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_tampered_resized_or_plain_http_archive_changes_nothing() {
        let dir = temp("manifest-tamper");
        let binary = old_binary(&dir);
        let install = ask(Channel::Stable, false);
        for (plan, expect) in [
            (
                Plan {
                    flip_byte: true,
                    ..Default::default()
                },
                "does not match the signed manifest",
            ),
            (
                Plan {
                    size_off_by_one: true,
                    ..Default::default()
                },
                "bytes, not the",
            ),
            (
                Plan {
                    asset_base: Some("http://downloads.example/o/r".into()),
                    ..Default::default()
                },
                "refusing to download over http",
            ),
        ] {
            let s = site(plan);
            let (result, _) = from_manifest(&s.source(None), Some(&s.key), &binary, &install).await;
            let err = result.unwrap_err().to_string();
            assert!(err.contains(expect), "{expect}: {err}");
            assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");
            assert!(!previous_of(&binary).exists());
        }
        let leftovers: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(leftovers.len(), 1, "no temporary files left behind");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_old_manifest_cannot_pass_for_a_new_one() {
        let dir = temp("manifest-replay");
        let binary = old_binary(&dir);
        let seen = dir.join(MANIFEST_SEEN);

        // A manifest offering less than this version: not installed...
        let s = site(Plan {
            stable: Some(("v0.0.0", "0.0.0")),
            ..Default::default()
        });
        let source = s.source(None);
        let (result, out) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Stable, false)).await;
        assert!(result.unwrap().is_none());
        assert!(out.contains("older than this one"), "{out}");
        assert!(out.contains("--allow-downgrade"), "{out}");
        assert!(!s.downloaded());
        assert!(!previous_of(&binary).exists());
        // ... unless asked for.
        let (result, out) = from_manifest(
            &source,
            Some(&s.key),
            &binary,
            &Request {
                allow_downgrade: true,
                ..ask(Channel::Stable, false)
            },
        )
        .await;
        assert_eq!(result.unwrap().as_deref(), Some("0.0.0"), "{out}");
        assert!(previous_of(&binary).exists());
        std::fs::remove_file(previous_of(&binary)).unwrap();

        // A manifest older than one already accepted is refused, even when
        // it offers more than this version.
        let new = site(Plan {
            date: "2026-11-20T10:00:00Z",
            ..Default::default()
        });
        let (result, _) = from_manifest(
            &new.source(Some(seen.clone())),
            Some(&new.key),
            &binary,
            &ask(Channel::Stable, true),
        )
        .await;
        assert!(result.is_ok());
        let old = site(Plan {
            date: "2026-11-01T10:00:00Z",
            stable: Some(("v98.0.0", "98.0.0")),
            ..Default::default()
        });
        let (result, _) = from_manifest(
            &old.source(Some(seen.clone())),
            Some(&old.key),
            &binary,
            &ask(Channel::Stable, false),
        )
        .await;
        let err = result.unwrap_err().to_string();
        assert!(
            err.contains("older than one this oscar already accepted"),
            "{err}"
        );
        assert!(!old.downloaded());
        assert!(!previous_of(&binary).exists());
        // The same date again is fine.
        let (result, out) = from_manifest(
            &new.source(Some(seen.clone())),
            Some(&new.key),
            &binary,
            &ask(Channel::Stable, true),
        )
        .await;
        assert!(
            result.is_ok() && out.contains("99.0.0 is available"),
            "{out}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn the_beta_channel_takes_the_newer_of_beta_and_stable() {
        let dir = temp("manifest-beta");
        let binary = old_binary(&dir);
        let s = site(Plan {
            beta: Some(("v99.1.0-beta.1", "99.1.0-beta.1")),
            ..Default::default()
        });
        let source = s.source(None);
        let (_, out) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Stable, true)).await;
        assert!(out.contains("oscar 99.0.0 is available"), "{out}");
        let (_, out) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Beta, true)).await;
        assert!(out.contains("oscar 99.1.0-beta.1 is available"), "{out}");
        let (result, out) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Beta, false)).await;
        assert_eq!(result.unwrap().as_deref(), Some("99.1.0-beta.1"), "{out}");
        assert_eq!(version_of(&binary).unwrap(), "oscar 99.1.0-beta.1");

        // A stable release newer than the beta: beta takes it too.
        let s = site(Plan {
            stable: Some(("v99.2.0", "99.2.0")),
            beta: Some(("v99.1.0-beta.1", "99.1.0-beta.1")),
            ..Default::default()
        });
        let (_, out) = from_manifest(
            &s.source(None),
            Some(&s.key),
            &binary,
            &ask(Channel::Beta, true),
        )
        .await;
        assert!(out.contains("oscar 99.2.0 is available"), "{out}");

        // Only a beta: stable has nothing.
        let s = site(Plan {
            stable: None,
            beta: Some(("v99.1.0-beta.1", "99.1.0-beta.1")),
            ..Default::default()
        });
        let (_, out) = from_manifest(
            &s.source(None),
            Some(&s.key),
            &binary,
            &ask(Channel::Stable, true),
        )
        .await;
        assert!(out.contains("no stable release published yet"), "{out}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn an_older_release_comes_from_the_repository_by_tag() {
        let dir = temp("manifest-tag");
        let binary = old_binary(&dir);
        let s = site(Plan {
            older: Some(("v98.0.0", "98.0.0")),
            ..Default::default()
        });
        let source = s.source(None);
        let tagged = |tag: &str, check: bool| Request {
            tag: Some(tag.to_string()),
            ..ask(Channel::Stable, check)
        };
        let (result, out) =
            from_manifest(&source, Some(&s.key), &binary, &tagged("v98.0.0", true)).await;
        assert!(result.unwrap().is_none());
        assert!(
            out.contains("oscar 98.0.0 is available") && out.contains("--tag v98.0.0"),
            "{out}"
        );
        let (result, out) =
            from_manifest(&source, Some(&s.key), &binary, &tagged("98.0.0", false)).await;
        assert_eq!(result.unwrap().as_deref(), Some("98.0.0"), "{out}");
        assert!(out.contains("verified: signature of SHA256SUMS"), "{out}");
        assert_eq!(version_of(&binary).unwrap(), "oscar 98.0.0");
        // A tag the manifest names comes from the manifest.
        let (result, out) =
            from_manifest(&source, Some(&s.key), &binary, &tagged("v99.0.0", false)).await;
        assert_eq!(result.unwrap().as_deref(), Some("99.0.0"), "{out}");
        assert!(out.contains("signature of latest.json"), "{out}");
        // A release that does not exist.
        let (result, _) =
            from_manifest(&source, Some(&s.key), &binary, &tagged("v97.0.0", false)).await;
        let err = format!("{:#}", result.unwrap_err());
        assert!(err.contains("not in the release manifest"), "{err}");
        assert!(s.repo_seen.lock().unwrap().iter().all(|(_, a)| a.is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn min_from_asks_for_a_step_between() {
        let dir = temp("manifest-min-from");
        let binary = old_binary(&dir);
        let s = site(Plan {
            min_from: Some("50.0.0"),
            ..Default::default()
        });
        let source = s.source(None);
        let (_, out) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Stable, true)).await;
        assert!(
            out.contains("updates only from 50.0.0 or newer: run `oscar update --tag v50.0.0`"),
            "{out}"
        );
        let (result, _) =
            from_manifest(&source, Some(&s.key), &binary, &ask(Channel::Stable, false)).await;
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("updates only from")
        );
        assert!(!s.downloaded());
        assert_eq!(version_of(&binary).unwrap(), "oscar 0.0.0");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifests_are_read_strictly() {
        let sha = "ab".repeat(32);
        let good = |patch: &dyn Fn(&mut serde_json::Value)| {
            let mut v = serde_json::json!({
                "schema": 1, "name": "oscar", "date": DATE,
                "channels": {"stable": {"version": "1.2.3", "tag": "v1.2.3",
                    "assets": {"x86_64-unknown-linux-musl":
                        {"url": "https://dl.example/o.tar.gz", "sha256": sha, "size": 10}}}}
            });
            patch(&mut v);
            serde_json::to_vec(&v).unwrap()
        };
        let m = parse_manifest(&good(&|_| {}), DATE).unwrap();
        let stable = m.offer(Channel::Stable).unwrap();
        assert_eq!(stable.version.to_string(), "1.2.3");
        assert_eq!(stable.assets["x86_64-unknown-linux-musl"].size, 10);
        assert_eq!(m.offer(Channel::Beta).unwrap().tag, "v1.2.3");
        assert!(m.tagged("1.2.3").is_some() && m.tagged("v1.2.4").is_none());
        type Patch = fn(&mut serde_json::Value);
        let cases: [(Patch, &str); 8] = [
            (|v| v["schema"] = 2.into(), "format 2"),
            (|v| v["name"] = "other".into(), "not Oscar's"),
            (
                |v| v["date"] = "2020-01-01T00:00:00Z".into(),
                "not the one its signature names",
            ),
            (
                |v| v["channels"]["stable"]["tag"] = "v9.9.9".into(),
                "not one for version",
            ),
            (
                |v| v["channels"]["stable"]["tag"] = "v1.2.3/../x".into(),
                "not one for version",
            ),
            (
                |v| {
                    v["channels"]["stable"]["assets"]["x86_64-unknown-linux-musl"]["sha256"] =
                        "abc".into()
                },
                "no SHA-256",
            ),
            (
                |v| {
                    v["channels"]["stable"]["assets"]["x86_64-unknown-linux-musl"]["size"] =
                        0.into()
                },
                "no size",
            ),
            (|v| v["channels"] = serde_json::Value::Null, "no channels"),
        ];
        for (patch, expect) in cases {
            let err = parse_manifest(&good(&patch), DATE).unwrap_err().to_string();
            assert!(err.contains(expect), "{expect}: {err}");
        }
        assert!(is_date("2026-11-23T08:00:00Z"));
        assert!(!is_date("2026-11-23 08:00:00Z"));
        assert!(!is_date("2026-11-23T08:00:00+01:00"));
    }

    #[test]
    fn the_signed_comment_must_name_the_manifest_and_a_date() {
        let (pubfile, signing) = test_key();
        let key = minisign_verify::PublicKey::decode(&pubfile).unwrap();
        let data = b"{}";
        let date =
            |comment: &str| verify_manifest(&key, data, sign(&signing, data, comment).as_bytes());
        assert_eq!(
            date(&format!("oscar latest.json {DATE} stable=v1.0.0")).unwrap(),
            DATE
        );
        assert!(date("oscar latest.json yesterday").is_err());
        assert!(date(&format!("oscar SHA256SUMS {DATE}")).is_err());
        assert!(date("oscar v1.0.0").is_err());
        let err = verify_manifest(&key, b"{ }", sign(&signing, data, "x").as_bytes())
            .unwrap_err()
            .to_string();
        assert!(err.contains("does not verify"), "{err}");
    }

    #[test]
    fn manifest_urls_and_the_source_setting() {
        assert!(
            ManifestSource::new("http://site.example/latest.json", DEFAULT_RELEASES, None).is_err()
        );
        assert!(ManifestSource::new(DEFAULT_MANIFEST, "http://repo.example/o/r", None).is_err());
        assert!(
            ManifestSource::new("http://127.0.0.1:9/latest.json", "http://[::1]:9/o/r", None)
                .is_ok()
        );
        let s = ManifestSource::new(
            "https://site.example/r/latest.json?v=1",
            "https://repo.example/o/r/",
            None,
        )
        .unwrap();
        assert_eq!(
            s.signature_url(),
            "https://site.example/r/latest.json.minisig?v=1"
        );
        assert_eq!(
            s.release_file("v1.0.0", SUMS),
            "https://repo.example/o/r/-/releases/v1.0.0/downloads/SHA256SUMS"
        );

        let dir = temp("source-setting");
        for (config, want) in [
            ("", Some(Source::Manifest)),
            ("update_source = \"manifest\"\n", Some(Source::Manifest)),
            ("update_source = \"forge\"\n", Some(Source::Forge)),
            // A forge URL alone does not switch the source.
            (
                "update_url = \"https://forge.example\"\n",
                Some(Source::Manifest),
            ),
            ("update_source = \"ftp\"\n", None),
        ] {
            std::fs::write(dir.join("config.toml"), config).unwrap();
            let got = source_of(&Lookup::load(&dir)).ok();
            assert_eq!(got, want, "{config}");
        }
        assert!(crate::config_cmd::validate("update_source", "forge").is_ok());
        assert!(crate::config_cmd::validate("update_source", "website").is_err());
        assert!(crate::config_cmd::validate("update_manifest", "ftp://x/latest.json").is_err());
        assert!(crate::config_cmd::validate("update_releases", DEFAULT_RELEASES).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// scripts/make-manifest.sh and scripts/sign-release.sh (with a key
    /// made here) write what this binary verifies and reads.
    #[test]
    fn the_release_scripts_make_a_manifest_this_binary_reads() {
        let has = |t: &str| {
            ["/usr/bin", "/bin"]
                .iter()
                .any(|d| Path::new(d).join(t).exists())
        };
        if !["minisign", "jq", "sha256sum"].iter().all(|t| has(t)) {
            eprintln!("skipped: needs minisign, jq and sha256sum");
            return;
        }
        let dir = temp("scripts");
        let scripts = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
        let run = |program: &str, args: &[&str]| {
            let out = std::process::Command::new(program)
                .args(args)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", &dir)
                .current_dir(&dir)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{program} {args:?}: {}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(
            "minisign",
            &["-G", "-W", "-p", "test.pub", "-s", "test.key"],
        );
        let dist = dir.join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        let tag = "v99.0.0";
        let mut sums = String::new();
        let mut archives = BTreeMap::new();
        for t in ["x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl"] {
            let name = asset_name(tag, t);
            let bytes = archive("99.0.0");
            sums.push_str(&format!("{}  {name}\n", sha256_hex(&bytes)));
            std::fs::write(dist.join(&name), &bytes).unwrap();
            archives.insert(t.to_string(), bytes);
        }
        std::fs::write(dist.join(SUMS), &sums).unwrap();
        let script = |name: &str| scripts.join(name).display().to_string();
        run(
            "sh",
            &[
                &script("make-manifest.sh"),
                "--tag",
                tag,
                "--dist",
                "dist",
                "--base-url",
                "https://gitlab.example/o/r/-/releases/v99.0.0/downloads",
                "--notes-url",
                "https://gitlab.example/o/r/-/releases/v99.0.0",
                "--min-from",
                "0.0.1",
                "--date",
                DATE,
            ],
        );
        run(
            "sh",
            &[
                &script("sign-release.sh"),
                "--key",
                "test.key",
                "--pubkey",
                "test.pub",
                "dist",
            ],
        );
        let key = minisign_verify::PublicKey::from_file(dir.join("test.pub")).unwrap();
        let bytes = std::fs::read(dist.join(MANIFEST)).unwrap();
        let sig = std::fs::read(dist.join("latest.json.minisig")).unwrap();
        let date = verify_manifest(&key, &bytes, &sig).unwrap();
        assert_eq!(date, DATE);
        let manifest = parse_manifest(&bytes, &date).unwrap();
        let offer = manifest.offer(Channel::Stable).unwrap();
        assert_eq!(offer.tag, tag);
        assert_eq!(
            offer.min_from.as_ref().map(|v| v.to_string()).as_deref(),
            Some("0.0.1")
        );
        assert_eq!(manifest.offer(Channel::Beta).unwrap().tag, tag);
        for (t, bytes) in &archives {
            let asset = &offer.assets[t];
            assert_eq!(asset.sha256, sha256_hex(bytes));
            assert_eq!(asset.size, bytes.len() as u64);
            assert!(asset.url.ends_with(&asset_name(tag, t)), "{}", asset.url);
        }
        // SHA256SUMS is signed for the release too (for --tag later).
        let sums_sig = std::fs::read(dist.join(SUMS_SIG)).unwrap();
        verify_sums(&key, sums.as_bytes(), &sums_sig, tag).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

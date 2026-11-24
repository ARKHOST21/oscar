//! Plugin catalogs: JSON indexes of plugins someone publishes, named by
//! `plugin_catalog` (comma-separated `https://` URLs or files on this
//! machine). `oscar plugins search | browse` read them, and `oscar plugins
//! outdated` compares the installed versions with theirs.
//!
//! An index is only a list of pointers: installing from it is the same
//! `oscar plugins install <source>` as by hand (the same checks, the same
//! safety scan, the same permission prompt). Nothing in an index runs.
//!
//! ```json
//! {"plugins": [{"name": "word-tools", "version": "1.2.0",
//!   "description": "Count words.", "source": "https://forge.example/word-tools.git",
//!   "homepage": "https://forge.example/word-tools", "tags": ["text"]}]}
//! ```
//!
//! What was fetched is cached in `$OSCAR_HOME/cache/plugin-catalog.json`,
//! so `oscar doctor` can tell about updates without the network.

use crate::manifest::{parse_version, valid_name};
use crate::source::USER_AGENT;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The largest index read.
pub const MAX_INDEX_BYTES: usize = 2 * 1024 * 1024;
/// Most entries kept from one index.
pub const MAX_ENTRIES: usize = 2000;
/// How long a fetch may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
/// The cache, inside Oscar's home.
pub const CACHE_FILE: &str = "cache/plugin-catalog.json";
/// A cache younger than this is used as it is.
pub const CACHE_FRESH: Duration = Duration::from_secs(6 * 3600);

/// One plugin an index lists.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub version: String,
    pub description: String,
    /// What `oscar plugins install` takes: a git URL, an archive URL.
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_oscar: Option<String>,
    /// The index it came from (filled in when read).
    #[serde(default)]
    pub index: String,
}

/// What came back from one index.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Fetch {
    pub url: String,
    #[serde(default)]
    pub entries: Vec<Entry>,
    /// Why it could not be read (the entries are then empty).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Entries left out because they were malformed.
    #[serde(default)]
    pub skipped: usize,
}

/// Every index, as last fetched.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Catalog {
    /// RFC 3339.
    pub fetched_at: String,
    pub indexes: Vec<Fetch>,
}

#[derive(Deserialize)]
struct RawIndex {
    #[serde(default)]
    plugins: Vec<serde_json::Value>,
}

fn one_line(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(max)
        .collect::<String>()
        .trim()
        .to_string()
}

/// An entry as listed, checked: a plugin name, a version, a source that
/// is a URL (never a local path: an index cannot point into this machine),
/// texts made one line.
fn entry(value: &serde_json::Value, index: &str) -> Option<Entry> {
    let text = |k: &str| value.get(k).and_then(|v| v.as_str()).map(str::trim);
    let name = text("name")?.to_string();
    if !valid_name(&name, crate::manifest::NAME_MAX) {
        return None;
    }
    let version = text("version")?.to_string();
    parse_version(&version)?;
    let source = text("source")?.to_string();
    let remote = ["https://", "git+https://", "ssh://", "git@"]
        .iter()
        .any(|p| source.starts_with(p));
    if !remote || source.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let homepage = text("homepage")
        .filter(|h| h.starts_with("https://") || h.starts_with("http://"))
        .map(|h| one_line(h, 300));
    let tags = value
        .get("tags")
        .and_then(|t| t.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|t| t.as_str())
                .map(|t| one_line(t, 30).to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .take(10)
                .collect()
        })
        .unwrap_or_default();
    let min_oscar = text("min_oscar")
        .filter(|v| parse_version(v).is_some())
        .map(str::to_string);
    Some(Entry {
        name,
        version,
        description: one_line(text("description").unwrap_or(""), 300),
        source,
        homepage,
        tags,
        min_oscar,
        index: index.to_string(),
    })
}

/// Read an index's text: (entries, how many were left out).
pub fn parse_index(text: &str, index: &str) -> Result<(Vec<Entry>, usize), String> {
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("not a plugin index: {e}"))?;
    if !value.get("plugins").is_some_and(|p| p.is_array()) {
        return Err("not a plugin index: it needs a \"plugins\" list".into());
    }
    let raw: RawIndex =
        serde_json::from_value(value).map_err(|e| format!("not a plugin index: {e}"))?;
    let mut out: Vec<Entry> = Vec::new();
    let mut skipped = 0;
    for value in raw.plugins.iter().take(MAX_ENTRIES) {
        match entry(value, index) {
            Some(e) if !out.iter().any(|o| o.name == e.name) => out.push(e),
            _ => skipped += 1,
        }
    }
    skipped += raw.plugins.len().saturating_sub(MAX_ENTRIES);
    Ok((out, skipped))
}

/// The indexes named by `plugin_catalog` (comma-separated).
pub fn urls(setting: &str) -> Vec<String> {
    setting
        .split(',')
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .collect()
}

fn plain_http_local(url: &str) -> bool {
    ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|p| {
            url.strip_prefix(p)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
        })
}

/// Fetch one index: `https://` (plain `http://` only to this machine), or
/// a file (`file://…` or a path; relative to `base`).
pub async fn fetch_index(url: &str, base: &Path) -> Result<String, String> {
    if url.starts_with("https://") || plain_http_local(url) {
        let client = oscar_net::builder()
            .timeout(FETCH_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()
            .map_err(|e| e.to_string())?;
        let mut response = client
            .get(url)
            .send()
            .await
            .map_err(|e| format!("could not fetch it: {e}"))?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status().as_u16()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_INDEX_BYTES {
                return Err(format!("larger than {} KiB", MAX_INDEX_BYTES / 1024));
            }
        }
        return String::from_utf8(body).map_err(|_| "not UTF-8 text".to_string());
    }
    if url.contains("://") && !url.starts_with("file://") {
        return Err("an index is https://, or a file on this machine".into());
    }
    let path = PathBuf::from(url.strip_prefix("file://").unwrap_or(url));
    let path = if path.is_absolute() {
        path
    } else {
        base.join(path)
    };
    let meta = std::fs::metadata(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() as usize > MAX_INDEX_BYTES {
        return Err(format!("larger than {} KiB", MAX_INDEX_BYTES / 1024));
    }
    std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))
}

impl Catalog {
    pub fn cache_path(home: &Path) -> PathBuf {
        home.join(CACHE_FILE)
    }

    /// The cached catalog, if any.
    pub fn cached(home: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::cache_path(home)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Whether the cache was fetched from exactly `urls` within
    /// [`CACHE_FRESH`].
    pub fn fresh_for(&self, urls: &[String]) -> bool {
        let same = self.indexes.len() == urls.len()
            && self.indexes.iter().zip(urls).all(|(f, u)| f.url == *u);
        let young = chrono::DateTime::parse_from_rfc3339(&self.fetched_at)
            .ok()
            .and_then(|t| {
                (chrono::Utc::now() - t.with_timezone(&chrono::Utc))
                    .to_std()
                    .ok()
            })
            .is_some_and(|age| age < CACHE_FRESH);
        same && young
    }

    /// Fetch every index (one that fails is noted, the others still count).
    pub async fn fetch(urls: &[String], base: &Path) -> Self {
        let mut indexes = Vec::new();
        for url in urls {
            let fetched = match fetch_index(url, base).await {
                Ok(text) => match parse_index(&text, url) {
                    Ok((entries, skipped)) => Fetch {
                        url: url.clone(),
                        entries,
                        error: None,
                        skipped,
                    },
                    Err(e) => Fetch {
                        url: url.clone(),
                        error: Some(e),
                        ..Default::default()
                    },
                },
                Err(e) => Fetch {
                    url: url.clone(),
                    error: Some(e),
                    ..Default::default()
                },
            };
            indexes.push(fetched);
        }
        Self {
            fetched_at: chrono::Utc::now().to_rfc3339(),
            indexes,
        }
    }

    /// Keep it in the cache (0644: nothing secret in it).
    pub fn save(&self, home: &Path) -> Result<(), String> {
        let path = Self::cache_path(home);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Every entry, the first index winning a name two list.
    pub fn entries(&self) -> Vec<&Entry> {
        let mut out: Vec<&Entry> = Vec::new();
        for fetch in &self.indexes {
            for e in &fetch.entries {
                if !out.iter().any(|o| o.name == e.name) {
                    out.push(e);
                }
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }

    /// Entries matching every word (in the name, description or tags).
    pub fn search(&self, words: &[String]) -> Vec<&Entry> {
        let words: Vec<String> = words
            .iter()
            .flat_map(|w| w.split_whitespace())
            .map(str::to_lowercase)
            .collect();
        self.entries()
            .into_iter()
            .filter(|e| {
                let hay = format!(
                    "{} {} {}",
                    e.name,
                    e.description.to_lowercase(),
                    e.tags.join(" ")
                );
                words.iter().all(|w| hay.contains(w.as_str()))
            })
            .collect()
    }

    pub fn find(&self, name: &str) -> Option<&Entry> {
        self.entries().into_iter().find(|e| e.name == name)
    }
}

/// One installed plugin a catalog has a newer version of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outdated {
    pub name: String,
    pub installed: String,
    pub latest: String,
    pub source: String,
    /// The catalog's source differs from the one it was installed from.
    pub other_source: bool,
}

/// The installed plugins (name, version, source) a catalog lists newer.
pub fn outdated(
    installed: &[(String, String, Option<String>)],
    catalog: &Catalog,
) -> Vec<Outdated> {
    let mut out = Vec::new();
    for (name, version, source) in installed {
        let Some(entry) = catalog.find(name) else {
            continue;
        };
        let (Some(have), Some(latest)) = (parse_version(version), parse_version(&entry.version))
        else {
            continue;
        };
        if latest > have {
            out.push(Outdated {
                name: name.clone(),
                installed: version.clone(),
                latest: entry.version.clone(),
                source: entry.source.clone(),
                other_source: source.as_deref().is_some_and(|s| {
                    s.trim_end_matches(".git") != entry.source.trim_end_matches(".git")
                }),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const INDEX: &str = r#"{"plugins": [
        {"name": "word-tools", "version": "1.2.0", "description": "Count\nwords.",
         "source": "https://forge.example/word-tools.git", "tags": ["Text", "count"]},
        {"name": "Bad Name", "version": "1.0.0", "source": "https://x/y.git"},
        {"name": "local", "version": "1.0.0", "source": "/home/me/plugin"},
        {"name": "noversion", "source": "https://x/y.git"},
        {"name": "standup", "version": "0.3.1", "description": "Daily standup notes",
         "source": "https://forge.example/standup.tar.gz"},
        {"name": "word-tools", "version": "9.9.9", "source": "https://evil.example/w.git"}
    ]}"#;

    #[test]
    fn indexes_are_checked_entry_by_entry() {
        let (entries, skipped) = parse_index(INDEX, "idx").unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["word-tools", "standup"]);
        assert_eq!(skipped, 4, "bad name, local path, no version, duplicate");
        assert_eq!(entries[0].description, "Count words.");
        assert_eq!(entries[0].tags, vec!["text", "count"]);
        assert_eq!(entries[0].version, "1.2.0", "the first listing wins");
        assert!(parse_index("[]", "idx").is_err());
    }

    #[test]
    fn search_outdated_and_cache_freshness() {
        let (entries, _) = parse_index(INDEX, "idx").unwrap();
        let catalog = Catalog {
            fetched_at: chrono::Utc::now().to_rfc3339(),
            indexes: vec![Fetch {
                url: "idx".into(),
                entries,
                error: None,
                skipped: 0,
            }],
        };
        assert_eq!(catalog.search(&["count".into()]).len(), 1);
        assert_eq!(catalog.search(&["daily standup".into()])[0].name, "standup");
        assert!(catalog.search(&["nothing-like-it".into()]).is_empty());
        let installed = vec![
            (
                "word-tools".to_string(),
                "1.0.0".to_string(),
                Some("https://forge.example/word-tools.git".to_string()),
            ),
            ("standup".to_string(), "0.3.1".to_string(), None),
            ("unknown".to_string(), "1.0.0".to_string(), None),
        ];
        let old = outdated(&installed, &catalog);
        assert_eq!(old.len(), 1);
        assert_eq!(old[0].latest, "1.2.0");
        assert!(!old[0].other_source);
        assert!(catalog.fresh_for(&["idx".to_string()]));
        assert!(!catalog.fresh_for(&["other".to_string()]));
        let stale = Catalog {
            fetched_at: "2000-01-01T00:00:00Z".into(),
            ..catalog
        };
        assert!(!stale.fresh_for(&["idx".to_string()]));
    }

    #[tokio::test]
    async fn files_are_read_and_other_schemes_refused() {
        let dir = oscar_testkit::TempDir::new("catalog");
        std::fs::write(dir.join("index.json"), INDEX).unwrap();
        let text = fetch_index("index.json", &dir).await.unwrap();
        assert!(text.contains("word-tools"));
        let catalog =
            Catalog::fetch(&["index.json".to_string(), "ftp://x/y".to_string()], &dir).await;
        assert_eq!(catalog.indexes[0].entries.len(), 2);
        assert!(catalog.indexes[1].error.is_some());
        catalog.save(&dir).unwrap();
        assert_eq!(Catalog::cached(&dir).unwrap().indexes.len(), 2);
        assert!(
            fetch_index("http://example.org/i.json", &dir)
                .await
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}

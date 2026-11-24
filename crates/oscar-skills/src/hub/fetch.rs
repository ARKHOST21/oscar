//! Downloading skills and searching the hubs. Only downloads: nothing
//! fetched here is run, and nothing is written to disk.
//!
//! - GitHub: the commit for the ref (the default branch when none is
//!   given), the repository tree at that commit, then each file of the
//!   skill's directory from `raw.githubusercontent.com` at that commit, so
//!   every file comes from the same revision. `GITHUB_TOKEN` (or
//!   `GH_TOKEN`) is sent to GitHub only, when set.
//! - skills.sh lists skills that live on GitHub: the listing names the
//!   repository and the skill, and the skill's directory is found in the
//!   repository tree.
//! - ClawHub serves each version as a zip.
//! - A site's `/.well-known/skills/index.json` lists its skills and their
//!   files.
//!
//! Every request carries `User-Agent: Oscar-Agent/<version>`. Every
//! download is size-capped while it streams.

use super::archive::{self, Kind, Limits};
use super::{
    Fetched, File, MAX_DOWNLOAD_BYTES, MAX_FILE_BYTES, MAX_FILES, MAX_TOTAL_BYTES, Source,
};
use serde_json::Value;
use std::time::Duration;

pub const USER_AGENT: &str = concat!("Oscar-Agent/", env!("CARGO_PKG_VERSION"));

/// Where the hubs live. Each can be pointed elsewhere (a GitHub Enterprise
/// API, a mirror) with the variable named in [`Endpoints::from_lookup`].
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub github_api: String,
    pub github_raw: String,
    pub skills_sh: String,
    pub clawhub: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            github_api: "https://api.github.com".into(),
            github_raw: "https://raw.githubusercontent.com".into(),
            skills_sh: "https://skills.sh".into(),
            clawhub: "https://clawhub.ai/api/v1".into(),
        }
    }
}

impl Endpoints {
    /// The defaults, overridden by `OSCAR_GITHUB_API_URL`,
    /// `OSCAR_GITHUB_RAW_URL`, `OSCAR_SKILLS_SH_URL`, `OSCAR_CLAWHUB_URL`.
    pub fn from_lookup(lookup: &dyn Fn(&str) -> Option<String>) -> Self {
        let d = Self::default();
        let pick = |name: &str, default: String| {
            lookup(name)
                .map(|v| v.trim().trim_end_matches('/').to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or(default)
        };
        Self {
            github_api: pick("OSCAR_GITHUB_API_URL", d.github_api),
            github_raw: pick("OSCAR_GITHUB_RAW_URL", d.github_raw),
            skills_sh: pick("OSCAR_SKILLS_SH_URL", d.skills_sh),
            clawhub: pick("OSCAR_CLAWHUB_URL", d.clawhub),
        }
    }
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// What to pass to `oscar skills install`.
    pub identifier: String,
    pub name: String,
    pub description: String,
    pub hub: &'static str,
    pub installs: Option<u64>,
}

pub struct Client {
    http: reqwest::Client,
    endpoints: Endpoints,
    github_token: Option<oscar_core::Secret>,
}

fn host_of(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| {
            u.host_str()
                .map(|h| format!("{h}:{}", u.port_or_known_default().unwrap_or(0)))
        })
        .unwrap_or_default()
}

fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|segment| {
            segment
                .bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                        (b as char).to_string()
                    }
                    other => format!("%{other:02X}"),
                })
                .collect::<String>()
        })
        .collect::<Vec<_>>()
        .join("/")
}

/// The first string among JSON pointers.
fn first_str(value: &Value, pointers: &[&str]) -> Option<String> {
    pointers
        .iter()
        .find_map(|p| value.pointer(p).and_then(Value::as_str))
        .map(str::to_string)
}

impl Client {
    pub fn new(endpoints: Endpoints, github_token: Option<String>) -> Result<Self, String> {
        let http = oscar_net::builder()
            .user_agent(USER_AGENT)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::limited(5))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            endpoints,
            github_token: github_token
                .filter(|t| !t.trim().is_empty())
                .map(|t| oscar_core::Secret::new(t.trim())),
        })
    }

    /// A GET with the GitHub token when (and only when) it goes to GitHub.
    fn get(&self, url: &str) -> reqwest::RequestBuilder {
        let mut request = self.http.get(url);
        if let Some(token) = &self.github_token {
            let host = host_of(url);
            if host == host_of(&self.endpoints.github_api)
                || host == host_of(&self.endpoints.github_raw)
            {
                request = request.bearer_auth(token.expose());
            }
        }
        request
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
        url: &str,
    ) -> Result<reqwest::Response, String> {
        let response = request
            .send()
            .await
            .map_err(|e| format!("{url}: {}", without_url(&e)))?;
        let status = response.status().as_u16();
        if (200..300).contains(&status) {
            return Ok(response);
        }
        let limited = response
            .headers()
            .get("x-ratelimit-remaining")
            .is_some_and(|v| v == "0");
        Err(match status {
            404 => format!("{url}: not found (HTTP 404)"),
            403 | 429 if limited || status == 429 => format!(
                "{url}: rate limited (HTTP {status}); try again later, or set GITHUB_TOKEN for GitHub"
            ),
            401 | 403 => format!("{url}: access refused (HTTP {status})"),
            other => format!("{url}: HTTP {other}"),
        })
    }

    async fn json(&self, url: &str) -> Result<Value, String> {
        let request = self
            .get(url)
            .header("Accept", "application/vnd.github+json, application/json");
        let bytes = self
            .read_capped(self.send(request, url).await?, url, 8 * 1024 * 1024)
            .await?;
        serde_json::from_slice(&bytes).map_err(|e| format!("{url}: not JSON ({e})"))
    }

    async fn bytes(&self, url: &str, limit: u64) -> Result<Vec<u8>, String> {
        let response = self.send(self.get(url), url).await?;
        self.read_capped(response, url, limit).await
    }

    async fn read_capped(
        &self,
        mut response: reqwest::Response,
        url: &str,
        limit: u64,
    ) -> Result<Vec<u8>, String> {
        if response.content_length().is_some_and(|n| n > limit) {
            return Err(format!("{url}: larger than {} KiB", limit / 1024));
        }
        let mut out = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("{url}: {}", without_url(&e)))?
        {
            out.extend_from_slice(&chunk);
            if out.len() as u64 > limit {
                return Err(format!("{url}: larger than {} KiB", limit / 1024));
            }
        }
        Ok(out)
    }

    /// Download a skill.
    pub async fn fetch(&self, source: &Source) -> Result<Fetched, String> {
        match source {
            Source::GitHub {
                owner,
                repo,
                path,
                reference,
            } => {
                let commit = self.commit(owner, repo, reference.as_deref()).await?;
                let tree = self.tree(owner, repo, &commit).await?;
                let dir = path.trim_matches('/').to_string();
                self.github_files(owner, repo, &commit, &tree, &dir, source)
                    .await
            }
            Source::SkillsSh { owner, repo, skill } => {
                let commit = self.commit(owner, repo, None).await?;
                let tree = self.tree(owner, repo, &commit).await?;
                let dir = find_skill_dir(&tree, repo, skill).ok_or_else(|| {
                    format!("{owner}/{repo} has no skill directory named `{skill}`")
                })?;
                self.github_files(owner, repo, &commit, &tree, &dir, source)
                    .await
            }
            Source::ClawHub { owner, slug } => self.clawhub(owner.as_deref(), slug, source).await,
            Source::WellKnown { base, name } => self.well_known(base, name, source).await,
            Source::Url(url) => {
                let bytes = self.bytes(url, MAX_FILE_BYTES).await?;
                if let Some(kind) = Kind::sniff(&bytes) {
                    return self.unpack(kind, &bytes, None, source, url);
                }
                let suggested = reqwest::Url::parse(url)
                    .ok()
                    .and_then(|u| {
                        let segments: Vec<String> =
                            u.path_segments()?.map(str::to_string).collect();
                        let n = segments.len();
                        segments.get(n.checked_sub(2)?).cloned()
                    })
                    .unwrap_or_else(|| "skill".into());
                Ok(Fetched {
                    files: vec![File {
                        path: "SKILL.md".into(),
                        bytes,
                        executable: false,
                    }],
                    source: source.canonical(),
                    kind: source.kind().into(),
                    revision: None,
                    url: Some(url.clone()),
                    suggested_name: suggested,
                })
            }
            Source::Archive { url, subdir } => {
                let bytes = self.bytes(url, MAX_DOWNLOAD_BYTES).await?;
                let kind = Kind::sniff(&bytes)
                    .or_else(|| Kind::of(url))
                    .ok_or_else(|| format!("{url}: not a zip or tar archive"))?;
                self.unpack(kind, &bytes, subdir.as_deref(), source, url)
            }
        }
    }

    /// The revision `source` would install now (a commit or a version), to
    /// compare with an installed one without downloading files. `None` when
    /// the source has no revisions (a plain URL).
    pub async fn revision(&self, source: &Source) -> Result<Option<String>, String> {
        match source {
            Source::GitHub {
                owner,
                repo,
                reference,
                ..
            } => self
                .commit(owner, repo, reference.as_deref())
                .await
                .map(Some),
            Source::SkillsSh { owner, repo, .. } => self.commit(owner, repo, None).await.map(Some),
            Source::ClawHub { owner, slug } => {
                let (version, _) = self.clawhub_version(owner.as_deref(), slug).await?;
                Ok(Some(version))
            }
            _ => Ok(None),
        }
    }

    async fn commit(
        &self,
        owner: &str,
        repo: &str,
        reference: Option<&str>,
    ) -> Result<String, String> {
        let api = &self.endpoints.github_api;
        let reference = match reference {
            Some(r) => r.to_string(),
            None => {
                let info = self.json(&format!("{api}/repos/{owner}/{repo}")).await?;
                info["default_branch"]
                    .as_str()
                    .unwrap_or("main")
                    .to_string()
            }
        };
        let url = format!(
            "{api}/repos/{owner}/{repo}/commits/{}",
            encode_path(&reference)
        );
        let value = self.json(&url).await?;
        value["sha"]
            .as_str()
            .filter(|s| s.len() >= 7 && s.chars().all(|c| c.is_ascii_hexdigit()))
            .map(str::to_string)
            .ok_or_else(|| format!("{url}: no commit for `{reference}`"))
    }

    async fn tree(&self, owner: &str, repo: &str, commit: &str) -> Result<Vec<TreeEntry>, String> {
        let url = format!(
            "{}/repos/{owner}/{repo}/git/trees/{commit}?recursive=1",
            self.endpoints.github_api
        );
        let value = self.json(&url).await?;
        if value["truncated"].as_bool() == Some(true) {
            return Err(format!(
                "{owner}/{repo} is too large for GitHub to list in one go; link the skill's \
                 archive instead"
            ));
        }
        Ok(value["tree"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                Some(TreeEntry {
                    path: e["path"].as_str()?.to_string(),
                    kind: e["type"].as_str().unwrap_or_default().to_string(),
                    mode: e["mode"].as_str().unwrap_or_default().to_string(),
                    size: e["size"].as_u64().unwrap_or(0),
                })
            })
            .collect())
    }

    async fn github_files(
        &self,
        owner: &str,
        repo: &str,
        commit: &str,
        tree: &[TreeEntry],
        dir: &str,
        source: &Source,
    ) -> Result<Fetched, String> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let main = format!("{prefix}SKILL.md");
        if !tree.iter().any(|e| e.path == main && e.kind == "blob") {
            let found: Vec<String> = tree
                .iter()
                .filter(|e| e.kind == "blob" && e.path.starts_with(&prefix))
                .filter_map(|e| e.path.strip_suffix("/SKILL.md").map(str::to_string))
                .take(10)
                .collect();
            let shown = if dir.is_empty() {
                "the repository root".to_string()
            } else {
                format!("`{dir}`")
            };
            return Err(if found.is_empty() {
                format!("{owner}/{repo}: no SKILL.md in {shown}")
            } else {
                format!(
                    "{owner}/{repo}: no SKILL.md in {shown}; skills found: {} (install one as \
                     {owner}/{repo}/<dir>)",
                    found.join(", ")
                )
            });
        }
        let mut wanted = Vec::new();
        let mut total = 0u64;
        for entry in tree.iter().filter(|e| e.path.starts_with(&prefix)) {
            let rel = &entry.path[prefix.len()..];
            // Repository plumbing (.github, .gitignore) is not part of a skill.
            if rel.split('/').any(|part| part.starts_with('.')) {
                continue;
            }
            match (entry.kind.as_str(), entry.mode.as_str()) {
                (_, "120000") => {
                    return Err(format!(
                        "{}: symlinks are not allowed in a skill",
                        entry.path
                    ));
                }
                ("blob", _) => {}
                _ => continue,
            }
            archive::clean_path(rel)?;
            if entry.size > MAX_FILE_BYTES {
                return Err(format!(
                    "{} is larger than {} KiB",
                    entry.path,
                    MAX_FILE_BYTES / 1024
                ));
            }
            total += entry.size;
            wanted.push(entry);
        }
        if wanted.len() > MAX_FILES || total > MAX_TOTAL_BYTES {
            return Err(format!(
                "the skill is too large ({} files, {} KiB)",
                wanted.len(),
                total / 1024
            ));
        }
        let mut files = Vec::new();
        for entry in wanted {
            let url = format!(
                "{}/{owner}/{repo}/{commit}/{}",
                self.endpoints.github_raw,
                encode_path(&entry.path)
            );
            let bytes = self.bytes(&url, MAX_FILE_BYTES).await?;
            files.push(File {
                path: entry.path[prefix.len()..].to_string(),
                bytes,
                executable: entry.mode == "100755",
            });
        }
        let suggested = dir
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or(repo)
            .to_string();
        Ok(Fetched {
            files,
            source: source.canonical(),
            kind: source.kind().into(),
            revision: Some(commit.to_string()),
            url: Some(format!(
                "https://github.com/{owner}/{repo}/tree/{commit}/{dir}"
            )),
            suggested_name: suggested,
        })
    }

    /// The version to install and the detail record.
    async fn clawhub_version(
        &self,
        owner: Option<&str>,
        slug: &str,
    ) -> Result<(String, Value), String> {
        let mut url = format!("{}/skills/{}", self.endpoints.clawhub, encode_path(slug));
        if let Some(owner) = owner {
            url.push_str(&format!("?owner={}", encode_path(owner)));
        }
        let detail = self.json(&url).await?;
        let version = first_str(
            &detail,
            &[
                "/latestVersion/version",
                "/skill/latestVersion/version",
                "/latestVersion",
                "/skill/latestVersion",
                "/tags/latest",
                "/skill/tags/latest",
                "/version",
            ],
        )
        .ok_or_else(|| format!("{url}: no published version"))?;
        Ok((version, detail))
    }

    async fn clawhub(
        &self,
        owner: Option<&str>,
        slug: &str,
        source: &Source,
    ) -> Result<Fetched, String> {
        let (version, _) = self.clawhub_version(owner, slug).await?;
        let mut url = format!(
            "{}/download?slug={}&version={}",
            self.endpoints.clawhub,
            encode_path(slug),
            encode_path(&version)
        );
        if let Some(owner) = owner {
            url.push_str(&format!("&owner={}", encode_path(owner)));
        }
        let bytes = self.bytes(&url, MAX_DOWNLOAD_BYTES).await?;
        let mut fetched = self.unpack(Kind::Zip, &bytes, None, source, &url)?;
        fetched.revision = Some(version);
        fetched.suggested_name = slug.to_string();
        fetched.url = Some(format!(
            "https://clawhub.ai/{}{slug}",
            owner.map(|o| format!("{o}/")).unwrap_or_default()
        ));
        Ok(fetched)
    }

    async fn well_known(&self, base: &str, name: &str, source: &Source) -> Result<Fetched, String> {
        let index_url = format!("{base}/.well-known/skills/index.json");
        let index = self.json(&index_url).await?;
        let entry = index["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|s| s["name"].as_str() == Some(name))
            .ok_or_else(|| format!("{index_url} does not list `{name}`"))?;
        let mut paths: Vec<String> = entry["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f.as_str().map(str::to_string))
            .collect();
        if !paths.iter().any(|p| p == "SKILL.md") {
            paths.insert(0, "SKILL.md".into());
        }
        if paths.len() > MAX_FILES {
            return Err(format!("`{name}` lists more than {MAX_FILES} files"));
        }
        let mut files = Vec::new();
        let mut total = 0u64;
        for path in paths {
            let rel = archive::clean_path(&path)?;
            let url = format!(
                "{base}/.well-known/skills/{}/{}",
                encode_path(name),
                encode_path(&rel)
            );
            let bytes = self.bytes(&url, MAX_FILE_BYTES).await?;
            total += bytes.len() as u64;
            if total > MAX_TOTAL_BYTES {
                return Err(format!(
                    "`{name}` is larger than {} MiB",
                    MAX_TOTAL_BYTES / (1024 * 1024)
                ));
            }
            files.push(File {
                path: rel,
                bytes,
                executable: false,
            });
        }
        Ok(Fetched {
            files,
            source: source.canonical(),
            kind: source.kind().into(),
            revision: None,
            url: Some(format!("{base}/.well-known/skills/{name}/SKILL.md")),
            suggested_name: name.to_string(),
        })
    }

    fn unpack(
        &self,
        kind: Kind,
        bytes: &[u8],
        subdir: Option<&str>,
        source: &Source,
        url: &str,
    ) -> Result<Fetched, String> {
        let limits = Limits {
            max_entries: 2000,
            max_file: MAX_FILE_BYTES,
            max_total: MAX_TOTAL_BYTES * 2,
        };
        let entries = archive::read(kind, bytes, limits)?;
        let root = skill_root(&entries, subdir)?;
        let prefix = if root.is_empty() {
            String::new()
        } else {
            format!("{root}/")
        };
        let files: Vec<File> = entries
            .into_iter()
            .filter_map(|e| {
                let rel = e.path.strip_prefix(&prefix)?.to_string();
                (!rel
                    .split('/')
                    .any(|p| p.starts_with('.') || p == "__MACOSX"))
                .then_some(File {
                    path: rel,
                    bytes: e.bytes,
                    executable: e.executable,
                })
            })
            .collect();
        let suggested = root
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                url.split(['?', '#'])
                    .next()?
                    .rsplit('/')
                    .next()
                    .map(|f| f.split('.').next().unwrap_or(f).to_string())
            })
            .unwrap_or_else(|| "skill".into());
        Ok(Fetched {
            files,
            source: source.canonical(),
            kind: source.kind().into(),
            revision: None,
            url: Some(url.to_string()),
            suggested_name: suggested,
        })
    }

    /// Search skills.sh and ClawHub. Each hub's failure is reported, not
    /// fatal: the other's results still come back.
    pub async fn search(&self, query: &str, limit: usize) -> (Vec<Hit>, Vec<String>) {
        let (sh, claw) = futures_util::future::join(
            self.search_skills_sh(query, limit),
            self.search_clawhub(query, limit),
        )
        .await;
        let mut hits = Vec::new();
        let mut errors = Vec::new();
        for result in [sh, claw] {
            match result {
                Ok(found) => hits.extend(found),
                Err(e) => errors.push(e),
            }
        }
        (hits, errors)
    }

    async fn search_skills_sh(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let url = format!(
            "{}/api/search?q={}&limit={limit}",
            self.endpoints.skills_sh,
            encode_path(query)
        );
        let value = self
            .json(&url)
            .await
            .map_err(|e| format!("skills.sh: {e}"))?;
        Ok(value["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let id = s["id"].as_str()?;
                let parts: Vec<&str> = id.split('/').collect();
                if parts.len() != 3 {
                    return None;
                }
                Some(Hit {
                    identifier: format!("skills-sh:{id}"),
                    name: first_str(s, &["/name", "/skillId"]).unwrap_or_else(|| parts[2].into()),
                    description: first_str(s, &["/description", "/summary"]).unwrap_or_default(),
                    hub: "skills.sh",
                    installs: s["installs"].as_u64(),
                })
            })
            .take(limit)
            .collect())
    }

    async fn search_clawhub(&self, query: &str, limit: usize) -> Result<Vec<Hit>, String> {
        let url = format!(
            "{}/skills?search={}&limit={limit}",
            self.endpoints.clawhub,
            encode_path(query)
        );
        let value = self.json(&url).await.map_err(|e| format!("ClawHub: {e}"))?;
        let items = value["items"]
            .as_array()
            .or(value.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(items
            .iter()
            .filter_map(|s| {
                let slug = s["slug"].as_str()?;
                Some(Hit {
                    identifier: format!("clawhub:{slug}"),
                    name: first_str(s, &["/displayName", "/name"]).unwrap_or_else(|| slug.into()),
                    description: first_str(s, &["/summary", "/description"]).unwrap_or_default(),
                    hub: "ClawHub",
                    installs: s["downloads"].as_u64().or(s["installs"].as_u64()),
                })
            })
            .take(limit)
            .collect())
    }

    /// The skills in a GitHub repository (folders holding a `SKILL.md`,
    /// under `path` when given): each with the identifier `oscar skills
    /// install` takes. Those at the positions in `describe` get their
    /// description read from the repository (one request each).
    pub async fn list_repo(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        reference: Option<&str>,
        describe: std::ops::Range<usize>,
    ) -> Result<Vec<Hit>, String> {
        let commit = self.commit(owner, repo, reference).await?;
        let tree = self.tree(owner, repo, &commit).await?;
        let prefix = path.trim_matches('/');
        let mut dirs: Vec<String> = tree
            .iter()
            .filter(|e| e.kind == "blob")
            .filter_map(|e| {
                if e.path == "SKILL.md" {
                    Some(String::new())
                } else {
                    e.path.strip_suffix("/SKILL.md").map(str::to_string)
                }
            })
            .filter(|d| prefix.is_empty() || d == prefix || d.starts_with(&format!("{prefix}/")))
            .filter(|d| {
                !d.split('/')
                    .any(|part| part.starts_with('.') && part != ".agents")
            })
            .collect();
        dirs.sort();
        let at = reference.map(|r| format!("@{r}")).unwrap_or_default();
        let mut hits = Vec::new();
        for (i, dir) in dirs.iter().enumerate() {
            let name = dir
                .rsplit('/')
                .next()
                .filter(|n| !n.is_empty())
                .unwrap_or(repo);
            let identifier = if dir.is_empty() {
                format!("{owner}/{repo}{at}")
            } else {
                format!("{owner}/{repo}/{dir}{at}")
            };
            let mut hit = Hit {
                identifier,
                name: name.to_string(),
                description: String::new(),
                hub: "github",
                installs: None,
            };
            if describe.contains(&i) {
                let main = if dir.is_empty() {
                    "SKILL.md".to_string()
                } else {
                    format!("{dir}/SKILL.md")
                };
                let url = format!(
                    "{}/{owner}/{repo}/{commit}/{}",
                    self.endpoints.github_raw,
                    encode_path(&main)
                );
                if let Ok(bytes) = self.bytes(&url, MAX_FILE_BYTES).await
                    && let Ok(skill) = crate::parse(
                        &String::from_utf8_lossy(&bytes),
                        std::path::Path::new("SKILL.md"),
                        crate::Origin::User,
                    )
                {
                    if !skill.name.is_empty() {
                        hit.name = skill.name;
                    }
                    hit.description = skill.description;
                }
            }
            hits.push(hit);
        }
        Ok(hits)
    }

    /// One page of ClawHub's catalogue.
    pub async fn list_clawhub(&self, limit: usize, offset: usize) -> Result<Vec<Hit>, String> {
        let url = format!(
            "{}/skills?limit={limit}&offset={offset}",
            self.endpoints.clawhub
        );
        let value = self.json(&url).await.map_err(|e| format!("ClawHub: {e}"))?;
        let items = value["items"]
            .as_array()
            .or(value.as_array())
            .cloned()
            .unwrap_or_default();
        Ok(items
            .iter()
            .filter_map(|s| {
                let slug = s["slug"].as_str()?;
                Some(Hit {
                    identifier: format!("clawhub:{slug}"),
                    name: first_str(s, &["/displayName", "/name"]).unwrap_or_else(|| slug.into()),
                    description: first_str(s, &["/summary", "/description"]).unwrap_or_default(),
                    hub: "ClawHub",
                    installs: s["downloads"].as_u64().or(s["installs"].as_u64()),
                })
            })
            .collect())
    }

    /// The skills an index lists: a JSON object whose `skills` are
    /// `{name, description, source}` (`source`: what `oscar skills install`
    /// takes; else `url`; else, for a site's `/.well-known/skills/index.json`,
    /// the skill's well-known address).
    pub async fn list_index(&self, url: &str) -> Result<Vec<Hit>, String> {
        let value = self.json(url).await?;
        let well_known = url
            .split_once("/.well-known/skills/")
            .map(|(base, _)| base.to_string());
        Ok(value["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let name = s["name"].as_str()?.to_string();
                let identifier = first_str(s, &["/source", "/url"]).or_else(|| {
                    well_known
                        .as_ref()
                        .map(|base| format!("{base}/.well-known/skills/{name}"))
                })?;
                Some(Hit {
                    identifier,
                    description: s["description"].as_str().unwrap_or_default().to_string(),
                    name,
                    hub: "index",
                    installs: s["installs"].as_u64(),
                })
            })
            .collect())
    }

    /// The skills a site lists in its `/.well-known/skills/index.json`,
    /// filtered by `query` (empty: all).
    pub async fn search_site(&self, base: &str, query: &str) -> Result<Vec<Hit>, String> {
        let base = base.trim_end_matches('/');
        let base = base.split("/.well-known/").next().unwrap_or(base);
        let value = self
            .json(&format!("{base}/.well-known/skills/index.json"))
            .await?;
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        Ok(value["skills"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| {
                let name = s["name"].as_str()?.to_string();
                let description = s["description"].as_str().unwrap_or_default().to_string();
                let haystack = format!("{name} {description}").to_lowercase();
                words.iter().all(|w| haystack.contains(w)).then(|| Hit {
                    identifier: format!("{base}/.well-known/skills/{name}"),
                    name,
                    description,
                    hub: "site",
                    installs: None,
                })
            })
            .collect())
    }
}

/// An error message without the URL reqwest appends (the caller names it).
fn without_url(error: &reqwest::Error) -> String {
    let text = error.to_string();
    match error.url() {
        Some(url) => text
            .replace(&format!(" ({url})"), "")
            .replace(url.as_str(), "<url>"),
        None => text,
    }
}

#[derive(Debug, Clone)]
pub struct TreeEntry {
    pub path: String,
    pub kind: String,
    pub mode: String,
    pub size: u64,
}

/// Where a skills.sh skill lives in its repository: the usual places first
/// (`<skill>`, `skills/<skill>`, `.agents/skills/<skill>`,
/// `.claude/skills/<skill>`), then any directory of that name holding a
/// `SKILL.md`, then the root when the repository is the skill.
pub fn find_skill_dir(tree: &[TreeEntry], repo: &str, skill: &str) -> Option<String> {
    let dirs: Vec<&str> = tree
        .iter()
        .filter(|e| e.kind == "blob")
        .filter_map(|e| {
            if e.path == "SKILL.md" {
                Some("")
            } else {
                e.path.strip_suffix("/SKILL.md")
            }
        })
        .collect();
    for candidate in [
        skill.to_string(),
        format!("skills/{skill}"),
        format!(".agents/skills/{skill}"),
        format!(".claude/skills/{skill}"),
    ] {
        if dirs.contains(&candidate.as_str()) {
            return Some(candidate);
        }
    }
    let named: Vec<&str> = dirs
        .iter()
        .copied()
        .filter(|d| d.rsplit('/').next() == Some(skill))
        .collect();
    if let [only] = named.as_slice() {
        return Some(only.to_string());
    }
    if let Some(shortest) = named.iter().min_by_key(|d| d.len()) {
        return Some(shortest.to_string());
    }
    (dirs.contains(&"") && (repo == skill || dirs.len() == 1)).then(String::new)
}

/// The directory inside an archive that holds the skill: the one named by
/// `subdir` (matched at the end of the path, so a wrapping folder does not
/// matter), or the only directory with a `SKILL.md`.
pub fn skill_root(entries: &[archive::Entry], subdir: Option<&str>) -> Result<String, String> {
    let dirs: Vec<&str> = entries
        .iter()
        .filter_map(|e| {
            if e.path == "SKILL.md" {
                Some("")
            } else {
                e.path.strip_suffix("/SKILL.md")
            }
        })
        .collect();
    if let Some(want) = subdir {
        let want = want.trim_matches('/');
        let matches: Vec<&str> = dirs
            .iter()
            .copied()
            .filter(|d| *d == want || d.ends_with(&format!("/{want}")))
            .collect();
        return match matches.as_slice() {
            [one] => Ok(one.to_string()),
            [] => Err(format!("the archive has no SKILL.md in `{want}`")),
            _ => Err(format!(
                "`{want}` matches several skills: {}",
                matches.join(", ")
            )),
        };
    }
    match dirs.as_slice() {
        [] => Err("the archive contains no SKILL.md".into()),
        [one] => Ok(one.to_string()),
        many => {
            // A skill with examples of skills inside: the shallowest one wins
            // when it contains all the others.
            let top = many
                .iter()
                .min_by_key(|d| d.matches('/').count())
                .copied()
                .unwrap_or("");
            let prefix = if top.is_empty() {
                String::new()
            } else {
                format!("{top}/")
            };
            if many.iter().all(|d| *d == top || d.starts_with(&prefix)) {
                Ok(top.to_string())
            } else {
                Err(format!(
                    "the archive holds several skills ({}); name one with <url>#<dir>",
                    many.iter().take(10).copied().collect::<Vec<_>>().join(", ")
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn blob(path: &str) -> TreeEntry {
        TreeEntry {
            path: path.into(),
            kind: "blob".into(),
            mode: "100644".into(),
            size: 10,
        }
    }

    #[test]
    fn skills_sh_dirs_are_found_where_they_usually_are() {
        let tree = vec![
            blob("README.md"),
            blob("skills/pdf/SKILL.md"),
            blob("skills/pdf/scripts/x.py"),
            blob("other/deep/web/SKILL.md"),
        ];
        assert_eq!(
            find_skill_dir(&tree, "r", "pdf").as_deref(),
            Some("skills/pdf")
        );
        assert_eq!(
            find_skill_dir(&tree, "r", "web").as_deref(),
            Some("other/deep/web")
        );
        assert_eq!(find_skill_dir(&tree, "r", "nope"), None);
        let root = vec![blob("SKILL.md")];
        assert_eq!(find_skill_dir(&root, "tool", "tool").as_deref(), Some(""));
    }

    #[test]
    fn archive_roots() {
        let entry = |p: &str| archive::Entry {
            path: p.into(),
            bytes: Vec::new(),
            executable: false,
        };
        let wrapped = [
            entry("repo-abc/skills/x/SKILL.md"),
            entry("repo-abc/skills/y/SKILL.md"),
        ];
        assert!(
            skill_root(&wrapped, None)
                .unwrap_err()
                .contains("several skills")
        );
        assert_eq!(
            skill_root(&wrapped, Some("skills/y")).unwrap(),
            "repo-abc/skills/y"
        );
        assert_eq!(
            skill_root(&[entry("pack/SKILL.md"), entry("pack/a.md")], None).unwrap(),
            "pack"
        );
        assert!(skill_root(&[entry("a.md")], None).is_err());
    }

    #[test]
    fn the_token_goes_to_github_only() {
        let client = Client::new(Endpoints::default(), Some("tok".into())).unwrap();
        let to_github = client
            .get("https://api.github.com/repos/o/r")
            .build()
            .unwrap();
        assert!(to_github.headers().get("authorization").is_some());
        let raw = client
            .get("https://raw.githubusercontent.com/o/r/x")
            .build()
            .unwrap();
        assert!(raw.headers().get("authorization").is_some());
        let elsewhere = client
            .get("https://clawhub.ai/api/v1/skills")
            .build()
            .unwrap();
        assert!(elsewhere.headers().get("authorization").is_none());
    }
}

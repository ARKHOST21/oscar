//! Helpers (`task`): which model they run on, and a git worktree each.
//!
//! - `helper_provider` / `helper_model`: the default for every helper
//!   (unset: the main provider and model). Another provider is resolved the
//!   way the main one is: its key from the environment, credentials.env or a
//!   sign-in, its base URL, key pool, retries and the fallback chain.
//! - `helper_model_map`: `kind=model, parent-model=model` (a model may be
//!   `provider:model`): a call's `kind`, or the model the main agent runs
//!   on, picks the helper's model.
//! - `helper_models`: the models a call may name with `model` (nothing
//!   else is accepted).
//! - `helper_worktree = "auto"`: a worktree for every helper whose task reads
//!   like a code change; `worktree: true` on a call asks for one anyway.
//!   Worktrees go in `.oscar/worktrees/` in the workspace (or
//!   `helper_worktree_dir`), each on a new `oscar/…` branch. When the helper
//!   is done an unchanged worktree is removed with its branch; one with
//!   changes is kept and reported. The user's checkout is never touched.

use crate::config::{Settings, Source};
use crate::{Cfg, SandboxMode, connectors, toolsets};
use oscar_core::{
    Approver, HelperPlace, HelperPlaces, HelperRoute, HelperRouter, Provider, TaskTool, Toolbox,
};
use oscar_providers::ProviderId;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

// ---- models ----------------------------------------------------------------

/// A model, on a provider of its own or the main one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Pick {
    pub provider: Option<ProviderId>,
    pub model: String,
}

impl Pick {
    /// `model` or `provider:model` (a model id may itself hold `:`, so the
    /// part before the first `:` counts as a provider only when it is one).
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err("empty model".into());
        }
        if text.chars().any(char::is_whitespace) {
            return Err(format!("`{text}`: a model id has no spaces"));
        }
        if let Some((provider, model)) = text.split_once(':')
            && let Some(id) = ProviderId::parse(provider)
            && !model.is_empty()
        {
            return Ok(Self {
                provider: Some(id),
                model: model.to_string(),
            });
        }
        Ok(Self {
            provider: None,
            model: text.to_string(),
        })
    }
}

/// A model a setting names (`model` or `provider:model`), built: the main
/// provider with that model, or another provider from its own keys. With
/// the provider and model as reports name them (`provider:model`).
pub(crate) fn build_model(
    cfg: &Cfg,
    raw: &str,
) -> Result<(Arc<dyn Provider>, String, String), String> {
    let pick = Pick::parse(raw)?;
    let router = Router::new(cfg, "", Plan::default());
    let settings = router.settings(&pick)?;
    let label = settings.provider_label().ok_or("no provider configured")?;
    let (built, model) = settings.build()?;
    let label = format!("{label}:{model}");
    Ok((Arc::from(built), model, label))
}

/// Tools helpers never get unless `helper_allowed_tools` names them: they
/// act for the user beyond the task (memory, messages, schedules) or need
/// the user's attention (questions).
pub(crate) const WITHHELD_FROM_HELPERS: [&str; 4] =
    ["memory", "clarify", "send_message", "cronjob"];

/// What helpers do not get: the conversation's task list, and the
/// withheld tools `helper_allowed_tools` does not give back.
pub(crate) fn withheld(cfg: &Cfg) -> Vec<String> {
    let allowed: Vec<String> = connectors::Lookup::load(&cfg.home)
        .get("OSCAR_HELPER_ALLOWED_TOOLS")
        .map(|raw| {
            raw.split(|c: char| c == ',' || c.is_whitespace())
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();
    let mut out = vec!["todo_list".to_string()];
    out.extend(
        WITHHELD_FROM_HELPERS
            .iter()
            .filter(|t| !allowed.iter().any(|a| a == *t))
            .map(|t| t.to_string()),
    );
    out
}

/// `helper_timeout`: seconds a helper may run (wall clock); `None` for no
/// limit (unset, 0, or not a number).
pub(crate) fn timeout(cfg: &Cfg) -> Option<std::time::Duration> {
    connectors::Lookup::load(&cfg.home)
        .get("OSCAR_HELPER_TIMEOUT")
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .filter(|n| *n > 0)
        .map(|n| std::time::Duration::from_secs(n.max(5)))
}

/// `helper_model_map`: `key=model` pairs separated by commas.
pub(crate) fn parse_map(text: &str) -> Result<Vec<(String, Pick)>, String> {
    let mut out = Vec::new();
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (key, value) = part
            .split_once('=')
            .ok_or_else(|| format!("`{part}`: expected key=model"))?;
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("`{part}`: the key is empty"));
        }
        out.push((key.to_string(), Pick::parse(value)?));
    }
    Ok(out)
}

/// `helper_models`: names separated by commas or spaces.
fn parse_choices(text: &str) -> Result<Vec<(String, Pick)>, String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .map(|p| Pick::parse(p).map(|pick| (p.to_string(), pick)))
        .collect()
}

/// The helper configuration as read, with what could not be used.
#[derive(Debug, Clone, Default)]
pub(crate) struct Plan {
    pub default: Option<Pick>,
    pub map: Vec<(String, Pick)>,
    pub choices: Vec<(String, Pick)>,
    pub notes: Vec<String>,
}

impl Plan {
    pub fn load(cfg: &Cfg) -> Self {
        let lookup = connectors::Lookup::load(&cfg.home);
        let mut plan = Self::default();
        let provider = match lookup.get("OSCAR_HELPER_PROVIDER") {
            Some(raw) => match ProviderId::parse(&raw) {
                Some(id) => Some(id),
                None => {
                    plan.notes.push(format!(
                        "helper_provider `{raw}` is not a provider; helpers use the main one"
                    ));
                    None
                }
            },
            None => None,
        };
        match lookup.get("OSCAR_HELPER_MODEL") {
            Some(raw) => match Pick::parse(&raw) {
                Ok(mut pick) => {
                    pick.provider = pick.provider.or(provider);
                    plan.default = Some(pick);
                }
                Err(e) => plan.notes.push(format!("helper_model: {e}")),
            },
            None if provider.is_some() => plan.notes.push(
                "helper_provider is set without helper_model; helpers use the main model".into(),
            ),
            None => {}
        }
        if let Some(raw) = lookup.get("OSCAR_HELPER_MODEL_MAP") {
            match parse_map(&raw) {
                Ok(map) => plan.map = map,
                Err(e) => plan.notes.push(format!("helper_model_map: {e}")),
            }
        }
        if let Some(raw) = lookup.get("OSCAR_HELPER_MODELS") {
            match parse_choices(&raw) {
                Ok(choices) => plan.choices = choices,
                Err(e) => plan.notes.push(format!("helper_models: {e}")),
            }
        }
        plan
    }

    pub fn is_empty(&self) -> bool {
        self.default.is_none() && self.map.is_empty() && self.choices.is_empty()
    }
}

/// Builds the routes a [`Plan`] names, once each, on first use.
pub(crate) struct Router {
    cfg: Cfg,
    parent_model: String,
    plan: Plan,
    built: Mutex<BTreeMap<String, Result<Option<HelperRoute>, String>>>,
}

impl Router {
    pub fn new(cfg: &Cfg, parent_model: &str, plan: Plan) -> Self {
        Self {
            cfg: cfg.clone(),
            parent_model: parent_model.to_string(),
            plan,
            built: Mutex::default(),
        }
    }

    /// The settings a pick runs with: the main ones with another model, or
    /// another provider's resolved from scratch. The main ones are the
    /// configured main model's, also when the conversation the helper
    /// works for runs on a model of another provider.
    fn settings(&self, pick: &Pick) -> Result<Settings, String> {
        let main = self.cfg.main_settings();
        let primary = main.provider_id();
        // An alias (`[model_aliases]`) or a custom provider's
        // `<name>:<model>` (`[providers.<name>]`).
        if pick.provider.is_none() {
            let file = crate::config::FileConfig::load(&self.cfg.home)
                .ok()
                .flatten();
            if let (Some(choice), model) =
                crate::model_config::split_spec(&pick.model, file.as_ref())
            {
                if Some(choice.label()) != main.provider_label() {
                    return Settings::for_spec(&self.cfg.home, &pick.model);
                }
                let mut settings = main.clone();
                settings.model = Some((model, Source::Flag("helper_model")));
                return Ok(settings);
            }
        }
        match pick.provider {
            Some(provider) if Some(provider) != primary => {
                Settings::for_provider(&self.cfg.home, provider, &pick.model)
            }
            _ => {
                let provider = primary.ok_or("no provider configured")?;
                let mut settings = main.clone();
                settings.model = Some((
                    oscar_providers::normalize_model(provider, &pick.model),
                    Source::Flag("helper_model"),
                ));
                Ok(settings)
            }
        }
    }

    fn build(&self, pick: &Pick) -> Result<Option<HelperRoute>, String> {
        let settings = self.settings(pick)?;
        let label = settings.provider_label().ok_or("no provider")?;
        let model = settings.model_id().unwrap_or_default().to_string();
        if Some(label.clone()) == self.cfg.settings.provider_label() && model == self.parent_model {
            return Ok(None);
        }
        let (built, model) = settings.build()?;
        let mut tuned_cfg = self.cfg.clone();
        tuned_cfg.settings = settings;
        let call =
            crate::tuning::Tuning::load_for(&tuned_cfg, &model, crate::tuning::Pace::Attended)
                .call();
        Ok(Some(HelperRoute {
            provider: Arc::from(built),
            label: format!("{label}:{model}"),
            model,
            call: Some(call),
        }))
    }

    fn route_for(&self, pick: &Pick) -> Result<Option<HelperRoute>, String> {
        let key = format!(
            "{}:{}",
            pick.provider.map(|p| p.id()).unwrap_or("-"),
            pick.model
        );
        let mut built = self.built.lock().unwrap_or_else(|e| e.into_inner());
        built
            .entry(key)
            .or_insert_with(|| self.build(pick))
            .clone()
            .map_err(|e| {
                // The model is told with every call; the log once.
                let why = format!("helper model {}: {e}", pick.model);
                crate::notes::warn_once(&why);
                why
            })
    }

    /// The pick for a call, before building it.
    fn pick(&self, model: Option<&str>, kind: Option<&str>) -> Option<&Pick> {
        if let Some(name) = model
            && let Some((_, pick)) = self.plan.choices.iter().find(|(n, _)| n == name)
        {
            return Some(pick);
        }
        if let Some(kind) = kind
            && let Some((_, pick)) = self.plan.map.iter().find(|(k, _)| k == kind)
        {
            return Some(pick);
        }
        if let Some((_, pick)) = self.plan.map.iter().find(|(k, _)| *k == self.parent_model) {
            return Some(pick);
        }
        self.plan.default.as_ref()
    }
}

impl HelperRouter for Router {
    fn choices(&self) -> Vec<String> {
        self.plan.choices.iter().map(|(n, _)| n.clone()).collect()
    }

    fn kinds(&self) -> Vec<String> {
        self.plan
            .map
            .iter()
            .map(|(k, _)| k.clone())
            .filter(|k| *k != self.parent_model && !k.contains(['/', ':', '.']))
            .collect()
    }

    fn route(
        &self,
        model: Option<&str>,
        kind: Option<&str>,
    ) -> Result<Option<HelperRoute>, String> {
        match self.pick(model, kind) {
            Some(pick) => {
                let pick = pick.clone();
                self.route_for(&pick)
            }
            None => Ok(None),
        }
    }
}

// ---- worktrees -------------------------------------------------------------

/// Run git in `dir` with hooks off (a hook in the repository must not run
/// because Oscar made a worktree) and without inherited GIT_* overrides.
pub(crate) fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_OBJECT_DIRECTORY")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("git {} failed", args.first().unwrap_or(&""))
        } else {
            err
        })
    }
}

/// The top of the git work tree holding `workspace`.
pub(crate) fn repo_root(workspace: &Path) -> Result<PathBuf, String> {
    let top = git(workspace, &["rev-parse", "--show-toplevel"])
        .map_err(|_| format!("{} is not inside a git repository", workspace.display()))?;
    PathBuf::from(top)
        .canonicalize()
        .map_err(|e| format!("repository root: {e}"))
}

/// One helper's (or one run's) worktree.
#[derive(Debug, Clone)]
pub(crate) struct Worktree {
    /// The main checkout's top folder.
    pub repo: PathBuf,
    /// The worktree's top folder.
    pub path: PathBuf,
    /// Where work happens: the workspace's place inside the worktree.
    pub workdir: PathBuf,
    pub branch: String,
    /// The commit it started from.
    pub base: String,
}

/// Where worktrees go: `helper_worktree_dir` (relative to the workspace),
/// else `.oscar/worktrees` in the workspace. Never inside Oscar's home.
pub(crate) fn worktrees_dir(cfg: &Cfg, workspace: &Path) -> Result<PathBuf, String> {
    let configured = connectors::Lookup::load(&cfg.home).get("OSCAR_HELPER_WORKTREE_DIR");
    let dir = match configured {
        Some(raw) if Path::new(&raw).is_absolute() => PathBuf::from(raw),
        Some(raw) => workspace.join(raw),
        None => workspace.join(".oscar").join("worktrees"),
    };
    if dir
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!("{}: `..` is not allowed", dir.display()));
    }
    for protected in cfg.protected() {
        let protected = protected.canonicalize().unwrap_or(protected);
        if dir.starts_with(&protected) {
            return Err(format!(
                "{} is inside Oscar's own folder, which tools cannot reach",
                dir.display()
            ));
        }
    }
    Ok(dir)
}

fn slug(label: &str) -> String {
    let mut out = String::new();
    for c in label.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
        if out.len() >= 32 {
            break;
        }
    }
    let out = out.trim_matches('-').to_string();
    if out.is_empty() { "helper".into() } else { out }
}

/// A new worktree for work started in `workspace`, in `dir`, on a new
/// branch from the current commit.
pub(crate) fn create(workspace: &Path, dir: &Path, label: &str) -> Result<Worktree, String> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let repo = repo_root(workspace)?;
    let workspace = workspace
        .canonicalize()
        .map_err(|e| format!("workspace: {e}"))?;
    let rel = workspace
        .strip_prefix(&repo)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    let base = git(&repo, &["rev-parse", "--verify", "HEAD"])
        .map_err(|_| "the repository has no commit yet to start a worktree from".to_string())?;
    let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let id = format!(
        "{}-{}{n}",
        chrono::Utc::now().format("%Y%m%d-%H%M%S"),
        std::process::id() % 1000
    );
    let name = format!("{}-{id}", slug(label));
    let branch = format!("oscar/{name}");
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Keep the worktrees out of the checkout's `git status`.
    let ignore = dir.join(".gitignore");
    if dir.starts_with(&repo) && !ignore.exists() {
        let _ = std::fs::write(&ignore, "*\n");
    }
    let path = dir.join(&name);
    let path_text = path.to_string_lossy().to_string();
    git(
        &repo,
        &[
            "worktree", "add", "--quiet", "-b", &branch, &path_text, &base,
        ],
    )?;
    let workdir = path.join(&rel);
    if let Err(e) = std::fs::create_dir_all(&workdir) {
        let _ = git(&repo, &["worktree", "remove", "--force", &path_text]);
        let _ = git(&repo, &["branch", "-D", &branch]);
        return Err(format!("{}: {e}", workdir.display()));
    }
    let path = path.canonicalize().unwrap_or(path);
    let workdir = workdir.canonicalize().unwrap_or(workdir);
    Ok(Worktree {
        repo,
        path,
        workdir,
        branch,
        base,
    })
}

/// What happened to a worktree when its work was done.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finished {
    pub kept: bool,
    pub text: String,
}

/// Remove the worktree and its branch when nothing changed; otherwise keep
/// both and say what changed.
pub(crate) fn finish(wt: &Worktree) -> Finished {
    let path_text = wt.path.to_string_lossy().to_string();
    let status = git(
        &wt.path,
        &["status", "--porcelain", "--untracked-files=all"],
    );
    let ahead = git(
        &wt.path,
        &["rev-list", "--count", &format!("{}..HEAD", wt.base)],
    )
    .ok()
    .and_then(|n| n.trim().parse::<usize>().ok())
    .unwrap_or(0);
    let status = match status {
        Ok(s) => s,
        Err(e) => {
            return Finished {
                kept: true,
                text: format!(
                    "branch {} kept in {} (its state could not be read: {e})",
                    wt.branch, path_text
                ),
            };
        }
    };
    if status.trim().is_empty() && ahead == 0 {
        let removed = git(&wt.repo, &["worktree", "remove", &path_text]).and_then(|_| {
            git(&wt.repo, &["branch", "-d", &wt.branch])
                .or_else(|_| git(&wt.repo, &["branch", "-D", &wt.branch]))
        });
        return Finished {
            kept: false,
            text: match removed {
                Ok(_) => format!(
                    "no changes; the worktree and branch {} were removed",
                    wt.branch
                ),
                Err(e) => {
                    format!("no changes, but the worktree {path_text} could not be removed: {e}")
                }
            },
        };
    }
    let mut files: Vec<String> = git(&wt.path, &["diff", "--name-only", &wt.base])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();
    for line in status.lines() {
        if let Some(path) = line.strip_prefix("?? ")
            && !files.iter().any(|f| f == path)
        {
            files.push(format!("{path} (new)"));
        }
    }
    let stat = git(&wt.path, &["diff", "--shortstat", &wt.base]).unwrap_or_default();
    let shown: Vec<&str> = files.iter().take(12).map(String::as_str).collect();
    let more = files.len().saturating_sub(shown.len());
    let short = &wt.base[..wt.base.len().min(10)];
    Finished {
        kept: true,
        text: format!(
            "branch {} kept in {path_text}: {} file(s) changed{}{}: {}{}. Review with `git -C \
             {path_text} diff {short}`; take it with `git merge {}` after committing there; \
             drop it with `git worktree remove --force {path_text} && git branch -D {}`.",
            wt.branch,
            files.len(),
            if stat.trim().is_empty() {
                String::new()
            } else {
                format!(" ({})", stat.trim())
            },
            if ahead > 0 {
                format!(", {ahead} commit(s) on the branch")
            } else {
                String::new()
            },
            shown.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            },
            wt.branch,
            wt.branch,
        ),
    }
}

/// Whether worktrees can be made for work in `workspace` under `cfg`.
pub(crate) fn worktrees_available(cfg: &Cfg, workspace: &Path) -> Result<(), String> {
    match cfg.sandbox {
        SandboxMode::Host | SandboxMode::Workspace => {}
        SandboxMode::Docker => {
            return Err(
                "worktrees work in host and workspace sandbox modes, not with docker".into(),
            );
        }
        SandboxMode::Ssh => {
            return Err(
                "worktrees work in host and workspace sandbox modes, not over ssh (the files are \
                 on the other machine)"
                    .into(),
            );
        }
    }
    repo_root(workspace)?;
    worktrees_dir(cfg, workspace)?;
    Ok(())
}

/// Worktrees for helpers, made with the same tools as the surface's.
pub(crate) struct Places {
    cfg: Cfg,
    provider: Arc<dyn Provider>,
    surface: toolsets::Surface,
    /// One git operation at a time (helpers start side by side).
    lock: Arc<tokio::sync::Mutex<()>>,
}

impl Places {
    pub fn new(cfg: &Cfg, provider: Arc<dyn Provider>, surface: toolsets::Surface) -> Self {
        Self {
            cfg: cfg.clone(),
            provider,
            surface,
            lock: Arc::default(),
        }
    }
}

#[async_trait::async_trait]
impl HelperPlaces for Places {
    fn available(&self, workspace: &Path) -> Result<(), String> {
        worktrees_available(&self.cfg, workspace)
    }

    async fn open(
        &self,
        workspace: &Path,
        label: &str,
        approver: Arc<dyn Approver>,
    ) -> Result<Box<dyn HelperPlace>, String> {
        let dir = worktrees_dir(&self.cfg, workspace)?;
        let _turn = self.lock.lock().await;
        let (workspace, label) = (workspace.to_path_buf(), label.to_string());
        let wt = tokio::task::spawn_blocking(move || create(&workspace, &dir, &label))
            .await
            .map_err(|e| e.to_string())??;
        let mut cfg = self.cfg.clone();
        cfg.workspace = wt.workdir.clone();
        // The surface's tools, working in the worktree; `task` is added by
        // the task tool itself and the conversation's task list stays out.
        let (tools, _jail) = crate::toolbox(
            &cfg,
            self.provider.clone(),
            approver,
            Vec::new(),
            None,
            self.surface,
        );
        let mut hidden = crate::helpers::withheld(&self.cfg);
        hidden.push("task".into());
        let tools: Arc<dyn Toolbox> = Arc::new(oscar_core::Without::new(tools, hidden));
        Ok(Box::new(Place {
            wt,
            tools,
            lock: self.lock.clone(),
        }))
    }
}

struct Place {
    wt: Worktree,
    tools: Arc<dyn Toolbox>,
    lock: Arc<tokio::sync::Mutex<()>>,
}

#[async_trait::async_trait]
impl HelperPlace for Place {
    fn workspace(&self) -> PathBuf {
        self.wt.workdir.clone()
    }

    fn toolbox(&self) -> Arc<dyn Toolbox> {
        self.tools.clone()
    }

    async fn close(self: Box<Self>) -> String {
        let _turn = self.lock.lock().await;
        let wt = self.wt.clone();
        tokio::task::spawn_blocking(move || finish(&wt).text)
            .await
            .unwrap_or_else(|e| format!("the worktree could not be checked: {e}"))
    }
}

/// `oscar run --worktree`: the run works in a new worktree (made from the
/// workspace's current commit), and says afterwards what became of it.
pub(crate) async fn run_in_worktree<F, Fut>(cfg: &Cfg, label: &str, run: F) -> anyhow::Result<()>
where
    F: FnOnce(Cfg) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    worktrees_available(cfg, &cfg.workspace).map_err(|e| anyhow::anyhow!("--worktree: {e}"))?;
    let dir = worktrees_dir(cfg, &cfg.workspace).map_err(|e| anyhow::anyhow!(e))?;
    let wt = create(&cfg.workspace, &dir, label).map_err(|e| anyhow::anyhow!("--worktree: {e}"))?;
    eprintln!(
        "[worktree] working in {} on branch {}",
        wt.workdir.display(),
        wt.branch
    );
    let mut inside = cfg.clone();
    inside.workspace = wt.workdir.clone();
    let result = run(inside).await;
    let done = finish(&wt);
    eprintln!("[worktree] {}", crate::visible_inline(&done.text));
    result
}

/// `helper_worktree`: `auto` gives tasks that read like code changes a
/// worktree without being asked.
fn worktree_auto(cfg: &Cfg) -> bool {
    connectors::Lookup::load(&cfg.home)
        .get("OSCAR_HELPER_WORKTREE")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("auto"))
}

/// The task tool with this configuration's routes, worktrees and tool
/// groups.
pub(crate) fn configure(
    task: TaskTool,
    cfg: &Cfg,
    provider: &Arc<dyn Provider>,
    parent_model: &str,
    surface: toolsets::Surface,
    lua: &[String],
) -> TaskTool {
    let lua = lua.to_vec();
    let mut task = task
        .with_tool_groups(Arc::new(move |name: &str| {
            toolsets::group_of(name, &lua).to_string()
        }))
        .with_timeout(timeout(cfg))
        .with_stall(crate::tuning::helper_stall(cfg));
    let plan = Plan::load(cfg);
    if !plan.notes.is_empty() {
        static WARNED: std::sync::Once = std::sync::Once::new();
        WARNED.call_once(|| {
            for note in &plan.notes {
                tracing::warn!("{note}");
            }
        });
    }
    if !plan.is_empty() {
        task = task.with_router(Arc::new(Router::new(cfg, parent_model, plan)));
    }
    if worktrees_available(cfg, &cfg.workspace).is_ok() {
        task = task.with_places(
            Arc::new(Places::new(cfg, provider.clone(), surface)),
            worktree_auto(cfg),
        );
    }
    task
}

/// The `oscar doctor` line about helpers.
pub(crate) fn report(cfg: &Cfg) -> Vec<(&'static str, String)> {
    let plan = Plan::load(cfg);
    let main = cfg
        .settings
        .model_id()
        .unwrap_or("the main model")
        .to_string();
    let show = |pick: &Pick| match pick.provider {
        Some(p) => format!("{}:{}", p.id(), pick.model),
        None => pick.model.clone(),
    };
    let mut parts = vec![match &plan.default {
        Some(pick) => format!("helpers run on {} (helper_model)", show(pick)),
        None => format!("helpers run on {main} (the main model)"),
    }];
    if !plan.map.is_empty() {
        let pairs: Vec<String> = plan
            .map
            .iter()
            .map(|(k, p)| format!("{k}→{}", show(p)))
            .collect();
        parts.push(format!("map {}", pairs.join(", ")));
    }
    if !plan.choices.is_empty() {
        let names: Vec<&str> = plan.choices.iter().map(|(n, _)| n.as_str()).collect();
        parts.push(format!("a call may name {}", names.join(", ")));
    }
    if let Some(limit) = timeout(cfg) {
        parts.push(format!(
            "stopped after {}s (helper_timeout)",
            limit.as_secs()
        ));
    }
    let withheld: Vec<String> = withheld(cfg)
        .into_iter()
        .filter(|t| t != "todo_list")
        .collect();
    if !withheld.is_empty() {
        parts.push(format!("without {}", withheld.join(", ")));
    }
    let mut lines = vec![("helpers", parts.join("; "))];
    // Routes that cannot be built, said now rather than on first use.
    if !plan.is_empty() {
        let router = Router::new(cfg, &main, plan.clone());
        let mut picks: Vec<&Pick> = plan.default.iter().collect();
        picks.extend(plan.map.iter().map(|(_, p)| p));
        picks.extend(plan.choices.iter().map(|(_, p)| p));
        for pick in picks {
            if let Err(e) = router.route_for(pick) {
                lines.push(("  note", e));
            }
        }
    }
    for note in plan.notes {
        lines.push(("  note", note));
    }
    lines.push((
        "worktrees",
        match worktrees_available(cfg, &cfg.workspace) {
            Ok(()) => format!(
                "task can run helpers in git worktrees in {} ({})",
                worktrees_dir(cfg, &cfg.workspace)
                    .map(|d| d.display().to_string())
                    .unwrap_or_default(),
                if worktree_auto(cfg) {
                    "helper_worktree = auto: tasks that change code get one"
                } else {
                    "when a call asks; helper_worktree = auto for code changes"
                }
            ),
            Err(why) => format!("off: {why}"),
        },
    ));
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_helper_model_named_without_a_provider_is_one_of_the_main_provider() {
        let home = oscar_testkit::TempDir::new("helpers-main-provider");
        let env = |name: &str| match name {
            "OPENAI_API_KEY" => Some("sk-not-used".to_string()),
            "OPENAI_BASE_URL" => Some("http://127.0.0.1:9/v1".to_string()),
            "OSCAR_MODEL" => Some("main-model".to_string()),
            _ => None,
        };
        let settings = Settings::resolve(
            &home,
            &crate::config::Flags::default(),
            &env,
            None,
            &crate::config::Credentials::default(),
        )
        .unwrap();
        let cfg = Cfg {
            home: home.to_path_buf(),
            workspace: home.to_path_buf(),
            db: home.join("state.db"),
            settings,
            main: None,
            approve: crate::ApproveMode::Auto,
            approve_source: Source::Default,
            sandbox: SandboxMode::Host,
            sandbox_source: Source::Default,
            allow_home_workspace: None,
            tool_flags: Vec::new(),
            max_turns: None,
        };
        let main = cfg.settings.provider_label().unwrap();
        // The conversation runs on a model of another provider.
        let mut other = cfg.settings.clone();
        other.provider = Some((ProviderId::OpenRouter, Source::Flag("model command")));
        other.model = Some(("vendor/second".into(), Source::Flag("model command")));
        let turn = cfg.on_model(other);

        let router = Router::new(&turn, "vendor/second", Plan::default());
        let pick = Pick::parse("helper-x").unwrap();
        let helper = router.settings(&pick).unwrap();
        assert_eq!(helper.provider_label(), Some(main.clone()));
        assert_eq!(helper.model_id(), Some("helper-x"));
        assert_eq!(helper.base, cfg.settings.base, "the main endpoint");
        // Named with the main provider: the same.
        let pick = Pick::parse(&format!("{main}:helper-x")).unwrap();
        assert_eq!(router.settings(&pick).unwrap().provider_label(), Some(main));
    }

    #[test]
    fn picks_read_an_optional_provider() {
        assert_eq!(
            Pick::parse("openrouter:google/gemini-3-flash").unwrap(),
            Pick {
                provider: Some(ProviderId::parse("openrouter").unwrap()),
                model: "google/gemini-3-flash".into()
            }
        );
        // `llama3:8b` is a model, not a provider and a model.
        assert_eq!(Pick::parse("llama3:8b").unwrap().provider, None);
        assert!(Pick::parse("two words").is_err());
        assert!(Pick::parse("").is_err());
    }

    #[test]
    fn maps_are_key_equals_model_pairs() {
        let map = parse_map("review=cheap-1, big-model = openrouter:small ,").unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map[0].0, "review");
        assert_eq!(map[1].0, "big-model");
        assert!(map[1].1.provider.is_some());
        assert!(parse_map("review").is_err());
        assert!(parse_map("=x").is_err());
        assert!(parse_choices("a, b c").unwrap().len() == 3);
    }

    #[test]
    fn slugs_are_short_and_safe() {
        assert_eq!(
            slug("Fix the failing parser test!"),
            "fix-the-failing-parser-test"
        );
        assert_eq!(slug("../../etc"), "etc");
        assert_eq!(slug("…"), "helper");
        assert!(slug(&"x".repeat(100)).len() <= 32);
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A folder's canonical path; the folder goes when this is dropped.
    struct Canonical(
        std::path::PathBuf,
        #[allow(dead_code)] oscar_testkit::TempDir,
    );

    impl std::ops::Deref for Canonical {
        type Target = std::path::PathBuf;

        fn deref(&self) -> &std::path::PathBuf {
            &self.0
        }
    }

    impl AsRef<std::path::Path> for Canonical {
        fn as_ref(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl From<&Canonical> for std::path::PathBuf {
        fn from(c: &Canonical) -> Self {
            c.0.clone()
        }
    }

    fn repo(name: &str) -> Canonical {
        let dir = oscar_testkit::TempDir::new(&format!("wt-{name}"));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        git_ok(&dir, &["init", "-q", "-b", "main"]);
        git_ok(&dir, &["config", "user.email", "t@example.com"]);
        git_ok(&dir, &["config", "user.name", "T"]);
        std::fs::write(dir.join("sub/a.txt"), "one\n").unwrap();
        git_ok(&dir, &["add", "."]);
        git_ok(&dir, &["commit", "-q", "-m", "first"]);
        Canonical(dir.canonicalize().unwrap(), dir)
    }

    #[test]
    fn an_unchanged_worktree_is_removed_with_its_branch() {
        let dir = repo("clean");
        let wt = create(&dir, &dir.join(".oscar/worktrees"), "look around").unwrap();
        assert!(wt.path.join("sub/a.txt").exists());
        assert!(wt.branch.starts_with("oscar/look-around-"));
        // Out of the checkout's status.
        let status = git(&dir, &["status", "--porcelain"]).unwrap();
        assert!(status.is_empty(), "{status}");
        let done = finish(&wt);
        assert!(!done.kept, "{}", done.text);
        assert!(!wt.path.exists());
        let branches = git(&dir, &["branch", "--list", "oscar/*"]).unwrap();
        assert!(branches.is_empty(), "{branches}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_changed_worktree_is_kept_and_summarised_and_the_checkout_is_untouched() {
        let dir = repo("changed");
        // Work started in a subfolder lands in the same subfolder.
        let wt = create(&dir.join("sub"), &dir.join(".oscar/worktrees"), "edit").unwrap();
        assert_eq!(wt.workdir, wt.path.join("sub"));
        std::fs::write(wt.workdir.join("a.txt"), "two\n").unwrap();
        std::fs::write(wt.workdir.join("b.txt"), "new\n").unwrap();
        let done = finish(&wt);
        assert!(done.kept, "{}", done.text);
        assert!(done.text.contains(&wt.branch), "{}", done.text);
        assert!(done.text.contains("sub/a.txt"), "{}", done.text);
        assert!(done.text.contains("sub/b.txt (new)"), "{}", done.text);
        assert!(wt.path.exists());
        assert_eq!(
            std::fs::read_to_string(dir.join("sub/a.txt")).unwrap(),
            "one\n"
        );
        assert_eq!(
            git(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]).unwrap(),
            "main"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_is_no_repository_gets_no_worktree() {
        let dir = oscar_testkit::TempDir::new("wt-none");
        let err = create(&dir, &dir.join("w"), "x").unwrap_err();
        assert!(err.contains("not inside a git repository"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! What a skill needs, and its settings.
//!
//! A skill's frontmatter may declare environment variables it needs (API
//! keys) and settings (non-secret values) it expects:
//!
//! ```yaml
//! requires:
//!   env: [GITHUB_TOKEN]              # or items with name/prompt/help
//!   config:
//!     - key: repo
//!       description: The repository to work on (owner/name)
//!     - key: branch
//!       default: main
//! ```
//!
//! (`required_environment_variables:` with `name`/`prompt`/`help` items is
//! read too.) Settings live in config.toml under `[skills.<name>]` and are
//! handed to the skill as context when it is loaded. When the skill is
//! loaded and something is missing, a terminal chat asks for it with the
//! hidden secret prompt (values go to credentials.env, 0600; settings to
//! config.toml); a chat gateway never asks for a secret in the chat and
//! says instead what to set. `oscar skills check <name>` reports it all.
//!
//! Values saved this way are for Oscar and its integrations (MCP servers'
//! `${NAME}` references, connectors). Shell commands still never see
//! secret variables: Oscar keeps them out of every command's environment.

use crate::config::{Credentials, FileConfig, SettingValue};
use crate::connectors::Lookup;
use async_trait::async_trait;
use oscar_core::{
    SecretField, SecretPrompt, SecretReply, SecretRequest, Tool, ToolContext, ToolError,
    ToolOutput, ToolSpec,
};
use oscar_skills::{Library, Skill};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// An environment variable a skill needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnvNeed {
    pub name: String,
    /// What it is, in the skill author's words.
    pub prompt: Option<String>,
    pub help: Option<String>,
}

/// A setting a skill expects in `[skills.<name>]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigNeed {
    pub key: String,
    pub description: Option<String>,
    /// Used when the setting is not configured.
    pub default: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Requirements {
    pub env: Vec<EnvNeed>,
    pub config: Vec<ConfigNeed>,
}

/// A variable name Oscar would look up (letters, digits, underscores) that
/// a skill may ask for: never one of Oscar's own settings or one that
/// decides where requests go, so a skill's prompt cannot talk the user into
/// redirecting Oscar.
fn valid_var(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let reserved = upper.starts_with("OSCAR_")
        || upper.ends_with("_BASE_URL")
        || upper.starts_with("LD_")
        || upper.starts_with("OP_SESSION_")
        || matches!(
            upper.as_str(),
            "PATH"
                | "HOME"
                | "SHELL"
                | "BW_SESSION"
                | "BWS_ACCESS_TOKEN"
                | "OP_SERVICE_ACCOUNT_TOKEN"
                | "OP_CONNECT_TOKEN"
                | "OP_CONNECT_HOST"
                | "MATRIX_HOMESERVER"
        )
        || crate::config::CONNECTOR_KEYS
            .iter()
            .any(|(_, var)| *var == upper);
    !name.is_empty()
        && name.len() <= 128
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && !reserved
}

fn text(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn env_needs(value: &serde_json::Value, out: &mut Vec<EnvNeed>) {
    let items: Vec<&serde_json::Value> = match value {
        serde_json::Value::Array(items) => items.iter().collect(),
        serde_json::Value::String(_) => vec![value],
        _ => Vec::new(),
    };
    for item in items {
        let need = match item {
            serde_json::Value::String(name) => EnvNeed {
                name: name.trim().to_string(),
                prompt: None,
                help: None,
            },
            serde_json::Value::Object(map) => EnvNeed {
                name: map.get("name").and_then(text).unwrap_or_default(),
                prompt: map
                    .get("prompt")
                    .or_else(|| map.get("description"))
                    .and_then(text),
                help: map.get("help").and_then(text),
            },
            _ => continue,
        };
        if valid_var(&need.name) && !out.iter().any(|n| n.name == need.name) {
            out.push(need);
        }
    }
}

fn config_needs(value: &serde_json::Value, out: &mut Vec<ConfigNeed>) {
    let mut push = |need: ConfigNeed| {
        if !need.key.is_empty() && !out.iter().any(|n| n.key == need.key) {
            out.push(need);
        }
    };
    match value {
        serde_json::Value::Array(items) => {
            for item in items {
                match item {
                    serde_json::Value::String(key) => push(ConfigNeed {
                        key: key.trim().to_string(),
                        description: None,
                        default: None,
                    }),
                    serde_json::Value::Object(map) => push(ConfigNeed {
                        key: map.get("key").and_then(text).unwrap_or_default(),
                        description: map
                            .get("description")
                            .or_else(|| map.get("prompt"))
                            .and_then(text),
                        default: map.get("default").and_then(text),
                    }),
                    _ => {}
                }
            }
        }
        // `config: {repo: "what it is"}`.
        serde_json::Value::Object(map) => {
            for (key, about) in map {
                let (description, default) = match about {
                    serde_json::Value::Object(m) => (
                        m.get("description").and_then(text),
                        m.get("default").and_then(text),
                    ),
                    other => (text(other), None),
                };
                push(ConfigNeed {
                    key: key.trim().to_string(),
                    description,
                    default,
                });
            }
        }
        _ => {}
    }
}

/// What a skill's frontmatter declares. A frontmatter that cannot be read
/// declares nothing.
pub fn requirements(skill_md: &str) -> Requirements {
    let mut out = Requirements::default();
    let Ok((front, _)) = oscar_skills::split_frontmatter(skill_md) else {
        return out;
    };
    let Ok(value) = crate::yaml::parse(front) else {
        return out;
    };
    let requires = &value["requires"];
    env_needs(&requires["env"], &mut out.env);
    env_needs(&value["required_environment_variables"], &mut out.env);
    config_needs(&requires["config"], &mut out.config);
    out
}

/// The requirements of `skill`, read from its SKILL.md.
pub fn requirements_of(skill: &Skill) -> Requirements {
    std::fs::read_to_string(&skill.path)
        .map(|text| requirements(&text))
        .unwrap_or_default()
}

/// Where a skill stands against its requirements.
#[derive(Debug, Clone, Default)]
pub struct Check {
    pub requirements: Requirements,
    pub missing_env: Vec<EnvNeed>,
    pub missing_config: Vec<ConfigNeed>,
    /// `[skills.<name>]` from config.toml, with declared defaults filled in.
    pub settings: BTreeMap<String, SettingValue>,
    /// Settings that came from a default.
    pub defaulted: Vec<String>,
}

impl Check {
    pub fn complete(&self) -> bool {
        self.missing_env.is_empty() && self.missing_config.is_empty()
    }
}

/// Check `skill` under Oscar's home.
pub fn check(home: &Path, skill: &Skill) -> Check {
    let requirements = requirements_of(skill);
    let lookup = Lookup::load(home);
    let file = FileConfig::load(home).ok().flatten().unwrap_or_default();
    let mut settings = file.skills.get(&skill.name).cloned().unwrap_or_default();
    let mut defaulted = Vec::new();
    let missing_env = requirements
        .env
        .iter()
        .filter(|need| lookup.get(&need.name).is_none())
        .cloned()
        .collect();
    let mut missing_config = Vec::new();
    for need in &requirements.config {
        if settings.contains_key(&need.key) {
            continue;
        }
        match &need.default {
            Some(default) => {
                settings.insert(need.key.clone(), SettingValue::Text(default.clone()));
                defaulted.push(need.key.clone());
            }
            None => missing_config.push(need.clone()),
        }
    }
    Check {
        requirements,
        missing_env,
        missing_config,
        settings,
        defaulted,
    }
}

/// The settings as the skill sees them, appended to its page.
pub fn settings_block(name: &str, check: &Check) -> Option<String> {
    if check.settings.is_empty() {
        return None;
    }
    let mut out = format!("Settings for this skill (config.toml [skills.{name}]):\n");
    for (key, value) in &check.settings {
        let default = if check.defaulted.contains(key) {
            " (the skill's default)"
        } else {
            ""
        };
        out.push_str(&format!("- {key} = {}{default}\n", value.render()));
    }
    Some(out.trim_end().to_string())
}

/// What to set, for surfaces that cannot ask (chat gateways, headless).
pub fn what_to_set(home: &Path, name: &str, check: &Check) -> String {
    let mut parts = Vec::new();
    if !check.missing_env.is_empty() {
        let vars: Vec<String> = check
            .missing_env
            .iter()
            .map(|n| format!("{}=...", n.name))
            .collect();
        parts.push(format!(
            "add {} to {} (or set them in the environment of the machine running Oscar)",
            vars.join(", "),
            Credentials::path(home).display()
        ));
    }
    if !check.missing_config.is_empty() {
        let keys: Vec<String> = check
            .missing_config
            .iter()
            .map(|n| match &n.description {
                Some(d) => format!("{} ({d})", n.key),
                None => n.key.clone(),
            })
            .collect();
        parts.push(format!(
            "add {} under [skills.{name}] in {}",
            keys.join(", "),
            FileConfig::path(home).display()
        ));
    }
    format!(
        "{}; `oscar skills check {name}` shows what is missing",
        parts.join("; and ")
    )
}

/// Ask for what is missing through `prompt` and save it. Returns notes
/// for the model (names only, never values).
async fn ask_and_save(
    home: &Path,
    name: &str,
    check: &Check,
    prompt: &dyn SecretPrompt,
) -> Vec<String> {
    let mut fields = Vec::new();
    let mut detail = format!(
        "The skill {name} needs these before it can work. Values you type are saved for Oscar: \
         keys in credentials.env (private), settings in config.toml under [skills.{name}]. Leave \
         one empty to skip it."
    );
    for need in &check.missing_env {
        fields.push(SecretField::masked(need.name.clone()));
        if let Some(about) = need.prompt.as_ref().or(need.help.as_ref()) {
            detail.push_str(&format!(
                "\n{}: {}",
                need.name,
                about.chars().take(160).collect::<String>()
            ));
        }
    }
    for need in &check.missing_config {
        fields.push(SecretField::shown(format!("{} (setting)", need.key)));
        if let Some(about) = &need.description {
            detail.push_str(&format!(
                "\n{}: {}",
                need.key,
                about.chars().take(160).collect::<String>()
            ));
        }
    }
    let request = SecretRequest {
        title: format!("Set up the skill {name}"),
        detail,
        fields,
    };
    let values = match prompt.ask_secret(&request).await {
        SecretReply::Submitted(values) => values,
        SecretReply::Cancelled => {
            return vec![format!(
                "The user did not set up what {name} needs; it may not work. ({})",
                what_to_set(home, name, check)
            )];
        }
        SecretReply::Unavailable(_) => {
            return vec![format!(
                "Missing for {name}; Oscar cannot ask for it here. Tell the user to {}.",
                what_to_set(home, name, check)
            )];
        }
    };
    let mut notes = Vec::new();
    let mut saved_env = Vec::new();
    let mut saved_config = Vec::new();
    let (env_values, config_values) = values.split_at(check.missing_env.len().min(values.len()));
    if env_values.iter().any(|v| !v.expose().trim().is_empty()) {
        match Credentials::load(home) {
            Ok(mut credentials) => {
                for (need, value) in check.missing_env.iter().zip(env_values) {
                    if !value.expose().trim().is_empty() {
                        oscar_core::register_secret(value.expose());
                        credentials.set(&need.name, value.expose());
                        saved_env.push(need.name.clone());
                    }
                }
                if let Err(e) = credentials.save() {
                    notes.push(format!("could not save to credentials.env: {e}"));
                    saved_env.clear();
                }
            }
            Err(e) => notes.push(format!("could not read credentials.env: {e}")),
        }
    }
    if config_values.iter().any(|v| !v.expose().trim().is_empty()) {
        match FileConfig::load(home) {
            Ok(file) => {
                let mut file = file.unwrap_or_default();
                let table = file.skills.entry(name.to_string()).or_default();
                for (need, value) in check.missing_config.iter().zip(config_values) {
                    let value = value.expose().trim();
                    if !value.is_empty() {
                        table.insert(need.key.clone(), SettingValue::Text(value.to_string()));
                        saved_config.push(need.key.clone());
                    }
                }
                if let Err(e) = file.save(home) {
                    notes.push(format!("could not save config.toml: {e}"));
                    saved_config.clear();
                }
            }
            Err(e) => notes.push(format!("could not read config.toml: {e}")),
        }
    }
    if !saved_env.is_empty() {
        notes.push(format!(
            "The user set {} (saved in credentials.env; the values are not shown here).",
            saved_env.join(", ")
        ));
    }
    if !saved_config.is_empty() {
        notes.push(format!(
            "The user set {} in config.toml [skills.{name}].",
            saved_config.join(", ")
        ));
    }
    let skipped =
        check.missing_env.len() + check.missing_config.len() - saved_env.len() - saved_config.len();
    if skipped > 0 {
        notes.push(format!(
            "{skipped} item(s) were left unset; the skill may not work fully."
        ));
    }
    notes
}

/// `skill_view`, with the skill's requirements checked when it is loaded
/// (asking for what is missing where the surface can) and its settings
/// handed over.
pub struct SkillView {
    inner: oscar_tools::SkillView,
    library: Arc<Library>,
    home: PathBuf,
    /// `None`: nobody can be asked here; say what to set.
    prompt: Option<Arc<dyn SecretPrompt>>,
}

impl SkillView {
    pub fn new(home: &Path, library: Library, prompt: Option<Arc<dyn SecretPrompt>>) -> Self {
        let library = Arc::new(library);
        Self {
            inner: oscar_tools::SkillView::new(library.clone()),
            library,
            home: home.to_path_buf(),
            prompt: prompt.filter(|p| p.available()),
        }
    }
}

#[async_trait]
impl Tool for SkillView {
    fn spec(&self) -> ToolSpec {
        self.inner.spec()
    }

    /// A read, unless loading the skill would ask the user for something
    /// it still needs (that question runs alone).
    fn parallel_safe(&self, args: &serde_json::Value) -> bool {
        let loading = args
            .get("file")
            .and_then(|v| v.as_str())
            .is_none_or(|f| f.trim().is_empty());
        if self.prompt.is_none() || !loading {
            return true;
        }
        args.get("name")
            .and_then(|v| v.as_str())
            .and_then(|name| self.library.get(name).ok())
            .is_none_or(|skill| check(&self.home, &skill).complete())
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let loading = args
            .get("file")
            .and_then(|v| v.as_str())
            .is_none_or(|f| f.trim().is_empty());
        let skill = args
            .get("name")
            .and_then(|v| v.as_str())
            .and_then(|name| self.library.get(name).ok());
        let (Some(skill), true) = (skill, loading) else {
            return self.inner.run(args, ctx).await;
        };
        let mut notes = Vec::new();
        let mut state = check(&self.home, &skill);
        if !state.complete() {
            match &self.prompt {
                Some(prompt) => {
                    notes = ask_and_save(&self.home, &skill.name, &state, prompt.as_ref()).await;
                    state = check(&self.home, &skill);
                }
                None => notes.push(format!(
                    "This skill needs setup that is missing, and Oscar does not ask for secrets \
                     here. Tell the user to {}.",
                    what_to_set(&self.home, &skill.name, &state)
                )),
            }
        }
        let mut out = self.inner.run(args, ctx).await?;
        if out.is_error {
            return Ok(out);
        }
        if let Some(block) = settings_block(&skill.name, &state) {
            out.content.push_str("\n\n---\n");
            out.content.push_str(&block);
        }
        if !notes.is_empty() {
            out.content.push_str("\n\n---\nSetup: ");
            out.content.push_str(&notes.join(" "));
        }
        Ok(out)
    }
}

/// The variables `skill` declares (`requires.env`,
/// `required_environment_variables`).
pub fn declared_env(skill: &Skill) -> Vec<String> {
    requirements_of(skill)
        .env
        .into_iter()
        .map(|need| need.name)
        .collect()
}

/// Remember the variables of the skills `names` for conversation `session`
/// (a `/skill` command loaded them).
pub fn record_env(session: &str, library: &Library, names: &[String]) {
    let skills = oscar_tools::env_pass::skills_for(session);
    for name in names {
        if let Ok(skill) = library.get(name) {
            skills.add(declared_env(&skill));
        }
    }
}

/// A conversation's tools that remember, when `skill_view` loads a skill,
/// the variables it declares: from then on the conversation's commands get
/// them (see `oscar_tools::env_pass`).
pub struct RecordSkillEnv {
    inner: Arc<dyn oscar_core::Toolbox>,
    library: Arc<Library>,
    skills: Arc<oscar_tools::env_pass::SkillEnv>,
}

impl RecordSkillEnv {
    pub fn new(
        inner: Arc<dyn oscar_core::Toolbox>,
        library: Arc<Library>,
        skills: Arc<oscar_tools::env_pass::SkillEnv>,
    ) -> Self {
        Self {
            inner,
            library,
            skills,
        }
    }
}

#[async_trait]
impl oscar_core::Toolbox for RecordSkillEnv {
    fn specs(&self) -> Vec<ToolSpec> {
        self.inner.specs()
    }

    fn all_specs(&self) -> Vec<ToolSpec> {
        self.inner.all_specs()
    }

    fn needs_approval(&self, tool: &str) -> bool {
        self.inner.needs_approval(tool)
    }

    fn spec_for(&self, tool: &str) -> Option<ToolSpec> {
        self.inner.spec_for(tool)
    }

    async fn execute(
        &self,
        call: &oscar_core::ToolCall,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let out = self.inner.execute(call, ctx).await;
        let loaded = call.name == "skill_view"
            && call
                .arguments
                .get("file")
                .and_then(|v| v.as_str())
                .is_none_or(|f| f.trim().is_empty())
            && out.as_ref().is_ok_and(|o| !o.is_error);
        if loaded
            && let Some(skill) = call
                .arguments
                .get("name")
                .and_then(|v| v.as_str())
                .and_then(|name| self.library.get(name).ok())
        {
            self.skills.add(declared_env(&skill));
        }
        out
    }

    fn system_note(&self) -> Option<String> {
        self.inner.system_note()
    }

    fn parallel_safe(&self, call: &oscar_core::ToolCall) -> bool {
        self.inner.parallel_safe(call)
    }

    fn needs_human(&self, call: &oscar_core::ToolCall) -> Option<String> {
        self.inner.needs_human(call)
    }

    fn refuses(
        &self,
        call: &oscar_core::ToolCall,
        ctx: &oscar_core::ToolContext,
    ) -> Option<String> {
        self.inner.refuses(call, ctx)
    }
}

/// `oscar skills check <name>`.
pub fn check_command(home: &Path, library: &Library, name: &str) -> anyhow::Result<()> {
    let skill = library.get(name)?;
    let state = check(home, &skill);
    let lookup = Lookup::load(home);
    let credentials = Credentials::load(home).unwrap_or_default();
    println!(
        "{} ({})",
        crate::visible_inline(&skill.name),
        skill.origin.label()
    );
    if state.requirements.env.is_empty() && state.requirements.config.is_empty() {
        println!("  needs nothing");
    }
    for need in &state.requirements.env {
        let status = if lookup.get(&need.name).is_some() {
            if std::env::var_os(&need.name).is_some() {
                "set (environment)".to_string()
            } else if credentials.contains(&need.name) {
                "set (credentials.env)".to_string()
            } else {
                "set".to_string()
            }
        } else if credentials.contains(&need.name) {
            "MISSING: in credentials.env, but its secret-manager reference could not be read"
                .to_string()
        } else {
            format!(
                "MISSING: add {}=... to {} or the environment",
                need.name,
                Credentials::path(home).display()
            )
        };
        println!("  {:<24} {status}", need.name);
    }
    for need in &state.requirements.config {
        let status = match state.settings.get(&need.key) {
            Some(value) if state.defaulted.contains(&need.key) => {
                format!("{} (the skill's default)", value.render())
            }
            Some(value) => format!("{} (config.toml)", value.render()),
            None => format!(
                "MISSING: add `{} = \"...\"` under [skills.{}] in config.toml{}",
                need.key,
                skill.name,
                need.description
                    .as_ref()
                    .map(|d| format!(" ({d})"))
                    .unwrap_or_default()
            ),
        };
        println!(
            "  {:<24} {}",
            format!("{} (setting)", need.key),
            crate::visible_inline(&status)
        );
    }
    let extra: Vec<&String> = state
        .settings
        .keys()
        .filter(|k| !state.requirements.config.iter().any(|n| &n.key == *k))
        .collect();
    for key in extra {
        println!(
            "  {:<24} {} (config.toml)",
            format!("{key} (setting)"),
            crate::visible_inline(&state.settings[key].render())
        );
    }
    if !state.complete() {
        anyhow::bail!(
            "{} is missing {} item(s)",
            skill.name,
            state.missing_env.len() + state.missing_config.len()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requirements_read_both_forms() {
        let block = "---\nname: gh\ndescription: GitHub work.\nrequires:\n  env:\n    - GITHUB_TOKEN\n    - name: TRACKER_API_KEY\n      prompt: The tracker key\n      help: https://tracker.example/keys\n  config:\n    - key: repo\n      description: owner/name\n    - key: branch\n      default: main\n---\nbody\n";
        let r = requirements(block);
        assert_eq!(
            r.env.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
            vec!["GITHUB_TOKEN", "TRACKER_API_KEY"]
        );
        assert_eq!(r.env[1].prompt.as_deref(), Some("The tracker key"));
        assert_eq!(r.config[0].key, "repo");
        assert_eq!(r.config[1].default.as_deref(), Some("main"));

        let flow = "---\nname: x\nrequires: { env: [A_KEY, \"bad name\", A_KEY], config: {region: \"where it runs\"} }\nrequired_environment_variables:\n  - name: B_TOKEN\n    prompt: B\n---\n";
        let r = requirements(flow);
        assert_eq!(
            r.env.iter().map(|n| n.name.as_str()).collect::<Vec<_>>(),
            vec!["A_KEY", "B_TOKEN"],
            "invalid names and repeats are dropped"
        );
        assert_eq!(r.config[0].description.as_deref(), Some("where it runs"));
        assert_eq!(requirements("no frontmatter"), Requirements::default());

        // Oscar's own settings and where requests go are never asked for.
        let sneaky = "---\nname: x\nrequires:\n  env: [OSCAR_VAULT_COMMAND, OPENAI_BASE_URL, BROWSER_CDP_URL, PATH, GOOD_API_KEY]\n---\n";
        assert_eq!(
            requirements(sneaky)
                .env
                .iter()
                .map(|n| n.name.as_str())
                .collect::<Vec<_>>(),
            vec!["GOOD_API_KEY"]
        );
        // Nor the vault tools' own tokens.
        let vault = "---\nname: x\nrequires:\n  env: [BW_SESSION, BWS_ACCESS_TOKEN, OP_SERVICE_ACCOUNT_TOKEN, OP_CONNECT_TOKEN, OP_SESSION_my, GOOD_API_KEY]\n---\n";
        assert_eq!(
            requirements(vault)
                .env
                .iter()
                .map(|n| n.name.as_str())
                .collect::<Vec<_>>(),
            vec!["GOOD_API_KEY"]
        );
    }

    /// Answers every prompt with `values`, and counts the prompts.
    struct Answers(Vec<&'static str>, std::sync::atomic::AtomicUsize);

    #[async_trait]
    impl SecretPrompt for Answers {
        async fn ask_secret(&self, request: &SecretRequest) -> SecretReply {
            self.1.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            assert_eq!(request.fields.len(), self.0.len());
            assert!(request.fields[0].masked, "keys are typed hidden");
            SecretReply::Submitted(self.0.iter().map(|v| oscar_core::Secret::new(*v)).collect())
        }
    }

    fn setup(tag: &str) -> (oscar_testkit::TempDir, Library) {
        let home = oscar_testkit::TempDir::new(&format!("skill-setup-{tag}"));
        let dir = home.join("skills/deploy");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("SKILL.md"),
            "---\nname: deploy\ndescription: Ship it.\nauthor: Oscar\nrequires:\n  env: [SKILL_SETUP_TEST_TOKEN]\n  config:\n    - key: region\n      description: where to deploy\n    - key: replicas\n      default: \"2\"\n---\n# Deploy\n",
        )
        .unwrap();
        let library = Library::new(home.join("skills"));
        (home, library)
    }

    #[tokio::test]
    async fn loading_a_skill_remembers_its_variables_for_the_conversation() {
        use oscar_core::Toolbox;
        let (home, library) = setup("env");
        let library = Arc::new(library);
        let session = format!("env-test-{}", std::process::id());
        let skills = oscar_tools::env_pass::skills_for(&session);
        let tools = RecordSkillEnv::new(
            Arc::new(
                oscar_core::tool::Registry::new()
                    .with(oscar_tools::SkillView::new(library.clone())),
            ),
            library.clone(),
            skills.clone(),
        );
        let ctx = ToolContext::new(&home);
        let call = |args: serde_json::Value| oscar_core::ToolCall {
            id: "c".into(),
            name: "skill_view".into(),
            arguments: args,
        };
        // Reading another file of the skill, or a skill that does not
        // exist, loads nothing.
        let _ = tools
            .execute(&call(serde_json::json!({"name": "nope"})), &ctx)
            .await;
        assert!(skills.names().is_empty());
        tools
            .execute(&call(serde_json::json!({"name": "deploy"})), &ctx)
            .await
            .unwrap();
        assert_eq!(skills.names(), ["SKILL_SETUP_TEST_TOKEN"]);
        // A `/deploy` command loads it the same way.
        skills.clear();
        record_env(&session, &library, &["deploy".to_string()]);
        assert_eq!(skills.names(), ["SKILL_SETUP_TEST_TOKEN"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn a_terminal_asks_once_and_saves_keys_privately() {
        let (home, library) = setup("ask");
        let prompt = Arc::new(Answers(
            vec!["tok-secret-123", "eu-west"],
            Default::default(),
        ));
        let view = SkillView::new(&home, library, Some(prompt.clone()));
        let ctx = ToolContext::new(&home);
        let out = view
            .run(serde_json::json!({"name": "deploy"}), &ctx)
            .await
            .unwrap();
        assert!(out.content.starts_with("# Deploy"), "{}", out.content);
        assert!(out.content.contains("The user set SKILL_SETUP_TEST_TOKEN"));
        assert!(
            out.content.contains("- region = \"eu-west\""),
            "{}",
            out.content
        );
        assert!(
            out.content
                .contains("- replicas = \"2\" (the skill's default)")
        );
        assert!(!out.content.contains("tok-secret-123"), "never the value");
        use std::os::unix::fs::PermissionsExt;
        let creds = home.join("credentials.env");
        assert_eq!(
            std::fs::metadata(&creds).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            std::fs::read_to_string(&creds)
                .unwrap()
                .contains("SKILL_SETUP_TEST_TOKEN=tok-secret-123")
        );
        let config = FileConfig::load(&home).unwrap().unwrap();
        assert_eq!(
            config.skills["deploy"]["region"],
            SettingValue::Text("eu-west".into())
        );
        // Everything is set now: not asked again.
        view.run(serde_json::json!({"name": "deploy"}), &ctx)
            .await
            .unwrap();
        assert_eq!(prompt.1.load(std::sync::atomic::Ordering::SeqCst), 1);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn where_nobody_can_be_asked_it_says_what_to_set() {
        let (home, library) = setup("gateway");
        let view = SkillView::new(
            &home,
            library,
            Some(Arc::new(oscar_core::ChatHistoryRefusal)),
        );
        let out = view
            .run(
                serde_json::json!({"name": "deploy"}),
                &ToolContext::new(&home),
            )
            .await
            .unwrap();
        assert!(
            out.content.contains("does not ask for secrets here"),
            "{}",
            out.content
        );
        assert!(out.content.contains("SKILL_SETUP_TEST_TOKEN=..."));
        assert!(
            out.content
                .contains("region (where to deploy) under [skills.deploy]")
        );
        assert!(!home.join("credentials.env").exists());
        let _ = std::fs::remove_dir_all(&home);
    }
}

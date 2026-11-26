//! `/model` in every chat (full-screen, line, the chat gateways) and
//! `oscar model alias`.
//!
//! `/model [target] [--provider P] [--global] [--reasoning LEVEL]`:
//! - `target`: a model of the chat's provider, `provider:model`, a custom
//!   provider's `<name>:<model>`, an alias (`[model_aliases]`), or `reset`
//!   (back to the configured model); a number picks from the last list;
//! - `--provider P`: the provider, when the target names only the model;
//! - `--global` (`-g`): also write the choice to config.toml (otherwise it
//!   holds for this conversation only);
//! - `--reasoning LEVEL`: the reasoning effort in the same step.
//!
//! Bare `/model` lists choices: the full-screen chat opens a picker you
//! type into, the line chat and Matrix print a numbered list, Telegram and
//! Discord put buttons under it.

use crate::Cfg;
use crate::config::{Credentials, FileConfig, Flags, Settings, Source};
use crate::model_config::{CustomProvider, split_spec};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_core::ReasoningEffort;
use std::path::Path;

/// What `/model …` asks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelArgs {
    /// The model choice as typed (alias, `provider:model`, id, or a number).
    pub target: Option<String>,
    pub provider: Option<String>,
    pub global: bool,
    pub reset: bool,
    pub reasoning: Option<ReasoningEffort>,
}

impl ModelArgs {
    /// Nothing asked: list the choices.
    pub fn is_bare(&self) -> bool {
        self.target.is_none() && self.provider.is_none() && !self.reset
    }
}

/// Read the words after `/model`.
pub fn parse_args(tail: &str) -> Result<ModelArgs, String> {
    let mut out = ModelArgs::default();
    let mut words = tail.split_whitespace();
    while let Some(word) = words.next() {
        let (flag, inline) = match word.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v.to_string())),
            _ => (word, None),
        };
        let mut value = |name: &str| {
            inline
                .clone()
                .or_else(|| words.next().map(str::to_string))
                .filter(|v| !v.is_empty())
                .ok_or_else(|| format!("{name} needs a value"))
        };
        match flag {
            "--global" | "-g" | "--save" => out.global = true,
            "--provider" | "-p" => out.provider = Some(value("--provider")?),
            "--reasoning" | "-r" => {
                let raw = value("--reasoning")?;
                out.reasoning = Some(ReasoningEffort::parse(&raw).ok_or_else(|| {
                    format!(
                        "unknown reasoning level `{raw}` (use {})",
                        ReasoningEffort::NAMES
                    )
                })?);
            }
            "--reset" | "reset" | "default" if out.target.is_none() => out.reset = true,
            other if other.starts_with("--") => {
                return Err(format!(
                    "unknown option `{other}` (use --provider, --global, --reasoning)"
                ));
            }
            other => {
                if out.target.is_some() || out.reset {
                    return Err("/model takes one model (Tab or a bare /model lists them)".into());
                }
                out.target = Some(other.to_string());
            }
        }
    }
    Ok(out)
}

/// What a switch resolved to.
pub struct Switch {
    /// The settings the conversation runs on from now on.
    pub settings: Settings,
    /// `provider:model`, for messages.
    pub label: String,
    pub reasoning: Option<ReasoningEffort>,
    pub global: bool,
    pub reset: bool,
}

/// Resolve `args` against `current` (the settings the conversation runs on
/// now): the new settings, checked to build. `listed` is the last list
/// shown (a number picks from it).
pub async fn resolve(
    cfg: &Cfg,
    current: &Settings,
    args: &ModelArgs,
    listed: &[String],
) -> Result<Switch, String> {
    let home = &cfg.home;
    let file = FileConfig::load(home)?;
    let credentials = Credentials::load(home)?;
    let env = |name: &str| crate::secret_refs::env_var(home, name);
    let plan = if args.reset {
        None
    } else {
        let plan = plan_switch(file.as_ref(), current, args, listed)?;
        if plan.same_provider
            && let Some(id) = &plan.flags.model
            && current.custom.is_none()
        {
            let known = crate::known_models_for(cfg, current).await;
            crate::check_model_switch(&[id.as_str()], &known)?;
        }
        Some(plan)
    };
    finish_switch(home, &env, file.as_ref(), &credentials, current, args, plan)
}

/// Where a `/model` choice goes: the provider and model to resolve, and
/// whether it stays on the chat's provider.
struct Plan {
    flags: Flags,
    same_provider: bool,
}

/// Read a choice (a number from `listed`, `provider:model`, an alias, a
/// model of the chat's provider, `--provider P`) into what to resolve.
/// A choice that names another provider switches to it.
fn plan_switch(
    file: Option<&FileConfig>,
    current: &Settings,
    args: &ModelArgs,
    listed: &[String],
) -> Result<Plan, String> {
    let mut target = args.target.clone().unwrap_or_default();
    if let Ok(n) = target.parse::<usize>()
        && n >= 1
        && n <= listed.len()
    {
        target = listed[n - 1].clone();
    }
    let (named, model) = split_spec(&target, file);
    let provider = match (&args.provider, named) {
        (Some(p), _) => {
            let choice = crate::model_config::parse_provider(p, file).ok_or_else(|| {
                format!(
                    "unknown provider `{p}` (known: {})",
                    crate::model_config::known_providers(file)
                )
            })?;
            Some(choice.label())
        }
        (None, Some(choice)) => Some(choice.label()),
        (None, None) => current.provider_label(),
    };
    // `--provider P` alone: that provider's configured or suggested model.
    let model = (!model.is_empty()).then_some(model);
    // A mixture's presets are not models of a provider's list.
    let same_provider = provider == current.provider_label() && current.moa.is_none();
    Ok(Plan {
        flags: Flags {
            provider,
            model,
            base_url: None,
        },
        same_provider,
    })
}

/// Resolve a planned switch (`None`: back to the configured model) into
/// settings checked to build.
fn finish_switch(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    file: Option<&FileConfig>,
    credentials: &Credentials,
    current: &Settings,
    args: &ModelArgs,
    plan: Option<Plan>,
) -> Result<Switch, String> {
    let settings = match plan {
        // The configured model, as config.toml and the environment say.
        None => Settings::resolve(home, &Flags::default(), env, file, credentials)?,
        Some(plan) => {
            let mut next = Settings::resolve(home, &plan.flags, env, file, credentials)?;
            // The same provider: the same endpoint as now (a --base-url).
            if plan.same_provider && current.custom.is_none() {
                next.base = current.base.clone();
            }
            next
        }
    };
    if settings.model.is_none() {
        return Err(format!(
            "no model for {}: name one (`/model {}:<model>`)",
            settings.provider_label().unwrap_or_default(),
            settings.provider_label().unwrap_or_default()
        ));
    }
    settings.build()?;
    Ok(Switch {
        label: settings.spec_label().unwrap_or_default(),
        settings,
        reasoning: args.reasoning,
        global: args.global,
        reset: args.reset,
    })
}

/// Write a switch to config.toml (`--global`): the provider, the model, and
/// the reasoning effort when one was given. A base URL that belonged to
/// another provider is dropped.
pub fn save_global(home: &Path, switch: &Switch) -> Result<String, String> {
    let mut file = FileConfig::load(home)?.unwrap_or_default();
    let settings = &switch.settings;
    let label = settings.provider_label().ok_or("no provider")?;
    let changed = file.provider.as_deref() != Some(label.as_str());
    file.provider = Some(label);
    // A mixture is saved as `provider = "moa"`, `model = "<preset>"`.
    file.model = match &settings.moa {
        Some(plan) => Some(plan.preset.clone()),
        None => settings.model_id().map(str::to_string),
    };
    if changed || settings.custom.is_some() || settings.moa.is_some() {
        file.base_url = None;
    }
    if let Some(effort) = switch.reasoning {
        file.connectors
            .insert("reasoning_effort".into(), effort.as_str().into());
    }
    let path = file.save(home)?;
    Ok(path.display().to_string())
}

/// The message after a switch, for every surface.
pub fn switched_note(
    switch: &Switch,
    saved: Option<&Result<String, String>>,
    here: &str,
) -> String {
    let mut text = if switch.reset {
        format!("back to the configured model: {}", switch.label)
    } else {
        format!("now using {} {here}", switch.label)
    };
    if let Some(effort) = switch.reasoning {
        text.push_str(&format!("; reasoning {effort}"));
    }
    match saved {
        Some(Ok(path)) => text.push_str(&format!(" (saved to {path})")),
        Some(Err(why)) => text.push_str(&format!(" (not saved: {why})")),
        None if !switch.reset => text.push_str(" (this conversation only; --global saves it)"),
        None => {}
    }
    text
}

/// The choices a bare `/model` offers, as (`provider:model` or alias, note),
/// the current one first: aliases, the provider's catalogue (cached or
/// fetched), custom providers' models, and the fallback chain. At most
/// `limit`.
pub async fn choices(cfg: &Cfg, current: &Settings, limit: usize) -> Vec<(String, String)> {
    let file = FileConfig::load(&cfg.home).ok().flatten();
    let mut out: Vec<(String, String)> = Vec::new();
    let push = |spec: String, note: String, out: &mut Vec<(String, String)>| {
        if !spec.is_empty() && !out.iter().any(|(s, _)| *s == spec) {
            out.push((spec, note));
        }
    };
    if let Some(spec) = current.spec_label() {
        let lab = current
            .model_id()
            .and_then(oscar_providers::maker)
            .map(|lab| format!("current · {lab}"))
            .unwrap_or_else(|| "current".into());
        push(spec, lab, &mut out);
    }
    if let Some(file) = &file {
        for (name, value) in &file.model_aliases {
            push(name.clone(), format!("alias for {value}"), &mut out);
        }
        for preset in file.moa.values() {
            push(format!("moa:{}", preset.name), preset.describe(), &mut out);
        }
    }
    if let (Some(label), Some(provider)) = (current.provider_label(), current.provider_id())
        && current.custom.is_none()
        && current.moa.is_none()
    {
        let base = current.base.as_ref().map(|(b, _)| b.as_str());
        let catalog = oscar_providers::catalog(
            provider,
            base,
            current.key(),
            Some(&cfg.home.join("cache")),
            false,
        )
        .await;
        for entry in catalog.entries.iter().filter(|e| e.usable()).take(40) {
            push(
                format!("{label}:{}", entry.id),
                crate::catalogue::model_note(&cfg.home, provider, base, entry),
                &mut out,
            );
        }
    }
    if let Some(file) = &file {
        for custom in file.providers.values() {
            for model in &custom.models {
                push(
                    format!("{}:{model}", custom.name),
                    format!("custom, {}", custom.base_url.as_deref().unwrap_or_default()),
                    &mut out,
                );
            }
        }
    }
    for fallback in &current.fallbacks {
        if let Ok(s) = &fallback.resolved
            && let Some(spec) = s.spec_label()
        {
            push(spec, "fallback".into(), &mut out);
        }
    }
    if let Ok(credentials) = Credentials::load(&cfg.home) {
        let env = |name: &str| crate::secret_refs::env_var(&cfg.home, name);
        for (spec, note) in
            other_provider_choices(&cfg.home, &env, file.as_ref(), &credentials, current)
        {
            push(spec, note, &mut out);
        }
    }
    out.truncate(limit.max(1));
    out
}

/// Most models listed per provider other than the chat's.
const PER_OTHER_PROVIDER: usize = 25;

/// The models of every other provider with a credential here (a key or a
/// sign-in), grouped by provider in auto-detection order, as
/// (`provider:model`, `provider · note`). Lists come from the cache that
/// `oscar model list` and earlier pickers wrote, else the built-in ones:
/// no request is made, so a slow or unreachable provider never holds up
/// the picker and no key is sent anywhere.
pub fn other_provider_choices(
    home: &Path,
    env: &dyn Fn(&str) -> Option<String>,
    file: Option<&FileConfig>,
    credentials: &Credentials,
    current: &Settings,
) -> Vec<(String, String)> {
    let skip = (current.custom.is_none() && current.moa.is_none())
        .then(|| current.provider_id())
        .flatten();
    let cache = home.join("cache");
    let mut out = Vec::new();
    let mut providers = crate::config::usable_providers(home, env, credentials);
    // Claude Code holds no key: listed when its program is installed (never
    // chosen on its own, so it is not among the usable providers).
    if let Some(cc) = oscar_providers::ProviderId::parse(oscar_providers::claude_code::ID) {
        let program = env(cc.spec().base_env).unwrap_or_else(|| cc.spec().default_base.into());
        let path = env("PATH");
        if !providers.contains(&cc)
            && oscar_providers::claude_code::find_program_in(
                &program,
                path.as_deref().map(std::ffi::OsStr::new),
            )
            .is_some()
        {
            providers.push(cc);
        }
    }
    for provider in providers {
        if Some(provider) == skip {
            continue;
        }
        // The provider's endpoint as a switch to it would resolve it (an
        // `*_BASE_URL`), so its cached list is the one that switch uses.
        let flags = Flags {
            provider: Some(provider.id().to_string()),
            model: None,
            base_url: None,
        };
        let base = Settings::resolve(home, &flags, env, file, credentials)
            .ok()
            .and_then(|s| s.base.map(|(b, _)| b));
        let catalog = oscar_providers::cached_catalog(provider, base.as_deref(), &cache)
            .unwrap_or_else(|| oscar_providers::static_catalog(provider, base.as_deref()));
        let built_in = catalog.source == oscar_providers::CatalogSource::Static;
        for entry in catalog
            .entries
            .iter()
            .filter(|e| e.usable())
            .take(PER_OTHER_PROVIDER)
        {
            let mut note = vec![provider.id().to_string()];
            let detail = crate::catalogue::model_note(home, provider, base.as_deref(), entry);
            if !detail.is_empty() {
                note.push(detail);
            }
            if built_in {
                note.push("built-in list".into());
            }
            out.push((format!("{provider}:{}", entry.id), note.join(" · ")));
        }
    }
    out
}

/// A numbered list of `choices` for text chats.
pub fn numbered(choices: &[(String, String)], prefix: &str) -> String {
    let mut text = String::from("Models (pick one with ");
    text.push_str(&format!(
        "{prefix}model <n>, or name any with {prefix}model <provider:model>):\n"
    ));
    for (i, (spec, note)) in choices.iter().enumerate() {
        text.push_str(&format!("{}. {spec} — {note}\n", i + 1));
    }
    text.pop();
    text
}

/// How a custom provider stands here, never the key.
pub fn custom_status(custom: &CustomProvider, credentials: &Credentials) -> String {
    match (&custom.key_env, custom.key_cmd.is_empty()) {
        (Some(var), _) if crate::setup::env_lookup(var).is_some() => format!("key in {var}"),
        (Some(var), _) if credentials.get(var).is_some() => "key saved".into(),
        (Some(var), _) => format!("needs {var}"),
        (None, false) => "key from key_cmd".into(),
        (None, true) => "no key needed".into(),
    }
}

/// The `doctor` lines for custom providers and aliases.
pub fn report(home: &Path) -> Vec<(&'static str, String)> {
    let Ok(Some(file)) = FileConfig::load(home) else {
        return Vec::new();
    };
    let credentials = Credentials::load(home).unwrap_or_default();
    let mut lines = Vec::new();
    for custom in file.providers.values() {
        let api = custom.mode().map(|m| m.label()).unwrap_or("?");
        let mut extras = Vec::new();
        if !custom.extra_headers.is_empty() {
            extras.push(format!("{} extra header(s)", custom.extra_headers.len()));
        }
        if !custom.extra_body.is_empty() {
            extras.push(format!("{} extra body field(s)", custom.extra_body.len()));
        }
        if custom.streaming == Some(false) {
            extras.push("whole replies".into());
        }
        if let Some(t) = custom.request_timeout {
            extras.push(format!("{t}s request timeout"));
        }
        if !custom.models.is_empty() {
            extras.push(format!("{} model(s) listed", custom.models.len()));
        }
        lines.push((
            "custom",
            format!(
                "{} — {api} at {} ({}){}",
                custom.name,
                custom.base_url.as_deref().unwrap_or_default(),
                custom_status(custom, &credentials),
                if extras.is_empty() {
                    String::new()
                } else {
                    format!("; {}", extras.join(", "))
                }
            ),
        ));
    }
    for settings in file.provider_settings.values() {
        lines.push((
            "provider",
            format!(
                "{} — [provider_settings.{}]: {}",
                settings.id,
                settings.id,
                settings.describe()
            ),
        ));
    }
    if !file.model_aliases.is_empty() {
        lines.push((
            "aliases",
            file.model_aliases
                .iter()
                .map(|(k, v)| format!("{k} → {v}"))
                .collect::<Vec<_>>()
                .join(", "),
        ));
    }
    lines
}

// ---- oscar model alias ----------------------------------------------------------------

#[derive(Subcommand, Debug, Clone)]
pub enum AliasCmd {
    /// Add or change an alias: `oscar model alias add fav openrouter:anthropic/claude-sonnet-5`.
    Add {
        name: String,
        /// `provider:model` (a custom provider's name works as provider).
        target: String,
    },
    /// Remove an alias.
    Remove { name: String },
    /// The aliases in config.toml.
    List,
}

pub fn alias_command(home: &Path, file: Option<FileConfig>, cmd: AliasCmd) -> Result<()> {
    match cmd {
        AliasCmd::List => {
            let aliases = file.map(|f| f.model_aliases).unwrap_or_default();
            if aliases.is_empty() {
                println!(
                    "no aliases; add one with `oscar model alias add <name> <provider:model>`"
                );
            }
            for (name, target) in aliases {
                println!("{name:<16} {}", crate::visible_inline(&target));
            }
            Ok(())
        }
        AliasCmd::Add { name, target } => {
            let name = name.trim().to_ascii_lowercase();
            if !crate::model_config::valid_name(&name) {
                bail!("an alias name is lowercase letters, digits, - and _ (got `{name}`)");
            }
            let mut config = file.unwrap_or_default();
            if oscar_providers::ProviderId::parse(&name).is_some()
                || config.providers.contains_key(&name)
            {
                bail!("`{name}` is a provider's name; pick another alias");
            }
            let target = target.trim().to_string();
            if split_spec(&target, Some(&config)).0.is_none() {
                bail!(
                    "write the target as provider:model (known providers: {})",
                    crate::model_config::known_providers(Some(&config))
                );
            }
            config.model_aliases.insert(name.clone(), target.clone());
            let path = config.save(home).map_err(|e| anyhow!(e))?;
            println!(
                "alias {name} → {} (written to {})",
                crate::visible_inline(&target),
                path.display()
            );
            Ok(())
        }
        AliasCmd::Remove { name } => {
            let mut config = file.unwrap_or_default();
            if config.model_aliases.remove(name.trim()).is_none() {
                bail!("no alias named `{name}`");
            }
            let path = config.save(home).map_err(|e| anyhow!(e))?;
            println!("alias {name} removed (written to {})", path.display());
            Ok(())
        }
    }
}

// ---- chat gateways ---------------------------------------------------------------------

/// A model list posted in a chat (buttons, number reactions or a typed
/// number pick from it).
#[derive(Debug, Clone)]
pub struct Posted {
    pub room: String,
    /// The message the list is on (its id on the platform).
    pub message: String,
    pub choices: Vec<String>,
    /// Who asked for it: only their typed number picks from it.
    pub asker: String,
    pub at: std::time::Instant,
}

/// What `/model` and `/fast` keep per chat in a gateway: the lists posted
/// (by token), and the reasoning effort and priority processing chosen for
/// a room (for this process; `--global` writes config.toml).
#[derive(Debug, Default)]
pub struct ChatModels {
    posted: std::sync::Mutex<std::collections::HashMap<String, Posted>>,
    reasoning: std::sync::Mutex<std::collections::HashMap<String, ReasoningEffort>>,
    fast: std::sync::Mutex<std::collections::HashMap<String, bool>>,
}

/// Number pills for a model list where choices are reactions (Matrix).
pub const KEYCAPS: [&str; 9] = ["1️⃣", "2️⃣", "3️⃣", "4️⃣", "5️⃣", "6️⃣", "7️⃣", "8️⃣", "9️⃣"];

/// The number a keycap reaction stands for (1–9).
pub fn keycap(key: &str) -> Option<usize> {
    let bare: String = key
        .chars()
        .filter(|c| !matches!(c, '\u{fe0f}' | '\u{fe0e}' | '\u{20e3}'))
        .collect();
    let n: usize = bare.trim().parse().ok()?;
    (1..=KEYCAPS.len()).contains(&n).then_some(n)
}

/// How long a posted list answers presses.
const POSTED_FOR: std::time::Duration = std::time::Duration::from_secs(30 * 60);

impl ChatModels {
    pub fn post(&self, token: &str, posted: Posted) {
        if let Ok(mut map) = self.posted.lock() {
            map.retain(|_, p| p.at.elapsed() < POSTED_FOR);
            map.insert(token.to_string(), posted);
        }
    }

    /// The choice `option` (1-based) of the list `token` on `message` in
    /// `room`, while it answers.
    pub fn pick(&self, token: &str, room: &str, message: &str, option: &str) -> Option<String> {
        let map = self.posted.lock().ok()?;
        let posted = map.get(token)?;
        if posted.message != message || posted.room != room || posted.at.elapsed() >= POSTED_FOR {
            return None;
        }
        let n: usize = option.parse().ok()?;
        posted.choices.get(n.checked_sub(1)?).cloned()
    }

    /// The choice `n` of the newest list on `message` in `room` (a number
    /// reaction).
    pub fn pick_on(&self, room: &str, message: &str, n: usize) -> Option<String> {
        let map = self.posted.lock().ok()?;
        map.values()
            .filter(|p| p.room == room && p.message == message && p.at.elapsed() < POSTED_FOR)
            .max_by_key(|p| p.at)
            .and_then(|p| p.choices.get(n.checked_sub(1)?).cloned())
    }

    /// The newest list in `room`, for `/model <n>`.
    pub fn last_in(&self, room: &str) -> Vec<String> {
        self.posted
            .lock()
            .ok()
            .and_then(|map| {
                map.values()
                    .filter(|p| p.room == room && p.at.elapsed() < POSTED_FOR)
                    .max_by_key(|p| p.at)
                    .map(|p| p.choices.clone())
            })
            .unwrap_or_default()
    }

    /// A number typed right after a list was posted in `room` (within ten
    /// minutes): its choice, and the list stops answering numbers.
    pub fn take_typed(&self, room: &str, sender: &str, n: usize) -> Option<String> {
        let mut map = self.posted.lock().ok()?;
        let token = map
            .iter()
            .filter(|(_, p)| {
                p.room == room
                    && p.asker == sender
                    && p.at.elapsed() < std::time::Duration::from_secs(600)
            })
            .max_by_key(|(_, p)| p.at)
            .map(|(t, _)| t.clone())?;
        let choice = map.get(&token)?.choices.get(n.checked_sub(1)?).cloned()?;
        map.remove(&token);
        Some(choice)
    }

    pub fn set_reasoning(&self, room: &str, effort: ReasoningEffort) {
        if let Ok(mut map) = self.reasoning.lock() {
            map.insert(room.to_string(), effort);
        }
    }

    pub fn reasoning(&self, room: &str) -> Option<ReasoningEffort> {
        self.reasoning.lock().ok()?.get(room).copied()
    }

    pub fn set_fast(&self, room: &str, on: bool) {
        if let Ok(mut map) = self.fast.lock() {
            map.insert(room.to_string(), on);
        }
    }

    pub fn fast(&self, room: &str) -> Option<bool> {
        self.fast.lock().ok()?.get(room).copied()
    }
}

/// The settings a chat's own model runs on (`model` command, `[rooms.*]
/// model`): a model of the main provider, `provider:model`, a custom
/// provider's `<name>:<model>` or an alias.
pub fn room_settings(cfg: &Cfg, spec: &str) -> Result<Settings, String> {
    crate::side_models::settings_for(cfg, spec, "model command")
}

/// The welcome line's note when the provider was auto-detected: which one
/// and why, and how to choose another.
pub fn auto_note(settings: &Settings) -> Option<String> {
    match &settings.provider {
        Some((_, Source::Derived(why))) if why.starts_with("auto-detected") => Some(format!(
            "provider {} ({why}); set `provider` in config.toml or run `oscar model` to choose",
            settings.provider_label().unwrap_or_default()
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_arguments_parse() {
        assert!(parse_args("").unwrap().is_bare());
        let a = parse_args("openrouter:x/y --global --reasoning high").unwrap();
        assert_eq!(a.target.as_deref(), Some("openrouter:x/y"));
        assert!(a.global);
        assert_eq!(a.reasoning, Some(ReasoningEffort::High));
        let a = parse_args("gpt-6 --provider=openai-codex -g").unwrap();
        assert_eq!(a.provider.as_deref(), Some("openai-codex"));
        assert!(a.global);
        let a = parse_args("reset").unwrap();
        assert!(a.reset && a.target.is_none());
        let a = parse_args("--reasoning max").unwrap();
        assert!(a.is_bare() && a.reasoning == Some(ReasoningEffort::Max));
        assert!(parse_args("a b").is_err());
        assert!(parse_args("glm-5.3 please").is_err());
        assert!(
            parse_args("--reasoning loud")
                .unwrap_err()
                .contains("minimal")
        );
        assert!(parse_args("--colour red").is_err());
        assert!(parse_args("--provider").is_err());
    }

    #[test]
    fn posted_lists_answer_their_own_presses_and_their_askers_numbers() {
        let models = ChatModels::default();
        models.post(
            "mtok",
            Posted {
                room: "!r".into(),
                message: "$list".into(),
                choices: vec!["a:x".into(), "b:y".into()],
                asker: "@me".into(),
                at: std::time::Instant::now(),
            },
        );
        assert_eq!(
            models.pick("mtok", "!r", "$list", "2").as_deref(),
            Some("b:y")
        );
        assert_eq!(
            models.pick("mtok", "!r", "$other", "2"),
            None,
            "another message"
        );
        assert_eq!(
            models.pick("other", "!r", "$list", "1"),
            None,
            "another token"
        );
        assert_eq!(models.pick("mtok", "!r", "$list", "9"), None);
        assert_eq!(models.pick_on("!r", "$list", 1).as_deref(), Some("a:x"));
        assert_eq!(models.last_in("!r"), ["a:x", "b:y"]);
        assert_eq!(models.take_typed("!r", "@someone-else", 1), None);
        assert_eq!(models.take_typed("!r", "@me", 2).as_deref(), Some("b:y"));
        assert_eq!(
            models.take_typed("!r", "@me", 1),
            None,
            "a list answers one number"
        );
        assert_eq!(keycap("3️⃣"), Some(3));
        assert_eq!(keycap("9\u{20e3}"), Some(9));
        assert_eq!(keycap("✅"), None);
        models.set_fast("!r", true);
        models.set_reasoning("!r", ReasoningEffort::Max);
        assert_eq!(models.fast("!r"), Some(true));
        assert_eq!(models.reasoning("!r"), Some(ReasoningEffort::Max));
        assert_eq!(models.fast("!elsewhere"), None);
    }

    #[test]
    fn numbered_lists_say_how_to_pick() {
        let text = numbered(
            &[
                ("anthropic:claude-sonnet-5".into(), "current".into()),
                ("fav".into(), "alias for openrouter:x".into()),
            ],
            "!",
        );
        assert!(text.contains("1. anthropic:claude-sonnet-5 — current"));
        assert!(text.contains("2. fav — alias"));
        assert!(text.contains("!model <n>"));
    }

    // ---- across providers -------------------------------------------------------------

    fn temp_home(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oscar-model-switch-{tag}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: std::collections::BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    /// A chat on the Codex sign-in (no sign-in needed to describe it).
    fn codex(home: &Path, env: &dyn Fn(&str) -> Option<String>) -> Settings {
        let flags = Flags {
            provider: Some("openai-codex".into()),
            model: Some("gpt-5.5".into()),
            base_url: None,
        };
        Settings::resolve(home, &flags, env, None, &Credentials::default()).unwrap()
    }

    /// Answers every request with `body` and counts them.
    fn serve(body: String) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = hits.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut buf = [0u8; 8192];
                let _ = stream.read(&mut buf);
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        (url, hits)
    }

    #[test]
    fn a_codex_chat_lists_opencode_go_models_by_provider() {
        let home = temp_home("list");
        let env = env_of(&[("OPENCODE_GO_API_KEY", "sk-go-secret")]);
        let current = codex(&home, &env);
        let listed = other_provider_choices(&home, &env, None, &Credentials::default(), &current);
        // No cache yet: the built-in list, labelled as such.
        let go: Vec<_> = listed
            .iter()
            .filter(|(spec, _)| spec.starts_with("opencode-go:"))
            .collect();
        assert!(!go.is_empty(), "OpenCode Go has a key: {listed:?}");
        assert!(go.iter().any(|(spec, _)| spec == "opencode-go:glm-5.3"));
        assert!(
            go.iter()
                .all(|(_, note)| note.starts_with("opencode-go") && note.contains("built-in list")),
            "{go:?}"
        );
        // The chat's own provider is listed by `choices` (live), not here,
        // and a provider without a credential is not listed.
        assert!(!listed.iter().any(|(s, _)| s.starts_with("openai-codex:")));
        assert!(!listed.iter().any(|(s, _)| s.starts_with("openrouter:")));
        // Nothing of the key leaks into the list.
        assert!(
            !listed
                .iter()
                .any(|(s, n)| s.contains("secret") || n.contains("secret"))
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn providers_without_a_credential_add_nothing() {
        let home = temp_home("none");
        let env = env_of(&[]);
        let current = codex(&home, &env);
        assert!(
            other_provider_choices(&home, &env, None, &Credentials::default(), &current).is_empty()
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[tokio::test]
    async fn another_providers_cached_list_is_used_without_a_request() {
        let home = temp_home("cache");
        let body = serde_json::json!({"data": [
            {"id": "go-cached-one"}, {"id": "go-cached-two"}
        ]})
        .to_string();
        let (url, hits) = serve(body);
        let env = env_of(&[
            ("OPENCODE_GO_API_KEY", "sk-go-secret"),
            ("OPENCODE_GO_BASE_URL", url.as_str()),
        ]);
        // What `oscar model list --provider opencode-go` leaves behind.
        let go = Settings::resolve(
            &home,
            &Flags {
                provider: Some("opencode-go".into()),
                ..Default::default()
            },
            &env,
            None,
            &Credentials::default(),
        )
        .unwrap();
        let base = go.base.as_ref().map(|(b, _)| b.clone());
        let fetched = oscar_providers::catalog(
            oscar_providers::ProviderId::OpenCodeGo,
            base.as_deref(),
            go.key(),
            Some(&home.join("cache")),
            true,
        )
        .await;
        assert_eq!(fetched.source, oscar_providers::CatalogSource::Live);
        let before = hits.load(std::sync::atomic::Ordering::SeqCst);

        let current = codex(&home, &env);
        let listed = other_provider_choices(&home, &env, None, &Credentials::default(), &current);
        let specs: Vec<&str> = listed.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(
            specs,
            ["opencode-go:go-cached-one", "opencode-go:go-cached-two"]
        );
        assert!(listed.iter().all(|(_, n)| !n.contains("built-in")));
        assert_eq!(
            hits.load(std::sync::atomic::Ordering::SeqCst),
            before,
            "the picker never asks a provider"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn picking_an_opencode_go_entry_from_codex_switches_provider_and_model() {
        let home = temp_home("switch");
        let env = env_of(&[("OPENCODE_GO_API_KEY", "sk-go-secret")]);
        let current = codex(&home, &env);
        let creds = Credentials::default();
        let listed: Vec<String> = std::iter::once(current.spec_label().unwrap())
            .chain(
                other_provider_choices(&home, &env, None, &creds, &current)
                    .into_iter()
                    .map(|(s, _)| s),
            )
            .collect();
        let n = listed
            .iter()
            .position(|s| s == "opencode-go:glm-5.3")
            .unwrap()
            + 1;

        // As the picker (its id) and as the line chat's `/model <n>`.
        for typed in ["opencode-go:glm-5.3".to_string(), n.to_string()] {
            let args = parse_args(&typed).unwrap();
            let plan = plan_switch(None, &current, &args, &listed).unwrap();
            assert!(!plan.same_provider, "{typed}");
            let switch =
                finish_switch(&home, &env, None, &creds, &current, &args, Some(plan)).unwrap();
            assert_eq!(
                switch.settings.provider_id(),
                Some(oscar_providers::ProviderId::OpenCodeGo)
            );
            assert_eq!(switch.settings.model_id(), Some("glm-5.3"));
            assert_eq!(switch.label, "opencode-go:glm-5.3");
            // Codex's endpoint is not carried over.
            assert_ne!(switch.settings.base, current.base);
            assert!(!switch.global, "for this conversation only");
            let note = switched_note(&switch, None, "for this chat");
            assert!(note.contains("--global saves it"), "{note}");
        }

        // `--global` still asks to save it, and `--provider` still works.
        let args = parse_args("glm-5.3 --provider opencode-go --global").unwrap();
        let plan = plan_switch(None, &current, &args, &listed).unwrap();
        let switch = finish_switch(&home, &env, None, &creds, &current, &args, Some(plan)).unwrap();
        assert!(switch.global);
        assert_eq!(switch.label, "opencode-go:glm-5.3");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn same_provider_choices_aliases_and_reset_still_resolve() {
        let home = temp_home("same");
        let env = env_of(&[("OPENCODE_GO_API_KEY", "sk-go-secret")]);
        let creds = Credentials::default();
        let current = codex(&home, &env);

        // A bare model stays on the chat's provider and endpoint.
        let args = parse_args("gpt-5.6-sol").unwrap();
        let plan = plan_switch(None, &current, &args, &[]).unwrap();
        assert!(plan.same_provider);
        assert_eq!(plan.flags.provider.as_deref(), Some("openai-codex"));

        // An alias to another provider switches to it.
        let file =
            FileConfig::parse("[model_aliases]\nfast = \"opencode-go:glm-5.3-flash\"\n").unwrap();
        let args = parse_args("fast").unwrap();
        let plan = plan_switch(Some(&file), &current, &args, &[]).unwrap();
        assert_eq!(plan.flags.provider.as_deref(), Some("opencode-go"));
        assert_eq!(plan.flags.model.as_deref(), Some("glm-5.3-flash"));

        // `reset`: back to config.toml's provider and model.
        let file = FileConfig::parse("provider = \"opencode-go\"\nmodel = \"kimi-k3\"\n").unwrap();
        let args = parse_args("reset").unwrap();
        let switch =
            finish_switch(&home, &env, Some(&file), &creds, &current, &args, None).unwrap();
        assert!(switch.reset);
        assert_eq!(switch.label, "opencode-go:kimi-k3");
        let _ = std::fs::remove_dir_all(&home);
    }
}

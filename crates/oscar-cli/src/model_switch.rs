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
    let settings = if args.reset {
        // The configured model, as config.toml and the environment say.
        Settings::resolve(home, &Flags::default(), &env, file.as_ref(), &credentials)?
    } else {
        let mut target = args.target.clone().unwrap_or_default();
        if let Ok(n) = target.parse::<usize>()
            && n >= 1
            && n <= listed.len()
            && !target.is_empty()
        {
            target = listed[n - 1].clone();
        }
        let (named, model) = split_spec(&target, file.as_ref());
        let provider = match (&args.provider, named) {
            (Some(p), _) => {
                let choice =
                    crate::model_config::parse_provider(p, file.as_ref()).ok_or_else(|| {
                        format!(
                            "unknown provider `{p}` (known: {})",
                            crate::model_config::known_providers(file.as_ref())
                        )
                    })?;
                Some(choice.label())
            }
            (None, Some(choice)) => Some(choice.label()),
            (None, None) => current.provider_label(),
        };
        let model = if model.is_empty() {
            // `--provider P` alone: that provider's configured or suggested model.
            None
        } else {
            Some(model)
        };
        // A mixture's presets are not models of a provider's list.
        let same_provider = provider == current.provider_label() && current.moa.is_none();
        if same_provider
            && let Some(id) = &model
            && current.custom.is_none()
        {
            let known = crate::known_models_for(cfg, current).await;
            crate::check_model_switch(&[id.as_str()], &known)?;
        }
        let flags = Flags {
            provider,
            model,
            base_url: None,
        };
        let mut next = Settings::resolve(home, &flags, &env, file.as_ref(), &credentials)?;
        // The same provider: the same endpoint as now (a --base-url).
        if same_provider && current.custom.is_none() {
            next.base = current.base.clone();
        }
        next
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
    out.truncate(limit.max(1));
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
}

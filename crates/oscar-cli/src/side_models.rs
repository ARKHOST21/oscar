//! Models for side tasks, on any provider.
//!
//! `aux_model` is the default for every side task; `compression_model`,
//! `title_model`, `approval_model`, `review_model` and `vision_model` pick
//! one for a single task. Each takes a model of the main provider, a
//! `provider:model` (a custom provider's `<name>:<model>` too) or an alias;
//! a model on another provider gets its key, sign-in, base URL, key pool
//! and fallback chain the way the main model does.

use crate::config::{Settings, Source};
use crate::{Cfg, connectors};
use oscar_core::Provider;
use std::sync::Arc;

/// A side task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    Compression,
    Title,
    Approval,
    Review,
    Vision,
}

impl Task {
    pub const ALL: [Task; 5] = [
        Task::Compression,
        Task::Title,
        Task::Approval,
        Task::Review,
        Task::Vision,
    ];

    /// The config.toml key.
    pub fn key(self) -> &'static str {
        match self {
            Self::Compression => "compression_model",
            Self::Title => "title_model",
            Self::Approval => "approval_model",
            Self::Review => "review_model",
            Self::Vision => "vision_model",
        }
    }

    fn var(self) -> &'static str {
        match self {
            Self::Compression => "OSCAR_COMPRESSION_MODEL",
            Self::Title => "OSCAR_TITLE_MODEL",
            Self::Approval => "OSCAR_APPROVAL_MODEL",
            Self::Review => "OSCAR_REVIEW_MODEL",
            Self::Vision => "OSCAR_VISION_MODEL",
        }
    }

    /// Whether `aux_model` stands in when the task has no model of its own.
    /// Vision does not: its model must see images, which the default side
    /// model need not.
    fn takes_aux(self) -> bool {
        self != Self::Vision
    }
}

/// The model configured for `task` and the key it came from: the task's
/// own, else `aux_model`.
pub fn configured(cfg: &Cfg, task: Task) -> Option<(String, &'static str)> {
    let lookup = connectors::Lookup::load(&cfg.home);
    let own = lookup
        .get(task.var())
        .filter(|m| !m.trim().is_empty())
        .map(|m| (m, task.key()));
    own.or_else(|| {
        task.takes_aux()
            .then(|| lookup.get("OSCAR_AUX_MODEL"))
            .flatten()
            .filter(|m| !m.trim().is_empty())
            .map(|m| (m, "aux_model"))
    })
}

/// The provider's built-in model for side tasks (its cheaper model) for
/// `settings`, unless the provider's model list, as last fetched, no
/// longer has it: providers retire models, and a request for one only
/// fails. `None`: none, and the conversation's model does the task.
pub fn builtin(cfg: &Cfg, settings: &Settings) -> Option<String> {
    let provider = settings.provider_id()?;
    let model = provider.spec().aux_model;
    if model.is_empty() {
        return None;
    }
    let base = settings.base.as_ref().map(|(b, _)| b.as_str());
    let retired = oscar_providers::retired(provider, base, model, &cfg.home.join("cache"));
    (!retired).then(|| model.to_string())
}

/// Settings for the side model `spec`: a bare id on the main provider (its
/// key and base URL), or `provider:model` / an alias resolved like the
/// primary. The main provider is the configured one
/// ([`Cfg::main_settings`]), also while the conversation runs on a model
/// of another.
pub fn settings_for(cfg: &Cfg, spec: &str, key: &'static str) -> Result<Settings, String> {
    let file = crate::config::FileConfig::load(&cfg.home)?;
    let main = cfg.main_settings();
    match crate::model_config::split_spec(spec, file.as_ref()) {
        (Some(provider), _) if Some(provider.label()) != main.provider_label() => {
            Settings::for_spec(&cfg.home, spec)
        }
        (_, model) => {
            let mut settings = main.clone();
            let provider = settings.provider_id().ok_or("no provider configured")?;
            settings.model = Some((
                oscar_providers::normalize_model(provider, &model),
                Source::Flag(key),
            ));
            Ok(settings)
        }
    }
}

/// A built side model: the provider, the model sent, and `provider:model`.
pub type Built = (Arc<dyn Provider>, String, String);

/// A ready provider and model for `task`, when one is configured and can
/// be built: `(provider, model sent, provider:model for notes)`. Side
/// models do not fall back to the main chain unless `fallbacks`.
pub fn build(cfg: &Cfg, task: Task, fallbacks: bool) -> Option<Result<Built, String>> {
    let (spec, key) = configured(cfg, task)?;
    Some(settings_for(cfg, &spec, key).and_then(|settings| {
        let settings = if fallbacks {
            settings
        } else {
            settings.without_fallback()
        };
        let label = settings.provider_label().unwrap_or_default();
        let (provider, model) = settings.build()?;
        Ok((
            Arc::from(provider),
            model.clone(),
            format!("{label}:{model}"),
        ))
    }))
}

/// The `doctor` lines: which model each side task uses.
pub fn report(cfg: &Cfg) -> Vec<(&'static str, String)> {
    let mut parts = Vec::new();
    for task in Task::ALL {
        if let Some((spec, from)) = configured(cfg, task) {
            let state = match settings_for(cfg, &spec, task.key())
                .and_then(|s| s.target().and_then(|t| s.credential(t.provider).map(|_| s)))
            {
                Ok(s) => s.spec_label().unwrap_or(spec.clone()),
                Err(why) => format!("{spec} — unusable: {why}"),
            };
            let from = if from == task.key() {
                String::new()
            } else {
                format!(" (from {from})")
            };
            parts.push(format!("{} {state}{from}", task.key()));
        }
    }
    if parts.is_empty() {
        return Vec::new();
    }
    vec![("side", parts.join("; "))]
}

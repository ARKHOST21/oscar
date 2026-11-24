//! Mixture of agents (`moa:<preset>`): how presets are configured and
//! resolved. The provider that does the work is
//! `oscar_providers::moa::Moa`.
//!
//! ```toml
//! [moa.deep]
//! aggregator = "anthropic:claude-opus-4-6"
//! references = ["openrouter:openai/gpt-5.1", "deepseek:deepseek-chat"]
//! reference_max_tokens = 2048   # optional: each analysis's cap
//! reference_timeout = 180       # optional: seconds a reference may take
//! ```
//!
//! `-m moa:deep`, `/model moa:deep` or `provider = "moa"` with
//! `model = "deep"` run on it. Each entry is a model choice like any other
//! (`provider:model`, a custom provider's `<name>:<model>`, an alias); its
//! key, sign-in and base URL are found the same way. Once per user turn the
//! references write an analysis of the conversation (no tools); the
//! aggregator answers with their analyses beside the user's message, and is
//! the only one that calls tools. The aggregator's model sets the window,
//! the output cap and the fallback chain. Every model's tokens and cost are
//! recorded under its own name.

use crate::config::{Credentials, FileConfig, Flags, Settings, Source, parse_string, quote};
use crate::model_config::{ProviderChoice, split_spec, valid_name};
use std::path::Path;
use std::sync::Arc;

/// Keys a `[moa.<preset>]` table may hold.
pub const PRESET_KEYS: [&str; 4] = [
    "aggregator",
    "references",
    "reference_max_tokens",
    "reference_timeout",
];

/// The most references one preset may have.
pub const MAX_REFERENCES: usize = 8;

/// One `[moa.<preset>]` table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Preset {
    pub name: String,
    /// `provider:model` (or an alias) that writes the reply.
    pub aggregator: Option<String>,
    /// The models that advise, in order.
    pub references: Vec<String>,
    pub reference_max_tokens: Option<u64>,
    pub reference_timeout: Option<u64>,
}

impl Preset {
    pub fn set(&mut self, key: &str, rest: &str) -> Result<(), String> {
        let name = self.name.clone();
        let number = |rest: &str| -> Result<u64, String> {
            rest.trim()
                .parse::<u64>()
                .ok()
                .filter(|n| *n > 0)
                .ok_or_else(|| format!("[moa.{name}] {key} must be a positive number"))
        };
        match key {
            "aggregator" => self.aggregator = Some(parse_string(rest)?.trim().to_string()),
            "references" => {
                self.references = crate::config::parse_string_array(rest)?
                    .into_iter()
                    .map(|r| r.trim().to_string())
                    .filter(|r| !r.is_empty())
                    .collect()
            }
            "reference_max_tokens" => self.reference_max_tokens = Some(number(rest)?),
            "reference_timeout" => self.reference_timeout = Some(number(rest)?),
            other => {
                return Err(format!(
                    "unknown key `{other}` in [moa.{name}] (known: {})",
                    PRESET_KEYS.join(", ")
                ));
            }
        }
        Ok(())
    }

    /// Checked as the table ends.
    pub fn check(&self) -> Result<(), String> {
        let name = &self.name;
        let Some(aggregator) = self.aggregator.as_deref().filter(|a| !a.is_empty()) else {
            return Err(format!(
                "[moa.{name}] needs aggregator = \"provider:model\" (the model that answers)"
            ));
        };
        if self.references.is_empty() {
            return Err(format!(
                "[moa.{name}] needs references = [\"provider:model\", …] (the models that advise)"
            ));
        }
        if self.references.len() > MAX_REFERENCES {
            return Err(format!(
                "[moa.{name}] has {} references; at most {MAX_REFERENCES}",
                self.references.len()
            ));
        }
        for entry in std::iter::once(aggregator).chain(self.references.iter().map(String::as_str)) {
            if entry.trim().to_ascii_lowercase().starts_with("moa:") {
                return Err(format!(
                    "[moa.{name}]: `{entry}` is a mixture itself; name provider:model entries"
                ));
            }
        }
        Ok(())
    }

    pub fn render(&self) -> String {
        let mut out = format!("\n[moa.{}]\n", self.name);
        if let Some(a) = &self.aggregator {
            out.push_str(&format!("aggregator = {}\n", quote(a)));
        }
        if !self.references.is_empty() {
            out.push_str(&format!(
                "references = [{}]\n",
                self.references
                    .iter()
                    .map(|r| quote(r))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if let Some(n) = self.reference_max_tokens {
            out.push_str(&format!("reference_max_tokens = {n}\n"));
        }
        if let Some(n) = self.reference_timeout {
            out.push_str(&format!("reference_timeout = {n}\n"));
        }
        out
    }

    /// One line for pickers and `oscar model`.
    pub fn describe(&self) -> String {
        format!(
            "mixture of agents: {} answers, {} advise{}",
            self.aggregator.as_deref().unwrap_or("?"),
            self.references.len(),
            if self.references.len() == 1 { "s" } else { "" }
        )
    }
}

/// `[moa.<preset>]`: the preset's name.
pub fn moa_table(header: &str) -> Option<String> {
    let inner = header.strip_prefix('[')?.strip_suffix(']')?.trim();
    if inner.starts_with('[') {
        return None;
    }
    let name = inner.strip_prefix("moa.")?.trim().trim_matches('"');
    valid_name(name).then(|| name.to_string())
}

/// What a `moa:<preset>` choice resolved to, beside the aggregator's own
/// settings (which the settings it hangs on are).
#[derive(Debug, Clone)]
pub struct Plan {
    pub preset: String,
    /// Each reference as written, and its settings or why it is unusable.
    pub references: Vec<(String, Result<Settings, String>)>,
    pub max_tokens: Option<u64>,
    pub timeout: Option<u64>,
}

/// The settings for `moa:<preset>`: the aggregator's, resolved like any
/// model choice, with the references in [`Settings::moa`]. `model` is the
/// preset's name (`-m moa:deep`, OSCAR_MODEL, or `model` in config.toml).
pub fn resolve(
    home: &Path,
    model: Option<String>,
    env: &dyn Fn(&str) -> Option<String>,
    file: Option<&FileConfig>,
    credentials: &Credentials,
) -> Result<Settings, String> {
    let presets: Vec<String> = file
        .map(|f| f.moa.keys().cloned().collect())
        .unwrap_or_default();
    let listed = if presets.is_empty() {
        "none is configured; add a [moa.<name>] table to config.toml".to_string()
    } else {
        format!("presets: {}", presets.join(", "))
    };
    let name = model
        .map(|m| m.trim().to_ascii_lowercase())
        .filter(|m| !m.is_empty())
        .ok_or_else(|| format!("moa needs a preset: moa:<preset> ({listed})"))?;
    let preset = file
        .and_then(|f| f.moa.get(&name))
        .ok_or_else(|| format!("no mixture-of-agents preset `{name}` ({listed})"))?;
    preset.check()?;
    let one = |entry: &str| -> Result<Settings, String> {
        let (provider, model) = match split_spec(entry, file) {
            (Some(ProviderChoice::Moa), _) => {
                return Err(format!("`{entry}` is a mixture itself"));
            }
            (Some(provider), model) => (provider.label(), model),
            (None, _) => {
                return Err(format!(
                    "write provider:model (got `{entry}`; known providers: {})",
                    crate::model_config::known_providers(file)
                ));
            }
        };
        let flags = Flags {
            provider: Some(provider),
            model: Some(model),
            base_url: None,
        };
        Settings::resolve_one(home, &flags, env, file, credentials)
    };
    let aggregator = preset.aggregator.as_deref().unwrap_or_default();
    let mut settings =
        one(aggregator).map_err(|e| format!("[moa.{name}] aggregator {aggregator}: {e}"))?;
    settings.moa = Some(Plan {
        preset: name.clone(),
        references: preset
            .references
            .iter()
            .map(|r| (r.clone(), one(r)))
            .collect(),
        max_tokens: preset.reference_max_tokens,
        timeout: preset.reference_timeout,
    });
    if let Some((_, source)) = settings.model.as_mut() {
        *source = Source::Derived(format!("aggregator of [moa.{name}]"));
    }
    Ok(settings)
}

/// `aggregator` (already built, with its retries and fallbacks) wrapped with
/// the references of `plan` that can be built. None buildable is an error.
pub fn wrap(
    plan: &Plan,
    aggregator: Box<dyn oscar_core::Provider>,
) -> Result<Box<dyn oscar_core::Provider>, String> {
    let mut references = Vec::new();
    let mut problems = Vec::new();
    for (entry, resolved) in &plan.references {
        let built = resolved.clone().and_then(|settings| {
            let target = settings.target()?;
            let provider = settings.build_target(&target)?;
            Ok(oscar_providers::moa::Reference {
                label: entry.clone(),
                model: target.model.clone(),
                provider,
            })
        });
        match built {
            Ok(reference) => references.push(reference),
            Err(why) => {
                tracing::warn!("moa:{} reference {entry} left out: {why}", plan.preset);
                problems.push(format!("{entry}: {why}"));
            }
        }
    }
    if references.is_empty() {
        return Err(format!(
            "no reference model of moa:{} can be used ({})",
            plan.preset,
            problems.join("; ")
        ));
    }
    let mut moa = oscar_providers::moa::Moa::new(
        format!("moa:{}", plan.preset),
        Arc::from(aggregator),
        references,
    );
    if let Some(n) = plan.max_tokens {
        moa = moa.with_max_tokens(u32::try_from(n).unwrap_or(u32::MAX));
    }
    if let Some(secs) = plan.timeout {
        moa = moa.with_timeout(std::time::Duration::from_secs(secs.min(3_600)));
    }
    Ok(Box::new(moa))
}

/// The `doctor` lines for a `moa:` choice: each reference and whether it
/// can be used.
pub fn report(plan: &Plan) -> Vec<(&'static str, String)> {
    let mut lines = vec![("moa", format!("preset {}", plan.preset))];
    for (entry, resolved) in &plan.references {
        lines.push((
            "  reference",
            match resolved.clone().and_then(|s| s.build().map(|_| ())) {
                Ok(()) => format!("{entry}: ok"),
                Err(why) => format!("{entry}: unusable — {why}"),
            },
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(text: &str) -> FileConfig {
        FileConfig::parse(text).unwrap()
    }

    const PRESETS: &str = "provider = \"openrouter\"\nmodel = \"x/y\"\n\n[moa.deep]\naggregator = \"anthropic:claude-opus-4-6\"\nreferences = [\"openrouter:openai/gpt-5.1\", \"deepseek:deepseek-chat\"]\nreference_max_tokens = 1024\n";

    #[test]
    fn presets_parse_render_and_are_checked() {
        let f = file(PRESETS);
        let deep = &f.moa["deep"];
        assert_eq!(
            deep.aggregator.as_deref(),
            Some("anthropic:claude-opus-4-6")
        );
        assert_eq!(deep.references.len(), 2);
        assert_eq!(deep.reference_max_tokens, Some(1024));
        let again = file(&f.render());
        assert_eq!(again.moa, f.moa);
        for (text, want) in [
            ("[moa.x]\nreferences = [\"a:b\"]\n", "needs aggregator"),
            ("[moa.x]\naggregator = \"a:b\"\n", "needs references"),
            (
                "[moa.x]\naggregator = \"moa:y\"\nreferences = [\"a:b\"]\n",
                "a mixture itself",
            ),
            ("[moa.x]\naggregator = \"a:b\"\nweight = 2\n", "unknown key"),
            (
                "[moa.x]\naggregator = \"a:b\"\nreferences = [\"a:b\"]\nreference_timeout = 0\n",
                "positive number",
            ),
        ] {
            let err = FileConfig::parse(text).unwrap_err();
            assert!(err.contains(want), "{text}: {err}");
        }
        assert_eq!(moa_table("[moa.deep]").as_deref(), Some("deep"));
        assert_eq!(moa_table("[moa.Deep]"), None);
        assert!(crate::config::known_table("[moa.deep]"));
    }

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn a_preset_resolves_to_its_aggregator_with_references() {
        let home = oscar_testkit::TempDir::new("moa-resolve");
        let f = file(PRESETS);
        let env = env_of(&[
            ("ANTHROPIC_API_KEY", "sk-ant-test-aaaaaaaaaaaaaaaaaaaa"),
            ("OPENROUTER_API_KEY", "sk-or-test-bbbbbbbbbbbbbbbbbbbb"),
        ]);
        // What `-m moa:deep` becomes.
        let flags = Flags {
            provider: Some("moa".into()),
            model: Some("deep".into()),
            base_url: None,
        };
        let settings =
            Settings::resolve(&home, &flags, &env, Some(&f), &Credentials::default()).unwrap();
        assert_eq!(settings.provider_label().as_deref(), Some("moa"));
        assert_eq!(settings.spec_label().as_deref(), Some("moa:deep"));
        assert_eq!(settings.model_id(), Some("claude-opus-4-6"));
        assert_eq!(settings.provider_id().map(|p| p.id()), Some("anthropic"));
        let plan = settings.moa.as_ref().unwrap();
        assert_eq!(plan.references.len(), 2);
        assert!(plan.references[0].1.is_ok());
        // No DeepSeek key: that reference is unusable, the other one works.
        let why = plan.references[1]
            .1
            .as_ref()
            .unwrap()
            .build()
            .err()
            .unwrap();
        assert!(why.contains("DEEPSEEK_API_KEY"), "{why}");
        let lines = report(plan);
        assert!(lines[1].1.ends_with(": ok"), "{lines:?}");
        assert!(lines[2].1.contains("unusable"), "{lines:?}");
        let (provider, model) = settings.build().unwrap();
        assert_eq!(provider.name(), "moa:deep");
        assert_eq!(model, "claude-opus-4-6");

        // An unknown preset says which exist.
        let flags = Flags {
            model: Some("fast".into()),
            ..flags
        };
        let err =
            Settings::resolve(&home, &flags, &env, Some(&f), &Credentials::default()).unwrap_err();
        assert!(err.contains("no mixture-of-agents preset `fast`") && err.contains("deep"));
        // No usable reference at all: building fails and says why.
        let env = env_of(&[("ANTHROPIC_API_KEY", "sk-ant-test-aaaaaaaaaaaaaaaaaaaa")]);
        let flags = Flags {
            model: Some("deep".into()),
            ..flags
        };
        let settings =
            Settings::resolve(&home, &flags, &env, Some(&f), &Credentials::default()).unwrap();
        let err = settings.build().err().unwrap();
        assert!(err.contains("no reference model of moa:deep"), "{err}");
    }
}

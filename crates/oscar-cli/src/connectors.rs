//! Optional components ("connectors"): web search, the browser, an external
//! memory provider and MCP servers.
//!
//! None of them is required. Each one is resolved from the environment,
//! `credentials.env` (keys) and `config.toml` (non-secret choices), in that
//! order; a component that is not configured or not usable is simply not
//! registered, and `oscar doctor` says why and how to turn it on.

use crate::config::{Credentials, FileConfig, Flags, Settings};
use oscar_tools::byterover::{ByteRover, ByteRoverConfig};
use oscar_tools::cognee::{Cognee, CogneeConfig};
use oscar_tools::hindsight::{Hindsight, HindsightConfig};
use oscar_tools::honcho::{HonchoConfig, HonchoProvider};
use oscar_tools::local_memory::{LocalConfig, LocalMemory};
use oscar_tools::mem0::{Mem0, Mem0Config};
use oscar_tools::memori::{Memori, MemoriConfig};
use oscar_tools::memory_kit::ExternalMemory;
use oscar_tools::mnemosyne::{Mnemosyne, MnemosyneConfig};
use oscar_tools::openviking::{OpenViking, OpenVikingConfig};
use oscar_tools::retaindb::{RetainDb, RetainDbConfig};
use oscar_tools::search::{Plan, SearchConfig};
use oscar_tools::supermemory::{Supermemory, SupermemoryConfig};
use std::path::Path;
use std::sync::Arc;

/// Name lookup: environment, then `credentials.env`, then `config.toml`.
pub struct Lookup {
    home: std::path::PathBuf,
    file: Option<FileConfig>,
    credentials: Credentials,
    /// The other `*.env` files in Oscar's home (e.g. `matrix.env`), after
    /// `credentials.env`.
    extra: Credentials,
}

impl Lookup {
    pub fn load(home: &Path) -> Self {
        Self {
            home: home.to_path_buf(),
            // A broken config.toml is reported by the settings loader; here
            // it just contributes nothing.
            file: FileConfig::load(home).ok().flatten(),
            credentials: Credentials::load(home).unwrap_or_default(),
            extra: Credentials::load_extra(home),
        }
    }

    /// Oscar's home the settings were read from.
    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn get(&self, name: &str) -> Option<String> {
        let clean = |v: String| {
            let v = v.trim().to_string();
            (!v.is_empty()).then_some(v)
        };
        // A secret-manager reference in the environment is resolved.
        crate::secret_refs::env_var(&self.home, name)
            .and_then(clean)
            .or_else(|| self.credentials.get(name).map(String::from).and_then(clean))
            .or_else(|| self.extra.get(name).map(String::from).and_then(clean))
            .or_else(|| {
                self.file
                    .as_ref()
                    .and_then(|f| f.connector(name))
                    .map(String::from)
                    .and_then(clean)
            })
    }

    pub fn as_fn(&self) -> impl Fn(&str) -> Option<String> + '_ {
        move |name| self.get(name)
    }
}

pub fn search_config(lookup: &Lookup) -> SearchConfig {
    SearchConfig::from_lookup(&lookup.as_fn())
}

pub fn browser_config(lookup: &Lookup) -> oscar_browser::BrowserConfig {
    oscar_browser::BrowserConfig::from_lookup(&lookup.as_fn())
}

/// A browser tool when a backend is usable (decided without network I/O or
/// launching anything; the browser starts on first use).
pub fn browser(lookup: &Lookup) -> Option<oscar_browser::BrowserTool> {
    let cfg = browser_config(lookup);
    match oscar_browser::detect(&cfg) {
        oscar_browser::Availability::Ready { .. } => Some(oscar_browser::BrowserTool::new(cfg)),
        _ => None,
    }
}

/// The external memory provider, as configured.
pub enum Memory {
    /// `memory_provider` is not set: built-in memory only.
    Off,
    Ready(Arc<dyn ExternalMemory>),
    Unavailable {
        name: String,
        reason: String,
        hint: String,
    },
}

/// The providers `memory_provider` may name.
pub const MEMORY_PROVIDERS: &[&str] = &[
    "local",
    "hindsight",
    "mnemosyne",
    "honcho",
    "mem0",
    "supermemory",
    "retaindb",
    "byterover",
    "cognee",
    "openviking",
    "memori",
];

/// The model the `local` provider extracts facts with:
/// `local_memory_model`, else `compression_model`, else the main model.
/// Built when first needed (no network I/O here).
fn extraction_model(
    home: &Path,
    lookup: &Lookup,
) -> Option<(Arc<dyn oscar_core::Provider>, String)> {
    let file = FileConfig::load(home).ok().flatten();
    let credentials = Credentials::load(home).unwrap_or_default();
    let settings = Settings::resolve(
        home,
        &Flags::default(),
        &|name| crate::secret_refs::env_var(home, name),
        file.as_ref(),
        &credentials,
    )
    .ok()?;
    let settings = match lookup
        .get("OSCAR_LOCAL_MEMORY_MODEL")
        .or_else(|| lookup.get("OSCAR_COMPRESSION_MODEL"))
    {
        Some(spec) => crate::cron_cmd::settings_with_model(home, &settings, &spec).ok()?,
        None => settings,
    };
    let (provider, model) = settings.build().ok()?;
    Some((Arc::from(provider), model))
}

/// `memory_mirror`: the built-in memory tool's changes go to the provider
/// too (on unless turned off).
pub fn memory_mirror(lookup: &Lookup) -> bool {
    !lookup.get("OSCAR_MEMORY_MIRROR").is_some_and(|v| {
        matches!(
            v.to_ascii_lowercase().as_str(),
            "off" | "false" | "0" | "no"
        )
    })
}

/// The built-in `memory` tool in `registry`, mirrored to `provider` when
/// `memory_mirror` is on.
pub fn mirror_memory_tool(
    mut registry: oscar_core::tool::Registry,
    provider: Arc<dyn ExternalMemory>,
    lookup: &Lookup,
) -> oscar_core::tool::Registry {
    if !memory_mirror(lookup) {
        return registry;
    }
    match registry.take("memory") {
        Some(memory) => registry.with(oscar_tools::memory_guard::MirroredMemory::new(
            memory, provider,
        )),
        None => registry,
    }
}

/// A conversation ends (`/new`, leaving a chat): the memory provider gets
/// all of it for a last look, waiting at most 20 seconds.
pub async fn end_memory_session(
    home: &Path,
    store: &std::sync::Arc<std::sync::Mutex<oscar_state::Store>>,
    session: &str,
) {
    let Memory::Ready(provider) = memory(home, &Lookup::load(home)) else {
        return;
    };
    let messages = store
        .lock()
        .ok()
        .and_then(|s| s.messages(session).ok())
        .unwrap_or_default();
    if messages.is_empty() {
        return;
    }
    let _ = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        provider.end_session(&messages, Some(session)),
    )
    .await;
}

/// A provider from its loaded settings: ready, or why not. `missing` says
/// how to configure it when nothing was found.
fn settle<C>(
    name: &str,
    loaded: Result<Option<C>, String>,
    missing: impl FnOnce() -> (String, String),
    problem: impl FnOnce(&C) -> Option<(String, String)>,
    make: impl FnOnce(C) -> Arc<dyn ExternalMemory>,
) -> Memory {
    let unavailable = |reason: String, hint: String| Memory::Unavailable {
        name: name.to_string(),
        reason,
        hint,
    };
    match loaded {
        Ok(Some(cfg)) => match problem(&cfg) {
            None => Memory::Ready(make(cfg)),
            Some((reason, hint)) => unavailable(reason, hint),
        },
        Ok(None) => {
            let (reason, hint) = missing();
            unavailable(reason, hint)
        }
        Err(e) => unavailable(e, "fix the file or remove it".into()),
    }
}

/// The configured memory provider; a usable one comes wrapped so every
/// text it is sent is scrubbed of secrets first.
pub fn memory(home: &Path, lookup: &Lookup) -> Memory {
    match configured_memory(home, lookup) {
        Memory::Ready(provider) => {
            Memory::Ready(oscar_tools::memory_guard::Scrubbed::new(provider))
        }
        other => other,
    }
}

fn configured_memory(home: &Path, lookup: &Lookup) -> Memory {
    let Some(choice) = lookup.get("OSCAR_MEMORY_PROVIDER") else {
        return Memory::Off;
    };
    let choice = choice.to_ascii_lowercase();
    let user_home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let get = lookup.as_fn();
    let config_file = |dir: &str| home.join(dir).join("config.json").display().to_string();
    match choice.as_str() {
        "" | "builtin" | "none" | "off" => Memory::Off,
        "local" => {
            let cfg = LocalConfig::load(home, &get);
            let extractor: Option<oscar_tools::local_memory::Extractor> = cfg.extract.then(|| {
                let home = home.to_path_buf();
                let extractor: oscar_tools::local_memory::Extractor =
                    Arc::new(move || extraction_model(&home, &Lookup::load(&home)));
                extractor
            });
            match LocalMemory::open(cfg, extractor) {
                Ok(local) => Memory::Ready(Arc::new(local)),
                Err(e) => Memory::Unavailable {
                    name: choice.clone(),
                    reason: format!("its database could not be opened: {e}"),
                    hint: format!(
                        "check {} (the folder must be writable)",
                        home.join("memory").display()
                    ),
                },
            }
        }
        "openviking" => settle(
            &choice,
            OpenVikingConfig::load(home, &get).map(Some),
            || (String::new(), String::new()),
            OpenVikingConfig::problem,
            |cfg| Arc::new(OpenViking::new(cfg)),
        ),
        "memori" => settle(
            &choice,
            MemoriConfig::load(home, &get),
            || {
                (
                    "no Memori settings found".into(),
                    format!(
                        "set MEMORI_API_KEY in credentials.env, or create {}",
                        config_file("memori")
                    ),
                )
            },
            MemoriConfig::problem,
            |cfg| Arc::new(Memori::new(cfg)),
        ),
        "hindsight" => settle(
            &choice,
            HindsightConfig::load(home, user_home.as_deref(), &get),
            || {
                (
                    "no Hindsight settings found".into(),
                    format!(
                        "create {} (mode, api_url, bank_id) or set HINDSIGHT_API_URL / \
                         HINDSIGHT_API_KEY",
                        config_file("hindsight")
                    ),
                )
            },
            HindsightConfig::problem,
            |cfg| Arc::new(Hindsight::new(cfg)),
        ),
        "mnemosyne" => settle(
            &choice,
            MnemosyneConfig::load(home, user_home.as_deref(), &get).map(Some),
            || (String::new(), String::new()),
            MnemosyneConfig::problem,
            |cfg| Arc::new(Mnemosyne::new(cfg)),
        ),
        "honcho" => settle(
            &choice,
            HonchoConfig::load(home, user_home.as_deref(), &get),
            || {
                (
                    "no Honcho settings found".into(),
                    format!(
                        "set HONCHO_API_KEY in credentials.env (or HONCHO_BASE_URL for a \
                         self-hosted Honcho), or create {}",
                        config_file("honcho")
                    ),
                )
            },
            HonchoConfig::problem,
            |cfg| Arc::new(HonchoProvider::new(cfg)),
        ),
        "mem0" => settle(
            &choice,
            Mem0Config::load(home, &get),
            || {
                (
                    "no Mem0 settings found".into(),
                    format!(
                        "set MEM0_API_KEY in credentials.env (or MEM0_HOST for a self-hosted \
                         Mem0 server), or create {}",
                        config_file("mem0")
                    ),
                )
            },
            Mem0Config::problem,
            |cfg| Arc::new(Mem0::new(cfg)),
        ),
        "supermemory" => settle(
            &choice,
            SupermemoryConfig::load(home, &get),
            || {
                (
                    "no Supermemory API key".into(),
                    "set SUPERMEMORY_API_KEY in credentials.env".into(),
                )
            },
            SupermemoryConfig::problem,
            |cfg| Arc::new(Supermemory::new(cfg)),
        ),
        "retaindb" => settle(
            &choice,
            RetainDbConfig::load(home, &get),
            || {
                (
                    "no RetainDB API key".into(),
                    "set RETAINDB_API_KEY in credentials.env".into(),
                )
            },
            RetainDbConfig::problem,
            |cfg| Arc::new(RetainDb::new(cfg)),
        ),
        "byterover" => settle(
            &choice,
            ByteRoverConfig::load(home, user_home.as_deref(), &get).map(Some),
            || (String::new(), String::new()),
            ByteRoverConfig::problem,
            |cfg| Arc::new(ByteRover::new(cfg)),
        ),
        "cognee" => settle(
            &choice,
            CogneeConfig::load(home, &get),
            || {
                (
                    "no Cognee server configured".into(),
                    format!(
                        "set COGNEE_BASE_URL and COGNEE_API_KEY, or create {}",
                        config_file("cognee")
                    ),
                )
            },
            CogneeConfig::problem,
            |cfg| Arc::new(Cognee::new(cfg)),
        ),
        other => Memory::Unavailable {
            name: other.to_string(),
            reason: format!("'{other}' is not a memory provider Oscar knows"),
            hint: format!(
                "use one of {}, or remove memory_provider for built-in memory only",
                MEMORY_PROVIDERS.join(", ")
            ),
        },
    }
}

/// One `doctor` line per component: (label, status text).
pub fn report(home: &Path, lookup: &Lookup) -> Vec<(String, String)> {
    let mut lines = Vec::new();

    let search = search_config(lookup);
    lines.push((
        "web_search".to_string(),
        match oscar_tools::search::plan(&search) {
            Plan::Use(oscar_tools::search::Backend::Keyless) => {
                "on: keyless free tier (Exa, then Parallel); set a provider key for reliable \
                 search"
                    .to_string()
            }
            Plan::Use(backend) => format!(
                "on: {}{}",
                backend.id(),
                if search.backend.is_some() {
                    " (web_backend)"
                } else {
                    " (key found)"
                }
            ),
            Plan::Unavailable { reason, hint } => format!("off: {reason} — {hint}"),
        },
    ));
    lines.push(crate::web_setup::report(lookup));
    lines.push((
        "x_search".to_string(),
        if lookup.get("XAI_API_KEY").is_some() {
            format!(
                "on: posts on X through xAI ({})",
                lookup
                    .get("OSCAR_X_SEARCH_MODEL")
                    .unwrap_or_else(|| oscar_tools::x_search::DEFAULT_MODEL.into())
            )
        } else {
            "off: set XAI_API_KEY to search posts on X".to_string()
        },
    ));

    let browser_cfg = browser_config(lookup);
    let mode_note = match lookup.get("BROWSER_MODE") {
        Some(raw) if oscar_browser::Mode::parse(&raw).is_none() => {
            format!(" (browser = \"{raw}\" is not a mode; using auto)")
        }
        _ => String::new(),
    };
    lines.push((
        "browser".to_string(),
        match oscar_browser::detect(&browser_cfg) {
            oscar_browser::Availability::Ready { backend, detail } => {
                format!("on: {backend} — {detail}{mode_note}")
            }
            oscar_browser::Availability::Off => "off (browser = \"off\")".to_string(),
            oscar_browser::Availability::Unavailable { reason, hint } => {
                format!("off: {reason} — {hint}{mode_note}")
            }
        },
    ));

    lines.push((
        "memory".to_string(),
        match memory(home, lookup) {
            Memory::Off => "built-in only (memory_provider not set)".to_string(),
            Memory::Ready(provider) => provider.describe(),
            Memory::Unavailable { name, reason, hint } => {
                format!("{name}: NOT ACTIVE: {reason} — {hint}")
            }
        },
    ));
    lines.extend(crate::mcp_cmd::report(home));
    lines.extend(crate::chat_cmd::report(lookup));
    lines
}

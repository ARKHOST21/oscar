//! The agent's limits and per-request settings, from the configuration: the
//! turn budget, the output cap, reasoning effort, prompt caching and context
//! compression. Every surface (the full-screen and line chats, `oscar run`,
//! the harness, the chat gateways) builds its agents through [`apply`], so
//! the same defaults hold everywhere unless configured. The HTTP API,
//! editors and scheduled jobs keep a turn budget of their own and go
//! through [`guard`], which sets everything else the same way.
//!
//! Each value is resolved the same way: the flag (`--max-turns`), then the
//! environment, `credentials.env` and `config.toml` (see
//! `config::CONNECTOR_KEYS`), then what the model's catalogue says, then
//! what Oscar knows about the model family, then a default per provider.

use crate::{Cfg, connectors};
use oscar_core::{
    Agent, Approver, CacheTtl, CallSettings, CompressionPolicy, DEFAULT_HELPER_MAX_TURNS,
    DEFAULT_MAX_TURNS, DEFAULT_PARALLEL_TOOLS, LoopPolicy, NO_TURN_LIMIT, Provider,
    ReasoningEffort, Toolbox,
};
use oscar_providers::{Group, Target};
use std::sync::Arc;
use std::time::Duration;

/// Who is there while an agent works, which sets several defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// A conversation a person paces: the chats (full-screen, line,
    /// dashboard), the chat gateways, editors over ACP. No turn limit, the
    /// repeat guard warns first, prompts cached for an hour.
    Chat,
    /// One task with someone who can step in: `oscar run` on a terminal,
    /// `oscar serve`. No turn limit, the repeat guard warns first, prompts
    /// cached for five minutes.
    Attended,
    /// Nobody watches: scheduled jobs, the HTTP API, `oscar run` from a
    /// script. A finite turn limit, the repeat guard stops the fourth
    /// identical call, prompts cached for five minutes.
    Unattended,
}

/// The turn watchdog when nothing says: a model request with no visible
/// progress for this long is given up (and recovery tries again).
pub const DEFAULT_WATCHDOG: Duration = Duration::from_secs(600);
/// Automatic recovery attempts after the retries and fallbacks are spent.
pub const DEFAULT_RECOVERY_CYCLES: usize = 5;
/// How long `clarify` waits for an answer before the model decides itself.
pub const DEFAULT_CLARIFY_TIMEOUT: Duration = Duration::from_secs(90);

/// Context window assumed when nothing says, for hosted models.
const DEFAULT_WINDOW: u64 = 128_000;
/// For a server on this machine (they often run with small windows).
const LOCAL_WINDOW: u64 = 32_768;
/// Output cap when nothing says.
const DEFAULT_OUTPUT: u64 = 16_384;
const LOCAL_OUTPUT: u64 = 4_096;
/// Bedrock is called without streaming: a reply is held until it is whole,
/// so very long ones are capped lower.
const BEDROCK_OUTPUT_CAP: u64 = 32_000;

/// The settings an agent is built with, and where each came from.
#[derive(Debug, Clone)]
pub struct Tuning {
    /// Model calls per turn; [`NO_TURN_LIMIT`] (0) for none.
    pub max_turns: usize,
    pub max_turns_from: String,
    pub helper_max_turns: usize,
    pub max_output_tokens: u32,
    pub max_output_from: String,
    pub reasoning: Option<ReasoningEffort>,
    /// Show reasoning in the line chat (`show_reasoning`, default off).
    pub show_reasoning: bool,
    /// Show reasoning in the full-screen chat (`show_reasoning`, default
    /// on). Chat gateways never show it.
    pub show_reasoning_tui: bool,
    pub prompt_cache: bool,
    /// How long cached prompt prefixes live where the API lets Oscar choose.
    pub cache_ttl: CacheTtl,
    pub cache_ttl_from: String,
    /// Repeats, parallel calls, the watchdog and automatic recovery.
    pub policy: LoopPolicy,
    /// The read and stall timeouts of model requests, as configured.
    pub timeouts: oscar_providers::http::Timeouts,
    /// `None` when compression is off.
    pub compression: Option<CompressionPolicy>,
    /// Provider, endpoint and model a learned window is kept under.
    pub window_key: Option<(String, String, String)>,
    pub context_window: u64,
    pub context_from: String,
    /// The model that writes the summaries (`compression_model`, else
    /// `aux_model`; any provider, see `side_models`).
    pub compression_model: Option<String>,
    /// Priority processing from the start (`fast_mode`, where offered).
    pub fast: bool,
    /// How long replies should be (`text_verbosity`), where the model
    /// takes it.
    pub verbosity: Option<oscar_core::Verbosity>,
    /// Compact a session resumed after this long idle
    /// (`idle_compact_after_seconds`); `None`: never.
    pub idle_compact_after: Option<Duration>,
    /// Sent with every request and never saved (`ephemeral_system_prompt`).
    pub ephemeral_system: Option<String>,
    /// Configured values that could not be used, and why.
    pub notes: Vec<String>,
}

/// `on`/`off` in the words people write.
fn switch(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" | "enabled" => Some(true),
        "off" | "false" | "no" | "0" | "disabled" => Some(false),
        _ => None,
    }
}

/// Which models.dev entry a value came from (`anthropic`, `openrouter`).
fn dev_from(dev: &Option<(String, oscar_providers::models_dev::Entry)>) -> &str {
    dev.as_ref().map(|(from, _)| from.as_str()).unwrap_or("?")
}

/// A share of the window: `0.6`, `60` or `60%`, within 20–95%.
pub fn parse_share(value: &str) -> Option<f64> {
    let raw = value.trim().trim_end_matches('%').trim();
    let n: f64 = raw.parse().ok()?;
    let share = if n > 1.0 { n / 100.0 } else { n };
    (0.2..=0.95).contains(&share).then_some(share)
}

/// `codex_context`: `standard` (`false`) or `extended` (`true`).
pub fn parse_codex_context(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "standard" => Some(false),
        "extended" => Some(true),
        _ => None,
    }
}

/// `unlimited` and the like, for `max_turns`.
fn unlimited(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "unlimited" | "none" | "off" | "no" | "inf" | "infinite" | "no limit" | "-1"
    )
}

impl Tuning {
    /// The settings for `model` (the id sent to the provider) under `cfg`,
    /// for a chat.
    pub fn load(cfg: &Cfg, model: &str) -> Self {
        Self::load_for(cfg, model, Pace::Chat)
    }

    /// [`Tuning::load`] for an agent run at `pace`.
    pub fn load_for(cfg: &Cfg, model: &str, pace: Pace) -> Self {
        let lookup = connectors::Lookup::load(&cfg.home);
        Self::resolve(cfg, model, pace, &|name| lookup.get(name))
    }

    fn resolve(cfg: &Cfg, model: &str, pace: Pace, get: &dyn Fn(&str) -> Option<String>) -> Self {
        let mut notes = Vec::new();
        let mut number = |var: &str, key: &str, min: u64, max: u64| -> Option<u64> {
            let raw = get(var)?;
            match raw.trim().replace('_', "").parse::<u64>() {
                Ok(n) if (min..=max).contains(&n) => Some(n),
                _ => {
                    notes.push(format!(
                        "{key} `{raw}` is not a number from {min} to {max}; using the default"
                    ));
                    None
                }
            }
        };

        let configured_turns = match get("OSCAR_MAX_TURNS") {
            Some(raw) if unlimited(&raw) => Some(NO_TURN_LIMIT as u64),
            Some(_) => number("OSCAR_MAX_TURNS", "max_turns", 0, 10_000),
            None => None,
        };
        let (max_turns, max_turns_from) = match (cfg.max_turns, configured_turns) {
            (Some(n), _) => (n, "--max-turns".to_string()),
            (None, Some(n)) => (n as usize, "configured".to_string()),
            (None, None) if pace == Pace::Unattended => (
                DEFAULT_MAX_TURNS,
                "default for runs nobody watches".to_string(),
            ),
            (None, None) => (NO_TURN_LIMIT, "default".to_string()),
        };
        let helper_max_turns = number("OSCAR_HELPER_MAX_TURNS", "helper_max_turns", 1, 10_000)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_HELPER_MAX_TURNS);
        let seconds = |n: Option<u64>| n.map(Duration::from_secs);
        let watchdog = match number("OSCAR_TURN_WATCHDOG", "turn_watchdog", 0, 86_400) {
            Some(0) => None,
            Some(n) => Some(Duration::from_secs(n)),
            None => Some(DEFAULT_WATCHDOG),
        };
        let recovery = number("OSCAR_AUTO_RECOVERY_CYCLES", "auto_recovery_cycles", 0, 10)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_RECOVERY_CYCLES);
        let parallel = number("OSCAR_PARALLEL_TOOLS", "parallel_tools", 1, 32)
            .map(|n| n as usize)
            .unwrap_or(DEFAULT_PARALLEL_TOOLS);
        let idle_compact_after = number(
            "OSCAR_IDLE_COMPACT_AFTER_SECONDS",
            "idle_compact_after_seconds",
            0,
            30 * 86_400,
        )
        .filter(|n| *n > 0)
        .map(Duration::from_secs);
        // Said with the other notes at the end (they are borrowed here).
        let mut verify_note = None;
        let verify_on_stop = match get("OSCAR_VERIFY_ON_STOP") {
            None => false,
            Some(raw) => switch(&raw).unwrap_or_else(|| {
                verify_note = Some(format!("verify_on_stop `{raw}` is not on or off; off"));
                false
            }),
        };
        let ephemeral_system = get("OSCAR_EPHEMERAL_SYSTEM_PROMPT")
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        let policy = LoopPolicy {
            attended: pace != Pace::Unattended,
            parallel,
            watchdog,
            recovery: oscar_core::recovery_waits(recovery),
            intent_nudge: true,
            verify_on_stop,
        };
        let timeouts = oscar_providers::http::Timeouts {
            request: seconds(number(
                "OSCAR_REQUEST_TIMEOUT",
                "request_timeout",
                5,
                86_400,
            )),
            stream_idle: seconds(number(
                "OSCAR_STREAM_IDLE_TIMEOUT",
                "stream_idle_timeout",
                5,
                86_400,
            )),
        };

        let target = target_of(cfg, model);
        // `[models."<provider>:<model>"]` for this model, read before any
        // catalogue (and before the settings for every model).
        let file = crate::config::FileConfig::load(&cfg.home).ok().flatten();
        let label = cfg.settings.provider_label().unwrap_or_default();
        let overrides = crate::model_config::model_overrides(file.as_ref(), &label, model)
            .cloned()
            .unwrap_or_default();
        let own = |key: &str| overrides.get(key).cloned();
        let own_number = |key: &str| match own(key) {
            Some(crate::config::SettingValue::Number(n)) if n > 0 => Some(n as u64),
            _ => None,
        };
        let own_text = |key: &str| match own(key) {
            Some(crate::config::SettingValue::Text(t)) => Some(t),
            Some(crate::config::SettingValue::Number(n)) => Some(n.to_string()),
            _ => None,
        };
        let custom = cfg.settings.custom.clone();
        let for_model = format!("[models.\"{label}:{model}\"]");
        let local = target
            .as_ref()
            .is_some_and(|t| t.provider.spec().group == Group::Local);
        let bedrock = target
            .as_ref()
            .is_some_and(|t| t.mode() == oscar_providers::ApiMode::BedrockConverse);
        let catalogue = target.as_ref().and_then(|t| {
            oscar_providers::cached_catalog(t.provider, Some(&t.base), &cfg.home.join("cache"))?
                .find(&t.model)
                .cloned()
        });
        // Claude Code's aliases (`sonnet`) stand for today's Claude models.
        let limits_model = match cfg.settings.provider_id() {
            Some(p) if p.id() == oscar_providers::claude_code::ID => {
                oscar_providers::claude_code::canonical(model)
            }
            _ => model.to_string(),
        };
        let known = oscar_providers::limits::known(&limits_model);
        // The models.dev catalogue, when it is on and has been fetched.
        let dev = crate::catalogue::lookup(&cfg.home, &cfg.settings, &limits_model);

        let configured_window =
            number("OSCAR_CONTEXT_WINDOW", "context_window", 1_000, 100_000_000);
        let custom_window = custom.as_ref().and_then(|c| c.context_length);
        // A window this provider's "too long" answer taught (kept 30 days):
        // after your settings, before any catalogue.
        let window_key = target
            .as_ref()
            .map(|t| (t.provider.id().to_string(), t.base.clone(), t.model.clone()));
        let learned_window = window_key
            .as_ref()
            .and_then(|(p, b, m)| crate::learned_windows::get(&cfg.home, p, b, m));
        // The ChatGPT plan's Codex backend holds a model to a smaller window
        // than OpenAI's API (which models.dev describes): the account's list
        // says which, and `codex_context = "extended"` takes the larger one
        // it also accepts.
        let codex = target
            .as_ref()
            .is_some_and(|t| t.provider.spec().codex_backend);
        let mut codex_note = None;
        let extended_wanted = match own_text("codex_context")
            .map(|raw| (parse_codex_context(&raw), raw))
            .or_else(|| {
                get("OSCAR_CODEX_CONTEXT")
                    .filter(|raw| !raw.trim().is_empty())
                    .map(|raw| (parse_codex_context(&raw), raw))
            }) {
            Some((Some(extended), _)) => extended,
            Some((None, raw)) => {
                codex_note = Some(format!(
                    "codex_context `{raw}` is not standard or extended; standard"
                ));
                false
            }
            None => false,
        };
        let codex_window = codex
            .then(|| {
                use oscar_providers::codex_windows;
                let listed = catalogue.as_ref().and_then(|e| e.context);
                let listed_max = catalogue.as_ref().and_then(|e| e.max_context);
                let extended = codex_windows::extended(model, listed, listed_max);
                if extended_wanted && let Some(window) = extended {
                    return Some((
                        window,
                        "the ChatGPT plan's extended window, codex_context = extended".to_string(),
                    ));
                }
                let window = codex_windows::standard(model, listed)?;
                let from = if listed.is_some() {
                    "the ChatGPT plan's model list"
                } else {
                    "the ChatGPT plan's usual window for this model"
                };
                let more = match extended {
                    Some(larger) => {
                        format!("; codex_context = extended allows {larger}")
                    }
                    None if extended_wanted => "; this model has no extended window".to_string(),
                    None => String::new(),
                };
                Some((window, format!("{from}{more}")))
            })
            .flatten();
        let (context_window, context_from) = match own_number("context_window")
            .or(configured_window)
            .or(custom_window)
        {
            Some(n) if own_number("context_window") == Some(n) => (n, for_model.clone()),
            Some(n) if configured_window == Some(n) => (n, "configured".to_string()),
            Some(n) => (
                n,
                format!(
                    "[providers.{}] context_length",
                    custom.as_ref().map(|c| c.name.as_str()).unwrap_or_default()
                ),
            ),
            None if learned_window.is_some() => (
                learned_window.unwrap_or_default(),
                "learned from the provider's \"too long\" answer".to_string(),
            ),
            None if codex_window.is_some() => codex_window.unwrap_or_default(),
            None => match (
                catalogue.as_ref().and_then(|e| e.context),
                dev.as_ref().and_then(|(_, e)| e.context),
                known.context,
            ) {
                (Some(n), _, _) => (n, "the model catalogue".to_string()),
                (None, Some(n), _) => (n, format!("models.dev: {}", dev_from(&dev))),
                (None, None, Some(n)) => (n, "known for this model family".to_string()),
                _ if local => (LOCAL_WINDOW, "default for local servers".to_string()),
                _ => (DEFAULT_WINDOW, "default".to_string()),
            },
        };

        let configured_output = number(
            "OSCAR_MAX_OUTPUT_TOKENS",
            "max_output_tokens",
            256,
            1_000_000,
        );
        notes.extend(codex_note);
        let custom_output = custom.as_ref().and_then(|c| c.max_output_tokens);
        let (max_output, max_output_from) = match (
            own_number("max_output_tokens"),
            configured_output,
            custom_output,
        ) {
            (Some(n), _, _) => (n.max(256), for_model.clone()),
            (None, Some(n), _) => (n, "configured".to_string()),
            (None, None, Some(n)) => (
                n.max(256),
                format!(
                    "[providers.{}] max_output_tokens",
                    custom.as_ref().map(|c| c.name.as_str()).unwrap_or_default()
                ),
            ),
            (None, None, None) => {
                let (n, from) = match (
                    catalogue.as_ref().and_then(|e| e.max_output),
                    dev.as_ref().and_then(|(_, e)| e.max_output),
                    known.max_output,
                ) {
                    (Some(n), _, _) => (n, "the model catalogue".to_string()),
                    (None, Some(n), _) => (n, format!("models.dev: {}", dev_from(&dev))),
                    (None, None, Some(n)) => (n, "known for this model family".to_string()),
                    _ if local || bedrock => {
                        (LOCAL_OUTPUT, "default for this provider".to_string())
                    }
                    _ => (DEFAULT_OUTPUT, "default".to_string()),
                };
                // Room for the conversation itself, and Bedrock's
                // whole-reply wait.
                let mut n = n.min((context_window / 2).max(1_024));
                if bedrock {
                    n = n.min(BEDROCK_OUTPUT_CAP);
                }
                (n, from)
            }
        };

        // `--reasoning` for this process wins over the configuration; this
        // model's own setting over the one for every model.
        let reasoning = crate::overrides::reasoning()
            .or_else(|| {
                own_text("reasoning_effort")
                    .as_deref()
                    .and_then(ReasoningEffort::parse)
            })
            .or_else(|| {
                get("OSCAR_REASONING_EFFORT").and_then(|raw| {
                    let parsed = ReasoningEffort::parse(&raw);
                    if parsed.is_none() && !matches!(raw.trim(), "" | "default") {
                        notes.push(format!(
                            "reasoning_effort `{raw}` is not one of {}; not set",
                            ReasoningEffort::NAMES
                        ));
                    }
                    parsed
                })
            });
        let mut flag = |var: &str, key: &str, default: bool| match get(var) {
            None => default,
            Some(raw) => switch(&raw).unwrap_or_else(|| {
                notes.push(format!(
                    "{key} `{raw}` is not on or off; using {}",
                    if default { "on" } else { "off" }
                ));
                default
            }),
        };
        let show_reasoning = flag("OSCAR_SHOW_REASONING", "show_reasoning", false);
        // The full-screen chat shows it unless it is turned off.
        let show_reasoning_tui =
            get("OSCAR_SHOW_REASONING").is_none_or(|raw| switch(&raw).unwrap_or(true));
        let prompt_cache = flag("OSCAR_PROMPT_CACHING", "prompt_caching", true);
        let compress = flag("OSCAR_COMPRESSION", "compression", true);
        let paced = if pace == Pace::Chat {
            (CacheTtl::Long, "default for chats".to_string())
        } else {
            (CacheTtl::Short, "default for one-shot runs".to_string())
        };
        let own_ttl = own_text("prompt_cache_ttl").and_then(|t| CacheTtl::parse(&t));
        let (cache_ttl, cache_ttl_from) = match get("OSCAR_PROMPT_CACHE_TTL") {
            _ if own_ttl.is_some() => (own_ttl.unwrap_or_default(), for_model.clone()),
            None => paced,
            Some(raw) if matches!(raw.trim(), "" | "auto") => paced,
            Some(raw) => match CacheTtl::parse(&raw) {
                Some(ttl) => (ttl, "configured".to_string()),
                None => {
                    notes.push(format!(
                        "prompt_cache_ttl `{raw}` is not 5m, 1h or auto; using the default"
                    ));
                    paced
                }
            },
        };

        let own_threshold = own_text("compression_threshold").and_then(|t| parse_share(&t));
        let threshold = own_threshold.or_else(|| {
            get("OSCAR_COMPRESSION_THRESHOLD").and_then(|raw| {
                let share = parse_share(&raw);
                if share.is_none() {
                    notes.push(format!(
                        "compression_threshold `{raw}` is not a share of the window from 20% to \
                         95%; using the default"
                    ));
                }
                share
            })
        });
        // Priority processing from the start (`fast_mode`), where the
        // provider offers it.
        let fast = match get("OSCAR_FAST_MODE").map(|raw| (switch(&raw), raw)) {
            None => false,
            Some((Some(on), _)) => {
                let support = target
                    .as_ref()
                    .map(|t| oscar_providers::fast_support(t))
                    .unwrap_or(Err("no provider".into()));
                match (on, support) {
                    (true, Err(why)) => {
                        notes.push(format!("fast_mode is on but not used: {why}"));
                        false
                    }
                    (on, _) => on,
                }
            }
            Some((None, raw)) => {
                notes.push(format!("fast_mode `{raw}` is not on or off; off"));
                false
            }
        };
        // `text_verbosity`: low, medium or high (models that take it).
        let verbosity = match get("OSCAR_TEXT_VERBOSITY") {
            None => None,
            Some(raw) if raw.trim().is_empty() => None,
            Some(raw) => match oscar_core::Verbosity::parse(&raw) {
                Some(v) => Some(v),
                None => {
                    notes.push(format!(
                        "text_verbosity `{raw}` is not low, medium or high; not sent"
                    ));
                    None
                }
            },
        };
        let compression = compress.then(|| {
            let mut policy = CompressionPolicy::for_window(context_window);
            if codex {
                // The Codex backend takes no output cap and counts the reply
                // apart from the window.
                policy = policy.with_reply_outside_window();
            }
            match threshold {
                Some(t) => policy.with_threshold(t),
                None => policy,
            }
        });
        let compression_model = get("OSCAR_COMPRESSION_MODEL")
            .or_else(|| get("OSCAR_AUX_MODEL"))
            .filter(|m| !m.trim().is_empty());
        notes.extend(verify_note);

        Self {
            max_turns,
            max_turns_from,
            helper_max_turns,
            max_output_tokens: max_output.min(u64::from(u32::MAX)) as u32,
            max_output_from,
            reasoning,
            show_reasoning,
            show_reasoning_tui,
            prompt_cache,
            cache_ttl,
            cache_ttl_from,
            policy,
            timeouts,
            compression,
            window_key,
            context_window,
            context_from,
            compression_model,
            fast,
            verbosity,
            idle_compact_after,
            ephemeral_system,
            notes,
        }
    }

    pub fn call(&self) -> CallSettings {
        CallSettings {
            max_output_tokens: self.max_output_tokens,
            reasoning: self.reasoning,
            prompt_cache: self.prompt_cache,
            cache_ttl: self.cache_ttl,
            fast: self.fast,
            verbosity: self.verbosity,
        }
    }

    /// The provider and model that write summaries, when a separate model
    /// is configured and can be built.
    fn summarizer(&self, cfg: &Cfg) -> Option<(Arc<dyn Provider>, String)> {
        let id = self.compression_model.clone()?;
        // `provider:model` or an alias puts the summaries on another
        // provider (see `side_models`).
        match crate::side_models::build(cfg, crate::side_models::Task::Compression, true)? {
            Ok((provider, model, _)) => Some((provider, model)),
            Err(e) => {
                // Once: this runs for every agent built.
                crate::notes::warn_once(&format!(
                    "compression_model {id} unusable, summarising with the main model: {e}"
                ));
                None
            }
        }
    }
}

/// Where `model` is reached with `cfg`'s settings.
fn target_of(cfg: &Cfg, model: &str) -> Option<Target> {
    cfg.settings.provider_id().map(|provider| {
        Target::new(
            provider,
            model,
            cfg.settings.base.as_ref().map(|(b, _)| b.as_str()),
        )
        .with_custom(cfg.settings.custom.as_ref().map(|c| c.wire()))
    })
}

/// Whether priority processing is offered for `model` where `cfg` reaches
/// it (what it is there), or why not.
pub fn fast_offered(cfg: &Cfg, model: &str) -> Result<&'static str, String> {
    match target_of(cfg, model) {
        Some(target) => oscar_providers::fast_support(&target),
        None => Err("no provider".into()),
    }
}

/// `agent` with the configured limits and settings for `model`, for a chat.
pub fn apply<P: Provider, B: Toolbox, A: Approver>(
    agent: Agent<P, B, A>,
    cfg: &Cfg,
    model: &str,
) -> Agent<P, B, A> {
    apply_for(agent, cfg, model, Pace::Chat)
}

/// [`apply`] for an agent run at `pace`.
pub fn apply_for<P: Provider, B: Toolbox, A: Approver>(
    agent: Agent<P, B, A>,
    cfg: &Cfg,
    model: &str,
    pace: Pace,
) -> Agent<P, B, A> {
    applied(agent, cfg, &resolved(cfg, model, pace))
}

/// The settings every agent on `model` at `pace` is built from. What of
/// the configuration could not be used is said here, each note once per
/// process (gateways build an agent per message, the HTTP API one per
/// turn; see `notes`).
fn resolved(cfg: &Cfg, model: &str, pace: Pace) -> Tuning {
    // The catalogue refreshes in the background when it is due; this turn
    // uses what is cached.
    crate::catalogue::ensure_fresh(&cfg.home, &cfg.settings);
    crate::catalogue::ensure_provider_list(&cfg.home, &cfg.settings);
    let tuning = Tuning::load_for(cfg, model, pace);
    for note in &tuning.notes {
        crate::notes::warn_once(note);
    }
    tuning
}

/// What [`apply_for`] sets, from settings already resolved: the turn
/// budget, and everything [`guard`] sets.
fn applied<P: Provider, B: Toolbox, A: Approver>(
    agent: Agent<P, B, A>,
    cfg: &Cfg,
    tuning: &Tuning,
) -> Agent<P, B, A> {
    guarded(agent.with_max_turns(tuning.max_turns), cfg, tuning)
}

/// `agent` with context compression as configured for the model `tuning`
/// was resolved for: at the configured share of the model's window
/// (`compression_threshold`, `context_window`), a window corrected by a
/// provider's "too long" answer kept for later agents, and the summaries
/// written by `compression_model` when one is set. With `compression =
/// "off"` the agent is left without compression.
///
/// The trigger also keeps the agent's output cap free of the window
/// (`CompressionPolicy::trigger_tokens`): an agent whose cap is changed
/// after this compresses where that cap leaves room.
fn compressing<P: Provider, B: Toolbox, A: Approver>(
    agent: Agent<P, B, A>,
    cfg: &Cfg,
    tuning: &Tuning,
) -> Agent<P, B, A> {
    let Some(policy) = tuning.compression.clone() else {
        return agent;
    };
    let mut agent = agent.with_compression(policy);
    if let Some((provider, base, model)) = tuning.window_key.clone() {
        let home = cfg.home.clone();
        let (p, b, m) = (provider.clone(), base.clone(), model.clone());
        agent = agent.with_window_learned(std::sync::Arc::new(move |tokens| {
            crate::learned_windows::save(&home, &p, &b, &m, tokens)
        }));
        // How this model counts tokens, as an earlier agent learned it.
        if let Some(ratio) = crate::learned_windows::get_ratio(&cfg.home, &provider, &base, &model)
        {
            agent = agent.with_token_ratio(ratio);
        }
        let home = cfg.home.clone();
        agent = agent.with_ratio_learned(std::sync::Arc::new(move |ratio| {
            crate::learned_windows::save_ratio(&home, &provider, &base, &model, ratio)
        }));
    }
    if let Some((provider, model)) = tuning.summarizer(cfg) {
        agent = agent.with_summarizer(provider, model);
    }
    agent
}

/// Everything [`apply_for`] sets but the turn budget, for an agent that
/// keeps its own (the HTTP API, editors, scheduled jobs): what every
/// request carries (the output cap, reasoning effort, prompt caching, fast
/// mode, verbosity), the loop's guards (repeats, parallel calls, the
/// watchdog, automatic recovery), subdirectory context files and context
/// compression, all as a chat on the same model gets them. `cfg.settings`
/// must be the settings `model` runs on (its provider and endpoint decide
/// the model's limits). What a job sets itself is set after this, on the
/// agent it returns.
pub fn guard<P: Provider, B: Toolbox, A: Approver>(
    agent: Agent<P, B, A>,
    cfg: &Cfg,
    model: &str,
    pace: Pace,
) -> Agent<P, B, A> {
    guarded(agent, cfg, &resolved(cfg, model, pace))
}

/// What [`guard`] sets, from settings already resolved.
fn guarded<P: Provider, B: Toolbox, A: Approver>(
    agent: Agent<P, B, A>,
    cfg: &Cfg,
    tuning: &Tuning,
) -> Agent<P, B, A> {
    let agent = agent
        .with_call_settings(tuning.call())
        .with_loop_policy(tuning.policy.clone())
        .with_context_discovery(oscar_core::Discovery::new(oscar_core::context_cap(Some(
            tuning.context_window,
        ))))
        .with_ephemeral_system(tuning.ephemeral_system.as_deref().unwrap_or(""));
    compressing(agent, cfg, tuning)
}

/// How long a helper may show no progress before it is stopped
/// (`helper_stall_seconds`, default 900; 0 never stops one).
pub fn helper_stall(cfg: &Cfg) -> Option<Duration> {
    match connectors::Lookup::load(&cfg.home)
        .get("OSCAR_HELPER_STALL_SECONDS")
        .map(|raw| raw.trim().replace('_', "").parse::<u64>())
    {
        None => Some(oscar_core::stall::DEFAULT_HELPER_STALL),
        Some(Ok(0)) => None,
        Some(Ok(n)) => Some(Duration::from_secs(n.clamp(5, 86_400))),
        Some(Err(_)) => {
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| {
                tracing::warn!("helper_stall_seconds is not a number; using 900");
            });
            Some(oscar_core::stall::DEFAULT_HELPER_STALL)
        }
    }
}

/// Model calls per turn for `pace`: `max_turns` as configured, else none
/// in chats and attended runs and a finite budget for runs nobody watches.
pub fn max_turns(cfg: &Cfg, pace: Pace) -> usize {
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    Tuning::load_for(cfg, &model, pace).max_turns
}

/// Use the configured `request_timeout` and `stream_idle_timeout` for every
/// model request this process makes.
pub fn set_http_timeouts(cfg: &Cfg) {
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    let lookup = connectors::Lookup::load(&cfg.home);
    let tuning = Tuning::resolve(cfg, &model, Pace::Chat, &|name| lookup.get(name));
    oscar_providers::http::set_timeouts(tuning.timeouts);
}

/// How long `clarify` waits (`clarify_timeout`, seconds; 0 waits until the
/// user answers). `None`: no limit.
pub fn clarify_timeout(cfg: &Cfg) -> Option<Duration> {
    let raw = connectors::Lookup::load(&cfg.home).get("OSCAR_CLARIFY_TIMEOUT");
    match raw.as_deref().map(str::trim).map(str::parse::<u64>) {
        Some(Ok(0)) => None,
        Some(Ok(n)) => Some(Duration::from_secs(n.min(86_400))),
        _ => Some(DEFAULT_CLARIFY_TIMEOUT),
    }
}

/// The `doctor` lines: budget, output cap, window and compression,
/// caching and reasoning for the configured model.
pub fn report(cfg: &Cfg) -> Vec<(&'static str, String)> {
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    let t = Tuning::load(cfg, &model);
    let target = cfg.settings.provider_id().map(|provider| {
        Target::new(
            provider,
            &model,
            cfg.settings.base.as_ref().map(|(b, _)| b.as_str()),
        )
    });
    let unattended = Tuning::load_for(cfg, &model, Pace::Unattended);
    let budget = |turns: usize| match turns {
        NO_TURN_LIMIT => "no limit on model calls per turn".to_string(),
        n => format!("{n} model calls per turn"),
    };
    let mut lines = vec![
        (
            "turns",
            format!(
                "{} ({}); unattended runs {}; helpers {}",
                budget(t.max_turns),
                t.max_turns_from,
                match unattended.max_turns {
                    NO_TURN_LIMIT => "no limit".to_string(),
                    n => n.to_string(),
                },
                t.helper_max_turns
            ),
        ),
        (
            "loop",
            format!(
                "up to {} read-only calls at once; watchdog {}; {} automatic recover{} after \
                 retries and fallbacks",
                t.policy.parallel,
                t.policy
                    .watchdog
                    .map(|w| format!("{}s", w.as_secs()))
                    .unwrap_or_else(|| "off".into()),
                t.policy.recovery.len(),
                if t.policy.recovery.len() == 1 {
                    "y"
                } else {
                    "ies"
                }
            ),
        ),
        (
            "extras",
            format!(
                "verify on stop {}; idle compaction {}; helper stall {}; ephemeral system \
                 prompt {}",
                if t.policy.verify_on_stop { "on" } else { "off" },
                t.idle_compact_after
                    .map(|d| format!("after {}s", d.as_secs()))
                    .unwrap_or_else(|| "off".into()),
                helper_stall(cfg)
                    .map(|d| format!("{}s", d.as_secs()))
                    .unwrap_or_else(|| "off".into()),
                if t.ephemeral_system.is_some() {
                    "set"
                } else {
                    "not set"
                }
            ),
        ),
        ("timeouts", {
            let base = cfg
                .settings
                .base
                .as_ref()
                .map(|(b, _)| b.clone())
                .or_else(|| target.as_ref().map(|t| t.base.clone()))
                .unwrap_or_default();
            let limits = t.timeouts.for_base(&base);
            format!(
                "reply must start within {}s (request_timeout), a stream stalls after {}s \
                     without an event (stream_idle_timeout)",
                limits.request.as_secs(),
                limits.stream_idle.as_secs()
            )
        }),
        (
            "output",
            format!(
                "{} tokens per reply ({})",
                t.max_output_tokens, t.max_output_from
            ),
        ),
        (
            "window",
            match &t.compression {
                Some(policy) => format!(
                    "{} tokens ({}); compresses at {} with a summary by {}",
                    t.context_window,
                    t.context_from,
                    trigger_text(policy, t.context_window, t.max_output_tokens),
                    t.compression_model.as_deref().unwrap_or("the main model")
                ),
                None => format!(
                    "{} tokens ({}); compression off",
                    t.context_window, t.context_from
                ),
            },
        ),
    ];
    let caching = match (&target, t.prompt_cache) {
        (_, false) => "off (prompt_caching = off)".to_string(),
        (Some(target), true) => format!(
            "{}; cache lifetime {} in chats ({}), 5m for one-shot runs",
            oscar_providers::caching(target),
            t.cache_ttl.label(),
            t.cache_ttl_from
        ),
        (None, true) => "on".to_string(),
    };
    lines.push(("caching", caching));
    let target = target.map(|t| t.with_custom(cfg.settings.custom.as_ref().map(|c| c.wire())));
    let reasoning = match (
        t.reasoning,
        target.as_ref().and_then(oscar_providers::reasoning_support),
    ) {
        (None, _) => "provider default (reasoning_effort not set)".to_string(),
        (Some(effort), Some(how)) => {
            let sent = target
                .as_ref()
                .and_then(|t| oscar_providers::effort_sent(t, effort))
                .filter(|s| s != effort.as_str())
                .map(|s| format!(" (this model has no `{effort}`; sent as {s})"))
                .unwrap_or_default();
            format!("{effort} — {how}{sent}")
        }
        (Some(effort), None) => format!(
            "{effort} — ignored: Oscar knows no reasoning setting for this provider and model"
        ),
    };
    let fast = match target.as_ref().map(oscar_providers::fast_support) {
        Some(Ok(how)) if t.fast => format!("on from the start (fast_mode) — {how}"),
        Some(Ok(how)) => format!("off; /fast turns it on — {how}"),
        Some(Err(why)) => format!("not offered: {why}"),
        None => "not offered".to_string(),
    };
    lines.push(("fast", fast));
    let native = crate::config::native_search_on(&cfg.home);
    let search = match target.as_ref().map(oscar_providers::native_search_support) {
        Some(Ok(how)) if native => format!("the provider's own (web_search_native) — {how}"),
        Some(Ok(how)) => format!("Oscar's web_search tool; web_search_native = on uses {how}"),
        Some(Err(why)) if native => format!("web_search_native is on, but {why}"),
        _ => "Oscar's web_search tool".to_string(),
    };
    lines.push(("web search", search));
    lines.push((
        "reasoning",
        format!(
            "{reasoning}; shown in the full-screen chat: {}",
            if t.show_reasoning_tui { "yes" } else { "no" }
        ),
    ));
    for note in t.notes {
        lines.push(("  note", note));
    }
    lines
}

/// What `/reasoning [arg]` asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReasoningCommand {
    /// No argument: say how things stand.
    Status,
    /// `show` / `hide`.
    Show(bool),
    /// A level (`none` … `max`), or `default` (the configured one).
    Effort(Option<ReasoningEffort>),
    Default,
    /// `<level> save`: set it here and write it to config.toml.
    Save(ReasoningEffort),
}

pub fn parse_reasoning(arg: Option<&str>) -> Result<ReasoningCommand, String> {
    let Some(arg) = arg.map(str::trim).filter(|a| !a.is_empty()) else {
        return Ok(ReasoningCommand::Status);
    };
    let words: Vec<String> = arg
        .split_whitespace()
        .map(str::to_ascii_lowercase)
        .collect();
    let unknown = || {
        format!(
            "unknown reasoning setting '{arg}': use {}, default, show or hide (add `save` after \
             a level to keep it)",
            ReasoningEffort::NAMES
        )
    };
    match words.as_slice() {
        [one] => match one.as_str() {
            "show" | "on" => Ok(ReasoningCommand::Show(true)),
            "hide" | "off" => Ok(ReasoningCommand::Show(false)),
            "default" | "reset" => Ok(ReasoningCommand::Default),
            other => ReasoningEffort::parse(other)
                .map(|e| ReasoningCommand::Effort(Some(e)))
                .ok_or_else(unknown),
        },
        [level, save] if matches!(save.as_str(), "save" | "--save" | "--global" | "-g") => {
            ReasoningEffort::parse(level)
                .map(ReasoningCommand::Save)
                .ok_or_else(unknown)
        }
        _ => Err(unknown()),
    }
}

/// Write `effort` to config.toml as `reasoning_effort` (`/reasoning <level>
/// save`); where it went, or why not.
pub fn save_reasoning(home: &std::path::Path, effort: ReasoningEffort) -> Result<String, String> {
    let mut file = crate::config::FileConfig::load(home)?.unwrap_or_default();
    file.connectors
        .insert("reasoning_effort".into(), effort.as_str().into());
    file.save(home).map(|p| p.display().to_string())
}

/// The line `/reasoning <level> save` answers with.
pub fn saved_note(effort: ReasoningEffort, shown: bool, saved: Result<String, String>) -> String {
    match saved {
        Ok(path) => format!(
            "{}\nsaved as reasoning_effort in {path}",
            reasoning_status(Some(effort), shown)
        ),
        Err(why) => format!(
            "{}\nnot saved: {why}",
            reasoning_status(Some(effort), shown)
        ),
    }
}

/// How reasoning stands, for `/reasoning` with no argument.
pub fn reasoning_status(effort: Option<ReasoningEffort>, shown: bool) -> String {
    format!(
        "reasoning effort {} · shown: {}\n/reasoning <none|minimal|low|medium|high|xhigh|max|default> \
         sets it for this chat (add `save` to keep it); /reasoning show|hide shows or hides the \
         model's reasoning.",
        effort.map_or("not set (the provider's default)".to_string(), |e| e
            .to_string()),
        if shown { "yes" } else { "no" }
    )
}

/// `/fast [on|off]` for a chat on `target` where priority processing is
/// now `on`: the new state and what to say.
pub fn fast_command(arg: Option<&str>, on: bool, target: Option<&Target>) -> (bool, String) {
    let support = target
        .map(oscar_providers::fast_support)
        .unwrap_or_else(|| Err("no provider configured".into()));
    match arg.map(|a| a.trim().to_ascii_lowercase()).as_deref() {
        None | Some("") | Some("status") => (
            on,
            match (on, support) {
                (true, Ok(how)) => {
                    format!("priority processing is on — {how}. /fast off stops it.")
                }
                (false, Ok(how)) => {
                    format!("priority processing is off; /fast on asks for it — {how}.")
                }
                (_, Err(why)) => format!("priority processing is not offered here: {why}."),
            },
        ),
        Some("on" | "fast" | "priority" | "true" | "yes") => match support {
            Ok(how) => (
                true,
                format!("priority processing on from the next request — {how}."),
            ),
            Err(why) => (false, format!("/fast not turned on: {why}.")),
        },
        Some("off" | "normal" | "false" | "no") => (
            false,
            "priority processing off: requests go at normal speed.".to_string(),
        ),
        Some(other) => (
            on,
            format!("unknown /fast setting `{other}`: use on or off"),
        ),
    }
}

/// One line about a compression, for the chats and the gateways.
pub fn compress_note(report: &oscar_core::CompressReport) -> String {
    if report.not_smaller {
        return format!(
            "Left the conversation as it was: a summary came out no shorter than the messages it \
             would replace (about {} tokens now).",
            report.tokens_before
        );
    }
    if !report.compressed {
        return format!(
            "Nothing to compress yet: the conversation is short (about {} tokens).",
            report.tokens_before
        );
    }
    let how = if report.summarized {
        format!("{} earlier messages are now a summary", report.replaced)
    } else if report.replaced > 0 {
        format!(
            "the summary could not be written, so {} earlier messages were left out",
            report.replaced
        )
    } else {
        "the summary could not be written, so long tool outputs were shortened".to_string()
    };
    format!(
        "Compressed the conversation: {how} (about {} → {} tokens).",
        report.tokens_before, report.tokens_after
    )
}

/// A short note for the loop's own events (compression, the output limit,
/// the turn budget), in the words every surface shows; `None` for the rest.
pub fn event_note(event: &oscar_core::AgentEvent) -> Option<String> {
    use oscar_core::AgentEvent;
    Some(match event {
        AgentEvent::ContextCompressed {
            summarized: true,
            replaced,
            tokens_before,
            tokens_after,
            ..
        } => format!(
            "context compressed: {replaced} earlier messages summarised (about {tokens_before} → \
             {tokens_after} tokens)"
        ),
        AgentEvent::ContextCompressed {
            elided_tool_outputs,
            replaced,
            ..
        } => format!(
            "context compressed without a summary ({elided_tool_outputs} tool output(s) \
             shortened{})",
            if *replaced > 0 {
                format!(", {replaced} earlier messages left out")
            } else {
                String::new()
            }
        ),
        AgentEvent::OutputTruncated {
            tool_call: true,
            limit,
            ..
        } => format!(
            "a tool call was cut off at the {limit}-token output limit; not run, the model was \
             asked to split the work"
        ),
        AgentEvent::OutputTruncated {
            continued: true,
            limit,
            ..
        } => format!("the reply reached the {limit}-token output limit; continuing it"),
        AgentEvent::OutputTruncated { limit, .. } => {
            format!("the reply reached the {limit}-token output limit and stops there")
        }
        AgentEvent::TurnBudget {
            stopped: false,
            used,
            max,
        } => format!("{used} of {max} steps used; the model was asked to wrap up"),
        AgentEvent::TurnBudget {
            stopped: true, max, ..
        } => {
            format!("stopped after {max} steps, the limit for one turn; say \"continue\" to go on")
        }
        _ => return None,
    })
}

/// How full the context window is, for status lines (`42%`).
/// When `policy` compresses a `window` whose replies may take
/// `max_output` tokens: the share, and when the room kept for a reply moves
/// the trigger below it, the tokens and why (`49% (126,976 tokens: 128,000
/// stay free for the reply)`).
pub fn trigger_text(policy: &CompressionPolicy, window: u64, max_output: u32) -> String {
    let share = policy.share();
    let trigger = policy.trigger_tokens(u64::from(max_output));
    let nominal = (window as f64 * share) as u64;
    if window == 0 || trigger >= nominal {
        return format!("{:.0}%", share * 100.0);
    }
    format!(
        "{}% ({} tokens: {} stay free for the reply; {:.0}% when replies are capped lower, \
         max_output_tokens)",
        trigger.saturating_mul(100) / window,
        thousands(trigger),
        thousands(u64::from(max_output)),
        share * 100.0
    )
}

/// `1234567` as `1,234,567`.
fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// How full the window is, its size first: `25k · 3%`.
pub fn context_label(estimate: u64, window: Option<u64>) -> Option<String> {
    let window = window.filter(|w| *w > 0)?;
    Some(format!(
        "{} · {}%",
        oscar_tui::short_count(estimate),
        (estimate.saturating_mul(100) / window).min(999)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use oscar_testkit::http::{FakeServer, Response};

    #[test]
    fn the_trigger_text_says_when_the_reply_room_moves_it() {
        let policy = CompressionPolicy::for_window(1_000_000);
        assert_eq!(trigger_text(&policy, 1_000_000, 384_000), "50%");
        // 256k at 75%, but 128k kept free for a reply: about half.
        let policy = CompressionPolicy::for_window(256_000);
        assert_eq!(
            trigger_text(&policy, 256_000, 128_000),
            "49% (126,976 tokens: 128,000 stay free for the reply; 75% when replies are \
             capped lower, max_output_tokens)"
        );
        assert_eq!(trigger_text(&policy, 256_000, 16_384), "75%");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_000), "1,000");
    }

    #[test]
    fn reasoning_arguments_parse() {
        assert_eq!(parse_reasoning(None), Ok(ReasoningCommand::Status));
        assert_eq!(
            parse_reasoning(Some("show")),
            Ok(ReasoningCommand::Show(true))
        );
        assert_eq!(
            parse_reasoning(Some("HIDE")),
            Ok(ReasoningCommand::Show(false))
        );
        assert_eq!(
            parse_reasoning(Some("high")),
            Ok(ReasoningCommand::Effort(Some(ReasoningEffort::High)))
        );
        assert_eq!(
            parse_reasoning(Some("default")),
            Ok(ReasoningCommand::Default)
        );
        assert!(parse_reasoning(Some("loud")).is_err());
    }

    #[test]
    fn compress_notes_say_what_happened() {
        let mut report = oscar_core::CompressReport {
            tokens_before: 900,
            tokens_after: 900,
            ..Default::default()
        };
        assert!(compress_note(&report).starts_with("Nothing to compress"));
        report.not_smaller = true;
        assert!(
            compress_note(&report).contains("no shorter"),
            "{}",
            compress_note(&report)
        );
        report.not_smaller = false;
        report.compressed = true;
        report.summarized = true;
        report.replaced = 40;
        report.tokens_after = 200;
        let note = compress_note(&report);
        assert!(
            note.contains("40 earlier messages are now a summary") && note.contains("900 → 200")
        );
        assert_eq!(
            context_label(50_000, Some(200_000)).as_deref(),
            Some("50k · 25%")
        );
        assert_eq!(context_label(1, None), None);
    }

    #[test]
    fn shares_read_as_fractions_or_percent() {
        assert_eq!(parse_share("0.6"), Some(0.6));
        assert_eq!(parse_share("60%"), Some(0.6));
        assert_eq!(parse_share(" 75 "), Some(0.75));
        assert_eq!(parse_share("5%"), None);
        assert_eq!(parse_share("99"), None);
        assert_eq!(parse_share("half"), None);
    }

    #[test]
    fn reasoning_levels_can_be_saved_and_fast_is_refused_where_not_offered() {
        assert_eq!(
            parse_reasoning(Some("max save")),
            Ok(ReasoningCommand::Save(ReasoningEffort::Max))
        );
        assert_eq!(
            parse_reasoning(Some("minimal")),
            Ok(ReasoningCommand::Effort(Some(ReasoningEffort::Minimal)))
        );
        assert!(parse_reasoning(Some("high later")).is_err());
        assert!(parse_reasoning(Some("loud save")).is_err());

        let openai = Target::new(
            oscar_providers::ProviderId::OpenAiCompatible,
            "gpt-4.1",
            None,
        );
        let (on, text) = fast_command(Some("on"), false, Some(&openai));
        assert!(on && text.contains("service_tier"), "{text}");
        let (on, text) = fast_command(None, true, Some(&openai));
        assert!(on && text.contains("is on"), "{text}");
        let (on, _) = fast_command(Some("off"), true, Some(&openai));
        assert!(!on);
        let other = Target::new(oscar_providers::ProviderId::OpenRouter, "x/y", None);
        let (on, text) = fast_command(Some("on"), false, Some(&other));
        assert!(!on && text.contains("not turned on"), "{text}");
        let (on, text) = fast_command(Some("turbo"), true, Some(&other));
        assert!(on && text.contains("unknown"), "{text}");
    }

    #[test]
    fn switches_read_the_usual_words() {
        assert_eq!(switch("Off"), Some(false));
        assert_eq!(switch("yes"), Some(true));
        assert_eq!(switch("maybe"), None);
    }

    /// Never called: these tests only build agents.
    struct Silent;

    #[async_trait::async_trait]
    impl Provider for Silent {
        fn name(&self) -> &str {
            "silent"
        }

        async fn complete(
            &self,
            _request: oscar_core::CompletionRequest,
            _sink: oscar_core::DeltaSink,
        ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
            Err(oscar_core::ProviderError::Transport {
                provider: "silent".into(),
                message: "no request is made".into(),
            })
        }
    }

    type Built = Agent<Silent, oscar_core::tool::Registry, oscar_core::AlwaysAllow>;

    /// A model whose window is known for its family: 128,000 tokens, with
    /// an output cap of 16,384.
    const MODEL: &str = "gpt-4o";

    fn agent() -> Built {
        Agent::new(
            Silent,
            oscar_core::tool::Registry::new(),
            oscar_core::AlwaysAllow,
            MODEL,
            "system",
            oscar_core::ToolContext::new(std::path::PathBuf::from("/")),
        )
    }

    /// [`MODEL`] on an OpenAI-compatible endpoint on this machine, with
    /// `config` as the home's config.toml.
    fn cfg_in(home: &std::path::Path, config: &str) -> Cfg {
        cfg_at(home, config, "http://127.0.0.1:9/v1")
    }

    /// [`cfg_in`] with the endpoint at `base`.
    fn cfg_at(home: &std::path::Path, config: &str, base: &'static str) -> Cfg {
        std::fs::write(home.join("config.toml"), config).unwrap();
        let file = crate::config::FileConfig::load(home).unwrap();
        let env = |name: &str| match name {
            "OPENAI_API_KEY" => Some("sk-not-used".to_string()),
            "OPENAI_BASE_URL" => Some(base.to_string()),
            "OSCAR_MODEL" => Some(MODEL.to_string()),
            _ => None,
        };
        let settings = crate::config::Settings::resolve(
            home,
            &crate::config::Flags::default(),
            &env,
            file.as_ref(),
            &crate::config::Credentials::default(),
        )
        .unwrap();
        Cfg {
            home: home.to_path_buf(),
            workspace: home.to_path_buf(),
            db: home.join("state.db"),
            settings,
            main: None,
            approve: crate::ApproveMode::Auto,
            approve_source: crate::config::Source::Default,
            sandbox: crate::SandboxMode::Host,
            sandbox_source: crate::config::Source::Default,
            allow_home_workspace: None,
            tool_flags: Vec::new(),
            max_turns: None,
        }
    }

    /// The settings `names` give (as the environment or config.toml would).
    fn settings_of(
        pairs: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> {
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| *k == name)
                .map(|(_, v)| v.to_string())
        }
    }

    /// The prompt tokens at which `agent` compresses; `None` when it never
    /// does.
    fn trigger(agent: &Built) -> Option<u64> {
        agent.context_pressure().map(|(_, at)| at)
    }

    /// How the surfaces built with [`guard`] are paced: an editor like a
    /// chat, the HTTP API and scheduled jobs with nobody watching.
    const GUARDED: [Pace; 2] = [Pace::Chat, Pace::Unattended];

    #[test]
    fn agents_built_with_guard_compress_where_a_chat_does() {
        let home = oscar_testkit::TempDir::new("tuning-guard");
        let cfg = cfg_in(&home, "");
        let get = settings_of(&[]);
        let chat = applied(
            agent(),
            &cfg,
            &Tuning::resolve(&cfg, MODEL, Pace::Chat, &get),
        );
        assert_eq!(chat.compression().unwrap().context_window, Some(128_000));
        assert_eq!(trigger(&chat), Some(96_000));
        for pace in GUARDED {
            let tuning = Tuning::resolve(&cfg, MODEL, pace, &get);
            assert_eq!(tuning.context_window, 128_000, "{pace:?}");
            let built = guarded(agent(), &cfg, &tuning);
            let policy = built.compression().expect("compression is on");
            assert_eq!(policy.context_window, Some(128_000), "{pace:?}");
            assert_eq!(policy.threshold, None, "{pace:?}");
            // Three quarters of the window, not the 6,000 tokens of a
            // policy that knows no window.
            assert_eq!(trigger(&built), Some(96_000), "{pace:?}");
            assert_eq!(trigger(&built), trigger(&chat), "{pace:?}");
        }
        // An agent nobody configured does not compress at all.
        assert_eq!(trigger(&agent()), None);
    }

    #[test]
    fn a_configured_window_and_threshold_reach_agents_built_with_guard() {
        let home = oscar_testkit::TempDir::new("tuning-guard-configured");
        let cfg = cfg_in(&home, "");
        let get = settings_of(&[
            ("OSCAR_CONTEXT_WINDOW", "200000"),
            ("OSCAR_COMPRESSION_THRESHOLD", "60%"),
        ]);
        let chat = applied(
            agent(),
            &cfg,
            &Tuning::resolve(&cfg, MODEL, Pace::Chat, &get),
        );
        assert_eq!(trigger(&chat), Some(120_000));
        for pace in GUARDED {
            let built = guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &get));
            let policy = built.compression().expect("compression is on");
            assert_eq!(policy.context_window, Some(200_000), "{pace:?}");
            assert_eq!(policy.threshold, Some(0.6), "{pace:?}");
            assert_eq!(trigger(&built), Some(120_000), "{pace:?}");
        }

        // A window of 512,000 tokens and more compresses at half.
        let get = settings_of(&[("OSCAR_CONTEXT_WINDOW", "1000000")]);
        for pace in GUARDED {
            let built = guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &get));
            assert_eq!(trigger(&built), Some(500_000), "{pace:?}");
        }

        // The model's own table wins over the settings for every model.
        let label = cfg.settings.provider_label().unwrap();
        let cfg = cfg_in(
            &home,
            &format!(
                "[models.\"{label}:{MODEL}\"]\ncontext_window = 64000\n\
                 compression_threshold = \"50%\"\n"
            ),
        );
        let get = settings_of(&[("OSCAR_CONTEXT_WINDOW", "200000")]);
        for pace in GUARDED {
            let built = guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &get));
            assert_eq!(trigger(&built), Some(32_000), "{pace:?}");
        }
    }

    #[test]
    fn agents_built_with_guard_send_what_a_chat_sends() {
        let home = oscar_testkit::TempDir::new("tuning-guard-call");
        // OpenAI's own endpoint: the one that takes priority processing.
        const OPENAI: &str = "https://api.openai.com/v1";
        let cfg = cfg_at(&home, "", OPENAI);
        // Nothing configured: the model's own output cap, no level asked.
        let get = settings_of(&[]);
        for pace in GUARDED {
            let call =
                guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &get)).call_settings();
            assert_eq!(call.max_output_tokens, 16_384, "{pace:?}");
            assert_eq!(call.reasoning, None, "{pace:?}");
            assert!(call.prompt_cache, "{pace:?}");
        }

        let get = settings_of(&[
            ("OSCAR_MAX_OUTPUT_TOKENS", "8000"),
            ("OSCAR_REASONING_EFFORT", "high"),
            ("OSCAR_TEXT_VERBOSITY", "low"),
            ("OSCAR_PROMPT_CACHING", "off"),
            ("OSCAR_FAST_MODE", "on"),
        ]);
        let chat = applied(
            agent(),
            &cfg,
            &Tuning::resolve(&cfg, MODEL, Pace::Chat, &get),
        )
        .call_settings();
        assert!(chat.fast, "priority processing is offered here");
        for pace in GUARDED {
            let tuning = Tuning::resolve(&cfg, MODEL, pace, &get);
            let call = guarded(agent(), &cfg, &tuning).call_settings();
            assert_eq!(call.max_output_tokens, 8_000, "{pace:?}");
            assert_eq!(call.reasoning, Some(ReasoningEffort::High), "{pace:?}");
            assert_eq!(call.verbosity, Some(oscar_core::Verbosity::Low));
            assert!(!call.prompt_cache && call.fast, "{pace:?}");
            // All of it as `apply_for` sets it at the same pace, and as a
            // chat has it but for how long prompts stay cached (an hour in
            // a conversation a person paces, five minutes otherwise).
            assert_eq!(call, applied(agent(), &cfg, &tuning).call_settings());
            assert_eq!(
                CallSettings {
                    cache_ttl: chat.cache_ttl,
                    ..call
                },
                chat,
                "{pace:?}"
            );
        }
        assert_eq!(chat.cache_ttl, CacheTtl::Long);
        let api = guarded(
            agent(),
            &cfg,
            &Tuning::resolve(&cfg, MODEL, Pace::Unattended, &get),
        );
        assert_eq!(api.call_settings().cache_ttl, CacheTtl::Short);

        // The model's own table reaches them too.
        let label = cfg.settings.provider_label().unwrap();
        let cfg = cfg_at(
            &home,
            &format!(
                "[models.\"{label}:{MODEL}\"]\nmax_output_tokens = 4000\n\
                 reasoning_effort = \"low\"\n"
            ),
            OPENAI,
        );
        for pace in GUARDED {
            let call =
                guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &get)).call_settings();
            assert_eq!(call.max_output_tokens, 4_000, "{pace:?}");
            assert_eq!(call.reasoning, Some(ReasoningEffort::Low), "{pace:?}");
        }
    }

    #[test]
    fn the_output_cap_is_kept_free_of_the_window_as_in_a_chat() {
        let home = oscar_testkit::TempDir::new("tuning-guard-reserve");
        let cfg = cfg_in(&home, "");
        // A cap of 64,000 on a window of 200,000 leaves less room than
        // three quarters of the window: 200,000 - 64,000 - 1,024.
        let get = settings_of(&[
            ("OSCAR_CONTEXT_WINDOW", "200000"),
            ("OSCAR_MAX_OUTPUT_TOKENS", "64000"),
        ]);
        let chat = applied(
            agent(),
            &cfg,
            &Tuning::resolve(&cfg, MODEL, Pace::Chat, &get),
        );
        assert_eq!(trigger(&chat), Some(134_976));
        // And a small cap on a small window more than the default would.
        let small = settings_of(&[
            ("OSCAR_CONTEXT_WINDOW", "32768"),
            ("OSCAR_MAX_OUTPUT_TOKENS", "4096"),
        ]);
        for pace in GUARDED {
            let built = guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &get));
            assert_eq!(trigger(&built), Some(134_976), "{pace:?}");
            let built = guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &small));
            assert_eq!(trigger(&built), Some(24_576), "{pace:?}");
        }
    }

    #[test]
    fn guard_leaves_the_turn_budget_to_the_surface() {
        let home = oscar_testkit::TempDir::new("tuning-guard-turns");
        let cfg = cfg_in(&home, "");
        let get = settings_of(&[("OSCAR_MAX_TURNS", "7")]);
        for pace in GUARDED {
            let tuning = Tuning::resolve(&cfg, MODEL, pace, &get);
            // The HTTP API keeps the budget an agent starts with, a
            // scheduled job its own.
            assert_eq!(
                guarded(agent(), &cfg, &tuning).max_turns(),
                DEFAULT_MAX_TURNS,
                "{pace:?}"
            );
            let job = guarded(agent().with_max_turns(30), &cfg, &tuning);
            assert_eq!(job.max_turns(), 30, "{pace:?}");
            assert_eq!(applied(agent(), &cfg, &tuning).max_turns(), 7);
        }
        // Nobody watches the API or a job: the strict repeat guard there,
        // the forgiving one in an editor, whatever else is the same.
        let none = settings_of(&[]);
        let policy = |pace| {
            guarded(agent(), &cfg, &Tuning::resolve(&cfg, MODEL, pace, &none))
                .loop_policy()
                .clone()
        };
        assert!(policy(Pace::Chat).attended);
        assert!(!policy(Pace::Unattended).attended);
    }

    #[test]
    fn settings_that_cannot_be_used_are_noted_at_every_pace() {
        let home = oscar_testkit::TempDir::new("tuning-notes");
        let cfg = cfg_in(&home, "");
        let get = settings_of(&[
            ("OSCAR_COMPRESSION_THRESHOLD", "banana"),
            ("OSCAR_MAX_OUTPUT_TOKENS", "lots"),
        ]);
        for pace in [Pace::Chat, Pace::Attended, Pace::Unattended] {
            let tuning = Tuning::resolve(&cfg, MODEL, pace, &get);
            assert!(
                tuning
                    .notes
                    .iter()
                    .any(|n| n.starts_with("compression_threshold `banana` is not a share")),
                "{pace:?}: {:?}",
                tuning.notes
            );
            assert!(
                tuning
                    .notes
                    .iter()
                    .any(|n| n.starts_with("max_output_tokens `lots` is not a number")),
                "{pace:?}: {:?}",
                tuning.notes
            );
            // And the defaults are used instead.
            let built = guarded(agent(), &cfg, &tuning);
            assert_eq!(trigger(&built), Some(96_000), "{pace:?}");
            assert_eq!(built.call_settings().max_output_tokens, 16_384);
        }
    }

    /// A conversation switched to a model of another provider.
    fn on_another_provider(cfg: &Cfg) -> Cfg {
        let mut other = cfg.settings.clone();
        other.provider = Some((
            oscar_providers::ProviderId::OpenRouter,
            crate::config::Source::Flag("model command"),
        ));
        other.model = Some((
            "vendor/second".to_string(),
            crate::config::Source::Flag("model command"),
        ));
        cfg.on_model(other)
    }

    #[test]
    fn a_model_named_without_a_provider_stays_on_the_main_provider() {
        let home = oscar_testkit::TempDir::new("tuning-main-provider");
        let cfg = cfg_in(&home, "");
        let main = cfg.settings.provider_label().unwrap();
        let turn = on_another_provider(&cfg);
        assert_eq!(
            turn.settings.provider_label().as_deref(),
            Some("openrouter")
        );
        assert_eq!(turn.main_settings().provider_label(), Some(main.clone()));
        assert_eq!(turn.main_settings().model_id(), Some(MODEL));

        // A side task's model (`approval_model = "judge"`).
        let judge = crate::side_models::settings_for(&turn, "judge", "approval_model").unwrap();
        assert_eq!(judge.provider_label(), Some(main.clone()));
        assert_eq!(judge.model_id(), Some("judge"));
        assert_eq!(judge.base, cfg.settings.base, "the main endpoint");
        // The same named with the main provider.
        let named = format!("{main}:judge");
        let judge = crate::side_models::settings_for(&turn, &named, "approval_model").unwrap();
        assert_eq!(judge.provider_label(), Some(main.clone()));
        // With nothing configured the judge is the main provider's too
        // (its cheap model, else the main model), not the conversation's.
        let (model, _) = crate::approvals::judge_model(&turn).unwrap();
        let judge = crate::side_models::settings_for(&turn, &model, "approval_model").unwrap();
        assert_eq!(judge.provider_label(), Some(main.clone()));
        // A scheduled job's own model, and what an MCP server may ask of.
        let job = crate::cron_cmd::settings_for(&turn, "job-model").unwrap();
        assert_eq!(job.provider_label(), Some(main.clone()));
        assert_eq!(job.model_id(), Some("job-model"));

        // Switched again, the main one is still the one configured; made
        // the main one (`/model … --global`), it is.
        let again = on_another_provider(&turn);
        assert_eq!(again.main_settings().provider_label(), Some(main));
        let global = cfg.with_main(turn.settings.clone());
        assert_eq!(
            global.main_settings().provider_label().as_deref(),
            Some("openrouter")
        );
        let judge = crate::side_models::settings_for(&global, "judge", "approval_model").unwrap();
        assert_eq!(judge.provider_label().as_deref(), Some("openrouter"));
    }

    #[test]
    fn compression_turned_off_leaves_agents_built_with_guard_without_it() {
        let home = oscar_testkit::TempDir::new("tuning-guard-off");
        let cfg = cfg_in(&home, "");
        let get = settings_of(&[("OSCAR_COMPRESSION", "off")]);
        let chat = applied(
            agent(),
            &cfg,
            &Tuning::resolve(&cfg, MODEL, Pace::Chat, &get),
        );
        assert!(chat.compression().is_none());
        for pace in GUARDED {
            let tuning = Tuning::resolve(&cfg, MODEL, pace, &get);
            assert!(tuning.compression.is_none(), "{pace:?}");
            let built = guarded(agent(), &cfg, &tuning);
            assert!(built.compression().is_none(), "{pace:?}");
            assert_eq!(trigger(&built), None, "{pace:?}");
        }
    }

    /// The ChatGPT plan's Codex backend at a fake server whose model list
    /// is `models`, read into the home's cache as Oscar reads it.
    fn codex_cfg(home: &std::path::Path, models: serde_json::Value) -> (Cfg, FakeServer) {
        let body = serde_json::json!({ "models": models }).to_string();
        let server = FakeServer::start(move |_| Response::json(200, body.clone()));
        let url = server.url().to_string();
        let provider = oscar_providers::ProviderId::parse("openai-codex").unwrap();
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(oscar_providers::catalog(
                provider,
                Some(&url),
                Some("token"),
                Some(&home.join("cache")),
                true,
            ));
        std::fs::write(
            home.join("config.toml"),
            "provider = \"openai-codex\"\nmodel = \"gpt-6.2-sol\"\n",
        )
        .unwrap();
        let file = crate::config::FileConfig::load(home).unwrap();
        let env = |name: &str| (name == "OPENAI_CODEX_BASE_URL").then(|| url.clone());
        let settings = crate::config::Settings::resolve(
            home,
            &crate::config::Flags::default(),
            &env,
            file.as_ref(),
            &crate::config::Credentials::default(),
        )
        .unwrap();
        let mut cfg = cfg_in(home, "");
        cfg.settings = settings;
        (cfg, server)
    }

    #[test]
    fn the_codex_backend_uses_the_plans_windows_not_the_apis() {
        let home = oscar_testkit::TempDir::new("tuning-codex");
        let (cfg, _server) = codex_cfg(
            &home,
            serde_json::json!([
                {"slug": "gpt-6.2-sol", "context_window": 500_000, "max_context_window": 872_000},
                {"slug": "gpt-5.5", "context_window": 272_000, "max_context_window": 272_000},
            ]),
        );
        let none = settings_of(&[]);
        let resolve = |model: &str, get: &dyn Fn(&str) -> Option<String>| {
            Tuning::resolve(&cfg, model, Pace::Chat, get)
        };

        // The standard window from the account's list, and what the larger
        // one would be.
        let standard = resolve("gpt-6.2-sol", &none);
        assert_eq!(standard.context_window, 500_000);
        assert!(
            standard.context_from.contains("model list")
                && standard.context_from.contains("allows 872000"),
            "{}",
            standard.context_from
        );
        // Three quarters of it: the reply is counted apart, so none of the
        // window is kept free for it.
        let built = applied(agent(), &cfg, &standard);
        assert_eq!(trigger(&built), Some(375_000));

        // Asked for: the larger window, compressed at half.
        let extended = settings_of(&[("OSCAR_CODEX_CONTEXT", "extended")]);
        let large = resolve("gpt-6.2-sol", &extended);
        assert_eq!(large.context_window, 872_000);
        assert!(
            large.context_from.contains("extended"),
            "{}",
            large.context_from
        );
        assert_eq!(trigger(&applied(agent(), &cfg, &large)), Some(436_000));

        // A model the list does not extend keeps its window and says so.
        let capped = resolve("gpt-5.5", &extended);
        assert_eq!(capped.context_window, 272_000);
        assert!(
            capped.context_from.contains("no extended window"),
            "{}",
            capped.context_from
        );

        // A model the list leaves out: the plan's usual window, not the
        // 1,050,000 of OpenAI's API.
        let unlisted = resolve("gpt-6-luna", &none);
        assert_eq!(unlisted.context_window, 272_000);
        assert!(unlisted.context_from.contains("usual window"));

        // A window set by hand still wins, and a wrong value is named.
        let set = settings_of(&[
            ("OSCAR_CONTEXT_WINDOW", "300000"),
            ("OSCAR_CODEX_CONTEXT", "huge"),
        ]);
        let by_hand = resolve("gpt-6.2-sol", &set);
        assert_eq!(by_hand.context_window, 300_000);
        assert!(
            by_hand
                .notes
                .iter()
                .any(|n| n.contains("codex_context `huge`")),
            "{:?}",
            by_hand.notes
        );
    }
}

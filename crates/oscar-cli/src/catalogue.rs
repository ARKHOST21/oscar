//! The models.dev catalogue in Oscar: prices for cost tracking (`/cost`,
//! `/usage`, `!usage`, the footer after each reply) and context windows and
//! output limits for `tuning`.
//!
//! - The cached copy (`$OSCAR_HOME/cache/models-dev.json`) is read once per
//!   process; prices come from it first, then from the built-in table.
//! - When it is older than a day (or missing), a refresh starts in the
//!   background as an agent is built; a turn never waits for it. A failed
//!   refresh keeps the old copy and is not retried for an hour.
//! - Only setups that talk to a hosted provider fetch it: a provider on
//!   this machine (a local server) stays offline.
//! - `models_dev = "off"` turns all of it off (built-in tables only).
//!   `OSCAR_MODELS_DEV_URL` points the fetch elsewhere (a mirror, a test).

use crate::config::Settings;
use crate::connectors::Lookup;
use oscar_providers::models_dev::{self, Catalogue, Entry};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

/// Not asked again for this long after a failed refresh.
const RETRY_AFTER: Duration = Duration::from_secs(3600);

/// Whether the catalogue is used (`models_dev`, default on).
pub fn enabled(home: &Path) -> bool {
    match Lookup::load(home).get("OSCAR_MODELS_DEV") {
        None => true,
        Some(raw) => !matches!(
            raw.trim().to_ascii_lowercase().as_str(),
            "off" | "false" | "no" | "0" | "disabled"
        ),
    }
}

/// Where the catalogue is fetched from.
pub fn url() -> String {
    std::env::var("OSCAR_MODELS_DEV_URL")
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| models_dev::URL.to_string())
}

fn cache_dir(home: &Path) -> PathBuf {
    home.join("cache")
}

/// The Oscar home a catalogue was read for, and the catalogue (if any).
type Loaded = Option<(PathBuf, Option<Arc<Catalogue>>)>;

/// The catalogue this process uses, per Oscar home.
fn memory() -> &'static RwLock<Loaded> {
    static MEMORY: std::sync::OnceLock<RwLock<Loaded>> = std::sync::OnceLock::new();
    MEMORY.get_or_init(|| RwLock::new(None))
}

/// The cached catalogue (read from disk once per process), however old.
pub fn current(home: &Path) -> Option<Arc<Catalogue>> {
    if let Ok(slot) = memory().read()
        && let Some((at, catalogue)) = slot.as_ref()
        && at == home
    {
        return catalogue.clone();
    }
    let loaded = Catalogue::load(&cache_dir(home)).map(Arc::new);
    if let Ok(mut slot) = memory().write() {
        *slot = Some((home.to_path_buf(), loaded.clone()));
    }
    loaded
}

fn remember(home: &Path, catalogue: Catalogue) {
    if let Ok(mut slot) = memory().write() {
        *slot = Some((home.to_path_buf(), Some(Arc::new(catalogue))));
    }
}

/// What the catalogue says about `model` on the configured provider, and
/// which entry said it. `None` when it is off, missing or silent.
pub fn lookup(home: &Path, settings: &Settings, model: &str) -> Option<(String, Entry)> {
    if !enabled(home) {
        return None;
    }
    let base = settings.base.as_ref().map(|(b, _)| b.as_str());
    current(home)?.lookup(settings.provider_id(), base, model)
}

/// The note a model picker shows next to a catalogue entry: the lab that
/// makes it and its context window (from the provider's list, else the
/// catalogue), e.g. `Z.ai · 200k window`. On the Codex backend, the
/// plan's window and the larger one `codex_context = "extended"` gives
/// (`OpenAI · 272k window · 872k extended`). Empty when nothing is known.
pub fn model_note(
    home: &Path,
    provider: oscar_providers::ProviderId,
    base: Option<&str>,
    entry: &oscar_providers::ModelEntry,
) -> String {
    use oscar_providers::codex_windows;
    let codex = provider.spec().codex_backend;
    let context = if codex {
        // Not the API's window from the catalogue: the plan's.
        codex_windows::standard(&entry.id, entry.context)
    } else {
        entry.context.or_else(|| {
            if !enabled(home) {
                return None;
            }
            current(home)?
                .lookup(Some(provider), base, &entry.id)
                .and_then(|(_, e)| e.context)
        })
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(lab) = oscar_providers::maker(&entry.id) {
        parts.push(lab.to_string());
    }
    if let Some(context) = context.filter(|c| *c >= 1000) {
        parts.push(format!("{}k window", context / 1000));
    }
    if codex
        && let Some(extended) = codex_windows::extended(&entry.id, entry.context, entry.max_context)
    {
        parts.push(format!("{}k extended", extended / 1000));
    }
    parts.join(" · ")
}

/// Use the catalogue's prices for every cost from now on (process-wide).
pub fn install(home: &Path, settings: &Settings) {
    if !enabled(home) {
        oscar_core::set_price_source(None);
        return;
    }
    let home = home.to_path_buf();
    let provider = settings.provider_id();
    let base = settings.base.as_ref().map(|(b, _)| b.clone());
    oscar_core::set_price_source(Some(Arc::new(move |model: &str| {
        current(&home)?
            .lookup(provider, base.as_deref(), model)
            .and_then(|(_, entry)| entry.price)
    })));
}

/// Whether this setup fetches at all: on, and talking to a hosted
/// provider.
fn fetches(home: &Path, settings: &Settings) -> bool {
    enabled(home) && settings.provider_id().is_some() && !local(settings)
}

/// Whether the model runs on this machine: a local provider on its default
/// address, or any provider pointed at a loopback address.
fn local(settings: &Settings) -> bool {
    settings.provider_id().is_some_and(|p| {
        p.spec().group == oscar_providers::Group::Local
            && settings
                .base
                .as_ref()
                .is_none_or(|(b, _)| oscar_providers::registry::is_loopback(b))
    }) || settings
        .base
        .as_ref()
        .is_some_and(|(b, _)| oscar_providers::registry::is_loopback(b))
}

/// The refresh in flight, or when the last one failed.
fn refreshing() -> &'static Mutex<(bool, Option<Instant>)> {
    static STATE: std::sync::OnceLock<Mutex<(bool, Option<Instant>)>> = std::sync::OnceLock::new();
    STATE.get_or_init(|| Mutex::new((false, None)))
}

/// Start a background refresh when the cached copy is missing or older
/// than a day. Returns at once; never more than one refresh at a time.
pub fn ensure_fresh(home: &Path, settings: &Settings) {
    if !fetches(home, settings) {
        return;
    }
    if current(home).is_some_and(|c| !c.is_stale()) {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    {
        let Ok(mut state) = refreshing().lock() else {
            return;
        };
        let recently_failed = state.1.is_some_and(|at| at.elapsed() < RETRY_AFTER);
        if state.0 || recently_failed {
            return;
        }
        state.0 = true;
    }
    let home = home.to_path_buf();
    runtime.spawn(async move {
        let outcome = models_dev::refresh(&cache_dir(&home), &url()).await;
        let failed = match outcome {
            Ok(catalogue) => {
                tracing::debug!(
                    models = catalogue.models(),
                    "models.dev catalogue refreshed"
                );
                remember(&home, catalogue);
                None
            }
            Err(e) => {
                tracing::debug!("models.dev catalogue not refreshed: {e}");
                Some(Instant::now())
            }
        };
        if let Ok(mut state) = refreshing().lock() {
            *state = (false, failed);
        }
    });
}

/// Start a background fetch of the provider's own model list (cached in
/// `$OSCAR_HOME/cache`, as the full-screen chat and `/model` fetch it)
/// at most once a day per process: it says which models the provider
/// still has, so a retired built-in model is skipped, and which take
/// images. Not for a model on this machine: a local server's list says
/// neither, and one that serves a request at a time would make the turn
/// wait. Returns at once.
pub fn ensure_provider_list(home: &Path, settings: &Settings) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let Some(provider) = settings.provider_id() else {
        return;
    };
    if local(settings) {
        return;
    }
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    {
        let Ok(mut last) = LAST.lock() else {
            return;
        };
        if last.is_some_and(|at| at.elapsed() < Duration::from_secs(24 * 3600)) {
            return;
        }
        *last = Some(Instant::now());
    }
    let base = settings.base.as_ref().map(|(b, _)| b.clone());
    let key = settings.key().map(str::to_string);
    let cache = cache_dir(home);
    runtime.spawn(async move {
        let list = oscar_providers::catalog(
            provider,
            base.as_deref(),
            key.as_deref(),
            Some(&cache),
            false,
        )
        .await;
        tracing::debug!(source = ?list.source, models = list.entries.len(), "provider model list");
    });
}

/// Fetch now (`oscar model catalogue --refresh`).
pub async fn refresh_now(home: &Path) -> Result<Arc<Catalogue>, String> {
    let catalogue = models_dev::refresh(&cache_dir(home), &url()).await?;
    remember(home, catalogue);
    current(home).ok_or_else(|| "the catalogue was fetched but could not be read back".into())
}

fn age(catalogue: &Catalogue) -> String {
    let secs = catalogue.age().as_secs();
    match secs {
        0..=89 => "just now".into(),
        90..=5399 => format!("{} min ago", secs.div_ceil(60)),
        5400..=172_799 => format!("{}h ago", secs / 3600),
        _ => format!("{} days ago", secs / 86_400),
    }
}

/// The price line for Claude Code as the model: a plan when it signs in
/// with the subscription; otherwise whoever the sign-in set in the
/// environment or in Claude Code's own settings bills (Oscar has no price
/// for Claude Code's model names there).
///
/// `sign_in` is read from the environment of whoever asks (`oscar doctor`,
/// `oscar model catalogue`), and the line says so: what a session's turns
/// were billed to is recorded with the session (`oscar usage`).
fn claude_code_price(sign_in: oscar_providers::claude_code::SignIn) -> String {
    const FROM_HERE: &str = "as Claude Code signs in when Oscar is started from here";
    match sign_in.source() {
        Some(source) if !sign_in.is_subscription() => format!(
            "billed where {source} points Claude Code, not to your Claude plan: costs show \
             as unknown, never as free ({FROM_HERE})"
        ),
        _ => format!(
            "none per token: included in your Claude plan, whose usage limits apply \
             ({FROM_HERE})"
        ),
    }
}

/// One price line: per million tokens, and where it came from.
pub fn price_line(home: &Path, settings: &Settings, model: &str) -> String {
    if settings
        .provider_id()
        .is_some_and(|p| p.id() == oscar_providers::claude_code::ID)
    {
        return claude_code_price(oscar_providers::claude_code::SignIn::detect());
    }
    let from_catalogue = lookup(home, settings, model)
        .and_then(|(from, entry)| entry.price.map(|p| (format!("models.dev: {from}"), p)));
    let found = from_catalogue
        .or_else(|| oscar_core::builtin_price(model).map(|p| ("built-in table".to_string(), p)));
    match found {
        Some((from, p)) => format!(
            "{} in · {} out · {} cached · {} cache write per million tokens ({from})",
            oscar_core::format_rate(p.input),
            oscar_core::format_rate(p.output),
            oscar_core::format_rate(p.cached_input),
            oscar_core::format_rate(p.cache_write),
        ),
        None => "unknown for this model: costs show as unknown, never as free".into(),
    }
}

/// The `doctor` lines: the catalogue and the configured model's prices.
pub fn report(home: &Path, settings: &Settings) -> Vec<(&'static str, String)> {
    let state = if !enabled(home) {
        "off (models_dev = off): built-in prices and limits only".to_string()
    } else {
        match current(home) {
            Some(c) => format!(
                "models.dev: {} models from {} providers, fetched {}{}",
                c.models(),
                c.providers(),
                age(&c),
                if c.is_stale() {
                    " (a refresh starts with the next chat or gateway turn)"
                } else {
                    "; refreshed daily in the background"
                }
            ),
            None if fetches(home, settings) => {
                "models.dev: not fetched yet (fetched in the background when a chat or gateway \
                 starts; `oscar model catalogue --refresh` fetches it now); built-in tables \
                 until then"
                    .to_string()
            }
            None => "models.dev: not fetched (a local provider stays offline; `oscar model \
                     catalogue --refresh` fetches it); built-in tables"
                .to_string(),
        }
    };
    let mut lines = vec![("catalogue", state)];
    if let Some(model) = settings.model_id() {
        lines.push(("prices", price_line(home, settings, model)));
    }
    lines
}

/// `oscar model catalogue [--refresh] [model]`.
pub async fn command(
    home: &Path,
    settings: &Settings,
    refresh: bool,
    model: Option<String>,
) -> anyhow::Result<()> {
    if refresh {
        match refresh_now(home).await {
            Ok(c) => println!(
                "fetched {}: {} models from {} providers",
                url(),
                c.models(),
                c.providers()
            ),
            Err(e) => anyhow::bail!("could not fetch {}: {e}", url()),
        }
    }
    for (label, line) in report(home, settings) {
        if label != "prices" {
            println!("{label:<11} {line}");
        }
    }
    let Some(model) = model.or_else(|| settings.model_id().map(str::to_string)) else {
        return Ok(());
    };
    println!("model       {}", crate::visible_inline(&model));
    match lookup(home, settings, &model) {
        Some((from, entry)) => {
            let n = |v: Option<u64>| v.map_or("not listed".to_string(), |n| format!("{n} tokens"));
            println!("window      {} (models.dev: {from})", n(entry.context));
            println!("output      {} (models.dev: {from})", n(entry.max_output));
        }
        None => println!("window      not in the catalogue"),
    }
    println!("prices      {}", price_line(home, settings, &model));
    Ok(())
}

#[cfg(test)]
mod model_note_tests {
    use super::model_note;
    use oscar_providers::{ApiMode, ModelEntry, ProviderId};

    #[test]
    fn claude_codes_price_follows_how_it_signs_in() {
        use oscar_providers::claude_code::{Origin, SignIn};
        let plan = super::claude_code_price(SignIn::Subscription);
        assert!(plan.contains("included in your Claude plan"), "{plan}");
        assert_eq!(
            super::claude_code_price(SignIn::SubscriptionToken(Origin::Environment)),
            plan
        );
        let key = super::claude_code_price(SignIn::ApiKey(Origin::Environment));
        assert!(
            key.contains("ANTHROPIC_API_KEY") && key.contains("not to your Claude plan"),
            "{key}"
        );
        assert!(
            super::claude_code_price(SignIn::Bedrock(Origin::Environment))
                .contains("CLAUDE_CODE_USE_BEDROCK")
        );
        let helper = super::claude_code_price(SignIn::KeyHelper);
        assert!(
            helper.contains("the apiKeyHelper in Claude Code's settings.json")
                && helper.contains("not to your Claude plan"),
            "{helper}"
        );
    }

    fn entry(id: &str, context: Option<u64>) -> ModelEntry {
        ModelEntry {
            id: id.into(),
            mode: ApiMode::ChatCompletions,
            tools: None,
            vision: None,
            context,
            max_output: None,
            max_context: None,
            apis: Vec::new(),
        }
    }

    #[test]
    fn names_the_lab_and_the_window() {
        let home = oscar_testkit::TempDir::new("model-note");
        let provider = ProviderId::parse("opencode-go").unwrap();
        assert_eq!(
            model_note(&home, provider, None, &entry("glm-5.3", Some(200_000))),
            "Z.ai · 200k window"
        );
        assert_eq!(
            model_note(&home, provider, None, &entry("kimi-k3", None)),
            "Moonshot AI"
        );
        assert_eq!(
            model_note(&home, provider, None, &entry("beam-free", None)),
            ""
        );
    }

    #[test]
    fn a_codex_model_shows_the_plans_windows() {
        let home = oscar_testkit::TempDir::new("model-note-codex");
        let codex = ProviderId::parse("openai-codex").unwrap();
        let listed = |id: &str, context, max_context| ModelEntry {
            max_context,
            ..entry(id, context)
        };
        let note = |e: &ModelEntry| model_note(&home, codex, None, e);
        assert_eq!(
            note(&listed("gpt-6.2-sol", Some(500_000), Some(872_000))),
            "OpenAI · 500k window · 872k extended"
        );
        assert_eq!(
            note(&listed("gpt-5.5", Some(272_000), Some(272_000))),
            "OpenAI · 272k window"
        );
        // Without the account's list: the plan's usual windows.
        assert_eq!(
            note(&entry("gpt-6-sol", None)),
            "OpenAI · 272k window · 900k extended"
        );
        assert_eq!(note(&entry("gpt-5.5", None)), "OpenAI · 272k window");
    }
}

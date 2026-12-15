//! Token cost estimation.
//!
//! Prices are per million tokens, USD. They come from, in order:
//!
//! 1. a price source the caller installs with [`set_price_source`] (the CLI
//!    installs one backed by the models.dev catalogue it keeps in
//!    `$OSCAR_HOME/cache`, so prices follow the providers);
//! 2. the built-in table below, for the main model families, used offline
//!    and before the catalogue was ever fetched.
//!
//! An unknown model costs `None`, not zero: pretending a cost is free is
//! worse than admitting it is unknown.

#![forbid(unsafe_code)]

use crate::message::Usage;
use std::sync::{Arc, RwLock};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    pub cached_input: f64,
    /// Input written to the prompt cache (Anthropic: 1.25 × input for the
    /// five-minute cache). Providers that cache on their own charge the
    /// plain input price.
    pub cache_write: f64,
}

impl Price {
    /// What `usage` costs. `hour_write` is the price of input written to
    /// the one-hour cache: no price source lists it, [`cost_usd`] knows it.
    pub fn cost(&self, usage: Usage, hour_write: f64) -> f64 {
        let written = usage.cache_write_tokens;
        // The hour's writes are a part of the writes, never more.
        let hour = usage.cache_write_1h_tokens.min(written);
        let uncached = usage
            .prompt_tokens
            .saturating_sub(usage.cached_tokens)
            .saturating_sub(written) as f64;
        // Every write at the write price, and what an hour costs above it
        // on top: where the two prices are one, or no write was for an
        // hour, that adds exactly nothing and the sum is what it always was.
        (uncached * self.input
            + usage.cached_tokens as f64 * self.cached_input
            + written as f64 * self.cache_write
            + hour as f64 * (hour_write - self.cache_write)
            + usage.completion_tokens as f64 * self.output)
            / 1_000_000.0
    }
}

/// A lookup the caller installs: the price of a model id, when it knows one.
pub type PriceSource = dyn Fn(&str) -> Option<Price> + Send + Sync;

fn source() -> &'static RwLock<Option<Arc<PriceSource>>> {
    static SOURCE: std::sync::OnceLock<RwLock<Option<Arc<PriceSource>>>> =
        std::sync::OnceLock::new();
    SOURCE.get_or_init(|| RwLock::new(None))
}

/// Consult `lookup` before the built-in table for every price from now on
/// (`None` removes it). Process-wide: the CLI installs one at start.
pub fn set_price_source(lookup: Option<Arc<PriceSource>>) {
    if let Ok(mut slot) = source().write() {
        *slot = lookup;
    }
}

/// The price of `model`: the installed source's, else the built-in table's.
pub fn price_for(model: &str) -> Option<Price> {
    let installed = source().read().ok().and_then(|s| s.clone());
    installed
        .and_then(|lookup| lookup(model))
        .or_else(|| builtin_price(model))
}

/// Per million tokens: input, output, cached input. Cache writes cost the
/// input price (Claude's are computed separately).
type Row = (&'static str, f64, f64, f64);

/// The main non-Claude families, by exact id. A dated snapshot
/// (`gpt-4.1-2026-01-02`) or a `-latest`/`-preview` alias resolves to its
/// row; a different model that merely shares a prefix (`gpt-5.5` and
/// `gpt-5`) does not, and stays unknown until the catalogue knows it.
const TABLE: &[Row] = &[
    ("gpt-5", 1.25, 10.0, 0.125),
    ("gpt-5-codex", 1.25, 10.0, 0.125),
    ("gpt-5-chat", 1.25, 10.0, 0.125),
    ("gpt-5-mini", 0.25, 2.0, 0.025),
    ("gpt-5-nano", 0.05, 0.40, 0.005),
    ("gpt-4.1", 2.0, 8.0, 0.5),
    ("gpt-4.1-mini", 0.4, 1.6, 0.1),
    ("gpt-4.1-nano", 0.1, 0.4, 0.025),
    ("gpt-4o", 2.5, 10.0, 1.25),
    ("gpt-4o-mini", 0.15, 0.6, 0.075),
    ("o1", 15.0, 60.0, 7.5),
    ("o3", 2.0, 8.0, 0.5),
    ("o3-mini", 1.1, 4.4, 0.55),
    ("o4-mini", 1.1, 4.4, 0.275),
    ("gemini-2.5-pro", 1.25, 10.0, 0.31),
    ("gemini-2.5-flash", 0.30, 2.50, 0.075),
    ("gemini-2.5-flash-lite", 0.10, 0.40, 0.025),
    ("deepseek-chat", 0.28, 0.42, 0.028),
    ("deepseek-reasoner", 0.28, 0.42, 0.028),
    ("grok-4", 3.0, 15.0, 0.75),
    ("grok-code-fast-1", 0.20, 1.50, 0.02),
];

/// The built-in price of `model`, without the installed source. Ids are
/// matched in the forms routers and clouds use (`anthropic/claude-…`,
/// `us.anthropic.claude-…-v1:0`, `models/gemini-…`).
pub fn builtin_price(model: &str) -> Option<Price> {
    let lower = model.trim().to_ascii_lowercase();
    if let Some(price) = claude_price(&lower) {
        return Some(price);
    }
    let bare = lower.rsplit('/').next().unwrap_or_default();
    TABLE.iter().find_map(|(id, input, output, cached)| {
        same_model(bare, id).then_some(Price {
            input: *input,
            output: *output,
            cached_input: *cached,
            cache_write: *input,
        })
    })
}

/// `model` is `id`, a dated snapshot of it, or an alias of it.
fn same_model(model: &str, id: &str) -> bool {
    let Some(rest) = model.strip_prefix(id) else {
        return false;
    };
    match rest.strip_prefix('-') {
        None => rest.is_empty(),
        Some(suffix) => {
            suffix.starts_with(|c: char| c.is_ascii_digit())
                || ["latest", "preview", "exp"]
                    .iter()
                    .any(|alias| suffix.starts_with(alias))
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Family {
    Opus,
    Sonnet,
    Haiku,
    Fable,
}

/// A Claude id's family and version (`major * 10 + minor`; `None` when the
/// id names no version, as in `claude-sonnet`).
fn claude_version(model: &str) -> Option<(Family, Option<u32>)> {
    let at = model.find("claude-")?;
    let id = model[at..]
        .split(['@', ':', '['])
        .next()
        .unwrap_or_default()
        .replace('.', "-");
    let parts: Vec<&str> = id.split('-').skip(1).collect();
    let number = |s: Option<&&str>| {
        s.filter(|s| !s.is_empty() && s.len() <= 2 && s.chars().all(|c| c.is_ascii_digit()))
            .and_then(|s| s.parse::<u32>().ok())
    };
    let family = |s: &str| match s {
        "opus" => Some(Family::Opus),
        "sonnet" => Some(Family::Sonnet),
        "haiku" => Some(Family::Haiku),
        "fable" | "mythos" => Some(Family::Fable),
        _ => None,
    };
    // `claude-3-5-haiku`: the version comes first.
    if let Some(major) = number(parts.first()) {
        let minor = number(parts.get(1));
        let name = if minor.is_some() {
            parts.get(2)
        } else {
            parts.get(1)
        };
        return Some((family(name?)?, Some(major * 10 + minor.unwrap_or(0).min(9))));
    }
    let family = family(parts.first()?)?;
    let version =
        number(parts.get(1)).map(|major| major * 10 + number(parts.get(2)).unwrap_or(0).min(9));
    Some((family, version))
}

/// Anthropic's first-party prices. Cache reads differ by model; five-minute
/// cache writes are 1.25 × input everywhere (an hour's: [`hour_write`]).
fn claude_price(model: &str) -> Option<Price> {
    let (family, version) = claude_version(model)?;
    let (input, output, cached) = match (family, version) {
        (Family::Fable, Some(52..)) | (Family::Fable, None) => (8.0, 40.0, 0.20),
        (Family::Fable, Some(51)) => (10.0, 50.0, 0.25),
        (Family::Fable, Some(_)) => (10.0, 50.0, 1.0),
        (Family::Opus, Some(55..)) => (4.0, 20.0, 0.20),
        (Family::Opus, Some(45..)) | (Family::Opus, None) => (5.0, 25.0, 0.5),
        (Family::Opus, Some(_)) => (15.0, 75.0, 1.5),
        (Family::Sonnet, Some(55..)) => (2.0, 10.0, 0.10),
        (Family::Sonnet, Some(50..)) => (2.0, 10.0, 0.20),
        (Family::Sonnet, _) => (3.0, 15.0, 0.3),
        // Up to 100K prompt tokens; longer prompts cost more.
        (Family::Haiku, Some(55..)) => (0.10, 0.50, 0.01),
        (Family::Haiku, Some(45..)) | (Family::Haiku, None) => (1.0, 5.0, 0.1),
        (Family::Haiku, Some(35..)) => (0.8, 4.0, 0.08),
        (Family::Haiku, Some(_)) => (0.25, 1.25, 0.03),
    };
    Some(Price {
        input,
        output,
        cached_input: cached,
        cache_write: input * 1.25,
    })
}

/// The price of input written to the one-hour cache. Anthropic bills it at
/// 2 × input (the five-minute cache at 1.25 ×), and the price sources list
/// one write price, the five-minute one: Claude's is computed here, from
/// whichever input price is in use. Another model has one write price.
fn hour_write(model: &str, price: &Price) -> f64 {
    if is_claude(model) {
        price.input * 2.0
    } else {
        price.cache_write
    }
}

/// `model` is one of Anthropic's, by its id: any of them, also a family the
/// built-in table does not know yet and a source prices. The same test
/// decides which models a router gets cache markers for.
fn is_claude(model: &str) -> bool {
    let id = model.trim().to_ascii_lowercase();
    id.starts_with("anthropic/") || id.contains("claude")
}

/// `Some(cost)` when the model is known, `None` otherwise.
pub fn cost_usd(model: &str, usage: Usage) -> Option<f64> {
    price_for(model).map(|p| p.cost(usage, hour_write(model, &p)))
}

pub fn format_usd(cost: f64) -> String {
    if cost < 0.01 {
        format!("${cost:.4}")
    } else {
        format!("${cost:.2}")
    }
}

/// A price per million tokens, for reports (`$3`, `$0.30`, `$0.075`).
pub fn format_rate(rate: f64) -> String {
    if rate == rate.trunc() {
        format!("${rate:.0}")
    } else if rate >= 0.1 {
        format!("${rate:.2}")
    } else {
        let text = format!("${rate:.4}");
        text.trim_end_matches('0').to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(p: u64, c: u64, cached: u64) -> Usage {
        Usage {
            prompt_tokens: p,
            completion_tokens: c,
            cached_tokens: cached,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
        }
    }

    #[test]
    fn cache_writes_cost_more_than_plain_input_on_claude() {
        let plain = cost_usd("claude-sonnet", usage(1_000_000, 0, 0)).unwrap();
        let written = cost_usd(
            "claude-sonnet",
            Usage {
                cache_write_tokens: 1_000_000,
                ..usage(1_000_000, 0, 0)
            },
        )
        .unwrap();
        assert!((written - plain * 1.25).abs() < 1e-9);
        // Elsewhere a write is ordinary input.
        let gpt = cost_usd(
            "gpt-4.1",
            Usage {
                cache_write_tokens: 1_000_000,
                ..usage(1_000_000, 0, 0)
            },
        )
        .unwrap();
        assert!((gpt - 2.0).abs() < 1e-9);
    }

    #[test]
    fn an_hour_in_the_cache_costs_twice_the_input_on_claude() {
        let written = |hour: u64| Usage {
            cache_write_tokens: 1_000_000,
            cache_write_1h_tokens: hour,
            ..usage(1_000_000, 0, 0)
        };
        // Sonnet 4.5 at $3 input: five minutes 1.25 ×, an hour 2 ×.
        let five = cost_usd("claude-sonnet-4-5", written(0)).unwrap();
        let hour = cost_usd("claude-sonnet-4-5", written(1_000_000)).unwrap();
        assert!((five - 3.75).abs() < 1e-9, "{five}");
        assert!((hour - 6.0).abs() < 1e-9, "{hour}");
        // A turn of both: each part at its own price.
        let mixed = cost_usd("claude-sonnet-4-5", written(400_000)).unwrap();
        assert!((mixed - (0.6 * 3.75 + 0.4 * 6.0)).abs() < 1e-9, "{mixed}");
        // The same model as routers name it.
        let routed = cost_usd("anthropic/claude-sonnet-4.5", written(1_000_000)).unwrap();
        assert!((routed - 6.0).abs() < 1e-9, "{routed}");
        // The hour's writes are part of the writes: no token is priced twice.
        let over = cost_usd("claude-sonnet-4-5", written(5_000_000)).unwrap();
        assert!((over - 6.0).abs() < 1e-9, "{over}");
        // A model with one write price pays it for every write.
        let gpt = cost_usd("gpt-4.1", written(1_000_000)).unwrap();
        assert!((gpt - 2.0).abs() < 1e-9, "{gpt}");
        // No price, no cost.
        assert_eq!(cost_usd("some-local-model", written(1_000_000)), None);
    }

    #[test]
    fn a_model_with_one_write_price_costs_the_same_to_the_last_digit() {
        // Counts whose sum, taken in two parts, rounds differently: the
        // cost recorded for such a model must not move at all.
        let spent = |hour: u64| Usage {
            prompt_tokens: 132_998,
            completion_tokens: 16_234,
            cached_tokens: 66_864,
            cache_write_tokens: 35_223,
            cache_write_1h_tokens: hour,
        };
        let p = builtin_price("deepseek-chat").unwrap();
        let before = (30_911.0 * p.input
            + 66_864.0 * p.cached_input
            + 35_223.0 * p.input
            + 16_234.0 * p.output)
            / 1_000_000.0;
        assert_eq!(cost_usd("deepseek-chat", spent(0)), Some(before));
        assert_eq!(cost_usd("deepseek-chat", spent(4_136)), Some(before));
        assert_eq!(cost_usd("deepseek-chat", spent(35_223)), Some(before));
    }

    #[test]
    fn usage_without_hour_writes_costs_what_it_did() {
        let spent = Usage {
            prompt_tokens: 123_457,
            completion_tokens: 6_789,
            cached_tokens: 100_003,
            cache_write_tokens: 20_011,
            cache_write_1h_tokens: 0,
        };
        let p = builtin_price("claude-opus-4-8").unwrap();
        let before = (3_443.0 * p.input
            + 100_003.0 * p.cached_input
            + 20_011.0 * p.cache_write
            + 6_789.0 * p.output)
            / 1_000_000.0;
        assert_eq!(cost_usd("claude-opus-4-8", spent), Some(before));
    }

    #[test]
    fn known_model_has_a_price() {
        let cost = cost_usd("claude-sonnet-4-5", usage(1_000_000, 0, 0)).unwrap();
        assert!((cost - 3.0).abs() < 1e-9);
    }

    #[test]
    fn unknown_model_is_unknown_not_free() {
        assert_eq!(cost_usd("some-local-model", usage(1000, 1000, 0)), None);
    }

    #[test]
    fn cached_tokens_use_the_cache_price() {
        let full = cost_usd("claude-sonnet", usage(1_000_000, 0, 0)).unwrap();
        let cached = cost_usd("claude-sonnet", usage(1_000_000, 0, 1_000_000)).unwrap();
        assert!(cached < full);
        assert!((cached - 0.3).abs() < 1e-9);
    }

    #[test]
    fn dated_snapshot_resolves_by_family() {
        assert!(price_for("gpt-4.1-2026-01-02").is_some());
        assert!(price_for("gpt-4.1-mini-2026-01-02").is_some());
    }

    #[test]
    fn claude_prices_follow_the_generation() {
        let input = |model: &str| builtin_price(model).map(|p| (p.input, p.output));
        // Opus 4.5 and later cost a third of the first Opus generations.
        assert_eq!(input("claude-opus-4-5-20251101"), Some((5.0, 25.0)));
        assert_eq!(input("claude-opus-4-8"), Some((5.0, 25.0)));
        assert_eq!(input("claude-opus-5-5"), Some((4.0, 20.0)));
        assert_eq!(input("claude-opus-4-1-20250805"), Some((15.0, 75.0)));
        assert_eq!(input("claude-3-opus-20240229"), Some((15.0, 75.0)));
        assert_eq!(input("claude-sonnet-5-5"), Some((2.0, 10.0)));
        assert_eq!(input("anthropic/claude-sonnet-4.6"), Some((3.0, 15.0)));
        assert_eq!(input("claude-haiku-4-5"), Some((1.0, 5.0)));
        assert_eq!(input("claude-3-5-haiku-latest"), Some((0.8, 4.0)));
        assert_eq!(input("claude-haiku-5-5"), Some((0.1, 0.5)));
        assert_eq!(input("claude-fable-5-2"), Some((8.0, 40.0)));
        assert_eq!(input("claude-mythos-5-1"), Some((10.0, 50.0)));
        assert_eq!(
            input("us.anthropic.claude-opus-4-1-20250805-v1:0"),
            Some((15.0, 75.0))
        );
        // Cache reads differ by model; writes are 1.25 × input.
        let opus = builtin_price("claude-opus-5-5").unwrap();
        assert!((opus.cached_input - 0.2).abs() < 1e-9);
        assert!((opus.cache_write - 5.0).abs() < 1e-9);
    }

    #[test]
    fn a_shared_prefix_is_not_the_same_model() {
        assert!(builtin_price("gpt-5").is_some());
        assert!(builtin_price("gpt-5-2025-08-07").is_some());
        assert!(builtin_price("openai/gpt-5-mini").is_some());
        assert_eq!(builtin_price("gpt-5.5"), None);
        assert_eq!(builtin_price("o3-pro"), None);
        assert_eq!(builtin_price("gpt-4o-mini").map(|p| p.input), Some(0.15));
    }

    #[test]
    fn an_installed_source_wins_and_falls_back_to_the_table() {
        // A model id no other test uses: the source is process-wide.
        set_price_source(Some(Arc::new(|model: &str| match model {
            "catalogue-only-model-x" => Some(Price {
                input: 1.0,
                output: 2.0,
                cached_input: 0.5,
                cache_write: 1.0,
            }),
            "claude-sonnet-catalogue-x" | "anthropic/claude-catalogue-y-7" => Some(Price {
                input: 10.0,
                output: 50.0,
                cached_input: 1.0,
                cache_write: 12.5,
            }),
            _ => None,
        })));
        assert_eq!(
            price_for("catalogue-only-model-x").map(|p| p.output),
            Some(2.0)
        );
        // An hour's cache writes follow the source's input price too, also
        // for a family of Claude the built-in table has never heard of.
        let written = Usage {
            cache_write_tokens: 1_000_000,
            cache_write_1h_tokens: 1_000_000,
            ..usage(1_000_000, 0, 0)
        };
        assert_eq!(builtin_price("anthropic/claude-catalogue-y-7"), None);
        for id in [
            "claude-sonnet-catalogue-x",
            "anthropic/claude-catalogue-y-7",
        ] {
            let hour = cost_usd(id, written).unwrap();
            assert!((hour - 20.0).abs() < 1e-9, "{id}: {hour}");
        }
        assert!(price_for("gpt-4.1").is_some(), "the table still answers");
        set_price_source(None);
        assert_eq!(price_for("catalogue-only-model-x"), None);
    }

    #[test]
    fn rates_print_short() {
        assert_eq!(format_rate(3.0), "$3");
        assert_eq!(format_rate(0.3), "$0.30");
        assert_eq!(format_rate(0.075), "$0.075");
        assert_eq!(format_rate(1.25), "$1.25");
    }
}

//! Context windows on the ChatGPT plan's Codex backend.
//!
//! The Codex backend holds a model to a smaller window than OpenAI's API
//! gives the same model. The account's model list names each model's
//! standard `context_window` (272,000 tokens for most) and, for some, a
//! larger `max_context_window` the backend also accepts. Oscar uses the
//! standard window unless `codex_context = "extended"` asks for the larger
//! one, at most [`EXTENDED_CAP`]. Both come from the account's list; the
//! tables here only stand in when that list cannot be read.
//!
//! The window counts what is sent; the backend takes no output cap and
//! counts the reply apart from it.

/// The most an extended window is given, whatever the list allows.
pub const EXTENDED_CAP: u64 = 900_000;

/// What some agents append to a model name to ask for the extended window
/// (`gpt-6.2-sol-900k`). No model the backend knows has it.
pub const VARIANT_SUFFIX: &str = "-900k";

/// Standard windows from OpenAI's Codex list (December 2026), used when the
/// account's list cannot be read. The longest name that matches wins, so
/// `gpt-5.4-mini` beats `gpt-5.4` and `gpt-5`.
const STANDARD: &[(&str, u64)] = &[
    ("gpt-6.2-astra", 272_000),
    ("gpt-6.2-sol", 500_000),
    ("gpt-6.1-sol", 500_000),
    ("gpt-6.1-terra", 500_000),
    ("gpt-6-astra", 272_000),
    ("gpt-6-sol", 272_000),
    ("gpt-6-luna", 272_000),
    ("gpt-5.6-sol", 272_000),
    ("gpt-5.6-terra", 272_000),
    ("gpt-5.6-luna", 272_000),
    ("gpt-daybreak-blue-latest", 272_000),
    ("gpt-5.5", 272_000),
    ("gpt-5.4-mini", 272_000),
    ("gpt-5.4", 272_000),
    ("gpt-5.3-codex-spark", 128_000),
    ("gpt-5.3-codex", 272_000),
    ("gpt-5.2-codex", 272_000),
    ("gpt-5.2", 272_000),
    ("gpt-5.1-codex-max", 272_000),
    ("gpt-5.1-codex-mini", 272_000),
    ("gpt-5", 272_000),
];

/// Models known to accept the extended window, used when the account's list
/// does not give both windows. Their dated snapshots
/// (`gpt-6-sol-2026-11-20`) count for those in [`SNAPSHOT_BASES`].
const EXTENDED_MODELS: &[&str] = &[
    "gpt-6.2-sol",
    "gpt-6.2-astra",
    "gpt-6.1-sol",
    "gpt-6.1-terra",
    "gpt-6-astra",
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
    "gpt-daybreak-blue-latest",
    "gpt-5.4",
];

const SNAPSHOT_BASES: &[&str] = &[
    "gpt-6-sol",
    "gpt-6-luna",
    "gpt-5.6-sol",
    "gpt-5.6-terra",
    "gpt-5.6-luna",
];

/// Without both windows from the list, a model known to take the extended
/// window gets it only when its standard window is unknown or at least this
/// (and below [`EXTENDED_CAP`]).
const STANDARD_FLOOR: u64 = 272_000;

/// The model's name without a `vendor/` part, in lower case.
fn bare(model: &str) -> String {
    model
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// `slug` is `key`, or `key` followed by a separator (`gpt-5.4-pro`,
/// `gpt-6-sol-2026-11-20`).
fn names(key: &str, slug: &str) -> bool {
    slug.strip_prefix(key)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['-', '.', ':', '@']))
}

/// A dated snapshot of `base`: `base-YYYY-MM-DD`.
fn snapshot_of(base: &str, slug: &str) -> bool {
    let Some(date) = slug
        .strip_prefix(base)
        .and_then(|rest| rest.strip_prefix('-'))
    else {
        return false;
    };
    let bytes = date.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, b)| match i {
            4 | 7 => *b == b'-',
            _ => b.is_ascii_digit(),
        })
}

fn known_extended(slug: &str) -> bool {
    EXTENDED_MODELS.contains(&slug) || SNAPSHOT_BASES.iter().any(|base| snapshot_of(base, slug))
}

/// The standard window of `model` on the Codex backend: `listed` (the
/// account list's `context_window`), else the table's for the model's
/// family. `None` when neither knows the model.
pub fn standard(model: &str, listed: Option<u64>) -> Option<u64> {
    if let Some(n) = listed.filter(|n| *n > 0) {
        return Some(n);
    }
    let slug = bare(model);
    STANDARD
        .iter()
        .filter(|(key, _)| names(key, &slug))
        .max_by_key(|(key, _)| key.len())
        .map(|(_, n)| *n)
}

/// The extended window of `model` on the Codex backend. With both windows
/// from the account's list (`listed`, `listed_max`): the larger one, at
/// most [`EXTENDED_CAP`], when it is above the standard one. Otherwise, for
/// a model known to take it whose standard window is unknown or from
/// 272,000 up to the cap: [`EXTENDED_CAP`]. `None`: the model has none.
pub fn extended(model: &str, listed: Option<u64>, listed_max: Option<u64>) -> Option<u64> {
    let listed = listed.filter(|n| *n > 0);
    if let (Some(standard), Some(max)) = (listed, listed_max.filter(|n| *n > 0)) {
        let window = max.min(EXTENDED_CAP);
        return (window > standard).then_some(window);
    }
    if !known_extended(&bare(model)) {
        return None;
    }
    listed
        .is_none_or(|n| (STANDARD_FLOOR..EXTENDED_CAP).contains(&n))
        .then_some(EXTENDED_CAP)
}

/// `model` without [`VARIANT_SUFFIX`], when it ends with it.
pub fn without_variant_suffix(model: &str) -> Option<&str> {
    let trimmed = model.trim();
    let cut = trimmed.len().checked_sub(VARIANT_SUFFIX.len())?;
    let (head, tail) = (trimmed.get(..cut)?, trimmed.get(cut..)?);
    (tail.eq_ignore_ascii_case(VARIANT_SUFFIX) && !head.is_empty()).then_some(head)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_gives_the_standard_window_and_the_table_stands_in() {
        assert_eq!(standard("gpt-6-sol", Some(272_000)), Some(272_000));
        assert_eq!(standard("gpt-6.2-sol", None), Some(500_000));
        assert_eq!(standard("openai/GPT-6-Luna", None), Some(272_000));
        // The most specific name wins over its family.
        assert_eq!(standard("gpt-5.4-mini", None), Some(272_000));
        assert_eq!(standard("gpt-5.3-codex-spark", None), Some(128_000));
        assert_eq!(standard("gpt-5.3-codex", None), Some(272_000));
        // A `-pro` model and a dated snapshot follow their family.
        assert_eq!(standard("gpt-6.2-sol-pro", None), Some(500_000));
        assert_eq!(standard("gpt-6-sol-2026-11-20", None), Some(272_000));
        // A name that only starts like one in the table is not it.
        assert_eq!(standard("gpt-6-solar", None), None);
        assert_eq!(standard("gpt-7-nova", None), None);
        assert_eq!(standard("gpt-6-sol", Some(0)), Some(272_000));
    }

    #[test]
    fn the_extended_window_follows_the_list_and_stops_at_the_cap() {
        // Both windows listed: the larger, capped.
        assert_eq!(
            extended("gpt-6.2-sol", Some(500_000), Some(872_000)),
            Some(872_000)
        );
        assert_eq!(
            extended("gpt-6-astra", Some(272_000), Some(1_000_000)),
            Some(900_000)
        );
        // A model the list does not extend gets none, whatever the table says.
        assert_eq!(extended("gpt-6-sol", Some(272_000), Some(272_000)), None);
        // A new model the list extends gets one with no table entry.
        assert_eq!(
            extended("gpt-6.3-nova", Some(400_000), Some(860_000)),
            Some(860_000)
        );
        // No list: the models known to take it.
        assert_eq!(extended("gpt-6.1-terra", None, None), Some(900_000));
        assert_eq!(extended("gpt-6-sol-2026-11-20", None, None), Some(900_000));
        assert_eq!(extended("openai/gpt-5.4", None, None), Some(900_000));
        assert_eq!(extended("gpt-5.5", None, None), None);
        assert_eq!(extended("gpt-5.4-mini", None, None), None);
        assert_eq!(extended("gpt-6-sol-2026-11", None, None), None);
        // Only the standard window listed: known models from 272,000 up.
        assert_eq!(extended("gpt-6-sol", Some(272_000), None), Some(900_000));
        assert_eq!(extended("gpt-6-sol", Some(128_000), None), None);
        assert_eq!(extended("gpt-6-sol", Some(900_000), None), None);
    }

    #[test]
    fn the_variant_suffix_comes_off() {
        assert_eq!(
            without_variant_suffix("gpt-6.2-sol-900k"),
            Some("gpt-6.2-sol")
        );
        assert_eq!(
            without_variant_suffix(" gpt-6-sol-900K "),
            Some("gpt-6-sol")
        );
        assert_eq!(without_variant_suffix("gpt-6.2-sol"), None);
        assert_eq!(without_variant_suffix("-900k"), None);
        assert_eq!(without_variant_suffix("é-900k"), Some("é"));
    }
}

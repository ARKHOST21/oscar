//! What OpenCode Go's models take as a reasoning setting, from Go's own
//! model list (`GET https://opencode.ai/zen/go/v1/models`, each model's
//! `capabilities.reasoning`; models.dev's `reasoning_options` for
//! `opencode-go` say the same): the effort levels a model accepts, and
//! whether its thinking switches off and on.
//!
//! Go passes the setting to the model's own API, which may refuse a level
//! it does not know, so Oscar sends only what a model lists: the level
//! asked for when listed, else the nearest one it has. A model with no
//! levels and no switch here (MiMo, Step) is sent nothing, as is one this
//! list does not know yet; Claude models on Go keep Claude's own thinking
//! settings ([`crate::limits::Claude`]).
//!
//! Each API carries it its own way: chat completions as `reasoning_effort`,
//! the messages API as `output_config.effort` (and `thinking: disabled` or
//! `adaptive` for the switch), the Responses API as `reasoning.effort`.

use oscar_core::ReasoningEffort::{self, High, Low, Max, Medium, Minimal, None, Xhigh};
use serde_json::{Value, json};

/// One model's reasoning setting on Go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reasoning {
    /// The effort levels it accepts, lowest first; empty when it has none.
    pub efforts: &'static [ReasoningEffort],
    /// Its thinking switches off (`thinking: disabled`) and on
    /// (`thinking: adaptive`) on the messages API.
    pub toggle: bool,
}

const fn levels(efforts: &'static [ReasoningEffort]) -> Reasoning {
    Reasoning {
        efforts,
        toggle: false,
    }
}

const fn switch(efforts: &'static [ReasoningEffort]) -> Reasoning {
    Reasoning {
        efforts,
        toggle: true,
    }
}

/// Go's list as of 2026-12-07. A model not here is sent nothing.
const MODELS: &[(&str, Reasoning)] = &[
    ("deepseek-v4.1-flash", levels(&[Low, High, Max])),
    ("deepseek-v4-pro", levels(&[High, Max])),
    ("glm-5.3", levels(&[Low, High, Max])),
    ("glm-5.3-flash", levels(&[Low, High, Max])),
    ("glm-5.4", levels(&[Low, High, Max])),
    ("kimi-k3", levels(&[Max])),
    ("kimi-k3.1-pro", levels(&[Low, High, Max])),
    ("minimax-m3", switch(&[])),
    (
        "minimax-m3.1-flash",
        levels(&[Low, Medium, High, Xhigh, Max]),
    ),
    ("minimax-m4", levels(&[Low, Medium, High, Xhigh, Max])),
    ("qwen3.7-plus", switch(&[])),
    ("qwen3.8-flash", switch(&[Low, Medium, Xhigh])),
    ("qwen3.8-max", switch(&[Low, Medium, Xhigh])),
    ("qwen4-max", switch(&[Low, High, Xhigh])),
    ("hy4", levels(&[None, High])),
    ("hy4-flash", levels(&[None, High])),
    ("beam-contributor", levels(&[Low, Medium, High, Xhigh, Max])),
    ("longcat-2.5", switch(&[])),
    ("subq-savant-1.4-free", levels(&[Low, High, Max])),
    ("gemini-4-argon", levels(&[Low, Medium, High])),
    (
        "gpt-5.6-luna",
        levels(&[None, Low, Medium, High, Xhigh, Max]),
    ),
    ("gpt-6-luna", levels(&[None, Low, Medium, High, Xhigh, Max])),
    ("grok-4.7", levels(&[Low, Medium, High, Xhigh])),
    (
        "muse-spark-1.2-contributor",
        levels(&[Minimal, Low, Medium, High, Xhigh]),
    ),
    (
        "muse-spark-1.3-contributor",
        levels(&[Minimal, Low, Medium, High, Xhigh]),
    ),
];

/// `model`'s reasoning setting on Go (`glm-5.3`, also `opencode-go/glm-5.3`),
/// or `None` when the list has no levels or switch for it.
pub fn of(model: &str) -> Option<Reasoning> {
    let model = model.trim().to_ascii_lowercase();
    let bare = model.rsplit('/').next().unwrap_or_default();
    MODELS
        .iter()
        .find(|(id, _)| *id == bare)
        .map(|(_, reasoning)| *reasoning)
}

fn rank(effort: ReasoningEffort) -> usize {
    ReasoningEffort::ALL
        .iter()
        .position(|e| *e == effort)
        .unwrap_or_default()
}

/// The level `wanted` goes as on a model accepting `efforts`: itself when
/// listed, else the nearest listed level, a tie going to the higher one
/// (`medium` among low, high and max goes as `high`). `none` on a model
/// that always thinks goes as its lowest level. `None` without levels.
pub fn nearest(efforts: &[ReasoningEffort], wanted: ReasoningEffort) -> Option<ReasoningEffort> {
    if efforts.contains(&wanted) {
        return Some(wanted);
    }
    efforts
        .iter()
        .copied()
        .min_by_key(|e| (rank(*e).abs_diff(rank(wanted)), std::cmp::Reverse(rank(*e))))
}

/// The `reasoning_effort` a chat-completions request carries for `wanted`
/// on `model`; `None` when the model lists no levels.
pub fn chat_effort(model: &str, wanted: ReasoningEffort) -> Option<ReasoningEffort> {
    nearest(of(model)?.efforts, wanted)
}

/// The `reasoning.effort` a Responses request carries for `wanted` on
/// `model`; `None` when the list does not know the model (its usual
/// mapping then applies).
pub fn responses_effort(model: &str, wanted: ReasoningEffort) -> Option<ReasoningEffort> {
    nearest(of(model)?.efforts, wanted)
}

/// The messages-API fields for `wanted` on `model`: for a model whose
/// thinking switches, `none` switches it off; else `output_config.effort`
/// at the nearest listed level; on a model with a switch and no levels,
/// any other level switches thinking on. Empty when the model has neither.
pub fn messages_fields(model: &str, wanted: ReasoningEffort) -> Vec<(&'static str, Value)> {
    let Some(reasoning) = of(model) else {
        return Vec::new();
    };
    if wanted == None && reasoning.toggle {
        return vec![("thinking", json!({"type": "disabled"}))];
    }
    if let Some(level) = nearest(reasoning.efforts, wanted) {
        return vec![("output_config", json!({"effort": level.as_str()}))];
    }
    if reasoning.toggle {
        return vec![("thinking", json!({"type": "adaptive"}))];
    }
    Vec::new()
}

/// How `wanted` reaches `model` over the messages API, in words for `oscar
/// doctor` and `/reasoning`; `None` when nothing is sent.
pub fn messages_sent(model: &str, wanted: ReasoningEffort) -> Option<String> {
    let fields = messages_fields(model, wanted);
    let (name, value) = fields.first()?;
    Some(match (*name, value["type"].as_str()) {
        ("thinking", Some("disabled")) => "none (thinking off)".to_string(),
        ("thinking", _) => "thinking on".to_string(),
        _ => value["effort"].as_str().unwrap_or_default().to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_level_goes_as_itself_or_the_nearest_the_model_lists() {
        let glm = of("glm-5.3").unwrap().efforts;
        assert_eq!(nearest(glm, Low), Some(Low));
        assert_eq!(nearest(glm, Max), Some(Max));
        assert_eq!(nearest(glm, Medium), Some(High), "a tie goes up");
        assert_eq!(nearest(glm, Xhigh), Some(Max), "a tie goes up");
        assert_eq!(nearest(glm, Minimal), Some(Low));
        assert_eq!(nearest(glm, None), Some(Low), "it always thinks");
        let kimi = of("kimi-k3").unwrap().efforts;
        for wanted in ReasoningEffort::ALL {
            assert_eq!(nearest(kimi, wanted), Some(Max), "{wanted}");
        }
        let hy = of("hy4").unwrap().efforts;
        assert_eq!(nearest(hy, None), Some(None));
        assert_eq!(nearest(hy, Minimal), Some(None));
        assert_eq!(nearest(hy, Low), Some(High), "a tie goes up");
        assert_eq!(nearest(&[], High), Option::None);
    }

    #[test]
    fn models_are_found_by_their_bare_id_and_unknown_ones_get_nothing() {
        assert_eq!(of("opencode-go/GLM-5.3"), of("glm-5.3"));
        assert!(of("glm-5.3").is_some());
        assert_eq!(of("mimo-v2.6-pro"), Option::None, "no levels, no switch");
        assert_eq!(of("glm-9"), Option::None, "not known yet");
        assert_eq!(chat_effort("mimo-v2.6-pro", High), Option::None);
        assert_eq!(chat_effort("glm-5.3", Medium), Some(High));
        assert_eq!(responses_effort("grok-4.7", Max), Some(Xhigh));
        assert_eq!(responses_effort("grok-4.7", None), Some(Low));
        assert_eq!(responses_effort("gpt-6-luna", Max), Some(Max));
    }

    #[test]
    fn the_messages_api_gets_the_effort_or_the_thinking_switch() {
        let fields = |model, wanted| messages_fields(model, wanted);
        assert_eq!(
            fields("minimax-m4", Low),
            vec![("output_config", json!({"effort": "low"}))]
        );
        assert_eq!(
            fields("minimax-m4", None),
            vec![("output_config", json!({"effort": "low"}))],
            "M4 always thinks: as little as it goes"
        );
        assert_eq!(
            fields("qwen3.8-flash", High),
            vec![("output_config", json!({"effort": "xhigh"}))],
            "between medium and xhigh, up"
        );
        assert_eq!(
            fields("qwen3.8-flash", None),
            vec![("thinking", json!({"type": "disabled"}))]
        );
        assert_eq!(
            fields("minimax-m3", High),
            vec![("thinking", json!({"type": "adaptive"}))],
            "off by default: any level switches it on"
        );
        assert_eq!(
            fields("minimax-m3", None),
            vec![("thinking", json!({"type": "disabled"}))]
        );
        assert!(fields("mimo-v2.6-pro", High).is_empty());
        assert_eq!(
            messages_sent("minimax-m3", Low).as_deref(),
            Some("thinking on")
        );
        assert_eq!(
            messages_sent("qwen4-max", None).as_deref(),
            Some("none (thinking off)")
        );
        assert_eq!(
            messages_sent("minimax-m4", Medium).as_deref(),
            Some("medium")
        );
        assert_eq!(messages_sent("mimo-v2.6-pro", Medium), Option::None);
    }
}

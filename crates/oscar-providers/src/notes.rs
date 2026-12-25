//! The notes newer Claude models write to the user between tool calls.
//!
//! From Claude Opus 5.5, Claude Sonnet 5.5 and Claude Fable 5 on, what the
//! model writes before a tool call may come back as a `thinking` block
//! instead of text when it is longer than a sentence or two: its own block,
//! right before the call, after the block of its reasoning (empty, or a
//! summary, as the request asked). Shown nowhere, an answer written there
//! is lost, and the model believes the user has read it. Told apart here,
//! it goes on as [`oscar_core::Delta::Note`].

use crate::limits::Claude;

/// What the API puts in the place of a note that was cut off.
const INTERRUPTED: &str = "This part of the response was interrupted before it finished.";

/// Follows the blocks of one reply, in order.
#[derive(Debug, Default)]
pub(crate) struct Notes {
    /// The model writes such notes.
    on: bool,
    /// Reasoning never comes with its text, so any thinking text right
    /// before a call is a note. Otherwise it is one only after a block of
    /// reasoning, which it can then not be itself.
    reasoning_hidden: bool,
    /// Thinking blocks since the last block of another kind.
    run: usize,
    last: String,
}

impl Notes {
    pub(crate) fn new(model: &str, reasoning_hidden: bool) -> Self {
        Self {
            on: Claude::parse(model).is_some_and(|c| c.writes_notes()),
            reasoning_hidden,
            ..Self::default()
        }
    }

    /// A thinking block, whole.
    pub(crate) fn thinking(&mut self, text: &str) {
        self.run += 1;
        self.last = text.trim().to_string();
    }

    /// A block that is neither thinking nor a tool call.
    pub(crate) fn other(&mut self) {
        self.run = 0;
        self.last.clear();
    }

    /// A tool call: the note right before it, if there is one.
    pub(crate) fn call(&mut self) -> Option<String> {
        let run = std::mem::take(&mut self.run);
        let last = std::mem::take(&mut self.last);
        let told = self.on && (run > 1 || self.reasoning_hidden);
        (told && !last.is_empty() && last != INTERRUPTED).then_some(last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_note_is_the_thinking_after_the_reasoning_right_before_a_call() {
        let mut notes = Notes::new("claude-opus-5-6", false);
        notes.thinking("weighing the options");
        notes.thinking("No, it needs none.\n\n");
        assert_eq!(notes.call().as_deref(), Some("No, it needs none."));
        assert_eq!(notes.call(), None, "told once");

        // Alone it may be the reasoning itself.
        notes.thinking("weighing the options");
        assert_eq!(notes.call(), None);
        // Followed by text, the text is what the user gets.
        notes.thinking("one");
        notes.thinking("two");
        notes.other();
        assert_eq!(notes.call(), None);
        // Nothing in it, or cut off.
        for text in ["", INTERRUPTED] {
            notes.thinking("");
            notes.thinking(text);
            assert_eq!(notes.call(), None);
        }
    }

    #[test]
    fn with_reasoning_hidden_any_thinking_text_before_a_call_is_a_note() {
        let mut notes = Notes::new("claude-opus-5-6", true);
        notes.thinking("No, it needs none.");
        assert_eq!(notes.call().as_deref(), Some("No, it needs none."));
        notes.thinking("");
        assert_eq!(notes.call(), None);
    }

    #[test]
    fn only_models_that_write_notes_have_them() {
        for (model, writes) in [
            ("claude-opus-5-5", true),
            ("claude-sonnet-5-6", true),
            ("claude-fable-5", true),
            ("us.anthropic.claude-opus-5-6-v1:0", true),
            ("claude-opus-5", false),
            ("claude-sonnet-5", false),
            ("claude-haiku-5-5", false),
            ("deepseek-v4", false),
        ] {
            let mut notes = Notes::new(model, true);
            notes.thinking("");
            notes.thinking("Yes.");
            assert_eq!(notes.call().is_some(), writes, "{model}");
        }
    }
}

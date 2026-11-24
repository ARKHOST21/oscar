//! The line chat's line editor (rustyline), used by the reader in
//! [`crate::line_input`] while the chat waits for a message.
//!
//! Keys: the usual Emacs (or, with `editor_mode = "vim"`, vi) editing;
//! ↑/↓ and Ctrl+R search the history shared with the full-screen chat;
//! Tab completes commands, their arguments, `@` references and file
//! names; Alt+Enter or Ctrl+J start a new line, and so does a trailing
//! backslash before Enter; Ctrl+G or Ctrl+X Ctrl+E open the message in
//! `$EDITOR`; Ctrl+C clears the line (on an empty one, twice leaves);
//! Ctrl+D on an empty line leaves.

use crate::line_input::EditSetup;
use rustyline::completion::{FilenameCompleter, Pair};
use rustyline::error::ReadlineError;
use rustyline::history::DefaultHistory;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};
use rustyline::{
    Cmd, ConditionalEventHandler, Event, EventContext, EventHandler, KeyCode, KeyEvent, Modifiers,
    Movement, RepeatCount,
};
use std::path::PathBuf;

/// Why reading a line stopped without one.
#[derive(Debug)]
pub enum Stop {
    /// Ctrl+C on an empty line.
    Interrupted,
    /// Ctrl+D on an empty line, or the end of input.
    Eof,
    /// The editor cannot work here (the reader falls back to plain lines).
    Broken(String),
}

pub struct LineEditor {
    editor: rustyline::Editor<Helper, DefaultHistory>,
    history: crate::input_history::History,
}

impl LineEditor {
    pub fn new(setup: EditSetup) -> Result<Self, String> {
        use rustyline::history::History as _;
        let size = setup.history.size().max(1_000);
        let config = rustyline::Config::builder()
            .max_history_size(size)
            .map_err(|e| e.to_string())?
            .history_ignore_dups(true)
            .map_err(|e| e.to_string())?
            .auto_add_history(false)
            .completion_type(rustyline::CompletionType::List)
            .edit_mode(if setup.vi {
                rustyline::EditMode::Vi
            } else {
                rustyline::EditMode::Emacs
            })
            .build();
        let mut editor = rustyline::Editor::<Helper, DefaultHistory>::with_config(config)
            .map_err(|e| e.to_string())?;
        editor.set_helper(Some(Helper {
            completer: setup.completer,
            files: FilenameCompleter::new(),
        }));
        for entry in setup.history.load() {
            let _ = editor.history_mut().add(&entry);
        }
        // New lines: Alt+Enter and Ctrl+J (a trailing backslash too, see
        // the validator).
        editor.bind_sequence(
            KeyEvent(KeyCode::Enter, Modifiers::ALT),
            EventHandler::Simple(Cmd::Newline),
        );
        editor.bind_sequence(KeyEvent::ctrl('J'), EventHandler::Simple(Cmd::Newline));
        // The message in $EDITOR.
        let external = || {
            EventHandler::Conditional(Box::new(External {
                tmp: setup.tmp.clone(),
            }))
        };
        editor.bind_sequence(KeyEvent::ctrl('G'), external());
        editor.bind_sequence(
            Event::KeySeq(vec![KeyEvent::ctrl('X'), KeyEvent::ctrl('E')]),
            external(),
        );
        // Ctrl+C clears a line; on an empty one it interrupts.
        editor.bind_sequence(
            KeyEvent::ctrl('C'),
            EventHandler::Conditional(Box::new(Interrupt)),
        );
        Ok(Self {
            editor,
            history: setup.history,
        })
    }

    /// One message, typed at `prompt` (plain, styled), starting with
    /// `initial` when given.
    pub fn read(
        &mut self,
        prompt: &(String, String),
        initial: Option<&str>,
    ) -> Result<String, Stop> {
        loop {
            let result = match initial {
                Some(text) => self.editor.readline_with_initial(prompt, (text, "")),
                None => self.editor.readline(prompt),
            };
            return match result {
                Ok(line) => Ok(continued(&line)),
                Err(ReadlineError::Interrupted) => Err(Stop::Interrupted),
                Err(ReadlineError::Eof) => Err(Stop::Eof),
                // A resize while reading: read again.
                Err(ReadlineError::Signal(_)) => continue,
                Err(e) => Err(Stop::Broken(e.to_string())),
            };
        }
    }

    /// A sent message: in the history (↑, Ctrl+R) and the history file,
    /// unless it looks like a secret.
    pub fn remember(&mut self, line: &str) {
        if line.trim().is_empty() || crate::input_history::looks_secret(line) {
            return;
        }
        let _ = self.editor.add_history_entry(line);
        self.history.add(line);
    }
}

/// A line continued with trailing backslashes, as sent: each `\` + new
/// line becomes the new line alone.
pub fn continued(line: &str) -> String {
    line.replace("\\\n", "\n")
}

/// Completion and the trailing-backslash rule.
struct Helper {
    completer: oscar_tui::Completer,
    files: FilenameCompleter,
}

impl rustyline::completion::Completer for Helper {
    type Candidate = Pair;

    fn complete(
        &self,
        line: &str,
        pos: usize,
        ctx: &rustyline::Context<'_>,
    ) -> rustyline::Result<(usize, Vec<Pair>)> {
        if let Some(found) = complete_chat(&self.completer, &line[..pos]) {
            return Ok((0, found));
        }
        self.files.complete(line, pos, ctx)
    }
}

/// What the chat completes itself: commands and their arguments (a line
/// starting with `/`) and `@` references; `None` for anything else (file
/// names complete then).
pub fn complete_chat(completer: &oscar_tui::Completer, before: &str) -> Option<Vec<Pair>> {
    let word = before
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or_default();
    let command = before.starts_with('/') && !before.contains('\n');
    if !command && !word.starts_with('@') {
        return None;
    }
    Some(
        completer
            .suggest(before)
            .into_iter()
            .map(|s| Pair {
                display: s.label,
                replacement: s.replacement,
            })
            .collect(),
    )
}

impl rustyline::hint::Hinter for Helper {
    type Hint = String;
}

impl rustyline::highlight::Highlighter for Helper {}

impl Validator for Helper {
    fn validate(&self, ctx: &mut ValidationContext) -> rustyline::Result<ValidationResult> {
        Ok(if ctx.input().ends_with('\\') {
            ValidationResult::Incomplete
        } else {
            ValidationResult::Valid(None)
        })
    }
}

impl rustyline::Helper for Helper {}

/// Ctrl+G / Ctrl+X Ctrl+E: the line in `$EDITOR`, replaced by what was
/// saved.
struct External {
    tmp: PathBuf,
}

impl ConditionalEventHandler for External {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, ctx: &EventContext) -> Option<Cmd> {
        let editor = crate::ext_editor::from_env();
        match crate::ext_editor::edit(ctx.line(), &self.tmp, &editor) {
            Ok(text) => Some(Cmd::Replace(Movement::WholeBuffer, Some(text))),
            Err(e) => {
                eprintln!("\n({e})");
                Some(Cmd::Repaint)
            }
        }
    }
}

/// Ctrl+C: clear the line; on an empty line, interrupt (the reader then
/// asks for a second Ctrl+C to leave).
struct Interrupt;

impl ConditionalEventHandler for Interrupt {
    fn handle(&self, _: &Event, _: RepeatCount, _: bool, ctx: &EventContext) -> Option<Cmd> {
        Some(if ctx.line().is_empty() {
            Cmd::Interrupt
        } else {
            Cmd::Kill(Movement::WholeBuffer)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_backslashes_continue_lines() {
        assert_eq!(continued("first\\\nsecond"), "first\nsecond");
        assert_eq!(continued("C:\\dir"), "C:\\dir");
        assert_eq!(continued("a\nb"), "a\nb");
    }

    #[derive(Debug)]
    struct Files;

    impl oscar_tui::PathSource for Files {
        fn complete(&self, partial: &str) -> Vec<String> {
            ["src/", "src/main.rs"]
                .iter()
                .filter(|p| p.starts_with(partial))
                .map(|p| p.to_string())
                .collect()
        }
    }

    #[test]
    fn commands_arguments_and_references_complete_like_the_palette() {
        let completer = oscar_tui::Completer {
            models: vec!["glm-5.3".into()],
            paths: Some(std::sync::Arc::new(Files)),
            ..Default::default()
        };
        let names = |found: Option<Vec<Pair>>| -> Vec<String> {
            found.unwrap().into_iter().map(|p| p.replacement).collect()
        };
        assert!(names(complete_chat(&completer, "/qu")).contains(&"/queue ".to_string()));
        assert_eq!(
            names(complete_chat(&completer, "/model g")),
            ["/model glm-5.3"]
        );
        assert_eq!(
            names(complete_chat(&completer, "explain @src/m")),
            ["explain @src/main.rs"]
        );
        // Anything else is left to file-name completion.
        assert!(complete_chat(&completer, "cat src/ma").is_none());
        assert!(complete_chat(&completer, "!ls ").is_none());
    }
}

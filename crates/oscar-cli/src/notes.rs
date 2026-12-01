//! Warnings said once per process.
//!
//! A gateway builds an agent for every message and the HTTP API one for
//! every turn, each from the configuration as it is then; what cannot be
//! used of it (a threshold that is no share, a side model that cannot be
//! built) is worth saying once, not with every message. Each distinct note
//! is logged the first time it comes up: a note that only a later turn's
//! model brings (`fast_mode` where that provider has none) is still said,
//! and one already said is not repeated.

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// Distinct notes remembered. An API client can name any number of models,
/// each with notes of its own: past this many, new ones are not kept (or
/// logged), so neither the memory nor the log grows without end.
const KEPT: usize = 512;

fn said() -> &'static Mutex<HashSet<String>> {
    static SAID: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SAID.get_or_init(Mutex::default)
}

/// Whether `note` is new to this process (and remember it).
fn first_time(note: &str) -> bool {
    let mut said = said().lock().unwrap_or_else(|e| e.into_inner());
    if said.contains(note) || said.len() >= KEPT {
        return false;
    }
    said.insert(note.to_string())
}

/// Log `note` as a warning unless this process already did. Returns
/// whether it was logged.
pub(crate) fn warn_once(note: &str) -> bool {
    let new = first_time(note);
    if new {
        tracing::warn!("{note}");
    }
    new
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_distinct_note_is_said_once() {
        // The first agent of a process may have nothing to say: what a
        // later one brings is still said, once.
        assert!(warn_once(
            "notes-test: fast_mode is on but not used: provider a"
        ));
        assert!(!warn_once(
            "notes-test: fast_mode is on but not used: provider a"
        ));
        assert!(warn_once(
            "notes-test: fast_mode is on but not used: provider b"
        ));
        assert!(!warn_once(
            "notes-test: fast_mode is on but not used: provider b"
        ));
        assert!(!warn_once(
            "notes-test: fast_mode is on but not used: provider a"
        ));
    }

    #[test]
    fn notes_from_many_threads_are_each_said_once() {
        let said: usize = std::thread::scope(|scope| {
            let threads: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| usize::from(warn_once("notes-test: said from threads"))))
                .collect();
            threads.into_iter().map(|t| t.join().unwrap()).sum()
        });
        assert_eq!(said, 1);
    }
}

//! The emergency stop: `oscar pause` (or `!pause all` from a chat) stops
//! this home's gateway from starting anything new, everywhere at once:
//! the chat platforms take no new turns (messages wait), scheduled jobs do
//! not start, and the board worker picks up no card. What is running
//! finishes. `oscar pause --resume` (or `!resume all`) lets everything go
//! on; waiting messages are answered then.
//!
//! The switch is a file in Oscar's home (`paused`), so it reaches a gateway
//! running in another process and holds across a restart. `oscar status`,
//! `oscar doctor` and `!status` show it.

use std::path::{Path, PathBuf};

/// The marker file.
pub fn file(home: &Path) -> PathBuf {
    home.join("paused")
}

/// Since when and by whom everything is paused, or `None`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paused {
    pub since: String,
    pub by: String,
}

/// Whether the emergency stop holds for `home`.
pub fn active(home: &Path) -> bool {
    file(home).exists()
}

/// The emergency stop, if it holds.
pub fn state(home: &Path) -> Option<Paused> {
    let text = std::fs::read_to_string(file(home)).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let field = |name: &str| {
        value[name]
            .as_str()
            .filter(|v| !v.is_empty())
            .unwrap_or("unknown")
            .to_string()
    };
    Some(Paused {
        since: field("since"),
        by: field("by"),
    })
}

/// Pause everything (`by` says who, for status). `false`: it already was.
pub fn pause(home: &Path, by: &str) -> std::io::Result<bool> {
    if active(home) {
        return Ok(false);
    }
    std::fs::create_dir_all(home)?;
    let note = serde_json::json!({
        "since": chrono::Local::now().format("%Y-%m-%d %H:%M").to_string(),
        "by": by,
    });
    std::fs::write(file(home), format!("{note}\n"))?;
    Ok(true)
}

/// Let everything go on. `false`: nothing was paused.
pub fn resume(home: &Path) -> std::io::Result<bool> {
    match std::fs::remove_file(file(home)) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// One line for `oscar status` and `oscar doctor`, when paused.
pub fn status_line(home: &Path) -> Option<String> {
    state(home).map(|p| {
        format!(
            "PAUSED since {} (by {}): no new chat turns, scheduled jobs or board cards; running \
             ones finish — `oscar pause --resume` lets them go on",
            p.since, p.by
        )
    })
}

/// `oscar pause [--resume]`.
pub fn run(home: &Path, resume_now: bool) -> anyhow::Result<()> {
    if resume_now {
        if resume(home)? {
            println!(
                "Resumed: chats, scheduled jobs and the board worker go on (a running gateway \
                 notices within seconds; waiting messages are answered then)."
            );
        } else {
            println!("Nothing was paused.");
        }
        return Ok(());
    }
    if pause(home, "oscar pause")? {
        println!(
            "Paused: the gateway starts no new chat turns (messages wait), scheduled jobs do not \
             start and the board worker picks up no card; what is running finishes. \
             `oscar pause --resume` lets everything go on."
        );
    } else if let Some(line) = status_line(home) {
        println!("Already {line}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pausing_and_resuming_go_through_a_file_in_the_home() {
        let dir = oscar_testkit::TempDir::new("oscar-pause");
        let home = dir.path();
        assert!(!active(home));
        assert!(status_line(home).is_none());
        assert!(pause(home, "oscar pause").unwrap());
        assert!(!pause(home, "again").unwrap(), "already paused");
        assert!(active(home));
        let state = state(home).unwrap();
        assert_eq!(state.by, "oscar pause");
        assert!(status_line(home).unwrap().starts_with("PAUSED since"));
        assert!(resume(home).unwrap());
        assert!(!resume(home).unwrap());
        assert!(!active(home));
    }

    #[test]
    fn pause_all_in_a_chat_and_oscar_pause_are_one_switch() {
        let dir = oscar_testkit::TempDir::new("oscar-pause-control");
        let control = crate::chat_admin::Control::for_home(dir.path());
        assert!(!control.all_paused());
        // `oscar pause` from another process: the gateway sees it.
        pause(dir.path(), "oscar pause").unwrap();
        assert!(control.all_paused());
        assert!(control.is_paused("telegram"));
        // `!resume all` lifts it for everything.
        control.set_all(false);
        assert!(!active(dir.path()));
        assert!(!control.is_paused("telegram"));
        // `!pause all` sets the home's switch (scheduled jobs and the board
        // worker read it).
        control.set_all(true);
        assert_eq!(state(dir.path()).unwrap().by, "!pause all in a chat");
        control.set_all(false);
        // A control without a home (tests) keeps to itself.
        let alone = crate::chat_admin::Control::default();
        alone.set_all(true);
        assert!(alone.all_paused());
    }

    #[test]
    fn the_cli_says_what_it_did() {
        let dir = oscar_testkit::TempDir::new("oscar-pause-cli");
        run(dir.path(), false).unwrap();
        assert!(active(dir.path()));
        run(dir.path(), false).unwrap();
        run(dir.path(), true).unwrap();
        assert!(!active(dir.path()));
    }
}

//! The sudo password for host commands (see `oscar_tools::sudo`).
//!
//! - in the terminal chats (the line chat and the full-screen chat, where a
//!   person is present) `SUDO_PASSWORD` (environment or credentials.env),
//!   when the user put it there, is used without asking; otherwise they ask
//!   with a hidden prompt when a command needs it, and keep it in this
//!   process's memory for the session (`sudo_password_cache = session`, the
//!   default) or ask every time (`never`);
//! - chat gateways, scheduled jobs, `oscar run`, batch, API runs and
//!   `oscar mcp serve` never ask and never use a password: such a command
//!   is refused with a note — unless the owner sets `sudo_unattended = on`,
//!   which lets them use `SUDO_PASSWORD` (they can then act as root after
//!   the usual approval check, with nobody watching).
//!
//! The approval gate decides on the command as written, as for any other
//! command; sudo keeps its usual tier.

use crate::Cfg;
use crate::connectors::Lookup;
use crate::toolsets::Surface;
use oscar_core::{Secret, SecretPrompt};
use oscar_tools::sudo::{Keep, Memory};
use std::sync::{Arc, OnceLock};

/// The variable holding a password the user chose to configure.
pub const PASSWORD_VAR: &str = "SUDO_PASSWORD";
/// The variable `sudo_password_cache` stands for.
pub const CACHE_VAR: &str = "OSCAR_SUDO_PASSWORD_CACHE";
/// The variable `sudo_unattended` stands for.
pub const UNATTENDED_VAR: &str = "OSCAR_SUDO_UNATTENDED";

/// `sudo_unattended = on`: unattended runs may use `SUDO_PASSWORD` (off by
/// default).
pub fn unattended(cfg: &Cfg) -> bool {
    crate::chat_cmd::flag(&Lookup::load(&cfg.home), UNATTENDED_VAR, false)
}

/// `SUDO_PASSWORD`, when set.
pub fn configured(cfg: &Cfg) -> Option<Secret> {
    Lookup::load(&cfg.home).get(PASSWORD_VAR).map(Secret::new)
}

/// `sudo_password_cache`.
pub fn keep(cfg: &Cfg) -> Keep {
    Keep::parse(Lookup::load(&cfg.home).get(CACHE_VAR).as_deref())
}

/// The password typed in this process's terminal chat, shared by its
/// conversations (`/new` does not ask again).
fn memory() -> Arc<Memory> {
    static MEMORY: OnceLock<Arc<Memory>> = OnceLock::new();
    MEMORY.get_or_init(Default::default).clone()
}

/// Whether `surface` has a person at a terminal who may be asked.
fn asks(surface: Surface) -> bool {
    matches!(surface, Surface::Cli | Surface::Tui)
}

/// Let the commands of `session` ask through `prompt`, when this is a
/// terminal chat whose commands run on this machine.
pub fn attach(cfg: &Cfg, session: &str, surface: Surface, prompt: &Arc<dyn SecretPrompt>) {
    if asks(surface) && prompt.available() && cfg.sandbox == crate::SandboxMode::Host {
        oscar_tools::sudo::attach(session, prompt.clone(), keep(cfg), memory());
    }
}

/// `oscar doctor`: where a sudo password would come from.
pub fn report(cfg: &Cfg) -> Vec<(&'static str, String)> {
    if cfg.sandbox != crate::SandboxMode::Host {
        return Vec::new();
    }
    let line = if configured(cfg).is_some() {
        if unattended(cfg) {
            format!(
                "{PASSWORD_VAR} is set and sudo_unattended = on: commands that need sudo use it \
                 everywhere, gateways and scheduled jobs included (after the approval check)"
            )
        } else {
            format!(
                "{PASSWORD_VAR} is set: the terminal chats use it without asking; gateways and \
                 unattended runs never do (sudo_unattended = off)"
            )
        }
    } else {
        match keep(cfg) {
            Keep::Session => "asked in the terminal chats when a command needs it, kept in \
                              memory for the session; never asked in gateways or unattended runs"
                .to_string(),
            Keep::Never => "asked in the terminal chats for every command that needs it \
                            (sudo_password_cache = never); never asked in gateways or \
                            unattended runs"
                .to_string(),
        }
    };
    vec![("sudo", line)]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unattended_sudo_is_off_unless_the_owner_turns_it_on() {
        let dir = oscar_testkit::TempDir::new("oscar-sudo-unattended");
        let flag = |home: &std::path::Path| {
            crate::chat_cmd::flag(&Lookup::load(home), UNATTENDED_VAR, false)
        };
        assert!(!flag(dir.path()), "off by default");
        std::fs::write(dir.path().join("config.toml"), "sudo_unattended = \"on\"\n").unwrap();
        assert!(flag(dir.path()));
        assert!(crate::config_cmd::validate("sudo_unattended", "maybe").is_err());
    }

    #[test]
    fn only_terminal_chats_ask() {
        assert!(asks(Surface::Cli));
        assert!(asks(Surface::Tui));
        for surface in [
            Surface::Matrix,
            Surface::Telegram,
            Surface::Discord,
            Surface::Slack,
            Surface::Api,
            Surface::Acp,
            Surface::Cron,
        ] {
            assert!(!asks(surface), "{surface:?}");
        }
    }
}

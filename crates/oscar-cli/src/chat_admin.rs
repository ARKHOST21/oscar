//! Admin commands in the chat gateways, handled as they arrive (a turn may
//! be running): pairing codes (`pair`), the gateway service (`restart`),
//! updates (`update`), pausing one platform (`platform`) and the room's
//! voice replies (`voice`). Only admins may use them (see [`crate::authz`]).

use crate::pairing::{self, Pairing};
use crate::rooms::{RoomState, VoiceReplies};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PairArgs {
    List,
    Approve(String),
    Deny(String),
    Revoke(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AdminCommand {
    /// `pair [list] | <code> | deny <code> | revoke <user>`
    Pair(PairArgs),
    /// `restart`: the gateway service.
    Restart,
    /// `update [check]` says what would happen; `update confirm` installs.
    Update { confirm: bool },
    /// `platform [list] | pause <name> | resume <name>`
    Platform(Option<(bool, String)>),
    /// `voice [off|voice|always]` (`on` = voice).
    Voice(Option<String>),
    /// `reload-mcp`: read mcp.json again and reconnect the MCP servers.
    ReloadMcp,
    /// `pause all` / `resume all`: the operator's kill switch. Every
    /// platform of this gateway takes no new turns (running ones finish;
    /// messages wait) until `resume all`.
    PauseAll(bool),
}

/// The admin commands, for menus: (name, description).
pub(crate) const MENU: [(&str, &str); 7] = [
    (
        "reload_mcp",
        "Admins: read mcp.json again and reconnect the MCP servers",
    ),
    (
        "pair",
        "Admins: pairing codes: /pair lists, /pair <code> approves",
    ),
    (
        "voice",
        "Admins: voice replies here: /voice off|voice|always",
    ),
    (
        "platform",
        "Admins: pause or resume a platform: /platform pause <name>",
    ),
    ("restart", "Admins: restart the gateway service"),
    (
        "update",
        "Admins: is there a newer Oscar? /update confirm installs it",
    ),
    (
        "curator",
        "Admins: the skill curator: /curator shows it, /curator run runs it",
    ),
];

pub(crate) const HELP: &str = "For admins:\n\
!pair [code | deny <code> | revoke <user>] — pairing codes waiting, approve or refuse one\n\
!voice [off|voice|always] — answer voice notes with voice here (voice), every message (always), or never\n\
!platform [pause|resume <name>] — the platforms of this gateway; pause one (its messages wait) or resume it\n\
!restart — restart the gateway service\n\
!update [check | confirm] — whether a newer release exists; confirm installs it (signed releases only)\n\
!reload-mcp (or !reload_mcp) — read mcp.json again, reconnect the MCP servers and say what changed\n\
!curator [status | run] — what the skill curator manages and protects, or run it now\n\
!pause all / !resume all — the emergency stop: no new turns on any platform here, no scheduled jobs, no board cards (running ones finish, messages wait), or let them go on (also `oscar pause [--resume]`)";

/// What `help` adds for admins (`help admin` shows [`HELP`]).
pub(crate) const HELP_LINE: &str = "Admins: !pair · !voice · !platform · !restart · !update · \
     !reload_mcp · !curator — !help admin explains them";

/// The lines of [`HELP`] that name the admin command `topic` (as
/// `commands::help_topic` gives it: no prefix, `-` for `_`), for
/// `help <command>`; `None` when none does.
pub(crate) fn help_for(topic: &str) -> Option<String> {
    let needle = format!("!{topic}");
    let lines: Vec<&str> = HELP
        .lines()
        .skip(1)
        .filter(|line| {
            line.match_indices(&needle).any(|(at, _)| {
                line[at + needle.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            })
        })
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Parse an admin command, or `None` for anything else.
pub(crate) fn parse(text: &str) -> Option<AdminCommand> {
    let text = text.trim();
    let rest = text.strip_prefix('!').or_else(|| text.strip_prefix('/'))?;
    let mut words = rest.split_whitespace();
    let name = words.next()?.to_ascii_lowercase();
    let args: Vec<&str> = words.collect();
    let lower: Vec<String> = args.iter().map(|a| a.to_ascii_lowercase()).collect();
    let lower: Vec<&str> = lower.iter().map(String::as_str).collect();
    Some(match (name.as_str(), lower.as_slice()) {
        ("pair" | "pairing", [] | ["list"]) => AdminCommand::Pair(PairArgs::List),
        ("pair" | "pairing", ["deny" | "refuse", _]) => {
            AdminCommand::Pair(PairArgs::Deny(args[1].to_string()))
        }
        ("pair" | "pairing", ["revoke", _]) => {
            AdminCommand::Pair(PairArgs::Revoke(args[1].to_string()))
        }
        ("pair" | "pairing", ["approve", _]) => {
            AdminCommand::Pair(PairArgs::Approve(args[1].to_string()))
        }
        ("pair" | "pairing", [_]) => AdminCommand::Pair(PairArgs::Approve(args[0].to_string())),
        ("restart", []) => AdminCommand::Restart,
        ("update", [] | ["check"]) => AdminCommand::Update { confirm: false },
        ("update", ["confirm"]) => AdminCommand::Update { confirm: true },
        ("platform" | "platforms", [] | ["list"]) => AdminCommand::Platform(None),
        ("platform", ["pause" | "resume", _]) => {
            AdminCommand::Platform(Some((lower[0] == "pause", lower[1].to_string())))
        }
        ("reload-mcp" | "reload_mcp" | "reloadmcp", []) => AdminCommand::ReloadMcp,
        ("pause", ["all"]) => AdminCommand::PauseAll(true),
        ("resume", ["all"]) => AdminCommand::PauseAll(false),
        ("voice", []) => AdminCommand::Voice(None),
        ("voice", [mode]) if VoiceReplies::parse(mode).is_some() => {
            AdminCommand::Voice(Some(mode.to_string()))
        }
        _ => return None,
    })
}

/// Platforms an admin paused in this process, and the kill switch
/// (`pause all`), which also holds platforms that start later.
#[derive(Debug, Default)]
pub(crate) struct Control {
    paused: Mutex<BTreeSet<String>>,
    all: std::sync::atomic::AtomicBool,
    /// Oscar's home: `pause all` is its emergency stop (see `pause`), set
    /// from a chat or by `oscar pause` in another process.
    home: Option<std::path::PathBuf>,
}

impl Control {
    /// The control of the gateway of `home`: its emergency stop included.
    pub fn for_home(home: &Path) -> Self {
        Self {
            home: Some(home.to_path_buf()),
            ..Default::default()
        }
    }

    /// Whether the emergency stop (`oscar pause`, `pause all`) holds.
    fn stopped(&self) -> bool {
        self.all.load(std::sync::atomic::Ordering::SeqCst)
            || self.home.as_deref().is_some_and(crate::pause::active)
    }

    pub fn is_paused(&self, platform: &str) -> bool {
        self.stopped()
            || self
                .paused
                .lock()
                .map(|p| p.contains(platform))
                .unwrap_or(false)
    }

    /// `pause all` (true) or `resume all` (false, which resumes each
    /// paused platform too).
    pub fn set_all(&self, pause: bool) {
        self.all.store(pause, std::sync::atomic::Ordering::SeqCst);
        if !pause && let Ok(mut paused) = self.paused.lock() {
            paused.clear();
        }
        // The home's emergency stop: scheduled jobs and the board worker
        // hold too, and it outlives a restart.
        if let Some(home) = &self.home {
            let done = if pause {
                crate::pause::pause(home, "!pause all in a chat").map(|_| ())
            } else {
                crate::pause::resume(home).map(|_| ())
            };
            if let Err(e) = done {
                eprintln!("pause: {e}");
            }
        }
    }

    /// Whether `pause all` (or `oscar pause`) holds.
    pub fn all_paused(&self) -> bool {
        self.stopped()
    }

    /// Pause or resume; whether anything changed.
    pub fn set(&self, platform: &str, pause: bool) -> bool {
        let Ok(mut paused) = self.paused.lock() else {
            return false;
        };
        if pause {
            paused.insert(platform.to_string())
        } else {
            paused.remove(platform)
        }
    }
}

/// What happens after the reply went out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum After {
    Nothing,
    /// Restart the installed service (in `scope`).
    Restart(crate::service::Scope),
}

/// Where an admin command runs.
pub(crate) struct Here<'a> {
    pub home: &'a Path,
    pub platform: &'a str,
    pub room: &'a str,
    pub sender: &'a str,
    pub prefix: &'a str,
    pub pairing: &'a Pairing,
    pub rooms: &'a RoomState,
    pub control: &'a Control,
    /// Platforms running in this process.
    pub running: Vec<String>,
    /// The gateway's configuration (`reload-mcp` connects servers with it).
    pub cfg: &'a crate::Cfg,
}

/// Run an admin command: the reply, and what follows it.
pub(crate) async fn run(command: AdminCommand, here: &Here<'_>) -> (String, After) {
    let p = here.prefix;
    let reply = match command {
        AdminCommand::Pair(args) => pair(args, here),
        AdminCommand::Voice(None) => format!(
            "Voice replies here: {}. {p}voice off|voice|always changes it.",
            current_voice(here)
        ),
        AdminCommand::Voice(Some(mode)) => {
            let mode = VoiceReplies::parse(&mode).unwrap_or(VoiceReplies::Off);
            match here
                .rooms
                .set_override(here.platform, here.room, "voice_replies", mode.name())
            {
                Ok(()) => match mode {
                    VoiceReplies::Off => "Voice replies are off here.".to_string(),
                    VoiceReplies::Voice => {
                        "I answer voice notes here with a voice note too (and the text)."
                            .to_string()
                    }
                    VoiceReplies::Always => {
                        "I answer every message here with a voice note too (and the text)."
                            .to_string()
                    }
                },
                Err(e) => format!("Not changed: {e}"),
            }
        }
        AdminCommand::Platform(None) => {
            let mut lines = vec!["Platforms in this gateway:".to_string()];
            for name in &here.running {
                lines.push(format!(
                    "• {name}: {}",
                    if here.control.is_paused(name) {
                        "paused"
                    } else {
                        "running"
                    }
                ));
            }
            lines.push(format!("{p}platform pause|resume <name>"));
            lines.join("\n")
        }
        AdminCommand::PauseAll(pause) => {
            let changed: Vec<&String> = here
                .running
                .iter()
                .filter(|name| here.control.set(name, pause))
                .collect();
            let was_all = here.control.all_paused();
            here.control.set_all(pause);
            let names = here.running.join(", ");
            match (pause, changed.is_empty() && was_all == pause) {
                (true, false) => format!(
                    "⏸ Paused every platform here ({names}), scheduled jobs and the board \
                     worker: nothing new starts; what runs finishes and messages wait. \
                     {p}resume all lets them go on."
                ),
                (true, true) => format!("Every platform here is already paused ({names})."),
                (false, false) => format!(
                    "▶ Resumed every platform here ({names}); waiting messages are answered now."
                ),
                (false, true) => "Nothing was paused.".to_string(),
            }
        }
        AdminCommand::Platform(Some((pause, name))) => {
            if !here.running.contains(&name) {
                format!(
                    "{name} is not a platform of this gateway (running: {}).",
                    here.running.join(", ")
                )
            } else if here.control.set(&name, pause) {
                if pause {
                    format!(
                        "Paused {name}: I answer nothing there until {p}platform resume {name} \
                         (from any chat with me; messages sent meanwhile wait)."
                    )
                } else {
                    format!("Resumed {name}; messages that waited are answered now.")
                }
            } else if pause {
                format!("{name} is already paused.")
            } else {
                format!("{name} is not paused.")
            }
        }
        AdminCommand::Restart => match crate::service::installed(here.home) {
            Some((_, scope)) => {
                return (
                    format!(
                        "Restarting the gateway service ({}); I'm back in a few seconds.",
                        crate::service::unit(here.home)
                    ),
                    After::Restart(scope),
                );
            }
            None => "This gateway does not run as an installed service, so I cannot restart \
                     it from here: restart `oscar gateway serve` where it runs, or install the \
                     service with `oscar gateway install --start`."
                .to_string(),
        },
        AdminCommand::Update { confirm } => update(here.home, confirm, p).await,
        AdminCommand::ReloadMcp => {
            // Connecting servers blocks: off the runtime's threads.
            let cfg = here.cfg.clone();
            tokio::task::spawn_blocking(move || crate::mcp_cmd::reload(&cfg))
                .await
                .unwrap_or_else(|e| format!("The reload did not finish: {e}"))
        }
    };
    (reply, After::Nothing)
}

fn current_voice(here: &Here<'_>) -> &'static str {
    here.rooms
        .overrides(here.platform, here.room)
        .get("voice_replies")
        .and_then(|v| VoiceReplies::parse(v))
        .map(VoiceReplies::name)
        .unwrap_or("as configured")
}

fn pair(args: PairArgs, here: &Here<'_>) -> String {
    let now = pairing::now();
    let p = here.prefix;
    match args {
        PairArgs::List => format!(
            "{}\n{p}pair <code> approves, {p}pair deny <code> refuses, {p}pair revoke <user> takes \
             an approval back.",
            pairing::listing(here.pairing, Some(here.platform), now)
        ),
        PairArgs::Approve(code) => {
            match here
                .pairing
                .approve(&code, Some(here.platform), here.sender, now)
            {
                Ok(a) => format!(
                    "Approved {}: they may talk to me now; I'll tell them.",
                    a.user
                ),
                Err(e) => format!("Not approved: {e}"),
            }
        }
        PairArgs::Deny(code) => match here.pairing.deny(&code, Some(here.platform), now) {
            Ok(d) => format!("Refused the code of {}.", d.user),
            Err(e) => format!("Nothing refused: {e}"),
        },
        PairArgs::Revoke(user) => match here.pairing.revoke(&user, Some(here.platform)) {
            Ok(0) => format!("{user} was not approved by pairing here."),
            Ok(_) => format!("Took back the approval of {user}."),
            Err(e) => format!("Not changed: {e}"),
        },
    }
}

/// `oscar update --check` (or the install, confirmed), run as a separate
/// process so its output is what it would print on a terminal.
async fn update(home: &Path, confirm: bool, p: &str) -> String {
    let Ok(exe) = std::env::current_exe() else {
        return "I cannot find my own binary to ask.".into();
    };
    if confirm && crate::update_cmd::built_in_key().is_none() {
        return "This build has no release signing key, so a download cannot be verified and I \
                will not install one. Build from source with `oscar update --from-source` where \
                Oscar runs."
            .into();
    }
    let args: &[&str] = if confirm {
        &["update", "--yes"]
    } else {
        &["update", "--check"]
    };
    let run = tokio::process::Command::new(exe)
        .args(args)
        .env("OSCAR_HOME", home)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output();
    let out = match tokio::time::timeout(Duration::from_secs(300), run).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return format!("Could not run the update check: {e}"),
        Err(_) => return "The update took too long and was stopped.".into(),
    };
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !out.status.success() && !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(err.lines().last().unwrap_or(&err));
    }
    if text.is_empty() {
        text = if out.status.success() {
            "Done.".into()
        } else {
            "The update did not work (no output).".into()
        };
    }
    let text = oscar_core::redact(&text);
    if confirm {
        if out.status.success() {
            format!("{text}\n{p}restart runs the new version.")
        } else {
            format!("Not updated: {text}")
        }
    } else if text.contains("is available") {
        format!(
            "{text}\n{p}update confirm installs it here (the download's signature is checked first)."
        )
    } else {
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reload_mcp_is_an_admin_command_alone() {
        assert_eq!(parse("!reload-mcp"), Some(AdminCommand::ReloadMcp));
        assert_eq!(parse("/reload_mcp"), Some(AdminCommand::ReloadMcp));
        assert_eq!(parse("!reload-mcp right now"), None);
        assert!(MENU.iter().any(|(n, _)| *n == "reload_mcp"));
    }

    #[test]
    fn admin_commands_parse_and_chatter_does_not() {
        assert_eq!(parse("!pair"), Some(AdminCommand::Pair(PairArgs::List)));
        assert_eq!(
            parse("/pair abcd-efgh"),
            Some(AdminCommand::Pair(PairArgs::Approve("abcd-efgh".into())))
        );
        assert_eq!(
            parse("!pair deny ABCDEFGH"),
            Some(AdminCommand::Pair(PairArgs::Deny("ABCDEFGH".into())))
        );
        assert_eq!(
            parse("!pair revoke @Bob:x"),
            Some(AdminCommand::Pair(PairArgs::Revoke("@Bob:x".into())))
        );
        assert_eq!(parse("!pair with me please"), None);
        assert_eq!(parse("!restart"), Some(AdminCommand::Restart));
        assert_eq!(parse("!restart the server now"), None);
        assert_eq!(
            parse("!update"),
            Some(AdminCommand::Update { confirm: false })
        );
        assert_eq!(
            parse("!update confirm"),
            Some(AdminCommand::Update { confirm: true })
        );
        assert_eq!(parse("!update the docs"), None);
        assert_eq!(
            parse("!platform pause Telegram"),
            Some(AdminCommand::Platform(Some((true, "telegram".into()))))
        );
        assert_eq!(parse("!platform"), Some(AdminCommand::Platform(None)));
        assert_eq!(parse("!voice"), Some(AdminCommand::Voice(None)));
        assert_eq!(
            parse("!voice always"),
            Some(AdminCommand::Voice(Some("always".into())))
        );
        assert_eq!(parse("!voice is nice"), None);
        assert_eq!(parse("pair"), None);
        for (name, _) in MENU {
            assert!(HELP.contains(&format!("!{name}")), "{name}");
            assert!(HELP_LINE.contains(&format!("!{name}")), "{name}");
        }
        // What `help` adds for admins is one short line.
        assert!(!HELP_LINE.contains('\n') && HELP_LINE.chars().count() < 120);
    }

    #[test]
    fn help_names_one_admin_command() {
        assert!(help_for("pair").unwrap().starts_with("!pair ["));
        assert!(help_for("reload-mcp").unwrap().contains("mcp.json"));
        assert!(help_for("resume").unwrap().contains("!resume all"));
        assert!(!help_for("restart").unwrap().contains("!pair"));
        assert_eq!(help_for("pa"), None, "a whole name, not its start");
        assert_eq!(help_for("admins"), None);
    }

    #[test]
    fn the_kill_switch_pauses_every_platform_and_resume_all_lets_go() {
        assert_eq!(parse("!pause all"), Some(AdminCommand::PauseAll(true)));
        assert_eq!(parse("/resume ALL"), Some(AdminCommand::PauseAll(false)));
        assert_eq!(parse("!pause"), None);
        assert_eq!(parse("!resume 2"), None, "a conversation, not the switch");
        let control = Control::default();
        control.set("telegram", true);
        control.set_all(true);
        assert!(control.is_paused("matrix") && control.is_paused("discord"));
        assert!(control.all_paused());
        control.set_all(false);
        assert!(
            !control.is_paused("telegram"),
            "resume all resumes each one too"
        );
        assert!(!control.all_paused());
        assert!(HELP.contains("!pause all") && HELP.contains("!resume all"));
    }

    #[test]
    fn pausing_is_per_platform() {
        let control = Control::default();
        assert!(!control.is_paused("telegram"));
        assert!(control.set("telegram", true));
        assert!(!control.set("telegram", true), "already");
        assert!(control.is_paused("telegram"));
        assert!(!control.is_paused("matrix"));
        assert!(control.set("telegram", false));
        assert!(!control.is_paused("telegram"));
    }
}

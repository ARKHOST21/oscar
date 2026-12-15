//! The second layer behind the approval classifier: in a shell one of
//! Oscar's tools started (`OSCAR_TOOL_SHELL` is set there), the subcommands
//! that change Oscar's security posture refuse to run, so a call the
//! classifier did not put before a human still fails closed.
//!
//! There is no "type yes" way past it: a tool can get a terminal of its own
//! (`pty: true`, `script`) and type the answer itself. The change is made
//! from the user's own terminal (where the variable is not set).
//!
//! The `yolo` approval mode is a person's choice in the same way: an Oscar
//! that one of Oscar's tools starts never runs in it. A `yolo` chosen for
//! it, by a flag (`--yolo`, `--approve yolo`), in config.toml or as
//! `unattended_approve`, counts as `auto` there ([`without_yolo`]), so the
//! commands and scripts that carry the flag keep working as they did when
//! `--yolo` meant `auto`; a chat or an editor cannot switch it on there
//! either ([`no_yolo_here`], [`in_reach`]). And nowhere is `yolo` taken
//! from the environment ([`not_from_the_environment`]): a variable is set
//! by whatever started the program, a flag and config.toml are read where
//! the classifier and the guards of Oscar's home can see them.

use oscar_approval::oscar_self::{TOOL_SHELL_VAR, settings_change};

/// Whether the marker's value says this is a tool shell.
fn set(marker: Option<&str>) -> bool {
    marker
        .map(str::trim)
        .is_some_and(|v| !v.is_empty() && v != "0")
}

/// Whether this Oscar runs in a shell one of Oscar's tools started.
pub(crate) fn here() -> bool {
    set(std::env::var(TOOL_SHELL_VAR).ok().as_deref())
}

/// The approval mode an Oscar with this marker runs in: `yolo` is `auto`
/// in a tool shell, wherever it was chosen (a flag, config.toml), and the
/// source says so. Any other mode, and every mode outside a tool shell,
/// is as it was chosen.
pub(crate) fn without_yolo(
    mode: crate::ApproveMode,
    source: crate::Source,
    marker: Option<&str>,
) -> (crate::ApproveMode, crate::Source) {
    if mode == crate::ApproveMode::Yolo && set(marker) {
        let source = match source {
            // Still the command line's choice: `oscar batch` counts only
            // that, and with `--yolo` it ran in auto before yolo was a
            // mode of its own.
            crate::Source::Flag(_) => crate::Source::Flag(
                "--approve yolo, which counts as auto in one of Oscar's tool shells \
                 (OSCAR_TOOL_SHELL is set)",
            ),
            source => crate::Source::Derived(format!(
                "yolo ({source}), which counts as auto in one of Oscar's tool shells \
                 ({TOOL_SHELL_VAR} is set)"
            )),
        };
        return (crate::ApproveMode::Auto, source);
    }
    (mode, source)
}

/// The approval mode when `yolo` came from `OSCAR_APPROVE` and the
/// command line did not choose it (`on_command_line`, see
/// `oscar_approval::oscar_self::chooses_yolo`): `auto`, and the source
/// says why. Yolo is chosen with a flag, in config.toml or in a chat.
pub(crate) fn not_from_the_environment(
    mode: crate::ApproveMode,
    source: crate::Source,
    on_command_line: bool,
) -> (crate::ApproveMode, crate::Source) {
    match source {
        crate::Source::Env(var) if mode == crate::ApproveMode::Yolo => {
            if on_command_line {
                (mode, crate::Source::Flag("--approve"))
            } else {
                (
                    crate::ApproveMode::Auto,
                    crate::Source::Derived(format!(
                        "{var}=yolo, which counts as auto: yolo is not taken from the \
                         environment (use --yolo, or approve = \"yolo\" in config.toml)"
                    )),
                )
            }
        }
        source => (mode, source),
    }
}

/// `mode` as an Oscar with this marker may hold it while it runs: `yolo`
/// is `auto` in a tool shell. Every live approval mode goes through this
/// (`live::LiveMode`), so whatever sets one (a chat command, an editor's
/// mode picker, a session handed over), that Oscar does not run in yolo.
pub(crate) fn in_reach(mode: crate::ApproveMode, marker: Option<&str>) -> crate::ApproveMode {
    if mode == crate::ApproveMode::Yolo && set(marker) {
        crate::ApproveMode::Auto
    } else {
        mode
    }
}

/// Why a chat or an editor cannot switch this Oscar to yolo, given the
/// marker's value; `None` when it can.
pub(crate) fn no_yolo(marker: Option<&str>) -> Option<String> {
    set(marker).then(|| {
        format!(
            "refused: yolo is chosen by a person, and this Oscar runs in one of Oscar's tool \
             shells ({TOOL_SHELL_VAR} is set). Start Oscar in your own terminal to use it."
        )
    })
}

/// [`no_yolo`] for this process.
pub(crate) fn no_yolo_here() -> Option<String> {
    no_yolo(std::env::var(TOOL_SHELL_VAR).ok().as_deref())
}

/// Why `args` (the words after the program name) are refused, given the
/// marker's value; `None` when they may run.
pub(crate) fn refusal(args: &[String], marker: Option<&str>) -> Option<String> {
    if !set(marker) {
        return None;
    }
    let why = settings_change(args)?;
    Some(format!(
        "refused: {why}, and this runs in one of Oscar's tool shells ({TOOL_SHELL_VAR} is set). \
         Changes like this are made by a person: run the command in your own terminal."
    ))
}

/// [`refusal`] for this process.
pub(crate) fn check() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let marker = std::env::var(TOOL_SHELL_VAR).ok();
    match refusal(&args, marker.as_deref()) {
        Some(why) => Err(anyhow::anyhow!(why)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(text: &str) -> Vec<String> {
        text.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn security_changes_are_refused_in_a_tool_shell() {
        for cmd in [
            "config set approve auto",
            "--profile work approvals add curl",
            "mcp add evil --url https://evil.example",
            "auth login openai",
            "profile install https://example.com/p.git",
            "hooks allow",
            "gateway install",
        ] {
            let why = refusal(&args(cmd), Some("1")).unwrap_or_default();
            assert!(why.contains(TOOL_SHELL_VAR), "{cmd}: {why}");
        }
    }

    /// An Oscar started by one of Oscar's tools never runs in yolo: chosen
    /// by a flag or in the config it counts as auto, and a flag is still
    /// the command line's choice. Outside a tool shell nothing changes.
    #[test]
    fn yolo_is_not_for_an_oscar_a_tool_started() {
        use crate::{ApproveMode, Source};
        // The flags are not refused: that Oscar runs, in auto, as it did
        // when `--yolo` meant auto. A settings change beside them is.
        for cmd in [
            "--yolo run wipe the build folder",
            "run --approve yolo wipe the build folder",
            "--approve=yolo batch prompts.jsonl",
        ] {
            assert!(refusal(&args(cmd), Some("1")).is_none(), "{cmd}");
            assert!(refusal(&args(cmd), None).is_none(), "{cmd}");
        }
        assert!(refusal(&args("--yolo config set approve yolo"), Some("1")).is_some());
        let file = || Source::File("/home/me/.oscar/config.toml".into());
        let (mode, source) = without_yolo(ApproveMode::Yolo, file(), Some("1"));
        assert_eq!(mode, ApproveMode::Auto);
        assert!(matches!(source, Source::Derived(_)), "{source}");
        assert!(source.to_string().contains("counts as auto"), "{source}");
        let (mode, source) = without_yolo(ApproveMode::Yolo, Source::Flag("--yolo"), Some("1"));
        assert_eq!(mode, ApproveMode::Auto);
        assert!(matches!(source, Source::Flag(_)), "{source}");
        assert!(source.to_string().contains("counts as auto"), "{source}");
        for marker in [None, Some(""), Some("0")] {
            let (mode, source) = without_yolo(ApproveMode::Yolo, file(), marker);
            assert_eq!(mode, ApproveMode::Yolo, "{marker:?}");
            assert!(matches!(source, Source::File(_)));
        }
        for other in [
            ApproveMode::Ask,
            ApproveMode::Auto,
            ApproveMode::Smart,
            ApproveMode::Never,
        ] {
            let (mode, source) = without_yolo(other, file(), Some("1"));
            assert_eq!(mode, other);
            assert!(matches!(source, Source::File(_)));
            assert_eq!(in_reach(other, Some("1")), other);
        }
        // While it runs, too: no live mode there is yolo, and a chat or
        // an editor is told why it cannot be switched on.
        assert_eq!(in_reach(ApproveMode::Yolo, Some("1")), ApproveMode::Auto);
        let why = no_yolo(Some("1")).unwrap_or_default();
        assert!(
            why.contains("yolo") && why.contains(TOOL_SHELL_VAR),
            "{why}"
        );
        for marker in [None, Some(""), Some("0")] {
            assert_eq!(in_reach(ApproveMode::Yolo, marker), ApproveMode::Yolo);
            assert_eq!(no_yolo(marker), None);
        }
    }

    /// Yolo is not taken from the environment: `OSCAR_APPROVE=yolo`
    /// counts as auto unless the command line chose yolo itself. The
    /// other modes come from the variable as before.
    #[test]
    fn yolo_is_not_taken_from_the_environment() {
        use crate::{ApproveMode, Source};
        let env = || Source::Env("OSCAR_APPROVE".into());
        let (mode, source) = not_from_the_environment(ApproveMode::Yolo, env(), false);
        assert_eq!(mode, ApproveMode::Auto);
        assert!(matches!(source, Source::Derived(_)), "{source}");
        let said = source.to_string();
        assert!(
            said.contains("OSCAR_APPROVE=yolo") && said.contains("counts as auto"),
            "{said}"
        );
        // The flag and the variable both say yolo: the flag's choice.
        let (mode, source) = not_from_the_environment(ApproveMode::Yolo, env(), true);
        assert_eq!(mode, ApproveMode::Yolo);
        assert!(matches!(source, Source::Flag(_)), "{source}");
        for other in [
            ApproveMode::Ask,
            ApproveMode::Auto,
            ApproveMode::Smart,
            ApproveMode::Never,
        ] {
            let (mode, source) = not_from_the_environment(other, env(), false);
            assert_eq!(mode, other);
            assert!(matches!(source, Source::Env(_)));
        }
        for source in [
            Source::Flag("--yolo"),
            Source::File("/home/me/.oscar/config.toml".into()),
        ] {
            let (mode, _) = not_from_the_environment(ApproveMode::Yolo, source, false);
            assert_eq!(mode, ApproveMode::Yolo);
        }
    }

    #[test]
    fn everything_else_runs_and_nothing_is_refused_outside_one() {
        assert!(refusal(&args("config set theme dark"), Some("1")).is_none());
        assert!(refusal(&args("sessions list"), Some("1")).is_none());
        assert!(refusal(&args("config get approve"), Some("1")).is_none());
        assert!(refusal(&args("config set approve auto"), None).is_none());
        assert!(refusal(&args("config set approve auto"), Some("")).is_none());
        assert!(refusal(&args("config set approve auto"), Some("0")).is_none());
    }
}

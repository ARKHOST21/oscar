//! The second layer behind the approval classifier: in a shell one of
//! Oscar's tools started (`OSCAR_TOOL_SHELL` is set there), the subcommands
//! that change Oscar's security posture refuse to run, so a call the
//! classifier did not put before a human still fails closed.
//!
//! There is no "type yes" way past it: a tool can get a terminal of its own
//! (`pty: true`, `script`) and type the answer itself. The change is made
//! from the user's own terminal (where the variable is not set).

use oscar_approval::oscar_self::{TOOL_SHELL_VAR, security_change};

/// Why `args` (the words after the program name) are refused, given the
/// marker's value; `None` when they may run.
pub(crate) fn refusal(args: &[String], marker: Option<&str>) -> Option<String> {
    marker
        .map(str::trim)
        .filter(|v| !v.is_empty() && *v != "0")?;
    let why = security_change(args)?;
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

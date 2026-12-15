//! Shell mode in the chats: a line starting with `!` is a command the user
//! runs themselves, not a message.
//!
//! - `!command` runs it and shows the output. No model turn, no tokens,
//!   nothing added to the conversation.
//! - `!!command` does the same, and the command with its output (redacted,
//!   at most [`CONTEXT_CHARS`] characters) goes to Oscar with the next
//!   message, so you can ask about it.
//!
//! It is the user's own command, so there is no approval prompt; it runs
//! like a command typed in a terminal: on this machine, in the workspace
//! folder, with `bash -c`, whatever the sandbox mode (Oscar's own tools use
//! the sandbox, not this). The guards of host commands still apply: Oscar's
//! secrets (API keys, tokens, password-manager sessions in its environment)
//! are not passed to it, a command naming Oscar's own data is refused, and
//! every command is written to the audit log (`user_command`). Its input is
//! not connected (interactive programs belong in a terminal; Ctrl+Z
//! suspends Oscar), and it is stopped after [`TIMEOUT`].
//!
//! Chat gateways never see this: there `!` starts Oscar's own commands.

use crate::Cfg;
use std::time::Duration;

/// A shell-mode command is stopped after this long.
pub const TIMEOUT: Duration = Duration::from_secs(600);
/// Output shown in the chat: the last this many characters.
pub const SHOWN_CHARS: usize = 64_000;
/// Output handed to Oscar with `!!`: at most this many characters.
pub const CONTEXT_CHARS: usize = 8_000;

/// What `!` alone says.
pub const USAGE: &str = "!<command> runs a shell command yourself in the workspace (no model turn, \
                         nothing sent to Oscar); !!<command> also gives Oscar the command and its \
                         output with your next message.";

/// How a shell-mode command went.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub command: String,
    /// stdout then stderr.
    pub output: String,
    /// The exit status, or why it did not run (refused, timed out).
    pub status: Result<i32, String>,
    pub took: Duration,
}

impl Outcome {
    pub fn ok(&self) -> bool {
        self.status == Ok(0)
    }

    /// `exit 0 · 1.2s`, `exit 2 · 0.1s`, or why it did not run.
    pub fn summary(&self) -> String {
        match &self.status {
            Ok(code) => format!("exit {code} · {:.1}s", self.took.as_secs_f32()),
            Err(why) => why.clone(),
        }
    }

    /// The output to show: its end when long (with a note), or a note when
    /// there is none.
    pub fn shown(&self) -> String {
        let text = self.output.trim_end();
        if text.is_empty() {
            return match &self.status {
                Ok(_) => "(no output)".into(),
                Err(why) => why.clone(),
            };
        }
        let count = text.chars().count();
        if count <= SHOWN_CHARS {
            return text.to_string();
        }
        let tail: String = text.chars().skip(count - SHOWN_CHARS).collect();
        format!(
            "[… the first {} characters are not shown …]\n{tail}",
            count - SHOWN_CHARS
        )
    }

    /// What `!!` hands to Oscar with the next message: the command, how it
    /// ended and its output, redacted, at most [`CONTEXT_CHARS`] of output
    /// (the start and the end when longer).
    pub fn context(&self) -> String {
        let output = oscar_core::redact(self.output.trim_end());
        let count = output.chars().count();
        let output = if count > CONTEXT_CHARS {
            let head: String = output.chars().take(CONTEXT_CHARS / 4).collect();
            let tail: String = output
                .chars()
                .skip(count - (CONTEXT_CHARS - CONTEXT_CHARS / 4))
                .collect();
            format!(
                "{head}\n[… {} characters left out …]\n{tail}",
                count - CONTEXT_CHARS
            )
        } else {
            output
        };
        let status = match &self.status {
            Ok(code) => format!("exit status {code}"),
            Err(why) => why.clone(),
        };
        format!(
            "[The user ran this shell command themselves in the workspace (shell mode) and shared \
             it with you: `{}` ({status}).]\nOutput:\n```\n{output}\n```",
            oscar_core::redact(&self.command)
        )
    }
}

/// The host shell the user's own commands run in (shell mode, a batch's
/// `setup` and `check`): the workspace, Oscar's secrets left out, the
/// protected paths refused, audited as `user_command`.
pub(crate) fn shell(cfg: &Cfg) -> oscar_tools::host::HostShell {
    users(
        oscar_tools::host::HostShell::new(
            &cfg.workspace,
            cfg.protected(),
            Some(cfg.home.join("audit").join("commands.jsonl")),
        )
        .with_readable(cfg.readable_dirs()),
    )
}

/// `shell` as the user's own: audited as `user_command`, and not one of
/// Oscar's tool shells, so `oscar config set …` works as in a terminal.
fn users(shell: oscar_tools::host::HostShell) -> oscar_tools::host::HostShell {
    shell.with_audit_event("user_command").as_users_own()
}

/// Run `command` as the user's own (see the module notes).
pub async fn run(cfg: &Cfg, command: &str) -> Outcome {
    run_in(&shell(cfg), command, TIMEOUT).await
}

async fn run_in(shell: &oscar_tools::host::HostShell, command: &str, timeout: Duration) -> Outcome {
    /// A command stopped by the user (the future dropped) is audited too.
    struct Running<'a> {
        shell: &'a oscar_tools::host::HostShell,
        command: &'a str,
        started: std::time::Instant,
        done: bool,
    }
    impl Drop for Running<'_> {
        fn drop(&mut self) {
            if !self.done {
                self.shell.audit(
                    self.command,
                    Err("stopped by the user".into()),
                    self.started.elapsed(),
                );
            }
        }
    }
    let started = std::time::Instant::now();
    let mut running = Running {
        shell,
        command,
        started,
        done: false,
    };
    let result = shell.exec(command, timeout).await;
    running.done = true;
    let (output, status) = match result {
        Ok((output, code)) => (output, Ok(code)),
        Err(why) => (String::new(), Err(why)),
    };
    Outcome {
        command: command.to_string(),
        output,
        status,
        took: started.elapsed(),
    }
}

/// The command the user meant when `command` starts with the name of one of
/// Oscar's chat commands that the shell does not know (`!steer …`, written
/// the way the chat gateways write Oscar's commands): `/steer …`. Run, the
/// line could only fail as "command not found". A name the shell knows
/// (`diff`, `clear`, `help`) runs as typed.
pub fn meant_command(command: &str) -> Option<String> {
    let word = command.split_whitespace().next()?;
    let slash = format!("/{word}");
    if !oscar_tui::complete::COMMANDS
        .iter()
        .any(|c| c.name == slash)
        || shell_knows(word)
    {
        return None;
    }
    Some(format!("/{}", command.trim()))
}

/// What to say instead of running a line [`meant_command`] caught.
pub fn meant_note(meant: &str) -> String {
    let name = meant.split_whitespace().next().unwrap_or(meant);
    format!(
        "Nothing was run: a line starting with ! is a shell command here, and the shell has no \
         `{}`. Oscar's command is {name}.",
        name.trim_start_matches('/')
    )
}

/// Whether bash runs `word` as something: a program on the PATH, a builtin,
/// a keyword. When it cannot be asked, the line runs as typed.
fn shell_knows(word: &str) -> bool {
    use std::process::{Command, Stdio};
    Command::new("bash")
        .args(["-c", "type -t -- \"$1\"", "_", word])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_or(true, |status| status.success())
}

/// `!` or `!!` and the command after it, for a typed line; `None` when the
/// line is not shell mode.
pub fn parse(line: &str) -> Option<(bool, &str)> {
    if let Some(rest) = line.strip_prefix("!!") {
        return Some((true, rest.trim()));
    }
    line.strip_prefix('!').map(|rest| (false, rest.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("shell-mode-{name}"))
    }

    #[test]
    fn an_oscar_command_the_shell_does_not_know_is_not_run() {
        assert_eq!(
            meant_command("steer also the other two addresses"),
            Some("/steer also the other two addresses".to_string())
        );
        assert_eq!(meant_command("stop"), Some("/stop".to_string()));
        // Names the shell knows run as typed: a program, a builtin.
        assert_eq!(meant_command("help"), None);
        assert_eq!(meant_command("history"), None);
        // Not one of Oscar's commands.
        assert_eq!(meant_command("git status"), None);
        assert_eq!(meant_command("no-such-program-here x"), None);
        assert_eq!(meant_command(""), None);
        assert_eq!(
            meant_note("/steer also"),
            "Nothing was run: a line starting with ! is a shell command here, and the shell has \
             no `steer`. Oscar's command is /steer."
        );
    }

    #[test]
    fn bang_lines_parse_into_share_and_command() {
        assert_eq!(parse("!git status"), Some((false, "git status")));
        assert_eq!(parse("!!cargo test "), Some((true, "cargo test")));
        assert_eq!(parse("!"), Some((false, "")));
        assert_eq!(parse("hello !there"), None);
    }

    #[tokio::test]
    async fn commands_run_in_the_workspace_without_secrets_and_are_audited() {
        let root = temp("run");
        let workspace = root.join("ws");
        let home = root.join("home");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&home).unwrap();
        let audit = home.join("audit").join("commands.jsonl");
        let shell = users(oscar_tools::host::HostShell::new(
            &workspace,
            vec![home.clone()],
            Some(audit.clone()),
        ));
        // HOME and PATH are passed like in a terminal; secret-named
        // variables (here: any `*_TOKEN` Oscar's process has) are not, and
        // it is no tool shell (the oscar binary takes settings from it).
        let out = run_in(
            &shell,
            "pwd; env | grep -c '_TOKEN=' || true; env | grep -c '^OSCAR_TOOL_SHELL=' || true; \
             echo to-stderr >&2; exit 3",
            Duration::from_secs(20),
        )
        .await;
        assert_eq!(out.status, Ok(3));
        assert!(!out.ok());
        let lines: Vec<&str> = out.output.lines().collect();
        assert_eq!(
            std::path::Path::new(lines[0]).canonicalize().unwrap(),
            workspace.canonicalize().unwrap()
        );
        assert_eq!(lines[1], "0", "no secret-named variable reaches it");
        assert_eq!(lines[2], "0", "not marked as one of Oscar's tool shells");
        assert!(out.output.contains("to-stderr"));
        assert!(out.summary().starts_with("exit 3 · "));
        let log = std::fs::read_to_string(&audit).unwrap();
        assert!(log.contains("\"event\":\"user_command\""), "{log}");
        assert!(log.contains("exit 3"), "{log}");
        // Naming Oscar's own data is refused (and audited).
        let refused = run_in(
            &shell,
            &format!("cat {}/credentials.env", home.display()),
            Duration::from_secs(20),
        )
        .await;
        assert!(refused.status.is_err());
        assert!(
            refused.shown().contains("refusing to run"),
            "{}",
            refused.shown()
        );
        // Too slow: stopped.
        let slow = run_in(&shell, "sleep 5", Duration::from_millis(300)).await;
        assert!(slow.status.unwrap_err().contains("timed out"));
        // Stopped by the user (Ctrl-C drops it): audited all the same.
        let stopped = tokio::time::timeout(
            Duration::from_millis(300),
            run_in(&shell, "sleep 7", Duration::from_secs(20)),
        )
        .await;
        assert!(stopped.is_err());
        let log = std::fs::read_to_string(&audit).unwrap();
        assert!(log.contains("stopped by the user"), "{log}");
        assert!(log.contains("sleep 7"), "{log}");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn shared_output_is_redacted_and_capped_and_shown_output_keeps_its_end() {
        let long: String = (0..3000).map(|i| format!("row {i}\n")).collect();
        let out = Outcome {
            command: "cat log  # key sk-abcdefghijklmnopqrstuvwxyz0123".into(),
            output: format!("token sk-abcdefghijklmnopqrstuvwxyz0123\n{long}"),
            status: Ok(0),
            took: Duration::from_millis(1200),
        };
        let context = out.context();
        assert!(
            !context.contains("sk-abcdefghijklmnopqrstuvwxyz0123"),
            "redacted"
        );
        assert!(context.contains("shell mode"));
        assert!(context.contains("exit status 0"));
        assert!(context.contains("characters left out"));
        assert!(context.contains("row 2999"), "the end is kept");
        assert!(context.chars().count() < CONTEXT_CHARS + 600);
        let shown = out.shown();
        assert!(shown.ends_with("row 2999"));
        assert!(shown.chars().count() <= SHOWN_CHARS + 80);
        assert_eq!(out.summary(), "exit 0 · 1.2s");
        let quiet = Outcome {
            output: String::new(),
            ..out
        };
        assert_eq!(quiet.shown(), "(no output)");
    }
}

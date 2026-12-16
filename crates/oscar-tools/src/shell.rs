use crate::host::Ran;
use crate::jail::Jail;
use crate::{schema, spec, string_arg, u64_arg};
use async_trait::async_trait;
use oscar_core::{Tool, ToolContext, ToolError, ToolOutput, ToolSpec};
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

/// Where `bash` runs.
#[derive(Clone)]
pub enum Executor {
    /// Namespace sandbox: only the workspace, no network.
    Jail(Jail),
    /// The machine, as the user running Oscar (see `host`).
    Host(crate::host::HostShell),
    /// A long-lived container for the workspace (see `docker`).
    Docker(Arc<crate::docker::DockerBox>),
    /// Another machine over SSH (see `ssh`).
    Ssh(Arc<crate::ssh::SshHost>),
    /// The configured backend cannot be used: every command is refused
    /// with this reason (never run somewhere else instead).
    Unavailable(String),
}

/// A background command, started: the local process, how to stop it where
/// it really runs, and the check to make when it ends.
pub struct Started {
    pub child: tokio::process::Child,
    pub killer: Option<Box<dyn Fn() + Send + Sync>>,
    pub finish: Option<Box<dyn FnOnce() -> Option<String> + Send>>,
}

/// Output a foreground command may return before it is cut (when large
/// outputs are not saved by the toolbox).
pub const DEFAULT_OUTPUT_CAP: usize = 64 * 1024;

/// How long a foreground command may run unless the call says otherwise.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(180);

type Check = Option<Box<dyn FnOnce() -> Option<String> + Send>>;

pub struct Bash {
    executor: Executor,
    /// Output kept from one foreground command; the rest is cut.
    output_cap: usize,
    /// Where background processes are tracked, and whose they are; `None`
    /// where there is no conversation (background runs are refused).
    processes: Option<(Arc<crate::process::ProcessRegistry>, String)>,
    /// Report a background process's exit unless the call says otherwise
    /// (on where someone watches the conversation).
    notify_default: bool,
    /// A foreground command still running after this long moves to the
    /// background (`bash_auto_background_secs`; off when `None`).
    auto_background: Option<Duration>,
    /// `SUDO_PASSWORD`, when the user configured one (host mode only; see
    /// `sudo`).
    sudo_password: Option<oscar_core::Secret>,
    /// `sudo_unattended = on`: `sudo_password` is used where no terminal
    /// chat runs the conversation too.
    sudo_unattended: bool,
}

impl Bash {
    pub fn new(jail: Jail) -> Self {
        Self::with_executor(Executor::Jail(jail))
    }

    pub fn with_executor(executor: Executor) -> Self {
        Self {
            executor,
            output_cap: DEFAULT_OUTPUT_CAP,
            processes: None,
            notify_default: false,
            auto_background: None,
            sudo_password: None,
            sudo_unattended: false,
        }
    }

    /// Use this sudo password (`SUDO_PASSWORD`) for commands that need one,
    /// where they run on this machine, without asking — in a terminal
    /// chat's conversation only (see `sudo`), unless
    /// [`Self::with_sudo_unattended`].
    pub fn with_sudo_password(mut self, password: Option<oscar_core::Secret>) -> Self {
        self.sudo_password = password.filter(|p| !p.is_empty());
        self
    }

    /// `sudo_unattended = on`: the sudo password is used where nobody is
    /// present too (gateways, scheduled jobs), after the approval check.
    pub fn with_sudo_unattended(mut self, on: bool) -> Self {
        self.sudo_unattended = on;
        self
    }

    /// Get `command` ready to run: on this machine, a command that uses
    /// sudo gets what it needs (see `sudo`); elsewhere it runs as written.
    async fn prepare(&self, command: &str, pty: bool) -> Result<crate::sudo::Prepared, String> {
        match &self.executor {
            Executor::Host(host) => {
                crate::sudo::prepare(
                    command,
                    host,
                    crate::sudo::Context {
                        conversation: self.processes.as_ref().map(|(_, owner)| owner.as_str()),
                        configured: self.sudo_password.as_ref(),
                        unattended: self.sudo_unattended,
                        pty,
                    },
                )
                .await
            }
            _ => Ok(crate::sudo::Prepared::unchanged(command)),
        }
    }

    /// Keep up to `bytes` of a command's output (the toolbox saves long
    /// outputs to a file and shows the model head and tail).
    pub fn with_output_cap(mut self, bytes: usize) -> Self {
        self.output_cap = bytes.max(1024);
        self
    }

    /// Allow `background: true`, tracked in `registry` for `owner` (the
    /// conversation).
    pub fn with_processes(
        mut self,
        registry: Arc<crate::process::ProcessRegistry>,
        owner: impl Into<String>,
    ) -> Self {
        self.processes = Some((registry, owner.into()));
        self
    }

    /// Whether `notify_on_complete` defaults to on.
    pub fn with_notify_default(mut self, on: bool) -> Self {
        self.notify_default = on;
        self
    }

    /// Move a foreground command to the background once it has run this
    /// long (where it runs on this machine and processes are tracked).
    pub fn with_auto_background(mut self, after: Option<Duration>) -> Self {
        self.auto_background = after.filter(|d| !d.is_zero());
        self
    }

    /// Pass these secret variables to commands (the sandbox and the host;
    /// containers and SSH hosts get none).
    pub fn with_env(mut self, env: crate::env_pass::EnvPass) -> Self {
        self.executor = match self.executor {
            Executor::Jail(jail) => Executor::Jail(jail.with_env(env)),
            Executor::Host(host) => Executor::Host(host.with_env(env)),
            other => other,
        };
        self
    }

    fn describe(&self) -> String {
        let place = match &self.executor {
            Executor::Jail(_) => {
                "Run a shell command in the workspace sandbox: only the workspace \
                                  exists (at /work) and there is no network."
                    .to_string()
            }
            Executor::Host(_) => {
                "Run a shell command on this machine, in the workspace directory, \
                                  with network. Commands that change things need approval."
                    .to_string()
            }
            Executor::Docker(d) => format!(
                "Run a shell command in this workspace's Docker container: {}. Commands that \
                 change things need approval.",
                d.describe()
            ),
            Executor::Ssh(s) => format!(
                "Run a shell command on the remote host {} over SSH, starting in {}, with that \
                 host's network. Commands that change things need approval.",
                s.label(),
                s.workspace().display()
            ),
            Executor::Unavailable(why) => {
                return format!("Run a shell command. Unavailable right now: {why}.");
            }
        };
        match self.auto_background {
            Some(after) if self.processes.is_some() && self.local() => format!(
                "{place} A command still running after {}s moves to the background by itself \
                 and you get its process_id.",
                after.as_secs()
            ),
            _ => place,
        }
    }

    /// Commands run on this machine (the sandbox or the host).
    fn local(&self) -> bool {
        matches!(self.executor, Executor::Jail(_) | Executor::Host(_))
    }

    /// `command` run in `workdir` (checked to be within reach), as the
    /// executor sees it: `cd <dir> && …`.
    fn in_workdir(
        &self,
        command: &str,
        workdir: Option<&str>,
        ctx: &ToolContext,
    ) -> Result<String, ToolError> {
        let Some(dir) = workdir
            .map(str::trim)
            .filter(|d| !d.is_empty() && *d != ".")
        else {
            return Ok(command.to_string());
        };
        let resolved = crate::resolve_for(ctx, dir)?;
        if let Some(why) = ctx.paths.write_block(&resolved) {
            return Err(ToolError::Failed(format!("workdir: {why}")));
        }
        if !matches!(ctx.reach, oscar_core::Reach::Remote(_)) && !resolved.is_dir() {
            return Err(ToolError::Failed(format!(
                "workdir {} is not a folder",
                resolved.display()
            )));
        }
        let shown = match &self.executor {
            // The sandbox sees the workspace at /work.
            Executor::Jail(_) => {
                let root = ctx
                    .workspace
                    .canonicalize()
                    .unwrap_or_else(|_| ctx.workspace.clone());
                match resolved.strip_prefix(&root) {
                    Ok(rel) if rel.as_os_str().is_empty() => "/work".to_string(),
                    Ok(rel) => format!("/work/{}", rel.display()),
                    Err(_) => {
                        return Err(ToolError::Failed(format!(
                            "workdir {dir} is outside the workspace"
                        )));
                    }
                }
            }
            _ => resolved.display().to_string(),
        };
        Ok(format!(
            "cd {} && {command}",
            oscar_approval::shell_word(&shown)
        ))
    }
}

/// `timeout` (seconds) or `timeout_ms`, else the default.
fn timeout_of(args: &serde_json::Value) -> Duration {
    if let Some(secs) = u64_arg(args, "timeout") {
        return Duration::from_secs(secs.max(1));
    }
    if let Some(ms) = u64_arg(args, "timeout_ms") {
        return Duration::from_millis(ms.max(1));
    }
    DEFAULT_TIMEOUT
}

/// What a non-zero exit status means, where it is well known, and whether
/// it is no error, as the reference agent tells its model: `grep` finding
/// nothing, `diff` finding a difference and a false `test` are no error;
/// others name their cause. The last command of a line sets the status.
/// Above 128 it is usually a signal that ended the command.
fn exit_meaning(command: &str, code: i32) -> Option<(String, bool)> {
    if code > 128 {
        let signal = code - 128;
        let what = match signal {
            3 => "SIGQUIT (quit from the keyboard)",
            4 => "SIGILL (illegal instruction: a broken binary or the wrong architecture)",
            6 => "SIGABRT (abort: a failed assertion or a fatal runtime error)",
            7 => "SIGBUS (bus error: bad memory access)",
            8 => "SIGFPE (fatal arithmetic error, such as a division by zero)",
            9 => "SIGKILL (often the system running out of memory, or kill -9)",
            11 => "SIGSEGV (segmentation fault: the program crashed)",
            13 => "SIGPIPE (it wrote to a pipe whose reader had exited)",
            15 => "SIGTERM (it was told to stop)",
            24 => "SIGXCPU (CPU time limit exceeded)",
            25 => "SIGXFSZ (file size limit exceeded)",
            _ => return None,
        };
        return Some((
            format!("usually the command was ended by signal {signal}, {what}"),
            false,
        ));
    }
    if code == 1 && false_test_before_echo(command) {
        return Some((
            "the condition is false, which is not an error".to_string(),
            true,
        ));
    }
    // Read as the shell reads it: a `|` or `;` in quotes (`grep -E
    // 'a|b'`) or in a comment ends no command.
    let parsed = oscar_approval::parse(command);
    let words = parsed
        .segments
        .iter()
        .rev()
        .find_map(|segment| match segment {
            oscar_approval::Segment::Program { program, args } => {
                Some(std::iter::once(program).chain(args))
            }
            oscar_approval::Segment::Redirect { .. } => None,
        })?;
    let program = words
        .map(String::as_str)
        .find(|word| !word.contains('=') || word.starts_with('-'))?;
    let program = program.rsplit('/').next().unwrap_or(program);
    let (meaning, no_error) = match (program, code) {
        ("grep" | "egrep" | "fgrep" | "rg" | "ag" | "ack", 1) => {
            ("no matches found, which is not an error", true)
        }
        ("diff" | "colordiff", 1) => ("the files differ, which is not an error", true),
        ("test" | "[", 1) => ("the condition is false, which is not an error", true),
        ("find", 1) => (
            "some folders could not be read; what it found may still be valid",
            false,
        ),
        ("curl", 6) => ("could not resolve the host", false),
        ("curl", 7) => ("could not connect to the host", false),
        ("curl", 22) => (
            "the server answered with an HTTP error (such as 404 or 500)",
            false,
        ),
        ("curl", 28) => ("the request timed out", false),
        ("git", 1) => (
            "often normal: `git diff` returns 1 when files differ, for example",
            false,
        ),
        _ => return None,
    };
    Some((meaning.to_string(), no_error))
}

/// Whether a line ends with echoes behind a test, `[ -n "$out" ] && echo
/// "$out"` or `… && { echo …; echo …; }`, alone or as the end of the body
/// of loops (`…; done`), so that its status 1 can only be that test being
/// false: the echoes did not run. Only that exact shape: another `&&` or
/// `||` anywhere, `exit`, `set`, `return` or `trap`, a subshell, a
/// here-document, a backtick, or a redirect or arithmetic in the echoes
/// could set the status otherwise, and the line is left to the rules for
/// its last command.
fn false_test_before_echo(command: &str) -> bool {
    // The line with what is quoted, escaped or inside `$( … )` blanked out,
    // so that only its own structure is left.
    let text: Vec<char> = command.chars().collect();
    let mut top = Vec::with_capacity(text.len());
    let (mut single, mut double, mut depth) = (false, false, 0usize);
    let mut i = 0;
    while i < text.len() {
        let c = text[i];
        if single {
            single = c != '\'';
            top.push('_');
        } else if c == '\\' {
            top.push('_');
            if i + 1 < text.len() {
                top.push('_');
                i += 1;
            }
        } else if double {
            double = c != '"';
            top.push('_');
        } else if c == '`' {
            return false;
        } else if c == '\'' || c == '"' {
            (single, double) = (c == '\'', c == '"');
            top.push('_');
        } else if c == '(' {
            // A subshell or a function: the status may come from inside.
            if i == 0 || text[i - 1] != '$' {
                return false;
            }
            depth += 1;
            top.push('_');
        } else if c == ')' {
            // One without its `(`: a `case` pattern.
            let Some(outer) = depth.checked_sub(1) else {
                return false;
            };
            depth = outer;
            top.push('_');
        } else {
            // Only the line's own ASCII structure is kept, so that a
            // position in it is one in `text` too.
            top.push(if depth > 0 || !c.is_ascii() { '_' } else { c });
        }
        i += 1;
    }
    if single || double || depth > 0 {
        return false;
    }
    let top: String = top.into_iter().collect();
    let words = |part: &str| -> Vec<String> {
        part.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    };
    if top.contains("<<")
        || top.contains("||")
        || words(&top)
            .iter()
            .any(|w| matches!(w.as_str(), "exit" | "set" | "return" | "trap"))
    {
        return false;
    }
    // The end of the line: loops closing, then the echoes and their test.
    let trim = |s: &str| {
        s.trim_end_matches(|c: char| c.is_whitespace() || c == ';')
            .len()
    };
    let mut end = trim(&top);
    while top[..end].ends_with("done")
        && top[..end - 4]
            .chars()
            .last()
            .is_none_or(|c| c.is_whitespace() || c == ';')
    {
        end = trim(&top[..end - 4]);
    }
    let group = top[..end].ends_with('}');
    if group {
        end = trim(&top[..end - 1]);
    }
    let Some(and) = top[..end].rfind("&&") else {
        return false;
    };
    // The one `&&` of the line.
    if top[..and].contains("&&") {
        return false;
    }
    let mut echoes = top[and + 2..end].trim_start();
    if group {
        let Some(rest) = echoes.strip_prefix('{') else {
            return false;
        };
        echoes = rest;
    }
    let echoes_at = end - echoes.len();
    let original: String = text[echoes_at..end].iter().collect();
    if original.contains("$((") || original.contains("${") {
        return false;
    }
    let pieces: Vec<&str> = echoes
        .split([';', '\n'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if pieces.is_empty()
        || (!group && pieces.len() > 1)
        || !pieces.iter().all(|p| {
            (*p == "echo" || p.starts_with("echo ") || p.starts_with("echo\t"))
                && !p.contains(['&', '|', '>', '<', '{', '}'])
        })
    {
        return false;
    }
    // The test: after the last `;`, line break or `do` before the `&&`.
    let before = &top[..and];
    let from = before.rfind([';', '\n']).map_or(0, |i| i + 1);
    let test = before[from..].trim();
    let test = test.strip_prefix("do ").map_or(test, str::trim);
    let bracketed = (test.starts_with("[ ") && test.ends_with(" ]"))
        || (test.starts_with("[[ ") && test.ends_with(" ]]"))
        || test.starts_with("test ");
    bracketed && !test.contains(['&', '|', '>', '<', '{', '}'])
}

#[async_trait]
impl Tool for Bash {
    fn spec(&self) -> ToolSpec {
        spec(
            "bash",
            &self.describe(),
            schema(
                json!({
                    "command": {"type": "string"},
                    "workdir": {"type": "string", "description": "folder to run in (relative to the workspace; must be within reach)"},
                    "timeout": {"type": "integer", "description": "seconds before a foreground command is stopped (default 180)"},
                    "timeout_ms": {"type": "integer", "description": "the same in milliseconds"},
                    "background": {"type": "boolean", "description": "Only for commands that must keep running after this call (servers, watchers, long builds): returns a process_id at once; use process_manage to read its output, send input or stop it."},
                    "pty": {"type": "boolean", "description": "run on a pseudo-terminal, for interactive programs (REPLs, prompts, TUIs); with background, drive it with process_manage write/submit"},
                    "notify_on_complete": {"type": "boolean", "description": "background only: tell you when it exits (default on in chats), so you need not poll."},
                    "watch": {"type": "array", "items": {"type": "string"}, "description": "background only: tell you when an output line contains one of these texts (or matches /regex/), e.g. [\"error\", \"listening on\"]; reports are rate-limited."},
                    "heartbeat_seconds": {"type": "integer", "description": "background only: every this many seconds (at least 10) while it runs, the output it printed since the last report reaches you with your next tool result or message (nothing when it printed nothing), so a long build or download can be followed without polling."}
                }),
                &["command"],
            ),
            true,
        )
    }

    async fn run(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let background = args.get("background").and_then(|v| v.as_bool()) == Some(true);
        let workdir = args
            .get("workdir")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|d| !d.is_empty() && *d != ".")
            .map(str::to_string);
        let mut output = self.run_command(args, ctx).await?;
        // A `drafts` folder the command made in a git repository (the email
        // skills keep message drafts in `drafts/`) stays out of commits.
        if self.local() && !background {
            let dir = match workdir {
                Some(dir) => crate::resolve_for(ctx, &dir).ok(),
                None => Some(ctx.workspace.clone()),
            };
            if let Some(note) = dir.and_then(|d| crate::drafts::keep_out_of_git(&d.join("drafts")))
            {
                output.content.push('\n');
                output.content.push_str(&note);
            }
        }
        Ok(output)
    }
}

impl Bash {
    /// The command as the tool runs it (see [`Tool::run`], which keeps a
    /// `drafts` folder it made out of commits).
    async fn run_command(
        &self,
        args: serde_json::Value,
        ctx: &ToolContext,
    ) -> Result<ToolOutput, ToolError> {
        let asked = string_arg("bash", &args, "command")?;
        let command = self.in_workdir(&asked, args.get("workdir").and_then(|v| v.as_str()), ctx)?;
        let pty = args.get("pty").and_then(|v| v.as_bool()) == Some(true);
        if pty && !self.local() {
            return Ok(ToolOutput::error(
                "pty is available where commands run on this machine (the workspace sandbox \
                 or the host), not in a container or over SSH",
            ));
        }
        let prepared = match self.prepare(&command, pty).await {
            Ok(prepared) => prepared,
            Err(refusal) => return Ok(ToolOutput::error(refusal)),
        };
        if args.get("background").and_then(|v| v.as_bool()) == Some(true) {
            return self.run_background(&command, &prepared, &args, pty).await;
        }
        let timeout = timeout_of(&args);

        // A foreground command runs as a tracked process where it can step
        // aside into the background: when the user redirects the turn, when
        // it runs past `bash_auto_background_secs`, or to be driven later
        // when it runs on a terminal.
        if let Some((registry, owner)) = &self.processes
            && self.local()
            && (ctx.control.is_some() || self.auto_background.is_some() || pty)
        {
            return self
                .run_attached(
                    registry,
                    owner,
                    ctx.control.as_ref(),
                    &command,
                    &prepared,
                    timeout,
                    pty,
                )
                .await;
        }
        if pty {
            return Ok(ToolOutput::error(
                "pty needs background processes, which are not available here",
            ));
        }

        let ran = match &self.executor {
            Executor::Jail(jail) => {
                if !jail.available() {
                    return Err(ToolError::Unavailable(
                        jail.unavailable_reason().to_string(),
                    ));
                }
                jail.exec(&command, timeout)
                    .await
                    .map(|(text, code)| Ran::Exited(text, code))
            }
            Executor::Host(host) => {
                host.run_script(&command, &prepared.script, timeout, prepared.input.as_ref())
                    .await
            }
            Executor::Docker(d) => d.exec_keeping_output(&command, timeout).await,
            Executor::Ssh(s) => s.exec_keeping_output(&command, timeout).await,
            Executor::Unavailable(why) => return Err(ToolError::Unavailable(why.clone())),
        };
        match ran {
            Ok(Ran::Exited(text, code)) => Ok(self.finished(&command, prepared.finish(text), code)),
            Ok(Ran::TimedOut(text)) => Ok(self.stopped(prepared.finish(text), timeout)),
            Err(e) => Err(ToolError::Failed(e)),
        }
    }
    /// A finished command's result: output cut to the cap, the exit status
    /// noted when not zero, with what it means where that is known (see
    /// [`exit_meaning`]). A status that is no error (`grep` finding
    /// nothing) is not a failed call.
    fn finished(&self, command: &str, text: String, code: i32) -> ToolOutput {
        let mut body = self.capped(text);
        if code == 0 {
            return ToolOutput::ok(body);
        }
        match exit_meaning(command, code) {
            Some((meaning, no_error)) => {
                body.push_str(&format!("\n[exit status {code}: {meaning}]"));
                if no_error {
                    ToolOutput::ok(body)
                } else {
                    ToolOutput::error(body)
                }
            }
            None => {
                body.push_str(&format!("\n[exit status {code}]"));
                ToolOutput::error(body)
            }
        }
    }

    /// A command stopped at its time limit: what it printed until then,
    /// cut to the cap, and what to do for one that takes longer.
    fn stopped(&self, text: String, after: Duration) -> ToolOutput {
        let mut body = self.capped(text);
        if !body.is_empty() && !body.ends_with('\n') {
            body.push('\n');
        }
        let printed = if body.trim().is_empty() {
            "it printed nothing before that"
        } else {
            "above is what it printed until then"
        };
        body.push_str(&format!(
            "[timed out after {}s and stopped; {printed}. For a command that takes longer, \
             give `timeout` more seconds or run it with `background: true`]",
            after.as_secs()
        ));
        ToolOutput::error(body)
    }

    /// Output cut to the cap.
    fn capped(&self, text: String) -> String {
        let mut body = text;
        if body.len() > self.output_cap {
            let mut end = self.output_cap;
            while !body.is_char_boundary(end) {
                end -= 1;
            }
            body.truncate(end);
            body.push_str(&format!(
                "\n… [output truncated at {} KiB]",
                self.output_cap / 1024
            ));
        }
        body
    }

    /// Start a local command for tracking: on a terminal, or with pipes.
    fn spawn_local(
        &self,
        command: &str,
        script: &str,
        pty: bool,
        attached: bool,
    ) -> Result<(crate::process::Spawned, Check), ToolError> {
        match &self.executor {
            Executor::Jail(jail) => {
                if !jail.available() {
                    return Err(ToolError::Unavailable(
                        jail.unavailable_reason().to_string(),
                    ));
                }
                if pty {
                    jail.spawn_pty(command)
                        .map(|(s, check)| (s, Some(check)))
                        .map_err(ToolError::Failed)
                } else {
                    jail.spawn_background(command)
                        .map(|(child, check)| (child.into(), Some(check)))
                        .map_err(ToolError::Failed)
                }
            }
            Executor::Host(host) => {
                // A terminal never gets a password (see `sudo`): the script
                // is the command there.
                let spawned = if pty {
                    host.spawn_pty(command)
                } else if attached {
                    host.spawn_attached_script(command, script).map(Into::into)
                } else {
                    host.spawn_background_script(command, script)
                        .map(Into::into)
                };
                spawned.map(|s| (s, None)).map_err(ToolError::Failed)
            }
            _ => Err(ToolError::Failed("not a local command".into())),
        }
    }

    async fn run_background(
        &self,
        command: &str,
        prepared: &crate::sudo::Prepared,
        args: &serde_json::Value,
        pty: bool,
    ) -> Result<ToolOutput, ToolError> {
        let Some((registry, owner)) = &self.processes else {
            return Ok(ToolOutput::error(
                "background processes are not available here; run it in the foreground",
            ));
        };
        let watch = match crate::process::parse_watch(args) {
            Ok(w) => w,
            Err(e) => {
                return Err(ToolError::InvalidArgs {
                    tool: "bash".into(),
                    message: e,
                });
            }
        };
        let notify = args
            .get("notify_on_complete")
            .and_then(|v| v.as_bool())
            .unwrap_or(self.notify_default);
        let heartbeat = match crate::process::parse_heartbeat(args) {
            Ok(h) => h,
            Err(e) => {
                return Err(ToolError::InvalidArgs {
                    tool: "bash".into(),
                    message: e,
                });
            }
        };
        let started: Result<(crate::process::Spawned, StartExtras), String> = match &self.executor {
            Executor::Jail(_) | Executor::Host(_) => self
                .spawn_local(command, &prepared.script, pty, false)
                .map(|(s, check)| {
                    (
                        s,
                        StartExtras {
                            killer: None,
                            finish: check,
                        },
                    )
                })
                .map_err(|e| e.to_string()),
            Executor::Docker(d) => d.spawn_background(command).await.map(Started::split),
            Executor::Ssh(s) => s.spawn_background(command).await.map(Started::split),
            Executor::Unavailable(why) => Err(why.clone()),
        };
        Ok(match started {
            Ok((mut spawned, extras)) => {
                // The sudo password first; the input stays open after it.
                if let (Some(line), Some(input)) = (&prepared.input, spawned.input.as_mut()) {
                    use tokio::io::AsyncWriteExt;
                    let _ = input.write_all(line.expose().as_bytes()).await;
                    let _ = input.flush().await;
                }
                let watching = watch.len();
                let proc = registry.start_with(
                    owner,
                    command,
                    spawned,
                    crate::process::StartOptions {
                        notify_on_complete: notify,
                        watch,
                        killer: extras.killer,
                        finish: extras.finish,
                        heartbeat,
                        ..Default::default()
                    },
                );
                let mut note = String::from(
                    "Running in the background. process_manage poll/log/wait reads its output; kill stops it. It stops when this Oscar process ends.",
                );
                if pty {
                    note.push_str(
                        " It runs on a terminal: process_manage submit types a line, write sends \
                         keys (\\u0003 is Ctrl-C).",
                    );
                }
                if notify {
                    note.push_str(" You will be told when it exits.");
                }
                if watching > 0 {
                    note.push_str(" Output lines matching the watch patterns are reported.");
                }
                if let Some(every) = heartbeat {
                    note.push_str(&format!(
                        " Every {}s its new output is reported with your next tool result or \
                         message.",
                        every.as_secs()
                    ));
                }
                ToolOutput::ok(
                    json!({
                        "process_id": proc.id,
                        "pid": proc.pid,
                        "note": note,
                    })
                    .to_string(),
                )
            }
            Err(e) => ToolOutput::error(e),
        })
    }
}

/// What a background start brings besides the process.
struct StartExtras {
    killer: Option<Box<dyn Fn() + Send + Sync>>,
    finish: Check,
}

impl Started {
    fn split(self) -> (crate::process::Spawned, StartExtras) {
        (
            self.child.into(),
            StartExtras {
                killer: self.killer,
                finish: self.finish,
            },
        )
    }
}

/// Kills a foreground command whose call was dropped (the user stopped the
/// turn), unless it finished or was moved to the background.
struct KillUnlessKept {
    proc: Option<std::sync::Arc<crate::process::Proc>>,
    registry: std::sync::Arc<crate::process::ProcessRegistry>,
}

impl KillUnlessKept {
    fn keep(mut self) -> std::sync::Arc<crate::process::Proc> {
        self.proc.take().expect("kept once")
    }
}

impl Drop for KillUnlessKept {
    fn drop(&mut self) {
        if let Some(proc) = self.proc.take() {
            self.registry.forget(&proc.id);
            std::thread::spawn(move || proc.kill());
        }
    }
}

/// Wait for `d`, or forever when there is none.
async fn sleep_or_never(d: Option<Duration>) {
    match d {
        Some(d) => tokio::time::sleep(d).await,
        None => std::future::pending().await,
    }
}

impl Bash {
    /// A foreground command that can be moved to the background: it runs
    /// as a tracked (unlisted) process; when the user redirects the turn,
    /// or it runs past the auto-background limit, it is revealed to
    /// `process_manage`, the call returns at once, and its exit is reported
    /// like a process started with `notify_on_complete` (one report,
    /// through the registry, to the model and the people watching).
    #[allow(clippy::too_many_arguments)]
    async fn run_attached(
        &self,
        registry: &std::sync::Arc<crate::process::ProcessRegistry>,
        owner: &str,
        control: Option<&oscar_core::TurnControl>,
        command: &str,
        prepared: &crate::sudo::Prepared,
        timeout: Duration,
        pty: bool,
    ) -> Result<ToolOutput, ToolError> {
        let (mut spawned, check) = self.spawn_local(command, &prepared.script, pty, true)?;
        // As in the plain foreground run, a piped command reads end of
        // input (after the sudo password, when there is one); a terminal
        // stays open for process_manage once moved.
        if !pty {
            if let (Some(line), Some(mut input)) = (&prepared.input, spawned.input.take()) {
                use tokio::io::AsyncWriteExt;
                let _ = input.write_all(line.expose().as_bytes()).await;
                let _ = input.shutdown().await;
            }
            drop(spawned.input.take());
        }
        let clock = std::time::Instant::now();
        let cap = self.output_cap;
        let guard = KillUnlessKept {
            proc: Some(registry.start_attached(
                owner,
                command,
                spawned,
                cap + 1,
                crate::process::StartOptions {
                    finish: check,
                    ..Default::default()
                },
            )),
            registry: registry.clone(),
        };
        let proc = guard.proc.clone().expect("just set");
        let audit = |status: Result<i32, String>| {
            if let Executor::Host(host) = &self.executor {
                host.audit(command, status, clock.elapsed());
            }
        };
        let detach = async {
            match control {
                Some(c) => c.detach_requested().await,
                None => std::future::pending().await,
            }
        };
        let moved = |proc: std::sync::Arc<crate::process::Proc>, why: &str, note: String| {
            // Listed from now on; its exit is reported once, through the
            // registry (like `notify_on_complete`).
            proc.reveal();
            audit(Err(why.to_string()));
            let so_far = proc.last_lines(40);
            let mut body = json!({
                "moved_to_background": true,
                "process_id": proc.id,
                "pid": proc.pid,
                "output_so_far": so_far,
                "note": note,
            });
            if pty {
                body["terminal"] = json!(
                    "it runs on a terminal: process_manage submit types a line, write sends keys"
                );
            }
            Ok(ToolOutput::ok(body.to_string()))
        };
        tokio::select! {
            code = proc.wait_exit() => {
                let proc = guard.keep();
                registry.forget(&proc.id);
                audit(Ok(code));
                if let Some(why) = proc.refused_reason() {
                    return Err(ToolError::Failed(format!("refusing to run: {why}")));
                }
                Ok(self.finished(command, prepared.finish(proc.attached_output()), code))
            }
            _ = tokio::time::sleep(timeout) => {
                let proc = guard.keep();
                registry.forget(&proc.id);
                let stopping = proc.clone();
                let _ = tokio::task::spawn_blocking(move || stopping.kill()).await;
                // What it printed until it was stopped, read to the end.
                let _ = tokio::time::timeout(Duration::from_secs(2), proc.wait_exit()).await;
                audit(Err(format!("timed out after {}s", timeout.as_secs())));
                Ok(self.stopped(prepared.finish(proc.attached_output()), timeout))
            }
            () = detach => {
                let proc = guard.keep();
                moved(
                    proc,
                    "moved to the background",
                    "The user sent a new message while this command ran, so it was \
                     moved to the background and keeps running. You will be told \
                     when it exits; process_manage poll/log/wait reads its output, \
                     kill stops it."
                        .to_string(),
                )
            }
            () = sleep_or_never(self.auto_background) => {
                let proc = guard.keep();
                let after = self.auto_background.unwrap_or_default().as_secs();
                moved(
                    proc,
                    "moved to the background after the auto-background limit",
                    format!(
                        "This command ran longer than {after}s, so it was moved to the \
                         background and keeps running. You will be told when it exits; \
                         process_manage poll/log/wait reads its output, kill stops it."
                    ),
                )
            }
        }
    }
}

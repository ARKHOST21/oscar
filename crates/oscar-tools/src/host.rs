//! Host execution: commands run on the machine as the user running Oscar,
//! in the workspace directory, with network — the same reach a person at a
//! terminal has. The approval gate decides what runs; this module adds three
//! guards of its own:
//! - Oscar's own data (`protected`: keys, audit log, crypto store) is refused
//!   when a command names it;
//! - secrets in Oscar's environment (API keys, tokens, passphrases) are not
//!   passed to commands;
//! - every command is appended to an audit log with its exit status.
//!
//! The textual check on `protected` is a guard against accidents and naive
//! prompts, not a sandbox: in host mode the approval gate is the boundary.
//! Use the workspace sandbox for work you do not want on the host.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::process::Command;

/// How a command run in the foreground ended, on the host
/// ([`HostShell::run_script`]), in a Docker container or over SSH.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ran {
    /// It exited: what it printed (its output, then its errors) and its
    /// exit status: on the host as a shell reports it, elsewhere what the
    /// `docker` or `ssh` program carrying it exited with.
    Exited(String, i32),
    /// It was stopped at its time limit: what it printed until then.
    TimedOut(String),
}

impl Ran {
    /// For a caller that has no use for partial output: a command stopped
    /// at its time limit (`timeout`) is an error.
    pub fn exited(self, timeout: std::time::Duration) -> Result<(String, i32), String> {
        match self {
            Ran::Exited(text, code) => Ok((text, code)),
            Ran::TimedOut(_) => Err(timed_out(timeout)),
        }
    }
}

fn timed_out(timeout: std::time::Duration) -> String {
    format!("timed out after {}s", timeout.as_secs())
}

/// What the audit log records of `outcome`: how the command ended (one
/// stopped at its time limit, `timeout`, as that), without a copy of what
/// it printed, which the log does not hold.
pub(crate) fn recorded(
    outcome: &Result<Ran, String>,
    timeout: std::time::Duration,
) -> Result<(String, i32), String> {
    match outcome {
        Ok(Ran::Exited(_, code)) => Ok((String::new(), *code)),
        Ok(Ran::TimedOut(_)) => Err(timed_out(timeout)),
        Err(e) => Err(e.clone()),
    }
}

/// What a pipe of a command delivers, read as it comes until it closes.
pub(crate) fn collect<R>(pipe: Option<R>) -> (Arc<Mutex<Vec<u8>>>, tokio::task::JoinHandle<()>)
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    use tokio::io::AsyncReadExt;
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let into = bytes.clone();
    let reading = tokio::spawn(async move {
        let Some(mut pipe) = pipe else {
            return;
        };
        let mut chunk = [0u8; 8192];
        loop {
            match pipe.read(&mut chunk).await {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if let Ok(mut all) = into.lock() {
                        all.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        }
    });
    (bytes, reading)
}

/// What [`collect`] has read so far.
fn taken(bytes: &Mutex<Vec<u8>>) -> Vec<u8> {
    bytes.lock().map(|all| all.clone()).unwrap_or_default()
}

#[derive(Debug, Clone)]
pub struct HostShell {
    workspace: PathBuf,
    protected: Vec<PathBuf>,
    /// Folders inside `protected` a command may name (the skill folders).
    readable: Vec<PathBuf>,
    audit: Option<PathBuf>,
    /// The audit log's `event` for its commands (`host_command`, or
    /// `user_command` for what the user typed in shell mode).
    event: &'static str,
    /// Secret variables passed anyway (skills' declared ones, the
    /// configured list).
    env: Option<crate::env_pass::EnvPass>,
    /// The user's own commands (shell mode), not a tool's: no
    /// [`TOOL_SHELL_VAR`](oscar_approval::oscar_self::TOOL_SHELL_VAR).
    users_own: bool,
}

/// The size of the terminal `pty: true` commands get.
pub(crate) const PTY_ROWS: u16 = 40;
pub(crate) const PTY_COLS: u16 = 120;

/// Environment variables never handed to a command (unless passed on
/// purpose, see `env_pass`).
pub fn is_secret(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.ends_with("_API_KEY")
        || upper.ends_with("_TOKEN")
        || upper.ends_with("_SECRET")
        || upper.ends_with("_PASSWORD")
        || upper.ends_with("_PASSPHRASE")
        || upper.contains("ACCESS_TOKEN")
        || upper == "MATRIX_RECOVERY_KEY"
        // Password-manager sessions (the vault's 1Password/Bitwarden
        // backends): each unlocks every saved password.
        || upper == "BW_SESSION"
        || upper.starts_with("OP_SESSION_")
}

impl HostShell {
    pub fn new(workspace: &Path, protected: Vec<PathBuf>, audit: Option<PathBuf>) -> Self {
        Self {
            workspace: workspace.to_path_buf(),
            protected,
            readable: Vec::new(),
            audit,
            event: "host_command",
            env: None,
            users_own: false,
        }
    }

    /// Commands the user types themselves (shell mode): they run like a
    /// command in a terminal, so the oscar binary lets them change its
    /// settings, which it refuses to Oscar's own tools.
    pub fn as_users_own(mut self) -> Self {
        self.users_own = true;
        self
    }

    /// Whether the commands of this shell carry the tool shell's marker
    /// (all but the user's own, see [`Self::as_users_own`]).
    pub fn is_tool_shell(&self) -> bool {
        !self.users_own
    }

    /// Record its commands under `event` in the audit log.
    pub fn with_audit_event(mut self, event: &'static str) -> Self {
        self.event = event;
        self
    }

    /// Pass these secret variables to commands despite their names.
    pub fn with_env(mut self, env: crate::env_pass::EnvPass) -> Self {
        self.env = Some(env);
        self
    }

    /// The environment changes for one command: secrets removed, the
    /// passed ones set.
    fn environment(&self) -> (Vec<std::ffi::OsString>, Vec<(String, String)>) {
        let mut passed = self.env.as_ref().map(|e| e.vars()).unwrap_or_default();
        // Every tool shell says so: the oscar binary then refuses the
        // subcommands that change its security posture
        // (`oscar_approval::oscar_self`). The user's own commands do not.
        if !self.users_own {
            passed.push((
                oscar_approval::oscar_self::TOOL_SHELL_VAR.into(),
                "1".into(),
            ));
        }
        let removed = std::env::vars_os()
            .map(|(name, _)| name)
            .filter(|name| {
                name.to_str()
                    .is_some_and(|n| is_secret(n) && !passed.iter().any(|(p, _)| p == n))
            })
            .collect();
        (removed, passed)
    }

    /// Start `command` on a pseudo-terminal (for interactive programs):
    /// the same guards and environment, its own session. Returns the child
    /// with the terminal as its input and output.
    pub fn spawn_pty(&self, command: &str) -> Result<crate::process::Spawned, String> {
        if let Some(why) = self.refusal(command) {
            self.record(command, &Err(why.clone()), std::time::Duration::ZERO);
            return Err(why);
        }
        let (pty, pts) = pty_process::open().map_err(|e| format!("open a terminal: {e}"))?;
        let _ = pty.resize(pty_process::Size::new(PTY_ROWS, PTY_COLS));
        let (removed, passed) = self.environment();
        let mut cmd = pty_process::Command::new("bash")
            .arg("-c")
            .arg(command)
            .current_dir(&self.workspace)
            .kill_on_drop(true)
            .env("TERM", "xterm-256color")
            .env("PYTHONDONTWRITEBYTECODE", "1");
        for name in removed {
            cmd = cmd.env_remove(name);
        }
        for (name, value) in passed {
            cmd = cmd.env(name, value);
        }
        let child = cmd.spawn(pts).map_err(|e| format!("spawn bash: {e}"));
        let status: Result<(String, i32), String> = match &child {
            Ok(_) => Err("started on a terminal".into()),
            Err(e) => Err(e.clone()),
        };
        self.record(command, &status, std::time::Duration::ZERO);
        let child = child?;
        let (read, write) = pty.into_split();
        Ok(crate::process::Spawned {
            child,
            input: Some(Box::new(write)),
            outputs: vec![Box::new(read)],
        })
    }

    /// Let commands name these folders inside `protected` (skill folders, so
    /// a skill's scripts run in place). A mention with `..` in it is refused.
    pub fn with_readable(mut self, readable: Vec<PathBuf>) -> Self {
        self.readable = readable;
        self
    }

    /// Whether the text right after a protected path is one of the readable
    /// folders, as a clean path with no `..`.
    fn readable_mention(&self, protected: &Path, rest: &str) -> bool {
        let token: &str = rest
            .split(|c: char| c.is_whitespace() || "'\";|&<>()`".contains(c))
            .next()
            .unwrap_or("");
        if token.split('/').any(|part| part == "..") {
            return false;
        }
        self.readable.iter().any(|r| {
            let Ok(sub) = r.strip_prefix(protected) else {
                return false;
            };
            let suffix = format!("/{}", sub.display());
            token == suffix
                || token
                    .strip_prefix(&suffix)
                    .is_some_and(|after| after.starts_with('/'))
        })
    }

    /// Why this shell refuses to run `command` at all: it names Oscar's
    /// own data ([`Self::names_protected`]). Every way a command starts
    /// here asks this first, and so does the tool before a person is asked
    /// to approve it.
    pub fn refusal(&self, command: &str) -> Option<String> {
        self.names_protected(command).map(|p| {
            format!(
                "refusing to run: the command names {}, Oscar's own data (keys, audit log); \
                 settings are read with `oscar config show` or `oscar config get <key>`",
                p.display()
            )
        })
    }

    /// The protected path a command names, if any.
    pub fn names_protected(&self, command: &str) -> Option<PathBuf> {
        let home = std::env::var("HOME").ok().map(PathBuf::from);
        for p in &self.protected {
            let mut forms = vec![p.display().to_string()];
            if let Ok(real) = p.canonicalize() {
                forms.push(real.display().to_string());
            }
            if let Some(home) = &home
                && let Ok(rel) = p.strip_prefix(home)
            {
                forms.push(format!("~/{}", rel.display()));
                forms.push(format!("$HOME/{}", rel.display()));
                forms.push(format!("${{HOME}}/{}", rel.display()));
            }
            if command.contains("$OSCAR_HOME") || command.contains("${OSCAR_HOME}") {
                return Some(p.clone());
            }
            // Every mention must be of a readable folder (a skill folder).
            for form in &forms {
                let mut from = 0;
                while let Some(at) = command[from..].find(form.as_str()) {
                    let end = from + at + form.len();
                    // Another name that starts the same (`~/.oscar-old`).
                    let longer = command[end..]
                        .chars()
                        .next()
                        .is_some_and(|c| c.is_alphanumeric() || "-_.".contains(c));
                    if !longer && !self.readable_mention(p, &command[end..]) {
                        return Some(p.clone());
                    }
                    from = end;
                }
            }
            // Relative to where commands start, when that is above Oscar's
            // data (started from the home directory): `.oscar/...`,
            // `./.oscar`, as a whole path segment.
            if let Ok(rel) = p.strip_prefix(&self.workspace)
                && !rel.as_os_str().is_empty()
            {
                let rel = rel.display().to_string();
                let delimiter = |c: char| c.is_whitespace() || "'\";|&<>()`=:,{".contains(c);
                let mut from = 0;
                while let Some(at) = command[from..].find(rel.as_str()) {
                    let start = from + at;
                    let end = start + rel.len();
                    from = end;
                    let before = &command[..start];
                    let before = before.strip_suffix("./").unwrap_or(before);
                    let starts_segment = before.chars().next_back().is_none_or(delimiter);
                    let ends_segment = command[end..]
                        .chars()
                        .next()
                        .is_none_or(|c| c == '/' || delimiter(c));
                    if starts_segment && ends_segment && !self.readable_mention(p, &command[end..])
                    {
                        return Some(p.clone());
                    }
                }
            }
        }
        None
    }

    pub async fn exec(
        &self,
        command: &str,
        timeout: std::time::Duration,
    ) -> Result<(String, i32), String> {
        self.exec_script(command, command, timeout, None).await
    }

    /// Run `script` for `command` (what was asked, checked and audited; the
    /// script may add a preamble), writing `input` on its standard input
    /// and closing it (the sudo password; see `sudo`). A command stopped
    /// at its time limit is an error here; [`Self::run_script`] keeps what
    /// it printed.
    pub async fn exec_script(
        &self,
        command: &str,
        script: &str,
        timeout: std::time::Duration,
        input: Option<&oscar_core::Secret>,
    ) -> Result<(String, i32), String> {
        self.run_script(command, script, timeout, input)
            .await?
            .exited(timeout)
    }

    /// [`Self::exec_script`], with what a command stopped at its time
    /// limit printed until then.
    pub async fn run_script(
        &self,
        command: &str,
        script: &str,
        timeout: std::time::Duration,
        input: Option<&oscar_core::Secret>,
    ) -> Result<Ran, String> {
        if let Some(why) = self.refusal(command) {
            return Err(why);
        }
        let started = std::time::Instant::now();
        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg(script)
            .current_dir(&self.workspace)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // Its own process group, so a timeout can stop everything it started.
            .process_group(0);
        let (removed, passed) = self.environment();
        for name in removed {
            cmd.env_remove(name);
        }
        for (name, value) in passed {
            cmd.env(name, value);
        }
        // Skill scripts run in place from Oscar's skill folders; keep Python
        // from writing byte-code caches there.
        cmd.env("PYTHONDONTWRITEBYTECODE", "1");
        let mut child = cmd.spawn().map_err(|e| format!("spawn bash: {e}"))?;
        if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
            use tokio::io::AsyncWriteExt;
            // Then closed: the command reads end of input after it.
            let _ = stdin.write_all(input.expose().as_bytes()).await;
        }
        let pid = child.id();
        // Read as it comes, so what it printed is there also when it is
        // stopped at its time limit.
        let (stdout, stdout_read) = collect(child.stdout.take());
        let (stderr, stderr_read) = collect(child.stderr.take());
        let printed = || {
            let mut text = String::from_utf8_lossy(&taken(&stdout)).into_owned();
            let errors = taken(&stderr);
            let errors = String::from_utf8_lossy(&errors);
            if !errors.is_empty() {
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&errors);
            }
            text
        };
        // One future for both readers: when the time is up it is taken up
        // where it was, so a reader that had finished is not awaited again
        // (a background child holding one pipe open lets the other finish).
        let reading = async {
            let _ = stdout_read.await;
            let _ = stderr_read.await;
        };
        tokio::pin!(reading);
        // Its exit and the end of its output, as `wait_with_output` waits.
        let finished = tokio::time::timeout(timeout, async {
            let status = child.wait().await;
            reading.as_mut().await;
            status
        })
        .await;
        let outcome = match finished {
            Ok(Ok(status)) => Ok(Ran::Exited(
                printed(),
                crate::process::shell_status(&status),
            )),
            Ok(Err(e)) => Err(format!("wait: {e}")),
            Err(_) => {
                if let Some(pid) = pid {
                    // Negative pid: the whole group.
                    let _ = std::process::Command::new("kill")
                        .args(["-KILL", "--", &format!("-{pid}")])
                        .stderr(Stdio::null())
                        .status();
                }
                // The rest of what it wrote before it was stopped.
                let _ = tokio::time::timeout(std::time::Duration::from_secs(2), reading).await;
                Ok(Ran::TimedOut(printed()))
            }
        };
        self.record(command, &recorded(&outcome, timeout), started.elapsed());
        outcome
    }

    /// Start `command` without waiting (a background process): same guards,
    /// same environment, its own process group, input left open.
    pub fn spawn_background(&self, command: &str) -> Result<tokio::process::Child, String> {
        self.spawn_background_script(command, command)
    }

    /// [`Self::spawn_background`] running `script` for `command`.
    pub fn spawn_background_script(
        &self,
        command: &str,
        script: &str,
    ) -> Result<tokio::process::Child, String> {
        let child = self.spawn(command, script);
        let status: Result<(String, i32), String> = match &child {
            Ok(_) => Err("started in the background".into()),
            Err(e) => Err(e.clone()),
        };
        self.record(command, &status, std::time::Duration::ZERO);
        child
    }

    /// Start a foreground command that may later be moved to the
    /// background, running `script` for `command`: the same guards and
    /// environment; the caller closes its input and writes the audit line
    /// with [`Self::audit`] once it knows how the command ended.
    pub fn spawn_attached_script(
        &self,
        command: &str,
        script: &str,
    ) -> Result<tokio::process::Child, String> {
        let child = self.spawn(command, script);
        if let Err(e) = &child {
            self.record(command, &Err(e.clone()), std::time::Duration::ZERO);
        }
        child
    }

    /// The audit line for a command started with
    /// [`Self::spawn_attached_script`]: its exit status, or what became of
    /// it.
    pub fn audit(&self, command: &str, status: Result<i32, String>, took: std::time::Duration) {
        let outcome = status.map(|code| (String::new(), code));
        self.record(command, &outcome, took);
    }

    fn spawn(&self, command: &str, script: &str) -> Result<tokio::process::Child, String> {
        if let Some(why) = self.refusal(command) {
            return Err(why);
        }
        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg(script)
            .current_dir(&self.workspace)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        let (removed, passed) = self.environment();
        for name in removed {
            cmd.env_remove(name);
        }
        for (name, value) in passed {
            cmd.env(name, value);
        }
        cmd.env("PYTHONDONTWRITEBYTECODE", "1");
        cmd.spawn().map_err(|e| format!("spawn bash: {e}"))
    }

    /// Whether `sudo` would ask for a password for a command here (`sudo
    /// -n -k true` fails), with the environment commands get. `None`: there
    /// is no sudo to run.
    pub async fn sudo_needs_password(&self) -> Option<bool> {
        let mut cmd = Command::new("bash");
        cmd.arg("-c")
            .arg("command -v sudo >/dev/null 2>&1 || exit 127; command sudo -n -k true")
            .current_dir(&self.workspace)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let (removed, passed) = self.environment();
        for name in removed {
            cmd.env_remove(name);
        }
        for (name, value) in passed {
            cmd.env(name, value);
        }
        let status = tokio::time::timeout(std::time::Duration::from_secs(15), cmd.status())
            .await
            .ok()?
            .ok()?;
        match status.code() {
            Some(0) => Some(false),
            Some(127) => None,
            _ => Some(true),
        }
    }

    fn record(
        &self,
        command: &str,
        outcome: &Result<(String, i32), String>,
        took: std::time::Duration,
    ) {
        if let Some(path) = &self.audit {
            audit(path, self.event, &self.workspace, command, outcome, took);
        }
    }
}

/// Append one command to the audit log (mode 0600): when, where, the
/// redacted command, its exit status and how long it took.
pub(crate) fn audit(
    path: &Path,
    event: &str,
    cwd: &Path,
    command: &str,
    outcome: &Result<(String, i32), String>,
    took: std::time::Duration,
) {
    {
        use std::io::Write;
        let status = match outcome {
            Ok((_, code)) => serde_json::json!(code),
            Err(e) => serde_json::json!(e),
        };
        let line = serde_json::json!({
            "ts": chrono::Utc::now().to_rfc3339(),
            "event": event,
            "cwd": cwd.display().to_string(),
            "command": oscar_core::redact(command),
            "status": status,
            "ms": took.as_millis() as u64,
        });
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let mut options = std::fs::OpenOptions::new();
        options.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        if let Ok(mut f) = options.open(path) {
            // One write for the whole line, so writers never splice lines.
            let _ = f.write_all(format!("{line}\n").as_bytes());
        }
    }
}

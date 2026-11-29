//! `oscar gateway install | uninstall | status | start | stop | restart`:
//! the unified gateway as a systemd service.
//!
//! Stopping drains: systemd sends SIGTERM to the gateway alone
//! (`KillMode=mixed`, so the commands its turns run are not killed first),
//! the gateway takes no new turns and lets running ones finish for up to
//! `drain_timeout`, and `TimeoutStopSec` leaves it that long plus a margin
//! before anything is killed.
//!
//! The unit runs `oscar gateway serve` in the workspace with `OSCAR_HOME`
//! and `OSCAR_WORKSPACE` set, and restarts it when it fails, but not
//! without end: after [`START_LIMIT_BURST`] starts within
//! [`START_LIMIT_INTERVAL_SECS`] systemd stops trying and marks it failed
//! (`oscar gateway status` shows it; `oscar gateway start` tries again).
//! Inside the process, a platform that keeps crashing is retried with a
//! growing pause and alerted (see `gateway_cmd`). Secrets never
//! go into the unit: `EnvironmentFile=` names the files that hold them
//! (`matrix.env` and every other `*.env` in Oscar's home, and any
//! `--env-file`). `credentials.env` is left out: Oscar reads it itself, and
//! loading it into the environment would hand every key to every child
//! process (the browser among them). As root it is a system unit, otherwise a user
//! unit (`systemctl --user`); `--system` / `--user` choose explicitly.
//!
//! Each profile has its own unit: `oscar-gateway.service` for the default
//! profile, `oscar-gateway-NAME.service` for profile NAME (see
//! [`crate::profile_cmd::unit_name`]), so several gateways run side by side.
//!
//! For tests and other machines: `OSCAR_SYSTEMD_UNIT_DIR` puts the unit in
//! another directory, and `OSCAR_SYSTEMCTL` names the program run instead
//! of `systemctl`. With a unit directory given and no program, nothing is
//! run; the commands are printed instead.

use crate::Cfg;
use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};

/// The unit's file name for Oscar's home `home` (one per profile).
pub(crate) fn unit(home: &Path) -> String {
    crate::profile_cmd::unit_name(home)
}

/// `--user` / `--system`.
#[derive(clap::Args, Debug, Clone, Copy, Default)]
pub(crate) struct ScopeFlags {
    /// A user unit (`systemctl --user`), even as root.
    #[arg(long)]
    pub user: bool,
    /// A system unit (needs root).
    #[arg(long, conflicts_with = "user")]
    pub system: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    System,
    User,
}

impl Scope {
    fn pick(flags: ScopeFlags) -> Self {
        if flags.system {
            Scope::System
        } else if flags.user || !is_root() {
            Scope::User
        } else {
            Scope::System
        }
    }

    fn wanted_by(self) -> &'static str {
        match self {
            Scope::System => "multi-user.target",
            Scope::User => "default.target",
        }
    }
}

/// Whether this process runs as root: `/proc/self` belongs to the
/// process's effective user.
fn is_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata("/proc/self").is_ok_and(|m| m.uid() == 0)
}

/// Where the unit goes.
fn unit_dir(scope: Scope) -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("OSCAR_SYSTEMD_UNIT_DIR").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(match scope {
        Scope::System => PathBuf::from("/etc/systemd/system"),
        Scope::User => {
            let config = std::env::var_os("XDG_CONFIG_HOME")
                .filter(|d| !d.is_empty())
                .map(PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
                .ok_or_else(|| anyhow!("neither XDG_CONFIG_HOME nor HOME is set"))?;
            config.join("systemd").join("user")
        }
    })
}

/// `systemctl` for one scope.
pub(crate) struct Systemctl {
    /// `None`: print what would run instead of running it.
    program: Option<String>,
    scope: Scope,
}

impl Systemctl {
    pub(crate) fn new(scope: Scope) -> Self {
        let program = match std::env::var("OSCAR_SYSTEMCTL") {
            Ok(p) if !p.is_empty() => Some(p),
            // A unit directory of its own and no systemctl of its own: this
            // is not the machine's systemd, so nothing is asked of it.
            _ if std::env::var_os("OSCAR_SYSTEMD_UNIT_DIR").is_some_and(|d| !d.is_empty()) => None,
            _ => Some("systemctl".to_string()),
        };
        Self { program, scope }
    }

    fn args<'a>(&self, verb: &[&'a str]) -> Vec<&'a str> {
        let mut args = Vec::new();
        if self.scope == Scope::User {
            args.push("--user");
        }
        args.extend_from_slice(verb);
        args
    }

    /// The command line, for messages.
    fn shown(&self, verb: &[&str]) -> String {
        format!("systemctl {}", self.args(verb).join(" "))
    }

    /// Run it (or say it would) and return its exit code.
    fn run(&self, verb: &[&str], dry_run: bool) -> Result<i32> {
        let program = match &self.program {
            Some(p) if !dry_run => p,
            _ => {
                eprintln!("would run: {}", self.shown(verb));
                return Ok(0);
            }
        };
        let status = std::process::Command::new(program)
            .args(self.args(verb))
            .status()
            .with_context(|| format!("could not run {program}"))?;
        Ok(status.code().unwrap_or(1))
    }

    /// Run it and fail when it fails.
    pub(crate) fn must(&self, verb: &[&str]) -> Result<()> {
        match self.run(verb, false)? {
            0 => Ok(()),
            code => bail!("`{}` failed (exit status {code})", self.shown(verb)),
        }
    }
}

/// Everything the unit says.
struct UnitSpec {
    exe: PathBuf,
    home: PathBuf,
    workspace: PathBuf,
    env_files: Vec<PathBuf>,
    /// `HOME` and `PATH` as the installer has them: a system service gets
    /// neither from systemd, and tools need both.
    user_home: Option<String>,
    path: Option<String>,
    /// The workspace is (or holds) `$HOME`, which `serve` refuses unless
    /// told this workspace is meant.
    allow_home_workspace: bool,
    scope: Scope,
    /// The profile, for the description (`None`: the default one).
    profile: Option<String>,
    /// How long a stop lets running turns finish (`drain_timeout`).
    drain: std::time::Duration,
}

/// What `TimeoutStopSec` gives beyond the drain: time to save and exit.
const STOP_MARGIN_SECS: u64 = 30;
/// The restart-loop guard: at most this many starts …
pub(crate) const START_LIMIT_BURST: u32 = 5;
/// … within this many seconds, then systemd gives up (the unit is failed).
pub(crate) const START_LIMIT_INTERVAL_SECS: u64 = 600;
/// `WatchdogSec`: a gateway that stops pinging for this long is restarted
/// (it pings at half of it, see `sd_notify`).
pub(crate) const WATCHDOG_SECS: u64 = 120;

/// A value systemd reads literally: no line breaks or control characters.
fn plain(value: &str) -> Result<&str> {
    if value.chars().any(|c| c.is_control()) {
        bail!("{value:?} has a control character; it cannot go into a unit file");
    }
    Ok(value)
}

/// `%` starts a specifier in unit files.
fn specifiers(value: &str) -> String {
    value.replace('%', "%%")
}

/// A double-quoted unit-file word (for `Environment=` and `ExecStart=`).
fn quoted(value: &str) -> Result<String> {
    Ok(format!(
        "\"{}\"",
        specifiers(plain(value)?)
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
    ))
}

/// An `ExecStart=` word: quoted, and `$` not taken as a variable.
fn exec_word(value: &str) -> Result<String> {
    Ok(quoted(value)?.replace('$', "$$"))
}

fn text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| anyhow!("{} is not UTF-8", path.display()))
}

fn render(spec: &UnitSpec) -> Result<String> {
    let exe = text(&spec.exe)?;
    let home = text(&spec.home)?;
    let workspace = text(&spec.workspace)?;
    let mut exec = format!("{} gateway serve", exec_word(&exe)?);
    if spec.allow_home_workspace {
        exec.push_str(&format!(
            " --allow-home-workspace {}",
            exec_word(&workspace)?
        ));
    }
    let mut env = vec![
        format!("Environment={}", quoted(&format!("OSCAR_HOME={home}"))?),
        format!(
            "Environment={}",
            quoted(&format!("OSCAR_WORKSPACE={workspace}"))?
        ),
    ];
    if let Some(user_home) = &spec.user_home {
        env.push(format!(
            "Environment={}",
            quoted(&format!("HOME={user_home}"))?
        ));
    }
    if let Some(path) = &spec.path {
        env.push(format!("Environment={}", quoted(&format!("PATH={path}"))?));
    }
    for file in &spec.env_files {
        // `-`: a file that is not there (yet) is not an error.
        env.push(format!(
            "EnvironmentFile=-{}",
            specifiers(plain(&text(file)?)?)
        ));
    }
    let (described, restart) = match &spec.profile {
        Some(name) => (
            format!(" — profile {name}"),
            format!("oscar -p {name} gateway restart"),
        ),
        None => (String::new(), "oscar gateway restart".to_string()),
    };
    Ok(format!(
        "# Oscar Agent chat gateway, written by `oscar gateway install`.\n\
         # No secrets in this file: the EnvironmentFile= lines name the files\n\
         # that hold them. Change settings there or in config.toml, then run\n\
         # `{restart}`.\n\
         [Unit]\n\
         Description=Oscar Agent chat gateway (Matrix, Telegram, Discord){described}\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         # A restart loop ends: after {} starts in {}s the unit is failed.\n\
         StartLimitIntervalSec={}\n\
         StartLimitBurst={}\n\
         \n\
         [Service]\n\
         # The gateway says when it is ready, and pings while it is alive: one\n\
         # that stops pinging for {WATCHDOG_SECS}s is restarted.\n\
         Type=notify\n\
         NotifyAccess=main\n\
         WatchdogSec={WATCHDOG_SECS}\n\
         ExecStart={exec}\n\
         WorkingDirectory={}\n\
         {}\n\
         Restart=on-failure\n\
         RestartSec=10\n\
         # A stop drains: running turns get drain_timeout ({}s) to finish.\n\
         KillMode=mixed\n\
         TimeoutStopSec={}\n\
         \n\
         [Install]\n\
         WantedBy={}\n",
        START_LIMIT_BURST,
        START_LIMIT_INTERVAL_SECS,
        START_LIMIT_INTERVAL_SECS,
        START_LIMIT_BURST,
        specifiers(plain(&workspace)?),
        env.join("\n"),
        spec.drain.as_secs(),
        spec.drain.as_secs() + STOP_MARGIN_SECS,
        spec.scope.wanted_by(),
    ))
}

/// Every `*.env` directly in Oscar's home except `credentials.env` (Oscar
/// reads that one itself, so its keys stay out of child processes), then
/// the `--env-file`s; each once. Only names are read, never contents.
fn env_files(home: &Path, extra: &[PathBuf]) -> Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = Vec::new();
    let credentials = home.join(crate::config::CREDENTIALS_FILE);
    let mut found: Vec<PathBuf> = std::fs::read_dir(home)
        .map(|entries| {
            entries
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "env"))
                .filter(|p| *p != credentials)
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    for file in found {
        if !files.contains(&file) {
            files.push(file);
        }
    }
    for file in extra {
        let real = file
            .canonicalize()
            .with_context(|| format!("--env-file {}", file.display()))?;
        if !real.is_file() {
            bail!("--env-file {} is not a file", file.display());
        }
        if !files.contains(&real) {
            files.push(real);
        }
    }
    Ok(files)
}

/// Secret files others can read are worth a word.
fn warn_open(files: &[PathBuf]) {
    use std::os::unix::fs::PermissionsExt;
    for file in files {
        if let Ok(meta) = std::fs::metadata(file)
            && meta.permissions().mode() & 0o077 != 0
        {
            eprintln!(
                "note: {} can be read by other users; `chmod 600` it",
                file.display()
            );
        }
    }
}

/// Write the unit, reload systemd, enable it (and start it with `start`).
pub(crate) fn install(
    cfg: &Cfg,
    flags: ScopeFlags,
    dry_run: bool,
    start: bool,
    extra: &[PathBuf],
) -> Result<()> {
    let scope = Scope::pick(flags);
    // Without a chat platform the gateway runs the scheduled jobs only. (An
    // extra environment file may hold the tokens, so it is not
    // second-guessed.)
    let no_platform = extra.is_empty() && !crate::gateway_cmd::any_platform(&cfg.home);
    const NO_PLATFORM: &str = "no chat platform is configured, so the gateway runs scheduled \
         jobs only: run `oscar setup gateways` (or set TELEGRAM_BOT_TOKEN, DISCORD_BOT_TOKEN, \
         SLACK_BOT_TOKEN and SLACK_APP_TOKEN, or MATRIX_HOMESERVER and MATRIX_ACCESS_TOKEN in \
         credentials.env) to chat with it";
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .context("where is this oscar binary?")?;
    let user_home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
    let allow_home_workspace = user_home.as_deref().is_some_and(|h| {
        Path::new(h)
            .canonicalize()
            .is_ok_and(|h| h.starts_with(&cfg.workspace))
    });
    let env_files = env_files(&cfg.home, extra)?;
    let spec = UnitSpec {
        exe,
        home: cfg.home.clone(),
        workspace: cfg.workspace.clone(),
        env_files,
        user_home,
        path: std::env::var("PATH").ok().filter(|p| !p.is_empty()),
        allow_home_workspace,
        scope,
        profile: crate::profile_cmd::profile_of(&cfg.home)
            .filter(|p| p != crate::profile_cmd::DEFAULT),
        drain: crate::chat_gateway::drain_timeout(&cfg.home),
    };
    let unit = render(&spec)?;
    let name = self::unit(&cfg.home);
    let path = unit_dir(scope)?.join(&name);
    let ctl = Systemctl::new(scope);
    let mut steps: Vec<Vec<&str>> = vec![vec!["daemon-reload"], vec!["enable", &name]];
    if start {
        steps.push(vec!["restart", &name]);
    }
    if dry_run {
        println!("# {}", path.display());
        print!("{unit}");
        for step in &steps {
            ctl.run(step, true)?;
        }
        if no_platform {
            eprintln!("note: {NO_PLATFORM}");
        }
        return Ok(());
    }
    if scope == Scope::System && !is_root() && std::env::var_os("OSCAR_SYSTEMD_UNIT_DIR").is_none()
    {
        bail!("a system unit needs root: run this with sudo, or use --user");
    }
    warn_open(&spec.env_files);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
    }
    std::fs::write(&path, unit).with_context(|| format!("write {}", path.display()))?;
    eprintln!("wrote {}", path.display());
    for step in &steps {
        ctl.must(step)?;
    }
    let user = if scope == Scope::User { " --user" } else { "" };
    if !start {
        eprintln!("enabled; start it now with `oscar gateway start`");
    } else {
        eprintln!("enabled and started");
    }
    if no_platform {
        eprintln!("note: {NO_PLATFORM}");
    }
    eprintln!("logs: oscar logs gateway -f (or journalctl{user} -u {name} -f)");
    if scope == Scope::User {
        eprintln!(
            "a user service runs while you are logged in; to keep it running after you log \
             out: loginctl enable-linger $USER"
        );
    }
    Ok(())
}

/// Stop and disable the service, remove the unit, reload systemd.
pub(crate) fn uninstall(home: &Path, flags: ScopeFlags, dry_run: bool) -> Result<()> {
    let scope = Scope::pick(flags);
    let name = unit(home);
    let path = unit_dir(scope)?.join(&name);
    let ctl = Systemctl::new(scope);
    // Not enabled or not running is fine: the goal is that it is gone.
    ctl.run(&["disable", "--now", &name], dry_run)?;
    if dry_run {
        eprintln!("would remove: {}", path.display());
    } else if path.exists() {
        std::fs::remove_file(&path).with_context(|| format!("remove {}", path.display()))?;
        eprintln!("removed {}", path.display());
    } else {
        eprintln!("no unit at {}", path.display());
    }
    ctl.run(&["daemon-reload"], dry_run)?;
    Ok(())
}

/// `systemctl <verb> oscar-gateway[-NAME].service`, with its exit status.
pub(crate) fn control(home: &Path, flags: ScopeFlags, verb: &str) -> Result<()> {
    let ctl = Systemctl::new(Scope::pick(flags));
    let name = unit(home);
    let mut args = vec![verb, name.as_str()];
    if verb == "status" {
        args.push("--no-pager");
    }
    // Asked from one of Oscar's own tool shells (a turn of the gateway
    // itself): waiting for the stop would wait for that very turn, which
    // waits for this command, until the drain gives up and cuts it off.
    // Ask without waiting: the turn ends, the drain finishes, the gateway
    // starts again.
    let from_a_turn = in_tool_shell() && matches!(verb, "restart" | "stop");
    if from_a_turn {
        args.push("--no-block");
    }
    match ctl.run(&args, false)? {
        0 => {
            if from_a_turn {
                println!(
                    "{verb} requested: the gateway {} once its running turns end (this one \
                     included), so this reply still goes out. Model and setting changes in \
                     config.toml need no restart: the next message uses them.",
                    if verb == "restart" {
                        "restarts"
                    } else {
                        "stops"
                    }
                );
            }
            Ok(())
        }
        // `status` says "inactive" with 3, and so on: pass it on.
        code => crate::exit(code),
    }
}

/// Whether this runs in one of Oscar's tool shells (its `bash` tool).
fn in_tool_shell() -> bool {
    std::env::var(oscar_approval::oscar_self::TOOL_SHELL_VAR).is_ok_and(|v| v == "1")
}

/// Whether the unit at `path` runs Oscar for `home`: its
/// `Environment="OSCAR_HOME=…"` names the same folder. A unit without that
/// line (written by hand) is taken as this home's.
fn serves_home(path: &Path, home: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let named = text.lines().find_map(|line| {
        let value = line.trim().strip_prefix("Environment=")?;
        let value = value.trim_matches('"');
        value.strip_prefix("OSCAR_HOME=").map(str::to_string)
    });
    match named {
        None => true,
        Some(named) => {
            let canonical = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
            canonical(Path::new(&named)) == canonical(home)
        }
    }
}

/// Where the gateway unit for `home` is installed, and in which scope: the
/// user unit directory first, then the system one. `None`: not installed.
pub(crate) fn installed(home: &Path) -> Option<(PathBuf, Scope)> {
    let name = unit(home);
    for scope in [Scope::User, Scope::System] {
        if let Ok(dir) = unit_dir(scope) {
            let path = dir.join(&name);
            // A unit of the same name for another Oscar home (another
            // user's, a second home on this machine) is not this one's.
            if path.is_file() && serves_home(&path, home) {
                // With a unit directory of its own, the scope is the one this
                // user would install into.
                let scope =
                    if std::env::var_os("OSCAR_SYSTEMD_UNIT_DIR").is_some_and(|d| !d.is_empty()) {
                        Scope::pick(ScopeFlags::default())
                    } else {
                        scope
                    };
                return Some((path, scope));
            }
        }
    }
    None
}

/// `systemctl is-active` for the installed unit: `Some("active")`,
/// `Some("inactive")`, ...; `None` when systemctl cannot be asked.
pub(crate) fn state(home: &Path, scope: Scope) -> Option<String> {
    let ctl = Systemctl::new(scope);
    let program = ctl.program.as_ref()?;
    let name = unit(home);
    let out = std::process::Command::new(program)
        .args(ctl.args(&["is-active", &name]))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// `systemctl <verb>` for the installed gateway unit of `home`, without
/// leaving the process: (exit code, what it printed). For the dashboard;
/// `OSCAR_SYSTEMCTL` is honoured as everywhere else.
pub(crate) fn act(home: &Path, verb: &str) -> Result<(i32, String)> {
    if !matches!(verb, "start" | "stop" | "restart") {
        bail!("the gateway service can be started, stopped or restarted");
    }
    let (_, scope) = installed(home).ok_or_else(|| {
        anyhow!("no gateway service is installed for this home (`oscar gateway install`)")
    })?;
    let ctl = Systemctl::new(scope);
    let name = unit(home);
    let program = ctl.program.clone().ok_or_else(|| {
        anyhow!(
            "there is no systemctl to ask here (a unit folder of its own without OSCAR_SYSTEMCTL)"
        )
    })?;
    let out = std::process::Command::new(&program)
        .args(ctl.args(&[verb, &name]))
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("could not run {program}"))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok((out.status.code().unwrap_or(1), text))
}

/// Restart the installed gateway unit for `home`.
pub(crate) fn restart(home: &Path, scope: Scope) -> Result<()> {
    let name = unit(home);
    Systemctl::new(scope).must(&["restart", &name])
}

impl Scope {
    /// ` --user` for user units, for messages.
    pub(crate) fn flag(self) -> &'static str {
        match self {
            Scope::System => "",
            Scope::User => " --user",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unit of the right name but for another Oscar home is not this
    /// home's service; one for this home, or written without the line, is.
    #[test]
    fn a_unit_serves_the_home_its_oscar_home_names() {
        let dir = oscar_testkit::TempDir::new("svc-owner");
        let mine = dir.join("mine");
        let theirs = dir.join("theirs");
        std::fs::create_dir_all(&mine).unwrap();
        std::fs::create_dir_all(&theirs).unwrap();
        let unit = dir.join("oscar-gateway.service");
        let write = |home: &Path| {
            std::fs::write(
                &unit,
                format!("[Service]\nEnvironment=\"OSCAR_HOME={}\"\n", home.display()),
            )
            .unwrap();
        };
        write(&theirs);
        assert!(!serves_home(&unit, &mine));
        assert!(serves_home(&unit, &theirs));
        write(&mine);
        assert!(serves_home(&unit, &mine));
        std::fs::write(&unit, "[Service]\nExecStart=oscar gateway serve\n").unwrap();
        assert!(serves_home(&unit, &mine), "a hand-written unit");
    }

    fn spec(workspace: &str) -> UnitSpec {
        UnitSpec {
            exe: PathBuf::from("/opt/oscar/bin/oscar"),
            home: PathBuf::from("/srv/oscar home"),
            workspace: PathBuf::from(workspace),
            env_files: vec![
                PathBuf::from("/srv/oscar home/matrix.env"),
                PathBuf::from("/srv/oscar home/other.env"),
            ],
            user_home: Some("/home/me".into()),
            path: Some("/usr/bin:/bin".into()),
            allow_home_workspace: false,
            scope: Scope::User,
            profile: None,
            drain: std::time::Duration::from_secs(60),
        }
    }

    #[test]
    fn a_stop_drains_before_anything_is_killed() {
        let unit = render(&spec("/w")).unwrap();
        assert!(unit.contains("KillMode=mixed\n"), "{unit}");
        assert!(unit.contains("TimeoutStopSec=90\n"), "{unit}");
        let mut long = spec("/w");
        long.drain = std::time::Duration::from_secs(300);
        assert!(render(&long).unwrap().contains("TimeoutStopSec=330\n"));
    }

    #[test]
    fn the_unit_waits_for_ready_and_watches_the_gateway() {
        let unit = render(&spec("/w")).unwrap();
        let (_, service) = unit.split_once("[Service]").unwrap();
        assert!(service.contains("\nType=notify\n"), "{unit}");
        assert!(service.contains("\nNotifyAccess=main\n"), "{unit}");
        assert!(service.contains("\nWatchdogSec=120\n"), "{unit}");
        assert!(!unit.contains("Type=simple"), "{unit}");
    }

    #[test]
    fn a_restart_loop_ends_in_a_failed_unit() {
        let unit = render(&spec("/w")).unwrap();
        let (head, service) = unit.split_once("[Service]").unwrap();
        assert!(head.contains("StartLimitIntervalSec=600\n"), "{unit}");
        assert!(head.contains("StartLimitBurst=5\n"), "{unit}");
        assert!(service.contains("Restart=on-failure\n"), "{unit}");
        assert!(service.contains("RestartSec=10\n"), "{unit}");
    }

    #[test]
    fn a_profile_unit_says_which_profile() {
        let mut named = spec("/w");
        named.profile = Some("work".into());
        let unit = render(&named).unwrap();
        assert!(unit.contains(
            "Description=Oscar Agent chat gateway (Matrix, Telegram, Discord) — profile work\n"
        ));
        assert!(unit.contains("`oscar -p work gateway restart`"));
    }

    #[test]
    fn the_unit_points_at_secrets_and_quotes_what_it_must() {
        let unit = render(&spec("/work/100% done")).unwrap();
        assert!(
            unit.contains("ExecStart=\"/opt/oscar/bin/oscar\" gateway serve\n"),
            "{unit}"
        );
        assert!(
            unit.contains("WorkingDirectory=/work/100%% done\n"),
            "{unit}"
        );
        assert!(unit.contains("Environment=\"OSCAR_HOME=/srv/oscar home\"\n"));
        assert!(unit.contains("Environment=\"OSCAR_WORKSPACE=/work/100%% done\"\n"));
        assert!(unit.contains("EnvironmentFile=-/srv/oscar home/matrix.env\n"));
        assert!(unit.contains("EnvironmentFile=-/srv/oscar home/other.env\n"));
        assert!(unit.contains("Restart=on-failure\n"));
        assert!(unit.contains("WantedBy=default.target\n"));

        let mut system = spec("/w");
        system.scope = Scope::System;
        system.allow_home_workspace = true;
        let unit = render(&system).unwrap();
        assert!(unit.contains("WantedBy=multi-user.target"));
        assert!(unit.contains("gateway serve --allow-home-workspace \"/w\""));

        assert!(exec_word("/a$b\"c").unwrap() == "\"/a$$b\\\"c\"");
        assert!(render(&spec("/w\nExecStartPre=/bin/evil")).is_err());
    }

    #[test]
    fn every_env_file_in_the_home_is_named_once_except_credentials() {
        let home = oscar_testkit::TempDir::new("svc-env");
        std::fs::write(home.join("matrix.env"), "X=1\n").unwrap();
        std::fs::write(home.join("credentials.env"), "Y=1\n").unwrap();
        std::fs::write(home.join("config.toml"), "").unwrap();
        let extra = home.join("matrix.env");
        let files = env_files(&home, &[extra]).unwrap();
        assert_eq!(files, vec![home.join("matrix.env")]);
        assert!(env_files(&home, &[home.join("missing.env")]).is_err());
    }
}

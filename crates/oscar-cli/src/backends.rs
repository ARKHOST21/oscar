//! Where commands run beyond the host and the namespace sandbox: the
//! Docker and SSH backends, configured from config.toml, shared by every
//! agent of the process (one container per workspace, one connection per
//! host), and cleaned up when Oscar exits.

use crate::connectors::Lookup;
use crate::{Cfg, SandboxMode};
use oscar_tools::docker::{DockerBox, DockerConfig, DockerUser};
use oscar_tools::ssh::{HostKeyCheck, SshConfig, SshHost};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The Docker settings for `cfg`, or what is wrong with them.
pub fn docker_config(cfg: &Cfg) -> Result<DockerConfig, String> {
    let lookup = Lookup::load(&cfg.home);
    let mut config = DockerConfig::new(&cfg.workspace);
    if let Some(image) = lookup.get("OSCAR_DOCKER_IMAGE") {
        config.image = image;
    }
    config.network = crate::tool_setup::switch(&lookup, "OSCAR_DOCKER_NETWORK", true);
    let limit = |value: Option<String>, default: Option<String>| match value.as_deref() {
        Some("0") | Some("none") | Some("off") => None,
        Some(v) => Some(v.to_string()),
        None => default,
    };
    config.cpus = limit(lookup.get("OSCAR_DOCKER_CPUS"), config.cpus.clone());
    config.memory = limit(lookup.get("OSCAR_DOCKER_MEMORY"), config.memory.clone());
    if let Some(mounts) = lookup.get("OSCAR_DOCKER_MOUNTS") {
        config.mounts = oscar_tools::docker::parse_mounts(&mounts, &cfg.protected())?;
    }
    config.user = match lookup.get("OSCAR_DOCKER_USER").as_deref().map(str::trim) {
        None | Some("") | Some("host") => DockerUser::Host,
        Some("root") => DockerUser::Root,
        Some(other) => return Err(format!("docker_user must be host or root (got `{other}`)")),
    };
    if let Some(minutes) = lookup.get("OSCAR_DOCKER_IDLE_MINUTES") {
        let minutes: u64 = minutes
            .trim()
            .parse()
            .map_err(|_| format!("docker_idle_minutes must be a number (got `{minutes}`)"))?;
        config.idle = (minutes > 0).then(|| Duration::from_secs(minutes * 60));
    }
    if let Some(program) = lookup.get("OSCAR_DOCKER_PROGRAM") {
        config.program = PathBuf::from(program);
    }
    config.audit = Some(cfg.home.join("audit").join("commands.jsonl"));
    Ok(config)
}

/// The workspace's container (one per workspace for the whole process).
pub fn docker_box(cfg: &Cfg) -> Result<Arc<DockerBox>, String> {
    static BOXES: std::sync::OnceLock<Mutex<HashMap<PathBuf, Arc<DockerBox>>>> =
        std::sync::OnceLock::new();
    let config = docker_config(cfg)?;
    let mut boxes = BOXES
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| "docker state poisoned".to_string())?;
    Ok(boxes
        .entry(config.workspace.clone())
        .or_insert_with(|| Arc::new(DockerBox::new(config)))
        .clone())
}

/// The SSH settings for `cfg`, or what is missing.
pub fn ssh_config(cfg: &Cfg) -> Result<SshConfig, String> {
    let lookup = Lookup::load(&cfg.home);
    let host = lookup.get("OSCAR_SSH_HOST").ok_or(
        "sandbox = ssh needs ssh_host in config.toml (and usually ssh_user, ssh_workspace)",
    )?;
    let port = match lookup.get("OSCAR_SSH_PORT") {
        Some(p) => Some(
            p.trim()
                .parse::<u16>()
                .map_err(|_| format!("ssh_port must be a port number (got `{p}`)"))?,
        ),
        None => None,
    };
    let workspace = match lookup.get("OSCAR_SSH_WORKSPACE") {
        Some(w) if w.starts_with('/') => Some(PathBuf::from(w)),
        Some(w) => {
            return Err(format!(
                "ssh_workspace must be an absolute path (got `{w}`)"
            ));
        }
        None => None,
    };
    let key = lookup.get("OSCAR_SSH_KEY").map(|k| {
        match (k.strip_prefix("~/"), std::env::var_os("HOME")) {
            (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
            _ => PathBuf::from(k),
        }
    });
    let host_key_check =
        HostKeyCheck::parse(&lookup.get("OSCAR_SSH_HOST_KEY_CHECK").unwrap_or_default())?;
    Ok(SshConfig {
        program: lookup
            .get("OSCAR_SSH_PROGRAM")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("ssh")),
        host,
        user: lookup.get("OSCAR_SSH_USER"),
        port,
        key,
        workspace,
        host_key_check,
        control_dir: oscar_tools::ssh::control_dir(&cfg.home)?,
        audit: Some(cfg.home.join("audit").join("commands.jsonl")),
    })
}

/// The remote host (one per configuration for the whole process).
pub fn ssh_host(cfg: &Cfg) -> Result<Arc<SshHost>, String> {
    static HOSTS: std::sync::OnceLock<Mutex<Vec<Arc<SshHost>>>> = std::sync::OnceLock::new();
    let config = ssh_config(cfg)?;
    let mut hosts = HOSTS
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| "ssh state poisoned".to_string())?;
    if let Some(found) = hosts.iter().find(|h| {
        let c = h.config();
        c.host == config.host
            && c.user == config.user
            && c.port == config.port
            && c.key == config.key
            && c.workspace == config.workspace
            && c.host_key_check == config.host_key_check
    }) {
        return Ok(found.clone());
    }
    let host = Arc::new(SshHost::new(config));
    hosts.push(host.clone());
    Ok(host)
}

/// File access for a misconfigured SSH backend: every call says why.
struct Unreachable(String);

impl oscar_core::RemoteFs for Unreachable {
    fn label(&self) -> String {
        "the SSH host (not configured)".into()
    }
    fn root(&self) -> PathBuf {
        PathBuf::from("/")
    }
    fn stat(&self, _: &Path, _: bool) -> std::io::Result<Option<oscar_core::RemoteStat>> {
        Err(std::io::Error::other(self.0.clone()))
    }
    fn read(&self, _: &Path, _: u64) -> std::io::Result<Vec<u8>> {
        Err(std::io::Error::other(self.0.clone()))
    }
    fn write(&self, _: &Path, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other(self.0.clone()))
    }
    fn remove(&self, _: &Path) -> std::io::Result<()> {
        Err(std::io::Error::other(self.0.clone()))
    }
    fn run(&self, _: &str, _: &[String], _: Duration) -> std::io::Result<(Vec<u8>, Vec<u8>, i32)> {
        Err(std::io::Error::other(self.0.clone()))
    }
}

/// What file tools reach with the SSH backend: the remote host (or, when
/// it is not configured, nothing, with the reason).
pub fn remote_reach(cfg: &Cfg) -> oscar_core::Reach {
    let fs: Arc<dyn oscar_core::RemoteFs> = match ssh_host(cfg) {
        Ok(host) => host,
        Err(why) => Arc::new(Unreachable(why)),
    };
    oscar_core::Reach::Remote(oscar_core::Remote(fs))
}

/// `bash`'s executor for the Docker and SSH backends.
pub fn executor(cfg: &Cfg) -> oscar_tools::shell::Executor {
    use oscar_tools::shell::Executor;
    let made = match cfg.sandbox {
        SandboxMode::Docker => docker_box(cfg).map(Executor::Docker),
        SandboxMode::Ssh => ssh_host(cfg).map(Executor::Ssh),
        _ => Err("not a remote backend".to_string()),
    };
    made.unwrap_or_else(Executor::Unavailable)
}

/// The workspace as the model should know it: the remote one over SSH.
pub fn workspace_shown(cfg: &Cfg) -> PathBuf {
    match cfg.sandbox {
        SandboxMode::Ssh => ssh_host(cfg)
            .map(|h| h.workspace())
            .unwrap_or_else(|_| cfg.workspace.clone()),
        _ => cfg.workspace.clone(),
    }
}

/// Where commands run, said for the model, when the backend needs its own
/// words (the container).
pub fn place(cfg: &Cfg) -> Option<String> {
    if cfg.sandbox != SandboxMode::Docker {
        return None;
    }
    Some(match docker_box(cfg) {
        Ok(b) => format!(
            "`bash` runs in a Docker container for this workspace: {}. File tools act on the \
             workspace, the same folder the container sees; commands reach nothing else on this \
             machine. Packages and files outside the workspace last until the container is \
             removed (when Oscar exits{}). Commands that change things pass the approval \
             gate, dangerous ones always need the human's yes.",
            b.describe(),
            match b.config().idle {
                Some(idle) => format!(" or after {} idle minutes", idle.as_secs() / 60),
                None => String::new(),
            }
        ),
        Err(why) => format!(
            "`bash` would run in a Docker container, but the Docker settings are wrong ({why}); \
             commands will fail until they are fixed. File tools take paths in the workspace."
        ),
    })
}

/// Stop what this process started: background processes, containers,
/// SSH connections, language servers. Called when a run, a chat or a
/// gateway ends.
pub async fn shutdown() {
    let _ = tokio::task::spawn_blocking(|| {
        oscar_tools::process::global().kill_all();
        oscar_tools::docker::remove_all();
        oscar_tools::ssh::close_all();
    })
    .await;
    oscar_tools::lsp::shutdown_all().await;
}

/// `oscar doctor`'s lines for the backend: what it is and whether it
/// answers.
pub async fn doctor_lines(cfg: &Cfg) -> Vec<(String, String)> {
    match cfg.sandbox {
        SandboxMode::Docker => {
            let line = match docker_box(cfg) {
                Err(why) => format!("misconfigured: {why}"),
                Ok(b) => match b.probe().await {
                    Ok(version) => format!(
                        "docker {version} reachable; container {} ({})",
                        b.name(),
                        b.describe()
                    ),
                    Err(why) => format!(
                        "NOT REACHABLE ({}): commands will fail until Docker answers",
                        why.lines().next().unwrap_or("no answer")
                    ),
                },
            };
            vec![("docker".into(), line)]
        }
        SandboxMode::Ssh => {
            let line = match ssh_host(cfg) {
                Err(why) => format!("misconfigured: {why}"),
                Ok(h) => {
                    let probe = {
                        let h = h.clone();
                        tokio::task::spawn_blocking(move || h.probe())
                            .await
                            .unwrap_or_else(|e| Err(e.to_string()))
                    };
                    match probe {
                        Ok(name) => format!(
                            "{} reachable ({name}); workspace {}, host keys {}",
                            h.label(),
                            h.workspace().display(),
                            match h.config().host_key_check {
                                HostKeyCheck::AcceptNew => "accept-new",
                                HostKeyCheck::Yes => "strict",
                            }
                        ),
                        Err(why) => format!("{} NOT REACHABLE: {why}", h.label()),
                    }
                }
            };
            vec![("ssh".into(), line)]
        }
        _ => Vec::new(),
    }
}

#[derive(clap::Subcommand, Debug)]
pub enum DockerCmd {
    /// Remove the containers Oscar left behind (their Oscar process is
    /// gone); with --all, every Oscar container, running ones included.
    Clean {
        #[arg(long)]
        all: bool,
    },
}

/// `oscar docker clean`.
pub fn docker_command(cfg: &Cfg, cmd: DockerCmd) -> anyhow::Result<()> {
    let DockerCmd::Clean { all } = cmd;
    let program = docker_config(cfg)
        .map(|c| c.program)
        .unwrap_or_else(|_| PathBuf::from("docker"));
    let removed = oscar_tools::docker::clean(&program, all).map_err(|e| anyhow::anyhow!(e))?;
    if removed.is_empty() {
        println!("No Oscar containers to remove.");
    } else {
        for name in &removed {
            println!("removed {name}");
        }
    }
    Ok(())
}

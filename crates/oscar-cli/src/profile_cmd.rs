//! Profiles: several independent Oscar homes on one machine.
//!
//! The default profile is `~/.oscar`; every other profile is
//! `~/.oscar/profiles/NAME`, with its own configuration, keys, memory,
//! sessions, skills and gateway service (`oscar-gateway-NAME.service`), so
//! several can run side by side. `--profile NAME` (`-p`) or `OSCAR_PROFILE`
//! selects one; `--home` / `OSCAR_HOME` still name any folder directly.
//!
//! Precedence: `--home` > `--profile` > `OSCAR_HOME` > `OSCAR_PROFILE` >
//! the default profile. Giving both flags is an error.

use anyhow::{Context, Result, anyhow, bail};
use clap::Subcommand;
use std::path::{Path, PathBuf};

/// The profile that lives in `~/.oscar` itself.
pub const DEFAULT: &str = "default";

/// Marks a wrapper script as written by `oscar profile alias`.
const ALIAS_MARKER: &str = "# Oscar profile alias";

#[derive(Subcommand, Debug)]
pub(crate) enum ProfileCmd {
    /// Every profile, the one in use marked with `*`.
    List,
    /// Create a profile (an empty home; `--from` copies settings).
    Create {
        name: String,
        /// Copy config.toml and SOUL.md from this profile.
        #[arg(long, value_name = "PROFILE")]
        from: Option<String>,
        /// With --from: also copy credentials.env and the other *.env files.
        #[arg(long, requires = "from")]
        with_secrets: bool,
    },
    /// A new profile with everything of FROM (skills, memory,
    /// personalities, config.toml with its rooms, MCP servers marked
    /// untrusted) except its secrets, sessions and history.
    Clone {
        from: String,
        name: String,
        /// Also copy credentials.env, the other *.env files, sign-ins and
        /// keys (kept private).
        #[arg(long)]
        with_secrets: bool,
    },
    /// Delete a profile and everything in it (asks first; refuses the
    /// default profile and the one in use).
    Delete {
        name: String,
        /// Do not ask (needed without a terminal).
        #[arg(long, short)]
        yes: bool,
    },
    /// Where a profile lives and how it is set up.
    Show { name: Option<String> },
    /// Write a profile to a backup archive (`oscar backup` of its home).
    Export {
        name: String,
        /// The archive to write (default: oscar-profile-NAME-DATE.tar.gz).
        #[arg(long, value_name = "FILE")]
        out: Option<PathBuf>,
        /// Include credentials.env, sign-ins, the Matrix keys and the vault.
        #[arg(long)]
        include_secrets: bool,
    },
    /// Create a profile from an archive written by `export` or `oscar backup`.
    Import {
        file: PathBuf,
        /// The profile's name (default: the one recorded in the archive).
        #[arg(long)]
        name: Option<String>,
        /// Replace an existing profile (it is moved aside, not deleted).
        #[arg(long)]
        force: bool,
    },
    /// Create a profile from a shared repository (a git URL, an archive or
    /// a folder): its config.toml, SOUL.md, skills and personalities. Shows
    /// what it holds; skills and MCP servers stay off (servers untrusted)
    /// unless you say yes; a repository carrying secrets is refused.
    Install {
        source: String,
        /// The profile's name (default: the repository's).
        #[arg(long)]
        name: Option<String>,
        /// Say yes to turning on its skills and MCP servers and keeping its
        /// hooks, allow rules and other settings (needed off a terminal;
        /// servers stay untrusted). Not the risky settings: see
        /// --accept-risky.
        #[arg(long, short)]
        yes: bool,
        /// Also keep its risky settings (key_cmd, custom providers, any
        /// base_url or URL, sudo_*, *_allowed_*, admins and approvers,
        /// web_fetch_allow_private, ca_bundle, values read from variables),
        /// which are otherwise asked about at a terminal and left out off
        /// one, even with --yes.
        #[arg(long)]
        accept_risky: bool,
    },
    /// Fetch an installed profile's repository again: files you did not
    /// change are replaced, your edits are kept.
    Update {
        name: String,
        #[arg(long, short)]
        yes: bool,
        /// As for `install`: also keep its risky settings.
        #[arg(long)]
        accept_risky: bool,
    },
    /// Make NAME the profile used when none is chosen (kept in
    /// ~/.oscar/active-profile; `--profile`, OSCAR_PROFILE and OSCAR_HOME
    /// still win). `default` goes back to ~/.oscar.
    Use { name: String },
    /// Rename a profile (not the default one, and not while its gateway
    /// service is installed).
    Rename { old: String, new: String },
    /// Write a small `oscar-NAME` command to ~/.local/bin that runs
    /// `oscar -p NAME`.
    Alias {
        name: String,
        /// Remove the command instead.
        #[arg(long)]
        remove: bool,
        /// Put it in this directory instead of ~/.local/bin.
        #[arg(long, value_name = "DIR")]
        dir: Option<PathBuf>,
        /// Replace a file of that name that Oscar did not write.
        #[arg(long)]
        force: bool,
    },
}

/// `$HOME`, which every profile hangs off.
pub fn user_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// `~/.oscar`: the default profile, and the parent of every other one.
pub fn root(user_home: &Path) -> PathBuf {
    user_home.join(".oscar")
}

fn profiles_dir(user_home: &Path) -> PathBuf {
    root(user_home).join("profiles")
}

/// A profile name: lowercase letters, digits, `-` and `_`, up to 32, not
/// starting with `-` (so it stays a safe file and unit name).
pub fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && !name.starts_with('-')
        && !name.starts_with('_');
    if !ok {
        bail!(
            "`{name}` is not a profile name: use 1-32 lowercase letters, digits, `-` or `_`, \
             starting with a letter or digit"
        );
    }
    Ok(())
}

/// The home folder of profile `name`.
pub fn home_for(user_home: &Path, name: &str) -> Result<PathBuf> {
    check_name(name)?;
    Ok(if name == DEFAULT {
        root(user_home)
    } else {
        profiles_dir(user_home).join(name)
    })
}

/// Which profile `home` is: `Some("default")` for `~/.oscar`, the name for
/// `~/.oscar/profiles/NAME`, `None` for any other folder.
pub fn profile_of(home: &Path) -> Option<String> {
    let user_home = user_home()?;
    profile_of_in(&user_home, home)
}

fn profile_of_in(user_home: &Path, home: &Path) -> Option<String> {
    let root = root(user_home);
    if home == root {
        return Some(DEFAULT.to_string());
    }
    let rest = home.strip_prefix(profiles_dir(user_home)).ok()?;
    let mut parts = rest.components();
    let name = parts.next()?.as_os_str().to_str()?.to_string();
    (parts.next().is_none() && check_name(&name).is_ok() && name != DEFAULT).then_some(name)
}

/// The gateway service unit for `home`: `oscar-gateway.service` for the
/// default profile and any other folder, `oscar-gateway-NAME.service` for a
/// named profile.
pub fn unit_name(home: &Path) -> String {
    match profile_of(home) {
        Some(name) if name != DEFAULT => format!("oscar-gateway-{name}.service"),
        _ => "oscar-gateway.service".to_string(),
    }
}

/// Folders tools must not reach besides the home: a named profile also
/// protects `~/.oscar`, where the default profile and every other profile
/// keep their keys.
pub fn protected_dirs(home: &Path) -> Vec<PathBuf> {
    let mut dirs = vec![home.to_path_buf()];
    if let Some(user_home) = user_home()
        && profile_of_in(&user_home, home).is_some_and(|p| p != DEFAULT)
    {
        dirs.push(root(&user_home));
    }
    dirs
}

/// Where the flags and environment put Oscar's home, and the profile name
/// when a profile chose it.
///
/// `home_flag` / `profile_flag` are what clap parsed (flag or environment);
/// a value equal to the environment variable counts as coming from it.
pub fn select_home(
    home_flag: Option<&Path>,
    profile_flag: Option<&str>,
    env: &dyn Fn(&str) -> Option<String>,
    user_home: Option<&Path>,
) -> Result<(PathBuf, Option<String>)> {
    let env_home = env("OSCAR_HOME").filter(|v| !v.is_empty());
    let env_profile = env("OSCAR_PROFILE").filter(|v| !v.is_empty());
    let home_is_flag = home_flag.is_some_and(|h| env_home.as_deref().map(Path::new) != Some(h));
    let profile_is_flag = profile_flag.is_some_and(|p| env_profile.as_deref() != Some(p));
    if home_is_flag && profile_is_flag {
        bail!("give --home or --profile, not both");
    }
    let by_profile = |name: &str| -> Result<(PathBuf, Option<String>)> {
        let user_home = user_home
            .ok_or_else(|| anyhow!("HOME is not set, so profile `{name}` has no folder"))?;
        Ok((home_for(user_home, name)?, Some(name.to_string())))
    };
    if home_is_flag {
        return Ok((home_flag.unwrap_or(Path::new("")).to_path_buf(), None));
    }
    if profile_is_flag {
        return by_profile(profile_flag.unwrap_or(DEFAULT));
    }
    if let Some(home) = env_home {
        return Ok((PathBuf::from(home), None));
    }
    if let Some(name) = env_profile {
        return by_profile(&name);
    }
    // The sticky default (`oscar profile use NAME`), while it exists.
    if let Some(user_home) = user_home
        && let Some(name) = sticky(user_home)
    {
        match home_for(user_home, &name) {
            Ok(home) if home.is_dir() => return Ok((home, Some(name))),
            _ => eprintln!(
                "note: the default profile `{name}` (from `oscar profile use`) does not exist; \
                 using ~/.oscar (`oscar profile use default` clears it)"
            ),
        }
    }
    let home = user_home
        .map(root)
        .unwrap_or_else(|| PathBuf::from(".oscar"));
    Ok((home, None))
}

/// Where `oscar profile use` keeps the default profile's name.
fn sticky_file(user_home: &Path) -> PathBuf {
    root(user_home).join("active-profile")
}

/// The profile `oscar profile use` chose, if any (not `default`).
pub fn sticky(user_home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(sticky_file(user_home)).ok()?;
    let name = text.trim().to_string();
    (check_name(&name).is_ok() && name != DEFAULT).then_some(name)
}

/// Make `name` the profile used when none is chosen (`default` clears it).
fn set_sticky(user_home: &Path, name: &str) -> Result<()> {
    let path = sticky_file(user_home);
    if name == DEFAULT {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(anyhow!("{}: {e}", path.display())),
        }
        return Ok(());
    }
    if !root(user_home).is_dir() {
        create_private_dir(&root(user_home))?;
    }
    crate::config::write_atomic(&path, &format!("{name}\n"), 0o600).map_err(|e| anyhow!(e))
}

/// Every profile that exists: the default one first, then by name.
pub(crate) fn all(user_home: &Path) -> Vec<(String, PathBuf)> {
    let mut out = vec![(DEFAULT.to_string(), root(user_home))];
    let mut named: Vec<(String, PathBuf)> = std::fs::read_dir(profiles_dir(user_home))
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .filter_map(|e| {
                    let name = e.file_name().to_str()?.to_string();
                    (check_name(&name).is_ok() && name != DEFAULT).then(|| (name, e.path()))
                })
                .collect()
        })
        .unwrap_or_default();
    named.sort();
    out.extend(named);
    out
}

/// `provider / model` from a profile's config.toml, without resolving keys.
fn provider_line(home: &Path) -> String {
    match crate::config::FileConfig::load(home) {
        Ok(Some(f)) => match (f.provider, f.model) {
            (Some(p), Some(m)) => format!("{p} / {m}"),
            (Some(p), None) => format!("{p} (no model)"),
            _ => "not configured".to_string(),
        },
        Ok(None) => "not configured".to_string(),
        Err(_) => "config.toml has errors (`oscar config check`)".to_string(),
    }
}

fn alias_dir(dir: Option<PathBuf>) -> Result<PathBuf> {
    match dir {
        Some(d) => Ok(d),
        None => Ok(user_home()
            .ok_or_else(|| anyhow!("HOME is not set; pass --dir"))?
            .join(".local")
            .join("bin")),
    }
}

fn alias_script(exe: &Path, name: &str) -> Result<String> {
    let exe = exe
        .to_str()
        .ok_or_else(|| anyhow!("{} is not UTF-8", exe.display()))?;
    if exe.contains('\'') || exe.chars().any(char::is_control) {
        bail!("cannot write a wrapper for {exe:?}");
    }
    Ok(format!(
        "#!/bin/sh\n{ALIAS_MARKER} (`oscar profile alias {name}`); remove with\n\
         # `oscar profile alias {name} --remove`.\n\
         exec '{exe}' --profile '{name}' \"$@\"\n"
    ))
}

fn is_ours(path: &Path) -> bool {
    std::fs::read_to_string(path).is_ok_and(|t| t.contains(ALIAS_MARKER))
}

/// Gateways running for `home` (renaming under one would pull its folder
/// away).
fn ops_gateways(home: &Path) -> Vec<(u32, String)> {
    crate::ops::running_gateways(home)
}

/// The gateway unit file for `home`, if one is installed (user or system).
fn installed_unit(home: &Path) -> Option<PathBuf> {
    crate::service::installed(home).map(|(path, _)| path)
}

pub(crate) async fn run(home: &Path, active: Option<&str>, cmd: ProfileCmd) -> Result<()> {
    let user_home = user_home().ok_or_else(|| anyhow!("HOME is not set"))?;
    let current = profile_of(home);
    match cmd {
        ProfileCmd::List => {
            for (name, dir) in all(&user_home) {
                let mark = if current.as_deref() == Some(name.as_str()) {
                    "*"
                } else {
                    " "
                };
                let state = if dir.exists() {
                    provider_line(&dir)
                } else {
                    "not created yet".to_string()
                };
                let unit = if installed_unit(&dir).is_some() {
                    format!("  [service {}]", unit_name(&dir))
                } else {
                    String::new()
                };
                let chosen = if sticky(&user_home).as_deref() == Some(name.as_str()) {
                    "  [default: `oscar profile use`]"
                } else {
                    ""
                };
                println!("{mark} {name:<16} {state}{unit}{chosen}");
            }
            if current.is_none() {
                println!("  (in use: {} — not a profile folder)", home.display());
            }
            Ok(())
        }
        ProfileCmd::Use { name } => {
            check_name(&name)?;
            let dir = home_for(&user_home, &name)?;
            if name != DEFAULT && !dir.is_dir() {
                bail!(
                    "profile `{name}` does not exist; create it with `oscar profile create {name}`"
                );
            }
            set_sticky(&user_home, &name)?;
            if name == DEFAULT {
                println!("`oscar` uses the default profile (~/.oscar) again");
            } else {
                println!(
                    "`oscar` now uses profile `{name}` ({}) unless --profile, OSCAR_PROFILE or \
                     OSCAR_HOME says otherwise; `oscar profile use default` goes back",
                    dir.display()
                );
            }
            for var in ["OSCAR_PROFILE", "OSCAR_HOME"] {
                if std::env::var(var).is_ok_and(|v| !v.is_empty()) {
                    println!("note: {var} is set in this environment and still wins here");
                }
            }
            Ok(())
        }
        ProfileCmd::Rename { old, new } => {
            check_name(&old)?;
            check_name(&new)?;
            if old == DEFAULT || new == DEFAULT {
                bail!("the default profile (~/.oscar) cannot be renamed");
            }
            let from = home_for(&user_home, &old)?;
            let to = home_for(&user_home, &new)?;
            if !from.is_dir() {
                bail!("profile `{old}` does not exist");
            }
            if to.exists() {
                bail!("profile `{new}` already exists ({})", to.display());
            }
            if let Some(unit) = installed_unit(&from) {
                bail!(
                    "profile `{old}` has a gateway service installed ({}); its unit names the \
                     folder. Remove it first with `oscar -p {old} gateway uninstall`, rename, then \
                     `oscar -p {new} gateway install`",
                    unit.display()
                );
            }
            if !ops_gateways(&from).is_empty() {
                bail!("a gateway is running for profile `{old}`; stop it first");
            }
            std::fs::rename(&from, &to)
                .with_context(|| format!("rename {} to {}", from.display(), to.display()))?;
            println!("renamed profile `{old}` to `{new}` ({})", to.display());
            if sticky(&user_home).as_deref() == Some(old.as_str()) {
                set_sticky(&user_home, &new)?;
                println!("the default profile is now `{new}`");
            }
            if let Ok(alias) = alias_dir(None).map(|d| d.join(format!("oscar-{old}")))
                && is_ours(&alias)
            {
                println!(
                    "note: {} still runs `oscar -p {old}`; `oscar profile alias {old} --remove` \
                     and `oscar profile alias {new}` replace it",
                    alias.display()
                );
            }
            Ok(())
        }
        ProfileCmd::Install {
            source,
            name,
            yes,
            accept_risky,
        } => {
            let consent = crate::profile_install::Consent { yes, accept_risky };
            crate::profile_install::install(&user_home, &source, name, consent).await
        }
        ProfileCmd::Update {
            name,
            yes,
            accept_risky,
        } => {
            let consent = crate::profile_install::Consent { yes, accept_risky };
            crate::profile_install::update(&user_home, &name, consent).await
        }
        ProfileCmd::Create {
            name,
            from,
            with_secrets,
        } => {
            check_name(&name)?;
            if name == DEFAULT {
                bail!("the default profile is ~/.oscar; it needs no creating");
            }
            let dir = home_for(&user_home, &name)?;
            if dir.exists() {
                bail!("profile `{name}` already exists ({})", dir.display());
            }
            let source = from
                .as_deref()
                .map(|f| home_for(&user_home, f))
                .transpose()?;
            if let Some(src) = &source
                && !src.is_dir()
            {
                bail!("profile `{}` does not exist", from.as_deref().unwrap_or(""));
            }
            create_private_dir(&dir)?;
            let mut copied = Vec::new();
            if let Some(src) = source {
                let mut names = vec!["config.toml".to_string(), "SOUL.md".to_string()];
                if with_secrets {
                    names.push(crate::config::CREDENTIALS_FILE.to_string());
                    if let Ok(entries) = std::fs::read_dir(&src) {
                        for e in entries.flatten() {
                            let n = e.file_name().to_string_lossy().to_string();
                            if n.ends_with(".env") && !names.contains(&n) {
                                names.push(n);
                            }
                        }
                    }
                }
                for n in names {
                    let from_file = src.join(&n);
                    if from_file.is_file() {
                        copy_keeping_mode(&from_file, &dir.join(&n))?;
                        copied.push(n);
                    }
                }
            }
            println!("created profile `{name}` at {}", dir.display());
            if !copied.is_empty() {
                println!("copied {}", copied.join(", "));
            }
            println!("set it up with `oscar -p {name} setup`; run it with `oscar -p {name}`");
            println!("a short command for it: `oscar profile alias {name}`");
            Ok(())
        }
        ProfileCmd::Clone {
            from,
            name,
            with_secrets,
        } => {
            check_name(&name)?;
            if name == DEFAULT {
                bail!("the default profile is ~/.oscar; clone into a new name");
            }
            let src = home_for(&user_home, &from)?;
            if !src.is_dir() {
                bail!("profile `{from}` does not exist");
            }
            let dir = home_for(&user_home, &name)?;
            if dir.exists() {
                bail!("profile `{name}` already exists ({})", dir.display());
            }
            create_private_dir(&dir)?;
            let report = match crate::profile_clone::clone_home(&src, &dir, with_secrets) {
                Ok(report) => report,
                Err(e) => {
                    let _ = std::fs::remove_dir_all(&dir);
                    return Err(e);
                }
            };
            println!(
                "cloned profile `{from}` into `{name}` at {} ({} files)",
                dir.display(),
                report.files
            );
            if report.mcp_untrusted > 0 {
                println!(
                    "its {} MCP server(s) are untrusted in the copy (`oscar -p {name} mcp` shows them)",
                    report.mcp_untrusted
                );
            }
            if !report.secrets_left.is_empty() {
                println!(
                    "secrets left out: {} (--with-secrets copies them; or `oscar -p {name} setup`)",
                    report.secrets_left.join(", ")
                );
            }
            if !report.secrets_copied.is_empty() {
                println!(
                    "secrets copied (private): {}",
                    report.secrets_copied.join(", ")
                );
            }
            println!("sessions and history stay with `{from}`; run it with `oscar -p {name}`");
            Ok(())
        }
        ProfileCmd::Delete { name, yes } => {
            check_name(&name)?;
            if name == DEFAULT {
                bail!("the default profile (~/.oscar) cannot be deleted this way");
            }
            if active == Some(name.as_str()) || current.as_deref() == Some(name.as_str()) {
                bail!("profile `{name}` is the one in use; run the command from another profile");
            }
            let dir = home_for(&user_home, &name)?;
            if !dir.is_dir() {
                bail!("profile `{name}` does not exist");
            }
            if let Some(unit) = installed_unit(&dir) {
                bail!(
                    "profile `{name}` has a gateway service installed ({}); remove it first with \
                     `oscar -p {name} gateway uninstall`",
                    unit.display()
                );
            }
            if !yes {
                if !crate::setup::terminal() {
                    bail!("deleting a profile needs a terminal to confirm, or --yes");
                }
                eprintln!(
                    "This deletes {} — its settings, keys, memory, sessions and skills.",
                    dir.display()
                );
                let typed = crate::setup::ask(&format!("Type `{name}` to delete it: "))?;
                if typed != name {
                    bail!("not deleted");
                }
            }
            std::fs::remove_dir_all(&dir).with_context(|| format!("remove {}", dir.display()))?;
            println!("deleted profile `{name}`");
            if sticky(&user_home).as_deref() == Some(name.as_str()) {
                set_sticky(&user_home, DEFAULT)?;
                println!("the default profile is ~/.oscar again");
            }
            if let Ok(alias) = alias_dir(None).map(|d| d.join(format!("oscar-{name}")))
                && is_ours(&alias)
            {
                let _ = std::fs::remove_file(&alias);
                println!("removed {}", alias.display());
            }
            Ok(())
        }
        ProfileCmd::Show { name } => {
            let (name, dir) = match name {
                Some(n) => {
                    let d = home_for(&user_home, &n)?;
                    (n, d)
                }
                None => (
                    current.clone().unwrap_or_else(|| "(not a profile)".into()),
                    home.to_path_buf(),
                ),
            };
            println!("profile    {name}");
            println!("home       {}", dir.display());
            if !dir.exists() {
                println!("state      not created yet");
                return Ok(());
            }
            println!("model      {}", provider_line(&dir));
            println!(
                "config     {}",
                crate::config::FileConfig::path(&dir).display()
            );
            let keys = crate::config::Credentials::load(&dir)
                .ok()
                .filter(|c| c.file().exists())
                .map(|_| "credentials.env present (values not shown)")
                .unwrap_or("no credentials.env");
            println!("keys       {keys}");
            let unit = unit_name(&dir);
            match installed_unit(&dir) {
                Some(path) => println!("service    {unit} (installed: {})", path.display()),
                None => println!("service    {unit} (not installed)"),
            }
            if name != DEFAULT
                && let Ok(alias) = alias_dir(None).map(|d| d.join(format!("oscar-{name}")))
                && alias.exists()
            {
                println!("alias      {}", alias.display());
            }
            Ok(())
        }
        ProfileCmd::Export {
            name,
            out,
            include_secrets,
        } => {
            let dir = home_for(&user_home, &name)?;
            if !dir.is_dir() {
                bail!("profile `{name}` does not exist");
            }
            let out = out.unwrap_or_else(|| {
                PathBuf::from(format!(
                    "oscar-profile-{name}-{}.tar.gz",
                    chrono::Utc::now().format("%Y%m%d-%H%M%S")
                ))
            });
            crate::backup_cmd::backup(&dir, Some(&name), &out, include_secrets)
        }
        ProfileCmd::Import { file, name, force } => {
            let name = match name {
                Some(n) => n,
                None => crate::backup_cmd::read_manifest(&file)?
                    .profile
                    .filter(|p| check_name(p).is_ok())
                    .ok_or_else(|| {
                        anyhow!("the archive does not name a profile; pass --name NAME")
                    })?,
            };
            check_name(&name)?;
            let dir = home_for(&user_home, &name)?;
            if active == Some(name.as_str()) || current.as_deref() == Some(name.as_str()) {
                bail!(
                    "profile `{name}` is the one in use; import it from another profile, or use \
                     `oscar restore`"
                );
            }
            crate::backup_cmd::restore(&file, &dir, false, force)?;
            println!("profile `{name}` is ready: `oscar -p {name}`");
            Ok(())
        }
        ProfileCmd::Alias {
            name,
            remove,
            dir,
            force,
        } => {
            check_name(&name)?;
            let path = alias_dir(dir)?.join(format!("oscar-{name}"));
            if remove {
                if !path.exists() {
                    println!("no {}", path.display());
                    return Ok(());
                }
                if !is_ours(&path) && !force {
                    bail!(
                        "{} was not written by Oscar; pass --force to remove it",
                        path.display()
                    );
                }
                std::fs::remove_file(&path)
                    .with_context(|| format!("remove {}", path.display()))?;
                println!("removed {}", path.display());
                return Ok(());
            }
            if name != DEFAULT && !home_for(&user_home, &name)?.is_dir() {
                bail!(
                    "profile `{name}` does not exist; create it with `oscar profile create {name}`"
                );
            }
            if path.exists() && !is_ours(&path) && !force {
                bail!(
                    "{} exists and was not written by Oscar; pass --force to replace it",
                    path.display()
                );
            }
            let exe = std::env::current_exe()
                .and_then(|p| p.canonicalize())
                .context("where is this oscar binary?")?;
            let script = alias_script(&exe, &name)?;
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("create {}", parent.display()))?;
            }
            write_executable(&path, &script)?;
            println!(
                "wrote {}: `oscar-{name}` runs `oscar -p {name}`",
                path.display()
            );
            let on_path = std::env::var("PATH").unwrap_or_default();
            if let Some(parent) = path.parent()
                && !std::env::split_paths(&on_path).any(|p| p == parent)
            {
                println!("note: {} is not on your PATH", parent.display());
            }
            Ok(())
        }
    }
}

/// A directory only its owner can enter.
pub fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("create {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .with_context(|| format!("chmod {}", dir.display()))?;
    Ok(())
}

fn copy_keeping_mode(from: &Path, to: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(from)
        .map(|m| m.permissions().mode() & 0o777)
        .unwrap_or(0o600);
    std::fs::copy(from, to).with_context(|| format!("copy {}", from.display()))?;
    std::fs::set_permissions(to, std::fs::Permissions::from_mode(mode))
        .with_context(|| format!("chmod {}", to.display()))?;
    Ok(())
}

fn write_executable(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let tmp = path.with_file_name(format!(
        ".{}.tmp-{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("oscar-alias"),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o755)
        .open(&tmp)
        .with_context(|| format!("write {}", tmp.display()))?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, path).with_context(|| format!("write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn env_of(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: BTreeMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn names_are_checked() {
        for good in ["work", "a", "dev-2", "my_bot", "0x"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
        for bad in ["", "Work", "a/b", "..", "-x", "_x", "a b", &"x".repeat(33)] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn homes_and_units_follow_the_profile() {
        let uh = Path::new("/home/me");
        assert_eq!(home_for(uh, DEFAULT).unwrap(), Path::new("/home/me/.oscar"));
        assert_eq!(
            home_for(uh, "work").unwrap(),
            Path::new("/home/me/.oscar/profiles/work")
        );
        assert!(home_for(uh, "../x").is_err());
        assert_eq!(
            profile_of_in(uh, Path::new("/home/me/.oscar")).as_deref(),
            Some(DEFAULT)
        );
        assert_eq!(
            profile_of_in(uh, Path::new("/home/me/.oscar/profiles/work")).as_deref(),
            Some("work")
        );
        assert_eq!(
            profile_of_in(uh, Path::new("/home/me/.oscar/profiles/work/x")),
            None
        );
        assert_eq!(profile_of_in(uh, Path::new("/srv/oscar")), None);
    }

    #[test]
    fn home_selection_precedence() {
        let uh = Path::new("/home/me");
        let none = env_of(&[]);
        // Nothing: the default profile.
        let (h, p) = select_home(None, None, &none, Some(uh)).unwrap();
        assert_eq!((h.as_path(), p), (Path::new("/home/me/.oscar"), None));
        // --profile.
        let (h, p) = select_home(None, Some("work"), &none, Some(uh)).unwrap();
        assert_eq!(h, Path::new("/home/me/.oscar/profiles/work"));
        assert_eq!(p.as_deref(), Some("work"));
        // --home and --profile together.
        assert!(select_home(Some(Path::new("/x")), Some("work"), &none, Some(uh)).is_err());
        // The --profile flag beats OSCAR_HOME from the environment.
        let env = env_of(&[("OSCAR_HOME", "/srv/o")]);
        let (h, _) = select_home(Some(Path::new("/srv/o")), Some("work"), &env, Some(uh)).unwrap();
        assert_eq!(h, Path::new("/home/me/.oscar/profiles/work"));
        // OSCAR_HOME beats OSCAR_PROFILE.
        let env = env_of(&[("OSCAR_HOME", "/srv/o"), ("OSCAR_PROFILE", "work")]);
        let (h, p) = select_home(Some(Path::new("/srv/o")), Some("work"), &env, Some(uh)).unwrap();
        assert_eq!((h.as_path(), p), (Path::new("/srv/o"), None));
        // OSCAR_PROFILE alone.
        let env = env_of(&[("OSCAR_PROFILE", "work")]);
        let (h, _) = select_home(None, Some("work"), &env, Some(uh)).unwrap();
        assert_eq!(h, Path::new("/home/me/.oscar/profiles/work"));
        // A bad name is refused, not turned into a path.
        assert!(select_home(None, Some("../../etc"), &none, Some(uh)).is_err());
    }

    #[test]
    fn the_sticky_profile_comes_after_the_flags_and_the_environment() {
        let uh = oscar_testkit::TempDir::new("sticky");
        std::fs::create_dir_all(uh.join(".oscar/profiles/work")).unwrap();
        let none = env_of(&[]);
        set_sticky(&uh, "work").unwrap();
        assert_eq!(sticky(&uh).as_deref(), Some("work"));
        let (h, p) = select_home(None, None, &none, Some(&uh)).unwrap();
        assert_eq!(h, uh.join(".oscar/profiles/work"));
        assert_eq!(p.as_deref(), Some("work"));
        // --profile, OSCAR_PROFILE and OSCAR_HOME still win.
        let (h, _) = select_home(None, Some("default"), &none, Some(&uh)).unwrap();
        assert_eq!(h, uh.join(".oscar"));
        let env = env_of(&[("OSCAR_PROFILE", "default")]);
        let (h, _) = select_home(None, Some("default"), &env, Some(&uh)).unwrap();
        assert_eq!(h, uh.join(".oscar"));
        let env = env_of(&[("OSCAR_HOME", "/srv/o")]);
        let (h, _) = select_home(Some(Path::new("/srv/o")), None, &env, Some(&uh)).unwrap();
        assert_eq!(h, Path::new("/srv/o"));
        // A profile that is gone falls back to ~/.oscar.
        std::fs::remove_dir_all(uh.join(".oscar/profiles/work")).unwrap();
        let (h, p) = select_home(None, None, &none, Some(&uh)).unwrap();
        assert_eq!((h, p), (uh.join(".oscar"), None));
        set_sticky(&uh, DEFAULT).unwrap();
        assert_eq!(sticky(&uh), None);
        let _ = std::fs::remove_dir_all(&uh);
    }

    #[test]
    fn the_alias_runs_oscar_with_the_profile() {
        let script = alias_script(Path::new("/opt/oscar/bin/oscar"), "work").unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("exec '/opt/oscar/bin/oscar' --profile 'work' \"$@\""));
        assert!(script.contains(ALIAS_MARKER));
        assert!(alias_script(Path::new("/o'p/oscar"), "work").is_err());
    }
}

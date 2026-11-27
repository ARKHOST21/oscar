//! `oscar uninstall`: remove the binary this command runs from (and the
//! `.oscar.previous` that `oscar update` keeps beside it) and this home's
//! gateway service when one is installed. Oscar's data (the home folder:
//! settings, keys, memory, sessions) is removed only when you say so.
//!
//! A service is only touched when its unit names this home
//! (`OSCAR_HOME=…`), so uninstalling from one home never stops another
//! home's gateway.

use crate::service::{self, ScopeFlags};
use crate::setup::{confirm, terminal};
use anyhow::{Context, Result, anyhow, bail};
use std::path::{Path, PathBuf};

#[derive(clap::Args, Debug)]
pub(crate) struct UninstallArgs {
    /// Keep Oscar's data (the home folder) without asking.
    #[arg(long)]
    keep_data: bool,
    /// Also delete Oscar's data without asking (the only way to delete it
    /// without a terminal).
    #[arg(long, conflicts_with = "keep_data")]
    delete_data: bool,
    /// Do not ask before removing the binary and the service.
    #[arg(long, short)]
    yes: bool,
    /// Show what would be removed; change nothing.
    #[arg(long)]
    dry_run: bool,
}

/// The binary this process runs from.
fn this_binary() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot tell which binary is running")?;
    exe.canonicalize()
        .with_context(|| format!("{} is gone already", exe.display()))
}

/// The installed gateway unit for `home`, when its unit file names `home`.
fn our_service(home: &Path) -> Option<(PathBuf, service::Scope)> {
    let (path, scope) = service::installed(home)?;
    let text = std::fs::read_to_string(&path).ok()?;
    let wanted = format!("OSCAR_HOME={}", home.display());
    text.contains(&wanted).then_some((path, scope))
}

/// Whether `home` looks like an Oscar home, so a mistyped `--home` never
/// deletes an unrelated folder.
fn looks_like_home(home: &Path) -> bool {
    let user_home = crate::profile_cmd::user_home();
    if home.parent().is_none() || user_home.as_deref() == Some(home) {
        return false;
    }
    [
        "config.toml",
        "oscar.db",
        "credentials.env",
        "skills",
        "logs",
    ]
    .iter()
    .any(|name| home.join(name).exists())
}

pub(crate) fn run(home: &Path, args: UninstallArgs) -> Result<()> {
    let binary = this_binary()?;
    let name = binary
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("oscar")
        .to_string();
    let previous = binary.with_file_name(format!(".{name}.previous"));
    let service = our_service(home);
    let home_exists = home.exists();
    // A package manager's binary is that manager's to remove.
    let packaged = crate::packaged::owner(&binary);

    println!("This removes:");
    match &packaged {
        Some(owner) => println!(
            "  (the binary {} stays: it belongs to {}; remove it with {})",
            binary.display(),
            owner.describe(),
            owner.remove_hint()
        ),
        None => {
            println!("  the binary       {}", binary.display());
            if previous.exists() {
                println!("  its old version  {}", previous.display());
            }
        }
    }
    match &service {
        Some((path, _)) => println!(
            "  the gateway      {} (stopped and disabled)",
            path.display()
        ),
        None => println!("  (no gateway service installed for {})", home.display()),
    }
    if home_exists {
        println!(
            "Oscar's data in {} {}",
            home.display(),
            if args.keep_data {
                "is kept (--keep-data)"
            } else if args.delete_data {
                "is deleted too (--delete-data)"
            } else {
                "is kept unless you say otherwise"
            }
        );
    }
    if args.dry_run {
        println!("(dry run: nothing was changed)");
        return Ok(());
    }
    if !args.yes {
        if !terminal() {
            bail!("`oscar uninstall` needs --yes when there is no terminal to ask");
        }
        if !confirm("Remove Oscar?", false)? {
            println!("nothing removed");
            return Ok(());
        }
    }

    if let Some((_, scope)) = &service {
        let flags = ScopeFlags {
            user: *scope == service::Scope::User,
            system: *scope == service::Scope::System,
        };
        service::uninstall(home, flags, false)?;
    }
    if packaged.is_none() {
        if previous.exists() {
            std::fs::remove_file(&previous).map_err(|e| anyhow!("{}: {e}", previous.display()))?;
            println!("removed {}", previous.display());
        }
        std::fs::remove_file(&binary).map_err(|e| anyhow!("{}: {e}", binary.display()))?;
        println!("removed {}", binary.display());
    }

    if !home_exists || args.keep_data {
        if home_exists {
            println!("kept {}", home.display());
        }
        return Ok(());
    }
    let delete = if args.delete_data {
        true
    } else if terminal() {
        let others = home.join("profiles").is_dir();
        confirm(
            &format!(
                "Also delete Oscar's data in {} (settings, keys, memory, sessions{})? This cannot \
                 be undone.",
                home.display(),
                if others {
                    ", and every other profile in it"
                } else {
                    ""
                }
            ),
            false,
        )?
    } else {
        false
    };
    if !delete {
        println!(
            "kept {} (delete it yourself, or run `oscar backup` first with a new install)",
            home.display()
        );
        return Ok(());
    }
    if !looks_like_home(home) {
        bail!(
            "{} does not look like an Oscar home; it was not deleted",
            home.display()
        );
    }
    std::fs::remove_dir_all(home).map_err(|e| anyhow!("{}: {e}", home.display()))?;
    println!("deleted {}", home.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_folders_that_look_like_a_home_are_deleted() {
        let dir = oscar_testkit::TempDir::new("uninstall-unit");
        assert!(!looks_like_home(&dir), "an empty folder is not a home");
        std::fs::write(dir.join("config.toml"), "").unwrap();
        assert!(looks_like_home(&dir));
        assert!(!looks_like_home(Path::new("/")));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

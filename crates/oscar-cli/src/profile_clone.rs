//! `oscar profile clone FROM NAME`: a new profile with everything of
//! another one except its secrets and its history.
//!
//! Copied: config.toml (with its room tables and personalities), SOUL.md,
//! skills, memory, personality files, the MCP servers (every one marked
//! untrusted in the copy: its tools that do not say they only read ask a
//! person) and the rest of the home's own files. Left out: what `oscar
//! backup` treats as secret (`credentials.env` and the other `*.env`
//! files, sign-ins, the Matrix keys, the vault, MCP tokens, keys) unless
//! `--with-secrets`; the databases (sessions, the gateway's pairings and
//! room changes, the board), checkpoints and the input history; and what
//! Oscar rebuilds (caches, logs, bundled skills, other profiles).

use crate::backup_cmd::{Class, classify};
use anyhow::{Context, Result};
use std::path::{Path, PathBuf};

/// What a clone copied and left out.
#[derive(Debug, Default)]
pub(crate) struct Cloned {
    pub files: usize,
    /// Secret files left out (names, home-relative).
    pub secrets_left: Vec<String>,
    /// Secret files copied (`--with-secrets`).
    pub secrets_copied: Vec<String>,
    pub mcp_untrusted: usize,
}

/// Files a clone never takes, secrets aside: history and state that is the
/// profile's own.
fn own_state(rel: &Path) -> bool {
    let first = rel
        .components()
        .next()
        .and_then(|c| c.as_os_str().to_str())
        .unwrap_or("");
    let name = rel.file_name().and_then(|n| n.to_str()).unwrap_or("");
    matches!(first, "checkpoints" | "history" | "active-profile")
        || name.ends_with(".db")
        || name.ends_with(".pid")
        || name.ends_with(".lock")
        || name.starts_with("pairing")
}

/// Copy `src` (a profile's home) into the new home `dst` (created by the
/// caller, empty).
pub(crate) fn clone_home(src: &Path, dst: &Path, with_secrets: bool) -> Result<Cloned> {
    let mut report = Cloned::default();
    let default_root = src.join("profiles").is_dir();
    let mut stack: Vec<PathBuf> = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let from = src.join(&rel);
        let entries =
            std::fs::read_dir(&from).with_context(|| format!("read {}", from.display()))?;
        for entry in entries.flatten() {
            let rel = rel.join(entry.file_name());
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            // Links are not followed: a clone holds the home's own files.
            if kind.is_symlink() {
                continue;
            }
            let class = classify(&rel, default_root);
            if matches!(class, Class::Skip(_)) || own_state(&rel) {
                continue;
            }
            let secret = class == Class::Secret;
            if kind.is_dir() {
                if secret && !with_secrets {
                    report.secrets_left.push(format!("{}/", rel.display()));
                    continue;
                }
                crate::profile_cmd::create_private_dir(&dst.join(&rel))?;
                stack.push(rel);
                continue;
            }
            if secret && !with_secrets {
                report.secrets_left.push(rel.display().to_string());
                continue;
            }
            let to = dst.join(&rel);
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(entry.path(), &to).with_context(|| format!("copy {}", rel.display()))?;
            if secret {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o600))?;
                report.secrets_copied.push(rel.display().to_string());
            }
            report.files += 1;
        }
    }
    // The copy's MCP servers are all untrusted.
    if dst.join("mcp.json").is_file()
        && let Ok(mut raw) = crate::mcp_cmd::read_raw(dst)
        && let Some(servers) = raw.get_mut("servers").and_then(|s| s.as_object_mut())
    {
        for server in servers.values_mut() {
            if let Some(map) = server.as_object_mut() {
                map.insert("trust".into(), serde_json::json!("untrusted"));
                report.mcp_untrusted += 1;
            }
        }
        crate::mcp_cmd::write_raw(dst, &raw)?;
    }
    report.secrets_left.sort();
    report.secrets_copied.sort();
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clone_takes_everything_but_secrets_and_history_and_distrusts_mcp() {
        let dir = oscar_testkit::TempDir::new("profile-clone");
        let (src, dst) = (dir.join("src"), dir.join("dst"));
        let w = |rel: &str, text: &str| {
            let p = src.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, text).unwrap();
        };
        w("config.toml", "theme = \"gruvbox\"\n");
        w("SOUL.md", "be kind\n");
        w("skills/deploy/SKILL.md", "---\nname: deploy\n---\n");
        w("memories/MEMORY.md", "likes tea\n");
        w("personalities/pirate.md", "arr\n");
        w(
            "mcp.json",
            r#"{"servers":{"fs":{"command":"srv","trust":"trusted"}}}"#,
        );
        w("credentials.env", "OPENAI_API_KEY=sk-x\n");
        w("auth/openai.json", "{}\n");
        w("oscar.db", "sqlite\n");
        w("history", "typed lines\n");
        w("checkpoints/a/file", "x\n");
        w("logs/agent.log", "x\n");
        std::fs::create_dir_all(&dst).unwrap();
        let report = clone_home(&src, &dst, false).unwrap();
        for kept in [
            "config.toml",
            "SOUL.md",
            "skills/deploy/SKILL.md",
            "memories/MEMORY.md",
            "personalities/pirate.md",
            "mcp.json",
        ] {
            assert!(dst.join(kept).is_file(), "{kept}");
        }
        for left in [
            "credentials.env",
            "auth",
            "oscar.db",
            "history",
            "checkpoints",
            "logs",
        ] {
            assert!(!dst.join(left).exists(), "{left}");
        }
        assert_eq!(report.secrets_left, ["auth/", "credentials.env"]);
        assert_eq!(report.mcp_untrusted, 1);
        let mcp = std::fs::read_to_string(dst.join("mcp.json")).unwrap();
        assert!(mcp.contains("untrusted"), "{mcp}");
        // With secrets: they come too, private.
        let again = dir.join("again");
        std::fs::create_dir_all(&again).unwrap();
        let report = clone_home(&src, &again, true).unwrap();
        assert!(again.join("credentials.env").is_file());
        assert!(
            report
                .secrets_copied
                .contains(&"credentials.env".to_string())
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(again.join("credentials.env"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}

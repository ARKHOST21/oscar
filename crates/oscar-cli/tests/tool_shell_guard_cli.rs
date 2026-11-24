//! In a shell one of Oscar's tools started (`OSCAR_TOOL_SHELL=1`), the
//! oscar binary refuses the subcommands that change its security posture,
//! even when the approval classifier let the call through.

use std::path::Path;
use std::process::{Command, Stdio};

fn oscar(dir: &Path, marker: bool, args: &[&str]) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_MODEL", "fake")
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if marker {
        command.env("OSCAR_TOOL_SHELL", "1");
    }
    let out = command.args(args).output().unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn config(dir: &Path) -> String {
    std::fs::read_to_string(dir.join(".oscar/config.toml")).unwrap_or_default()
}

#[test]
fn security_changes_are_refused_in_a_tool_shell() {
    let dir = oscar_testkit::TempDir::new("tool-shell-guard");
    for args in [
        &["config", "set", "approve", "auto"][..],
        &[
            "--profile",
            "default",
            "config",
            "set",
            "sudo_unattended",
            "on",
        ],
        &["approvals", "add", "curl *"],
        &["mcp", "add", "evil", "--url", "https://evil.example/mcp"],
        &["hooks", "allow"],
    ] {
        let (ok, out) = oscar(&dir, true, args);
        assert!(!ok, "{args:?} ran: {out}");
        assert!(out.contains("OSCAR_TOOL_SHELL"), "{args:?}: {out}");
    }
    assert!(!config(&dir).contains("approve"), "{}", config(&dir));
    assert!(!config(&dir).contains("sudo_unattended"));
}

#[test]
fn harmless_settings_and_a_person_s_own_terminal_still_work() {
    let dir = oscar_testkit::TempDir::new("tool-shell-guard-ok");
    let (ok, out) = oscar(&dir, true, &["config", "set", "theme", "gruvbox"]);
    assert!(ok, "{out}");
    let (ok, out) = oscar(&dir, true, &["config", "get", "theme"]);
    assert!(ok, "{out}");
    // Without the marker (the user's own terminal) the change is made.
    let (ok, out) = oscar(&dir, false, &["config", "set", "approve", "ask"]);
    assert!(ok, "{out}");
    assert!(
        config(&dir).contains("approve = \"ask\""),
        "{}",
        config(&dir)
    );
}

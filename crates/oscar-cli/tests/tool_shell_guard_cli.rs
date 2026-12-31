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

/// A setting takes `${NAME}` from the saved keys, so a tool shell adds none:
/// `fallback list` and the like would show the value. One a person wrote
/// stays, and other settings can be changed beside it.
#[test]
fn a_tool_shell_puts_no_variable_into_a_setting() {
    let dir = oscar_testkit::TempDir::new("tool-shell-guard-vars");
    for args in [
        &["config", "set", "model", "${DEMO_API_KEY}"][..],
        &["config", "set", "fallback", "openrouter:${DEMO_API_KEY}"],
        &["config", "set", "personality", "x ${DEMO_API_KEY}"],
        &["fallback", "add", "openrouter:${DEMO_API_KEY}"],
        &["model", "set", "openrouter:${DEMO_API_KEY}"],
        &["model", "alias", "add", "fav", "openrouter:${DEMO_API_KEY}"],
    ] {
        let (ok, out) = oscar(&dir, true, args);
        assert!(!ok, "{args:?} ran: {out}");
        assert!(!config(&dir).contains("DEMO_API_KEY"), "{args:?}");
    }
    let (ok, out) = oscar(&dir, false, &["config", "set", "model", "${TEAM_MODEL}"]);
    assert!(ok, "{out}");
    let (ok, out) = oscar(&dir, true, &["config", "set", "theme", "gruvbox"]);
    assert!(ok, "{out}");
    let (ok, out) = oscar(&dir, true, &["config", "set", "aux_model", "${TEAM_MODEL}"]);
    assert!(!ok, "{out}");
    assert!(out.contains("only a person puts a variable"), "{out}");
    let text = config(&dir);
    assert!(
        text.contains("model = \"${TEAM_MODEL}\"") && text.contains("gruvbox"),
        "{text}"
    );
}

/// Switching to the yolo approval mode is a person's: from a tool shell
/// neither the setting nor the saved default of unattended runs gets
/// through, however the command is dressed. The flags that start Oscar
/// in it are not refused there: that Oscar runs in auto, as it did when
/// `--yolo` meant auto.
#[test]
fn yolo_cannot_be_chosen_from_a_tool_shell() {
    let dir = oscar_testkit::TempDir::new("tool-shell-guard-yolo");
    for args in [
        &["config", "set", "approve", "yolo"][..],
        &["config", "set", "unattended_approve", "yolo"],
        &["config", "unset", "approve"],
        &["--yolo", "config", "set", "approve", "yolo"],
        // `help` as the value of a flag is no wish for help.
        &["-m", "help", "config", "set", "approve", "yolo"],
        &[
            "--model",
            "help",
            "config",
            "set",
            "unattended_approve",
            "yolo",
        ],
        &["--provider", "help", "config", "set", "approve", "auto"],
    ] {
        let (ok, out) = oscar(&dir, true, args);
        assert!(!ok, "{args:?} ran: {out}");
        assert!(out.contains("OSCAR_TOOL_SHELL"), "{args:?}: {out}");
    }
    assert!(!config(&dir).contains("approve"), "{}", config(&dir));
    for args in [
        &["--yolo", "config", "path"][..],
        &["--approve", "yolo", "config", "path"],
        &["config", "path", "--approve=yolo"],
    ] {
        let (ok, out) = oscar(&dir, true, args);
        assert!(ok, "{args:?}: {out}");
    }
    let (_, out) = oscar(&dir, true, &["--yolo", "approvals", "list"]);
    let line = out.lines().find(|l| l.starts_with("approve")).unwrap_or("");
    assert!(
        line.contains("auto") && line.contains("counts as auto"),
        "{out}"
    );
    assert!(!config(&dir).contains("yolo"), "{}", config(&dir));
    // In a person's own terminal the setting is made, and a tool shell
    // then reads it as auto (the other commands keep working there).
    let (ok, out) = oscar(&dir, false, &["config", "set", "approve", "yolo"]);
    assert!(ok, "{out}");
    assert!(
        config(&dir).contains("approve = \"yolo\""),
        "{}",
        config(&dir)
    );
    let (ok, out) = oscar(&dir, true, &["config", "get", "approve"]);
    assert!(ok, "{out}");
    let (ok, out) = oscar(&dir, true, &["approvals", "list"]);
    assert!(ok, "{out}");
    let line = out.lines().find(|l| l.starts_with("approve")).unwrap_or("");
    assert!(
        line.contains("auto") && line.contains("counts as auto"),
        "{out}"
    );
    let (_, out) = oscar(&dir, false, &["approvals", "list"]);
    let line = out.lines().find(|l| l.starts_with("approve")).unwrap_or("");
    assert!(
        line.contains("yolo") && !line.contains("counts as"),
        "{out}"
    );
}

#[test]
fn harmless_settings_and_a_person_s_own_terminal_still_work() {
    let dir = oscar_testkit::TempDir::new("tool-shell-guard-ok");
    let (ok, out) = oscar(&dir, true, &["config", "set", "theme", "gruvbox"]);
    assert!(ok, "{out}");
    let (ok, out) = oscar(&dir, true, &["config", "get", "theme"]);
    assert!(ok, "{out}");
    // The models it works with, the fallback chain among them.
    let chain = "openrouter:vendor/model, anthropic:claude-sonnet-5";
    let (ok, out) = oscar(&dir, true, &["config", "set", "fallback", chain]);
    assert!(ok, "{out}");
    assert!(config(&dir).contains(chain), "{}", config(&dir));
    // Without the marker (the user's own terminal) the change is made.
    let (ok, out) = oscar(&dir, false, &["config", "set", "approve", "ask"]);
    assert!(ok, "{out}");
    assert!(
        config(&dir).contains("approve = \"ask\""),
        "{}",
        config(&dir)
    );
}

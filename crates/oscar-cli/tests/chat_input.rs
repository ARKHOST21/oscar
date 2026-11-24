//! The line chat's input with the real binary and a scripted model:
//! shell mode (`!` runs a command yourself, `!!` shares it with the next
//! message), `/quit`, and the recap when a session is resumed.

mod chat_support;

use chat_support::{fresh_dir, last_user, scripted};
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Echoes the last message, and says whether shared shell output reached
/// it.
fn model() -> String {
    scripted(|body| {
        let whole = body.to_string();
        let shared = if whole.contains("shared-42") {
            "saw the shared output"
        } else {
            "no shared output"
        };
        let last = last_user(body);
        let first_line = last.lines().next().unwrap_or("");
        json!({"content": format!("echo: {first_line} ({shared})\n")})
    })
}

/// `oscar --line chat <args>` fed `lines`: (stdout, stderr).
fn line_chat(dir: &Path, model: &str, args: &[&str], lines: &[&str]) -> (String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_SESSION_TITLES", "off")
        .args(["--line", "chat"])
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

#[test]
fn shell_mode_runs_commands_yourself_and_shares_them_only_when_asked() {
    let dir = fresh_dir("shell-mode");
    std::fs::write(dir.join("ws").join("notes.txt"), "in the workspace\n").unwrap();
    let model = model();
    let (out, err) = line_chat(
        &dir,
        &model,
        &[],
        &[
            "!cat notes.txt",
            "!env | grep -c OPENAI_API_KEY",
            "first question",
            "!!printf 'shared-%s' 42",
            "second question",
            "!",
            " !not a command",
            "/quit",
            "never sent",
        ],
    );
    // The command ran in the workspace, without Oscar's keys.
    assert!(out.contains("in the workspace"), "{out}\n{err}");
    let lines: Vec<&str> = out.lines().collect();
    assert!(lines.contains(&"0"), "no API key in its environment\n{out}");
    assert!(err.contains("exit 0"), "{err}");
    // `!` shares nothing; `!!` goes with the next message only.
    assert!(
        out.contains("echo: first question (no shared output)"),
        "{out}"
    );
    assert!(
        out.contains("echo: second question (saw the shared output)"),
        "{out}"
    );
    assert!(err.contains("shared: the command and its output go to Oscar"));
    // A bare `!` explains itself; `/quit` leaves before the last line.
    assert!(
        err.contains("!<command> runs a shell command yourself"),
        "{err}"
    );
    assert!(!out.contains("never sent"), "{out}");
    // A blank before the `!`: a message after all.
    assert!(out.contains("echo: !not a command"), "{out}");
    // Every command is in the audit log as the user's own.
    let audit =
        std::fs::read_to_string(dir.join("home").join("audit").join("commands.jsonl")).unwrap();
    assert_eq!(
        audit.matches("\"event\":\"user_command\"").count(),
        3,
        "{audit}"
    );
    assert!(audit.contains("cat notes.txt"), "{audit}");
    // Commands naming Oscar's own data are refused, as for every host
    // command.
    let home = dir.join("home");
    let (out, err) = line_chat(
        &dir,
        &model,
        &[],
        &[&format!("!ls {}", home.display()), "/exit"],
    );
    assert!(
        out.contains("refusing to run") || err.contains("refusing to run"),
        "{out}\n{err}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn resuming_a_session_recaps_where_it_left_off() {
    let dir = fresh_dir("recap");
    let model = model();
    let (_, err) = line_chat(&dir, &model, &[], &["plan the walrus trip", "/exit"]);
    assert!(!err.contains("where you left off"), "a new session: {err}");
    let (_, err) = line_chat(&dir, &model, &["-c"], &["/quit"]);
    assert!(
        err.contains("where you left off (1 exchange in this session):"),
        "{err}"
    );
    assert!(err.contains("you › plan the walrus trip"), "{err}");
    assert!(err.contains("oscar › echo: plan the walrus trip"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

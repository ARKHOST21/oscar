//! `bash` options: `workdir`, `timeout` in seconds, moving a long command
//! to the background by itself, `pty: true`, and secret variables passed on
//! purpose. Host executor, each test with its own workspace and home.

use oscar_core::{PathGuard, Tool, ToolContext};
use oscar_tools::env_pass::{EnvPass, skills_for};
use oscar_tools::host::HostShell;
use oscar_tools::process::{EventKind, ProcessManage, ProcessRegistry};
use oscar_tools::shell::{Bash, Executor};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

fn setup(tag: &str) -> (oscar_testkit::TempDir, PathBuf, PathBuf) {
    let root = oscar_testkit::TempDir::new(&format!("bashopt-{tag}"));
    let ws = root.join("ws");
    let home = root.join("home");
    std::fs::create_dir_all(ws.join("sub dir")).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let (ws, home) = (ws.canonicalize().unwrap(), home.canonicalize().unwrap());
    (root, ws, home)
}

fn host(ws: &Path, home: &Path) -> HostShell {
    HostShell::new(ws, vec![home.join(".oscar")], None)
}

fn ctx(ws: &Path, home: &Path) -> ToolContext {
    ToolContext::new(ws).with_paths(PathGuard::for_home(home))
}

#[tokio::test]
async fn workdir_and_timeout_in_seconds() {
    let (_root, ws, home) = setup("workdir");
    let tool = Bash::with_executor(Executor::Host(host(&ws, &home)));
    let ctx = ctx(&ws, &home);
    let out = tool
        .run(json!({"command": "pwd", "workdir": "sub dir"}), &ctx)
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.trim().ends_with("sub dir"), "{}", out.content);
    // Outside the workspace, or not a folder: refused.
    let err = tool
        .run(json!({"command": "pwd", "workdir": ".."}), &ctx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("outside"), "{err}");
    std::fs::write(ws.join("file.txt"), "x").unwrap();
    let err = tool
        .run(json!({"command": "pwd", "workdir": "file.txt"}), &ctx)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("not a folder"), "{err}");
    // `timeout` is seconds.
    let started = std::time::Instant::now();
    let out = tool
        .run(json!({"command": "sleep 20", "timeout": 1}), &ctx)
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("timed out after 1s")
            && out.content.contains("it printed nothing before that"),
        "{}",
        out.content
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    // The schema offers both forms.
    let spec = tool.spec();
    assert!(spec.parameters["properties"]["timeout"].is_object());
    assert!(spec.parameters["properties"]["timeout_ms"].is_object());
    assert!(spec.parameters["properties"]["workdir"].is_object());
    assert!(spec.parameters["properties"]["pty"].is_object());
}

#[tokio::test]
async fn a_command_stopped_at_its_time_limit_keeps_what_it_printed() {
    let (_root, ws, home) = setup("timeout-output");
    let tool = Bash::with_executor(Executor::Host(host(&ws, &home)));
    let ctx = ctx(&ws, &home);
    let out = tool
        .run(
            json!({"command": "echo first-result; echo second-result; sleep 20", "timeout": 1}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.contains("first-result\nsecond-result\n"),
        "{}",
        out.content
    );
    assert!(
        out.content
            .contains("[timed out after 1s and stopped; above is what it printed until then."),
        "{}",
        out.content
    );
    assert!(
        out.content.contains("`background: true`"),
        "{}",
        out.content
    );
}

#[tokio::test]
async fn a_tracked_command_stopped_at_its_time_limit_keeps_what_it_printed_too() {
    // Run as a tracked process (as in a chat, where it could step into
    // the background), with a time limit that comes first.
    let (_root, ws, home) = setup("timeout-tracked");
    let reg = Arc::new(ProcessRegistry::default());
    let tool = Bash::with_executor(Executor::Host(host(&ws, &home)))
        .with_processes(reg.clone(), "s-tracked")
        .with_auto_background(Some(Duration::from_secs(60)));
    let out = tool
        .run(
            json!({"command": "echo tracked-result; sleep 20", "timeout": 1}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content.starts_with("tracked-result\n"),
        "{}",
        out.content
    );
    assert!(
        out.content
            .contains("[timed out after 1s and stopped; above is what it printed until then."),
        "{}",
        out.content
    );
    assert!(reg.list("s-tracked").is_empty(), "stopped, not kept");
}

#[tokio::test]
async fn a_shell_ended_by_a_signal_reports_it_as_a_shell_does() {
    let (_root, ws, home) = setup("signal");
    let tool = Bash::with_executor(Executor::Host(host(&ws, &home)));
    let out = tool
        .run(
            json!({"command": "echo before; kill -TERM $$"}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert!(out.content.contains("before"), "{}", out.content);
    assert!(
        out.content
            .contains("[exit status 143: usually the command was ended by signal 15, SIGTERM"),
        "128 + SIGTERM, not -1, and what it means: {}",
        out.content
    );
}

#[tokio::test]
async fn a_status_that_is_no_error_says_so_and_is_no_failed_call() {
    let (_root, ws, home) = setup("meaning");
    let tool = Bash::with_executor(Executor::Host(host(&ws, &home)));
    let ctx = ctx(&ws, &home);
    std::fs::write(ws.join("a.txt"), "one\n").unwrap();
    std::fs::write(ws.join("b.txt"), "two\n").unwrap();
    // The last command of the line sets the status: grep finding nothing,
    // diff finding a difference and a false test are no error.
    for (command, said) in [
        (
            "ls; grep -i nothing-here a.txt",
            "no matches found, which is not an error",
        ),
        (
            "echo x | grep -c zzz",
            "no matches found, which is not an error",
        ),
        (
            "diff a.txt b.txt",
            "the files differ, which is not an error",
        ),
        (
            "[ -f missing.txt ]",
            "the condition is false, which is not an error",
        ),
        (
            "ls /etc/passwd && test -d a.txt",
            "the condition is false, which is not an error",
        ),
        // A `|` or `;` in quotes ends no command.
        (
            "cat a.txt | grep -iE 'zzz|yyy' ",
            "no matches found, which is not an error",
        ),
        (
            "ls; grep -c \"zzz; yyy\" a.txt",
            "no matches found, which is not an error",
        ),
        (
            "LC_ALL=C grep 'x||y' a.txt",
            "no matches found, which is not an error",
        ),
        // Echoes behind a test that was false did not run: the last round
        // of a loop that found nothing to print.
        (
            "for f in a.txt b.txt; do out=$(grep -h one $f); [ -n \"$out\" ] && { echo \"== $f\"; echo \"$out\"; }; done",
            "the condition is false, which is not an error",
        ),
        (
            "out=$(grep zzz a.txt); [ -n \"$out\" ] && echo \"$out\"",
            "the condition is false, which is not an error",
        ),
        (
            "for a in x y; do for m in A B; do out=$(printf '%s\\n' \"$a/$m\" 2>/dev/null | grep -E '^│ zz'); [ -n \"$out\" ] && { echo \"== $a / $m\"; echo \"$out\"; }; done; done",
            "the condition is false, which is not an error",
        ),
        (
            "[[ -s missing.txt ]] && echo yes",
            "the condition is false, which is not an error",
        ),
    ] {
        let out = tool.run(json!({"command": command}), &ctx).await.unwrap();
        assert!(!out.is_error, "{command}: {}", out.content);
        assert!(
            out.content.contains(&format!("[exit status 1: {said}]")),
            "{command}: {}",
            out.content
        );
    }
    // A real error stays one, with or without a known cause.
    for (command, said) in [
        ("grep -q x a.txt; ls missing.txt", "[exit status 2]"),
        ("cat missing.txt 2>&1", "[exit status 1]"),
        ("grep zzz missing.txt", "[exit status 2]"),
        ("echo x | grep zzz; exit 3", "[exit status 3]"),
        // Neither a quoted nor a commented-out grep is the last command.
        ("cat missing.txt '| grep x' 2>&1", "[exit status 1]"),
        ("cat missing.txt 2>&1 # | grep x", "[exit status 1]"),
        // Where something else may have set the status, it stays a failure:
        // an echo that ran and failed, a branch, an earlier failure in a
        // chain, `exit` or `set -e`, a subshell, `printf`.
        (
            "grep -q zzz a.txt || echo zzz >> /nonexistent-dir/a.txt",
            "[exit status 1]",
        ),
        (
            "[ -f a.txt ] && echo key=val >> /nonexistent-dir/cfg",
            "[exit status 1]",
        ),
        ("[ -f a.txt ] && echo $((1/0))", "[exit status 1]"),
        (
            "if [ -f a.txt ]; then\n cat missing.txt\nelse\n grep -q zzz a.txt\nfi",
            "[exit status 1]",
        ),
        (
            "case start in start) cat missing.txt ;; *) echo usage; grep -q zzz a.txt ;; esac",
            "[exit status 1]",
        ),
        (
            "cat missing.txt && grep -q zzz a.txt && echo found",
            "[exit status 1]",
        ),
        (
            "cd /nonexistent-dir || exit 1; [ -n \"\" ] && echo x",
            "[exit status 1]",
        ),
        (
            "set -e; cat missing.txt; [ -f a.txt ] && echo ok",
            "[exit status 1]",
        ),
        (
            "(cd /nonexistent-dir && grep -q one a.txt) && echo ok",
            "[exit status 1]",
        ),
        (
            "cat missing.txt && for f in a.txt; do [ -n \"\" ] && echo x; done",
            "[exit status 1]",
        ),
        ("[ -f a.txt ] && printf '%d\\n' abc", "[exit status 1]"),
    ] {
        let out = tool.run(json!({"command": command}), &ctx).await.unwrap();
        assert!(out.is_error, "{command}: {}", out.content);
        assert!(out.content.ends_with(said), "{command}: {}", out.content);
    }
}

#[tokio::test]
async fn a_long_command_moves_to_the_background_by_itself() {
    let (_root, ws, home) = setup("autobg");
    let reg = Arc::new(ProcessRegistry::default());
    let mut reports = reg.subscribe();
    let tool = Bash::with_executor(Executor::Host(host(&ws, &home)))
        .with_processes(reg.clone(), "s-auto")
        .with_auto_background(Some(Duration::from_secs(1)));
    assert!(tool.spec().description.contains("moves to the background"));
    let ctx = ctx(&ws, &home);
    // A quick command returns as usual.
    let quick = tool
        .run(json!({"command": "echo quick"}), &ctx)
        .await
        .unwrap();
    assert_eq!(quick.content.trim(), "quick");
    let started = std::time::Instant::now();
    let out = tool
        .run(json!({"command": "echo begun; sleep 3; echo ended"}), &ctx)
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_millis(2_800));
    let v: Value = serde_json::from_str(&out.content).unwrap();
    assert_eq!(v["moved_to_background"], true);
    assert!(v["note"].as_str().unwrap().contains("longer than 1s"));
    let id = v["process_id"].as_str().unwrap().to_string();
    assert_eq!(
        reg.list("s-auto")
            .iter()
            .map(|p| p.id.clone())
            .collect::<Vec<_>>(),
        vec![id.clone()]
    );
    let event = tokio::time::timeout(Duration::from_secs(10), reports.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(event.process_id, id);
    assert!(matches!(event.kind, EventKind::Exited { code: 0, .. }));
    // Off by default: the same command just runs.
    let plain = Bash::with_executor(Executor::Host(host(&ws, &home)))
        .with_processes(reg.clone(), "s-plain");
    let out = plain
        .run(json!({"command": "sleep 1.2; echo done"}), &ctx)
        .await
        .unwrap();
    assert_eq!(out.content.trim(), "done");
}

#[tokio::test]
async fn pty_commands_see_a_terminal_and_take_input() {
    let (_root, ws, home) = setup("pty");
    let reg = Arc::new(ProcessRegistry::default());
    let tool =
        Bash::with_executor(Executor::Host(host(&ws, &home))).with_processes(reg.clone(), "s-pty");
    let ctx = ctx(&ws, &home);
    let out = tool
        .run(
            json!({"command": "if [ -t 0 ] && [ -t 1 ]; then echo on-a-tty; else echo no-tty; fi", "pty": true}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(out.content.contains("on-a-tty"), "{}", out.content);
    let piped = tool
        .run(
            json!({"command": "if [ -t 1 ]; then echo on-a-tty; else echo no-tty; fi"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(piped.content.contains("no-tty"), "{}", piped.content);

    // In the background, driven with process_manage.
    let started = tool
        .run(
            json!({"command": "read -r name; echo \"hello $name\"", "pty": true, "background": true}),
            &ctx,
        )
        .await
        .unwrap();
    let v: Value = serde_json::from_str(&started.content).unwrap();
    assert!(v["note"].as_str().unwrap().contains("terminal"));
    let id = v["process_id"].as_str().unwrap().to_string();
    let pm = ProcessManage::new(reg.clone(), "s-pty");
    let sent = pm
        .run(
            json!({"action": "submit", "process_id": id, "data": "oscar"}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!sent.is_error, "{}", sent.content);
    let waited = pm
        .run(
            json!({"action": "wait", "process_id": id, "timeout": 10}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(waited.content.contains("hello oscar"), "{}", waited.content);
}

#[tokio::test]
async fn skill_and_configured_variables_are_passed_others_are_not() {
    let (_root, ws, home) = setup("env");
    let skills = skills_for("bash-env-test-conversation");
    let pass = EnvPass::new(
        vec!["LISTED_TOKEN".into()],
        |name| match name {
            "LISTED_TOKEN" => Some("listed-value".into()),
            "DEPLOY_API_KEY" => Some("skill-value".into()),
            "OPENAI_API_KEY" => Some("oscar-own-value".into()),
            _ => None,
        },
        |name| name == "OPENAI_API_KEY",
    )
    .with_skills(skills.clone());
    let tool = Bash::with_executor(Executor::Host(host(&ws, &home))).with_env(pass);
    let ctx = ctx(&ws, &home);
    let show = json!({"command": "echo \"[${LISTED_TOKEN:-}] [${DEPLOY_API_KEY:-}] [${OPENAI_API_KEY:-}]\""});
    let out = tool.run(show.clone(), &ctx).await.unwrap();
    assert_eq!(out.content.trim(), "[listed-value] [] []");
    // A loaded skill declares DEPLOY_API_KEY (and asks for Oscar's own key,
    // which is never passed for a skill).
    skills.add(["DEPLOY_API_KEY".to_string(), "OPENAI_API_KEY".to_string()]);
    let out = tool.run(show, &ctx).await.unwrap();
    assert_eq!(out.content.trim(), "[listed-value] [skill-value] []");
}

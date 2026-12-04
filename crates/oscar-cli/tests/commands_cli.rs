//! The commands added for the command line: `config set NAME` into
//! credentials.env and `${VAR}` in config.toml, `fallback`, `profile use`
//! and `rename`, `checkpoints`, `worktree`, `hooks`, `doctor --fix` and its
//! exit code, `uninstall` (on a copy of the binary), `setup` parts and
//! `model provider:model`. Every test has its own HOME and OSCAR_HOME.

mod chat_support;

use chat_support::{echo_model, fresh_dir, two_writes_model};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn oscar(dir: &Path, model: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
    command
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .env("OPENAI_API_KEY", "test")
        .env("OPENAI_BASE_URL", model)
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_REVIEW", "0")
        .stdin(Stdio::null());
    command
}

fn text(out: &Output) -> (String, String) {
    (
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

fn ok(out: Output) -> String {
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stdout}\n{stderr}");
    stdout
}

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn config_set_puts_secrets_in_credentials_and_expands_references() {
    let dir = fresh_dir("cmd-config");
    let model = echo_model();
    let secret = "sk-test-0123456789abcdefghijklmnop";
    let out = ok(oscar(&dir, &model)
        .args(["config", "set", "MY_SERVICE_API_KEY", secret])
        .output()
        .unwrap());
    assert!(!out.contains(secret), "the value was echoed: {out}");
    let creds = dir.join("home/credentials.env");
    assert!(
        std::fs::read_to_string(&creds)
            .unwrap()
            .contains(&format!("MY_SERVICE_API_KEY={secret}"))
    );
    assert_eq!(mode(&creds), 0o600);
    assert!(
        !dir.join("home/config.toml").exists()
            || !std::fs::read_to_string(dir.join("home/config.toml"))
                .unwrap()
                .contains(secret)
    );
    // From stdin with `-`.
    let mut child = oscar(&dir, &model)
        .args(["config", "set", "OTHER_TOKEN", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"tok-from-stdin\n")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success(), "{}", text(&out).1);
    assert!(
        std::fs::read_to_string(&creds)
            .unwrap()
            .contains("OTHER_TOKEN=tok-from-stdin")
    );
    // Lower-case keys still go to config.toml; a variable name of one too.
    ok(oscar(&dir, &model)
        .args(["config", "set", "theme", "gruvbox"])
        .output()
        .unwrap());
    ok(oscar(&dir, &model)
        .args(["config", "set", "OSCAR_MOUSE", "off"])
        .output()
        .unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(
        config.contains("theme = \"gruvbox\"") && config.contains("mouse = \"off\""),
        "{config}"
    );
    ok(oscar(&dir, &model)
        .args(["config", "unset", "OTHER_TOKEN"])
        .output()
        .unwrap());
    assert!(
        !std::fs::read_to_string(&creds)
            .unwrap()
            .contains("OTHER_TOKEN")
    );

    // `${VAR}` from the environment and from credentials.env.
    std::fs::write(
        dir.join("home/config.toml"),
        "provider = \"openai-compatible\"\nmodel = \"${MODEL_NAME}\"\nbase_url = \"${FAKE_URL}\"\nupdate_repo = \"${MISSING_VAR}\"\n",
    )
    .unwrap();
    std::fs::write(&creds, "MODEL_NAME=from-credentials\nOPENAI_API_KEY=test\n").unwrap();
    std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).unwrap();
    let run = |extra: &[(&str, &str)]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .env("OSCAR_HOME", dir.join("home"))
            .env("OSCAR_WORKSPACE", dir.join("ws"))
            .env("OSCAR_REVIEW", "0")
            .env("FAKE_URL", &model)
            .stdin(Stdio::null());
        for (k, v) in extra {
            command.env(k, v);
        }
        command
    };
    let out = ok(run(&[]).args(["run", "hi", "--json"]).output().unwrap());
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["model"], "from-credentials");
    let out = ok(run(&[("MODEL_NAME", "from-env")])
        .args(["run", "hi", "--json"])
        .output()
        .unwrap());
    let v: serde_json::Value = serde_json::from_str(out.trim()).unwrap();
    assert_eq!(v["model"], "from-env");
    // `check` warns about the one that resolves to nothing.
    let out = ok(run(&[]).args(["config", "check"]).output().unwrap());
    assert!(out.contains("unresolved ${MISSING_VAR}"), "{out}");
    // Saving through the settings keeps the references as written.
    ok(run(&[]).args(["model", "set", "another"]).output().unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(config.contains("${FAKE_URL}"), "{config}");
    assert!(!config.contains(&model), "{config}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_fallback_chain_is_edited_and_checked() {
    let dir = fresh_dir("cmd-fallback");
    let model = echo_model();
    let out = ok(oscar(&dir, &model).arg("fallback").output().unwrap());
    assert!(out.contains("no fallback chain"), "{out}");
    ok(oscar(&dir, &model)
        .args(["fallback", "add", "openrouter:x/y"])
        .output()
        .unwrap());
    ok(oscar(&dir, &model)
        .args(["fallback", "add", "anthropic:claude-z", "--at", "1"])
        .output()
        .unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(
        config.contains("fallback = \"anthropic:claude-z, openrouter:x/y\""),
        "{config}"
    );
    let out = ok(oscar(&dir, &model)
        .args(["fallback", "list"])
        .output()
        .unwrap());
    assert!(
        out.contains("1. anthropic") && out.contains("not ready"),
        "{out}"
    );
    // Neither has a key: check fails.
    let out = oscar(&dir, &model)
        .args(["fallback", "check"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out).0);
    let out = ok(oscar(&dir, &model)
        .env("ANTHROPIC_API_KEY", "sk-ant-test")
        .env("OPENROUTER_API_KEY", "sk-or-test")
        .args(["fallback", "check"])
        .output()
        .unwrap());
    assert!(out.contains("ready"), "{out}");
    // Bad entries and duplicates are refused.
    for entry in ["nonsense", "nosuchprovider:x", "openrouter:x/y"] {
        let out = oscar(&dir, &model)
            .args(["fallback", "add", entry])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{entry}");
    }
    ok(oscar(&dir, &model)
        .args(["fallback", "remove", "1"])
        .output()
        .unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(config.contains("fallback = \"openrouter:x/y\""), "{config}");
    ok(oscar(&dir, &model)
        .args(["fallback", "clear"])
        .output()
        .unwrap());
    assert!(
        !std::fs::read_to_string(dir.join("home/config.toml"))
            .unwrap()
            .contains("fallback")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_profile_can_be_the_default_and_renamed() {
    let dir = fresh_dir("cmd-profile");
    // No OSCAR_HOME here: profiles hang off HOME.
    let bare = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .stdin(Stdio::null());
        command
    };
    ok(bare().args(["profile", "create", "work"]).output().unwrap());
    let path = |out: String| out.trim().to_string();
    let default_config = dir.join(".oscar/config.toml").display().to_string();
    assert_eq!(
        path(ok(bare().args(["config", "path"]).output().unwrap())),
        default_config
    );
    ok(bare().args(["profile", "use", "work"]).output().unwrap());
    assert_eq!(
        std::fs::read_to_string(dir.join(".oscar/active-profile"))
            .unwrap()
            .trim(),
        "work"
    );
    let work_config = dir
        .join(".oscar/profiles/work/config.toml")
        .display()
        .to_string();
    assert_eq!(
        path(ok(bare().args(["config", "path"]).output().unwrap())),
        work_config
    );
    // The flag and the environment still win.
    assert_eq!(
        path(ok(bare()
            .args(["-p", "default", "config", "path"])
            .output()
            .unwrap())),
        default_config
    );
    assert_eq!(
        path(ok(bare()
            .env("OSCAR_PROFILE", "default")
            .args(["config", "path"])
            .output()
            .unwrap())),
        default_config
    );
    let listed = ok(bare().args(["profile", "list"]).output().unwrap());
    assert!(
        listed.contains("work") && listed.contains("default: `oscar profile use`"),
        "{listed}"
    );
    // Renaming carries the default along.
    ok(bare()
        .args(["-p", "default", "profile", "rename", "work", "job"])
        .output()
        .unwrap());
    assert!(dir.join(".oscar/profiles/job").is_dir());
    assert!(!dir.join(".oscar/profiles/work").exists());
    assert_eq!(
        std::fs::read_to_string(dir.join(".oscar/active-profile"))
            .unwrap()
            .trim(),
        "job"
    );
    let out = bare()
        .args(["profile", "rename", "default", "x"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let out = bare().args(["profile", "use", "nosuch"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    ok(bare().args(["profile", "use", "default"]).output().unwrap());
    assert!(!dir.join(".oscar/active-profile").exists());
    assert_eq!(
        path(ok(bare().args(["config", "path"]).output().unwrap())),
        default_config
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn checkpoints_are_listed_pruned_and_cleared() {
    let dir = fresh_dir("cmd-checkpoints");
    let model = two_writes_model();
    let out = ok(oscar(&dir, &model).arg("checkpoints").output().unwrap());
    assert!(out.contains("none yet"), "{out}");
    ok(oscar(&dir, &model)
        .args(["run", "write them", "--approve", "auto"])
        .output()
        .unwrap());
    let out = ok(oscar(&dir, &model)
        .args(["checkpoints", "status"])
        .output()
        .unwrap());
    assert!(out.contains("1 checkpoint(s): 1 automatic"), "{out}");
    let out = ok(oscar(&dir, &model)
        .args(["checkpoints", "list"])
        .output()
        .unwrap());
    assert!(out.contains("a.txt"), "{out}");
    let out = ok(oscar(&dir, &model)
        .args(["checkpoints", "prune"])
        .output()
        .unwrap());
    assert!(out.contains("nothing to prune"), "{out}");
    let out = ok(oscar(&dir, &model)
        .args(["checkpoints", "prune", "--older-than", "0", "--dry-run"])
        .output()
        .unwrap());
    assert!(out.contains("would delete 1"), "{out}");
    let out = oscar(&dir, &model)
        .args(["checkpoints", "clear"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "no terminal, no --yes");
    let out = ok(oscar(&dir, &model)
        .args(["checkpoints", "clear", "--yes"])
        .output()
        .unwrap());
    assert!(out.contains("deleted 1"), "{out}");
    let out = ok(oscar(&dir, &model).arg("checkpoints").output().unwrap());
    assert!(out.contains("none yet"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.email=t@example.com", "-c", "user.name=t"])
        .args(args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

#[test]
fn worktrees_are_listed_pruned_and_restored() {
    let dir = fresh_dir("cmd-worktree");
    let ws = dir.join("ws");
    git(&ws, &["init", "-q", "-b", "main"]);
    std::fs::write(ws.join("README"), "hi\n").unwrap();
    git(&ws, &["add", "."]);
    git(&ws, &["commit", "-q", "-m", "first"]);
    let model = two_writes_model();
    let out = ok(oscar(&dir, &model).arg("worktree").output().unwrap());
    assert!(out.contains("no Oscar worktrees"), "{out}");
    // One with changes (a run), one without (made by hand on an oscar/ branch).
    let run = oscar(&dir, &model)
        .args(["run", "write them", "--worktree", "--approve", "auto"])
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", text(&run).1);
    git(
        &ws,
        &[
            "worktree",
            "add",
            "-q",
            ".oscar/worktrees/empty-1",
            "-b",
            "oscar/empty-1",
        ],
    );
    let out = ok(oscar(&dir, &model)
        .args(["worktree", "list"])
        .output()
        .unwrap());
    assert!(
        out.contains("oscar/empty-1") && out.contains("no changes"),
        "{out}"
    );
    assert!(out.contains("2 changed file(s)"), "{out}");
    let out = ok(oscar(&dir, &model)
        .args(["worktree", "prune"])
        .output()
        .unwrap());
    assert!(
        out.contains("removed 1 worktree(s) without changes; kept 1"),
        "{out}"
    );
    assert!(!ws.join(".oscar/worktrees/empty-1").exists());
    // The kept one loses its folder; its branch brings it back.
    let kept = std::fs::read_dir(ws.join(".oscar/worktrees"))
        .unwrap()
        .flatten()
        .find(|e| e.path().is_dir())
        .unwrap()
        .path();
    let name = kept.file_name().unwrap().to_string_lossy().to_string();
    std::fs::remove_dir_all(&kept).unwrap();
    let out = ok(oscar(&dir, &model)
        .args(["worktree", "list"])
        .output()
        .unwrap());
    assert!(out.contains("folder gone"), "{out}");
    ok(oscar(&dir, &model)
        .args(["worktree", "restore", &name])
        .output()
        .unwrap());
    assert!(kept.join("README").exists());
    let out = oscar(&dir, &model)
        .args(["worktree", "restore", "../escape"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn hooks_are_listed_tested_and_checked() {
    let dir = fresh_dir("cmd-hooks");
    let model = echo_model();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "[[hooks]]\nevent = \"before_tool\"\ncommand = \"echo '{\\\"decision\\\": \\\"block\\\", \\\"reason\\\": \\\"not today\\\"}'\"\ntools = [\"bash\"]\n\n[[hooks]]\nevent = \"turn_end\"\ncommand = \"exit 3\"\n",
    )
    .unwrap();
    let out = ok(oscar(&dir, &model)
        .args(["hooks", "list"])
        .output()
        .unwrap());
    assert!(
        out.contains("before_tool") && out.contains("turn_end"),
        "{out}"
    );
    let out = ok(oscar(&dir, &model)
        .args(["hooks", "test", "before_tool"])
        .output()
        .unwrap());
    assert!(out.contains("blocks the call: not today"), "{out}");
    assert!(
        out.contains("\"tool\": \"bash\""),
        "the made-up event is shown: {out}"
    );
    let out = oscar(&dir, &model)
        .args(["hooks", "test", "turn_end"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out).0.contains("BROKEN: exited with 3"),
        "{}",
        text(&out).0
    );
    let out = oscar(&dir, &model)
        .args(["hooks", "doctor"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out).0);
    let out = oscar(&dir, &model)
        .args(["hooks", "test", "lunch"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let out = ok(oscar(&dir, &model)
        .args(["hooks", "test", "session_end"])
        .output()
        .unwrap());
    assert!(out.contains("no session_end hooks"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn doctor_fixes_modes_and_exits_1_when_something_is_broken() {
    let dir = fresh_dir("cmd-doctor");
    let model = echo_model();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let creds = dir.join("home/credentials.env");
    std::fs::write(&creds, "SOME_TOKEN=x\n").unwrap();
    std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o644)).unwrap();
    let out = ok(oscar(&dir, &model).arg("doctor").output().unwrap());
    assert!(out.contains("verdict     ok"), "{out}");
    let out = ok(oscar(&dir, &model)
        .args(["doctor", "--fix"])
        .output()
        .unwrap());
    assert!(
        out.contains("fixed") && out.contains("verdict     ok"),
        "{out}"
    );
    assert_eq!(mode(&creds), 0o600);
    let bare = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_oscar"));
        command
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .env("OSCAR_HOME", dir.join("home"))
            .env("OSCAR_WORKSPACE", dir.join("ws"));
        command
    };
    // Nothing set up yet: doctor says so, and that is not broken.
    let out = bare().arg("doctor").output().unwrap();
    assert!(out.status.success(), "{}", text(&out).0);
    assert!(
        text(&out).0.contains("run `oscar setup`"),
        "{}",
        text(&out).0
    );
    // A provider without its key is.
    std::fs::write(
        dir.join("home/config.toml"),
        "provider = \"openrouter\"\nmodel = \"x/y\"\n",
    )
    .unwrap();
    let out = bare().arg("doctor").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out).0.contains("PROBLEM") && text(&out).0.contains("OPENROUTER_API_KEY"),
        "{}",
        text(&out).0
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn uninstall_removes_a_copy_of_the_binary_and_only_its_own_service() {
    let dir = fresh_dir("cmd-uninstall");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    std::fs::create_dir_all(dir.join("units")).unwrap();
    std::fs::create_dir_all(dir.join("home/skills")).unwrap();
    std::fs::write(dir.join("home/config.toml"), "").unwrap();
    // A copy: the binary the tests use is never the one removed.
    let copy = dir.join("bin/oscar");
    // Written through the test kit: run right after a plain copy, the file
    // can still be open in another test's fork ("Text file busy").
    oscar_testkit::write_executable(&copy, std::fs::read(env!("CARGO_BIN_EXE_oscar")).unwrap());
    std::fs::write(dir.join("bin/.oscar.previous"), "old").unwrap();
    let unit = dir.join("units/oscar-gateway.service");
    std::fs::write(
        &unit,
        format!(
            "[Service]\nExecStart=/x gateway serve\nEnvironment=\"OSCAR_HOME={}\"\n",
            dir.join("home").display()
        ),
    )
    .unwrap();
    let uninstall = |extra: &[&str]| {
        Command::new(&copy)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .env("HOME", &dir)
            .env("OSCAR_HOME", dir.join("home"))
            // A unit folder of its own and no systemctl: nothing is asked of
            // this machine's systemd.
            .env("OSCAR_SYSTEMD_UNIT_DIR", dir.join("units"))
            .stdin(Stdio::null())
            .arg("uninstall")
            .args(extra)
            .output()
            .unwrap()
    };
    let out = ok(uninstall(&["--dry-run"]));
    assert!(
        out.contains("dry run") && copy.exists() && unit.exists(),
        "{out}"
    );
    let out = uninstall(&[]);
    assert_eq!(out.status.code(), Some(1), "no terminal and no --yes");
    assert!(copy.exists());
    let out = ok(uninstall(&["--yes", "--keep-data"]));
    assert!(out.contains("removed"), "{out}");
    assert!(!copy.exists(), "the copy is gone");
    assert!(!dir.join("bin/.oscar.previous").exists());
    assert!(!unit.exists(), "its own service is gone");
    assert!(dir.join("home/config.toml").exists(), "data kept");

    // Another home's service is left alone; data goes with --delete-data.
    std::fs::copy(env!("CARGO_BIN_EXE_oscar"), &copy).unwrap();
    std::fs::write(
        &unit,
        "[Service]\nEnvironment=\"OSCAR_HOME=/somewhere/else\"\n",
    )
    .unwrap();
    ok(uninstall(&["--yes", "--delete-data"]));
    assert!(!copy.exists());
    assert!(unit.exists(), "another home's service stays");
    assert!(!dir.join("home").exists(), "data deleted when asked");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn setup_parts_for_the_sandbox_and_tools_and_reset() {
    let dir = fresh_dir("cmd-setup");
    let model = echo_model();
    ok(oscar(&dir, &model)
        .args([
            "setup",
            "sandbox",
            "--sandbox-mode",
            "docker",
            "--docker-image",
            "alpine:3",
        ])
        .output()
        .unwrap());
    ok(oscar(&dir, &model)
        .args(["setup", "toolsets", "--toolsets", "files,terminal"])
        .output()
        .unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(
        config.contains("sandbox") && config.contains("docker"),
        "{config}"
    );
    assert!(config.contains("docker_image = \"alpine:3\""), "{config}");
    assert!(config.contains("tools = \"files,terminal\""), "{config}");
    let out = oscar(&dir, &model)
        .args(["setup", "sandbox", "--sandbox-mode", "moon"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    ok(oscar(&dir, &model)
        .args(["setup", "--reset", "sandbox"])
        .output()
        .unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(!config.contains("docker"), "{config}");
    assert!(
        config.contains("tools = \"files,terminal\""),
        "other parts stay: {config}"
    );
    // `--quick` and `oscar model provider:model` without a terminal.
    ok(oscar(&dir, &model)
        .args([
            "setup",
            "--quick",
            "--non-interactive",
            "-m",
            "openai-compatible:quick-model",
            "--skip-verify",
        ])
        .output()
        .unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(config.contains("model = \"quick-model\""), "{config}");
    ok(oscar(&dir, &model)
        .args(["model", "openai-compatible:direct-model"])
        .output()
        .unwrap());
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap();
    assert!(config.contains("direct-model"), "{config}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn setting_reasoning_says_when_the_model_ignores_it_or_takes_another_level() {
    let dir = fresh_dir("cmd-reasoning");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    let set_for = |provider: &str, model: &str, level: &str| {
        std::fs::write(
            dir.join("home/config.toml"),
            format!("provider = \"{provider}\"\nmodel = \"{model}\"\n"),
        )
        .unwrap();
        ok(oscar(&dir, "http://127.0.0.1:9")
            .args(["config", "set", "reasoning_effort", level])
            .output()
            .unwrap())
    };
    // OpenCode Go lists no levels for MiMo: ignored, and it says so.
    let out = set_for("opencode-go", "mimo-v2.6-pro", "max");
    assert!(
        out.contains("reasoning_effort = \"max\"") && out.contains("ignores this"),
        "{out}"
    );
    // A level the model does not list goes as the nearest it does.
    let out = set_for("opencode-go", "glm-5.3-flash", "medium");
    assert!(out.contains("has no `medium`; it is sent as high"), "{out}");
    let out = set_for("openai-codex", "gpt-5.5", "max");
    assert!(out.contains("has no `max`; it is sent as xhigh"), "{out}");
    // Listed levels go as they are.
    for (provider, model) in [
        ("opencode-go", "glm-5.3-flash"),
        ("opencode-go", "gpt-5.6-luna"),
        ("anthropic", "claude-opus-5-5"),
    ] {
        let out = set_for(provider, model, "max");
        assert!(
            !out.contains("note:"),
            "{provider}:{model} takes it as it is: {out}"
        );
    }
}

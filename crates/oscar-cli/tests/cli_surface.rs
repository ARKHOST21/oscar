//! The command-line surface: choosing sessions (`--session`, `-r`, `-c`,
//! `--new-session-id`), `oscar run` for scripts (stdin, `--query-file`,
//! `-z`, `--format stream-json`, `--usage-file`, exit codes), `chat -q`,
//! `-m provider:model`, `--image`, `-q`, and the switches that leave things
//! out. Every test has its own HOME and OSCAR_HOME, and a fake model.

mod chat_support;

use chat_support::{echo_model, fresh_dir, last_user, scripted, two_writes_model};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

/// `oscar` with its own HOME, OSCAR_HOME, workspace and the fake model.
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

fn json_run(dir: &Path, model: &str, args: &[&str]) -> Value {
    let out = oscar(dir, model)
        .arg("run")
        .args(args)
        .arg("--json")
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{args:?}\n{stdout}\n{stderr}");
    serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout}"))
}

fn store(dir: &Path) -> oscar_state::Store {
    oscar_state::Store::open(dir.join("home/oscar.db")).unwrap()
}

#[test]
fn sessions_are_found_by_name_and_never_made_up() {
    let dir = fresh_dir("surface-sessions");
    let model = echo_model();

    // An explicit new id, then continuing it by id and by prefix.
    let first = json_run(&dir, &model, &["hello", "--new-session-id", "job-alpha-1"]);
    assert_eq!(first["session"], "job-alpha-1");
    let again = json_run(&dir, &model, &["again", "--session", "job-alpha-1"]);
    assert_eq!(again["session"], "job-alpha-1");
    let prefix = json_run(&dir, &model, &["and again", "-r", "job-alpha"]);
    assert_eq!(prefix["session"], "job-alpha-1");
    assert_eq!(store(&dir).messages("job-alpha-1").unwrap().len(), 6);

    // An id in use is not "new".
    let out = oscar(&dir, &model)
        .args(["run", "x", "--new-session-id", "job-alpha-1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).1.contains("already exists"), "{}", text(&out).1);

    // A name that matches nothing is an error, and nothing is created.
    for args in [
        vec!["run", "x", "--session", "no-such-session"],
        vec!["run", "x", "-r", "no-such-session"],
        vec!["--line", "chat", "--session", "no-such-session"],
        vec!["--line", "-r", "no-such-session"],
    ] {
        let out = oscar(&dir, &model).args(&args).output().unwrap();
        let (_, stderr) = text(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {stderr}");
        assert!(stderr.contains("no session matches"), "{args:?}: {stderr}");
    }
    assert!(!store(&dir).session_exists("no-such-session").unwrap());
    // A script still gets its usage file and its final line.
    let usage = dir.join("usage.json");
    let out = oscar(&dir, &model)
        .args([
            "run",
            "x",
            "--session",
            "no-such-session",
            "--format",
            "stream-json",
        ])
        .args(["--usage-file", usage.to_str().unwrap()])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let last: Value = serde_json::from_str(text(&out).0.lines().last().unwrap()).unwrap();
    assert_eq!(
        (last["type"].as_str(), last["exit_code"].as_i64()),
        (Some("final"), Some(1))
    );
    let report: Value = serde_json::from_str(&std::fs::read_to_string(&usage).unwrap()).unwrap();
    assert!(
        report["error"]
            .as_str()
            .unwrap()
            .contains("no session matches"),
        "{report}"
    );

    // Two titles that match: both listed, nothing chosen.
    {
        let store = store(&dir);
        for (id, title) in [
            ("s-20260101-000001", "Trip to Lisbon"),
            ("s-20260101-000002", "Trip to Porto"),
        ] {
            store.create_session_with_id(id, "fake", "/ws").unwrap();
            store.append(id, &oscar_core::Message::user("hi")).unwrap();
            store.set_session_title(id, Some(title)).unwrap();
        }
    }
    let out = oscar(&dir, &model)
        .args(["run", "x", "--session", "Trip"])
        .output()
        .unwrap();
    let (_, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("matches 2 sessions")
            && stderr.contains("Lisbon")
            && stderr.contains("Porto"),
        "{stderr}"
    );
    // A whole title picks one.
    let lisbon = json_run(&dir, &model, &["x", "--session", "trip to lisbon"]);
    assert_eq!(lisbon["session"], "s-20260101-000001");
    // Only one way to choose at a time.
    let out = oscar(&dir, &model)
        .args(["run", "x", "--session", "job-alpha-1", "-r", "job-alpha-1"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).1.contains("only one of"), "{}", text(&out).1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn continue_picks_up_this_workspaces_latest_session() {
    let dir = fresh_dir("surface-continue");
    let model = echo_model();
    let first = json_run(&dir, &model, &["the first"]);
    let session = first["session"].as_str().unwrap().to_string();
    assert!(session.starts_with("s-"), "{session}");
    // `-c` before the subcommand, and inside `run` before the task.
    let later = json_run(&dir, &model, &["-c", "the second"]);
    assert_eq!(later["session"], session.as_str());
    let out = oscar(&dir, &model)
        .args(["-c", "run", "the third", "--json"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out).1);
    let v: Value = serde_json::from_str(text(&out).0.trim()).unwrap();
    assert_eq!(v["session"], session.as_str());
    // `-r latest` is the same thing.
    let latest = json_run(&dir, &model, &["-r", "latest", "the fourth"]);
    assert_eq!(latest["session"], session.as_str());
    // A title with `--continue=`.
    store(&dir)
        .set_session_title(&session, Some("Weekly report"))
        .unwrap();
    let titled = json_run(&dir, &model, &["--continue=weekly", "the fifth"]);
    assert_eq!(titled["session"], session.as_str());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_task_comes_from_stdin_or_a_file() {
    let dir = fresh_dir("surface-stdin");
    let model = echo_model();
    for args in [vec!["run", "--json"], vec!["run", "-", "--json"]] {
        let mut child = oscar(&dir, &model)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(b"summarise `$(this)` literally\n")
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success(), "{}", text(&out).1);
        let v: Value = serde_json::from_str(text(&out).0.trim()).unwrap();
        assert_eq!(v["text"], "echo: summarise `$(this)` literally");
    }
    std::fs::write(dir.join("task.txt"), "from a file\n").unwrap();
    let v = json_run(
        &dir,
        &model,
        &["--query-file", dir.join("task.txt").to_str().unwrap()],
    );
    assert_eq!(v["text"], "echo: from a file");
    // Nothing at all is an error, not a hang.
    let out = oscar(&dir, &model).arg("run").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).1.contains("empty"), "{}", text(&out).1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn bare_runs_print_only_the_answer() {
    let dir = fresh_dir("surface-bare");
    let model = echo_model();
    let out = oscar(&dir, &model)
        .args(["run", "-z", "hello"])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success());
    assert_eq!(stdout, "echo: hello\n");
    assert_eq!(stderr, "", "nothing on stderr");
    // A failure is the exit code, still silent.
    let out = oscar(&dir, &model)
        .args(["run", "-z", "x", "--session", "nope"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(text(&out), (String::new(), String::new()));
    let _ = std::fs::remove_dir_all(&dir);
}

fn lines(stdout: &str) -> Vec<Value> {
    stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .collect()
}

#[test]
fn stream_json_is_one_event_per_line_and_ends_with_final() {
    let dir = fresh_dir("surface-stream");
    let model = two_writes_model();
    let usage = dir.join("usage.json");
    let out = oscar(&dir, &model)
        .args([
            "run",
            "write them",
            "--format",
            "stream-json",
            "--approve",
            "auto",
        ])
        .args(["--usage-file", usage.to_str().unwrap()])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    let events = lines(&stdout);
    assert_eq!(events[0]["type"], "start");
    let last = events.last().unwrap();
    assert_eq!(last["type"], "final");
    assert_eq!(last["exit_code"], 0);
    assert_eq!(last["text"], "done");
    let kinds: Vec<&str> = events.iter().filter_map(|e| e["type"].as_str()).collect();
    for kind in ["tool_call", "tool_result", "usage", "delta"] {
        assert!(kinds.contains(&kind), "{kind} missing: {kinds:?}");
    }
    let call = events.iter().find(|e| e["type"] == "tool_call").unwrap();
    assert_eq!(call["name"], "write_file");
    assert!(call.get("arguments").is_none(), "names only: {call}");
    assert!(events.iter().all(|e| e["time"].is_number()));
    let report: Value = serde_json::from_str(&std::fs::read_to_string(&usage).unwrap()).unwrap();
    assert_eq!(report["exit_code"], 0);
    assert_eq!(report["ok"], true);
    assert!(report["total_tokens"].is_number());
    assert_eq!(report["session"], last["session"]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_refused_call_with_nobody_to_ask_exits_2() {
    let dir = fresh_dir("surface-refused");
    let model = two_writes_model();
    let usage = dir.join("usage.json");
    let out = oscar(&dir, &model)
        .args([
            "run",
            "write them",
            "--format",
            "stream-json",
            "--approve",
            "ask",
        ])
        .args(["--usage-file", usage.to_str().unwrap()])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(2), "{stdout}\n{stderr}");
    let events = lines(&stdout);
    assert!(
        events
            .iter()
            .any(|e| e["type"] == "approval" && e["decision"] == "refused"),
        "{stdout}"
    );
    assert_eq!(events.last().unwrap()["exit_code"], 2);
    let report: Value = serde_json::from_str(&std::fs::read_to_string(&usage).unwrap()).unwrap();
    assert_eq!(report["refused"], true);
    assert!(!dir.join("ws/a.txt").exists(), "nothing ran unapproved");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ctrl_c_stops_the_run_with_130() {
    let dir = fresh_dir("surface-interrupt");
    let model = echo_model();
    let usage = dir.join("usage.json");
    let child = oscar(&dir, &model)
        .args(["run", "slow please", "--format", "stream-json"])
        .args(["--usage-file", usage.to_str().unwrap()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let pid = child.id();
    std::thread::sleep(std::time::Duration::from_millis(3000));
    let killed = Command::new("kill")
        .args(["-INT", &pid.to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let out = child.wait_with_output().unwrap();
    let (stdout, stderr) = text(&out);
    assert_eq!(out.status.code(), Some(130), "{stdout}\n{stderr}");
    assert_eq!(lines(&stdout).last().unwrap()["exit_code"], 130);
    let report: Value = serde_json::from_str(&std::fs::read_to_string(&usage).unwrap()).unwrap();
    assert_eq!(report["interrupted"], true);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chat_q_sends_the_first_message_as_typed() {
    let dir = fresh_dir("surface-chat-q");
    let model = echo_model();
    let out = oscar(&dir, &model)
        .args(["--line", "chat", "-q", "/help is not a command here"])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(
        stdout.contains("echo: /help is not a command here"),
        "{stdout}\n{stderr}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn chat_prompt_is_the_launchers_spelling_and_takes_any_text() {
    // As a launcher starts it (Omarchy's `omarchy agent`): unattended, with a
    // first message that may start with a dash or span several lines.
    let dir = fresh_dir("surface-chat-prompt");
    let model = echo_model();
    for prompt in [
        "-v starts with a dash",
        "--help is a message too",
        "two lines\nwith \"quotes\" and 'more'",
        "Բարև 😀 unicode",
    ] {
        let out = oscar(&dir, &model)
            .args(["chat", "--approve", "auto", "--prompt", prompt])
            .output()
            .unwrap();
        let (stdout, stderr) = text(&out);
        assert!(out.status.success(), "{prompt:?}: {stderr}");
        let first_line = prompt.lines().last().unwrap_or(prompt);
        assert!(
            stdout.contains("echo: ") && stdout.contains(first_line),
            "{prompt:?} sent as typed: {stdout}\n{stderr}"
        );
    }
    // `-q` and `--query` are the same option; `--prompt=` works too.
    for args in [
        vec!["chat", "-q", "short"],
        vec!["chat", "--query", "short"],
        vec!["chat", "--prompt=short"],
    ] {
        let out = oscar(&dir, &model).args(&args).output().unwrap();
        assert!(
            text(&out).0.contains("echo: short"),
            "{args:?}: {}",
            text(&out).1
        );
    }
    // An empty prompt (a launcher with nothing typed) is no first message.
    let out = oscar(&dir, &model)
        .args(["chat", "--approve", "auto", "--prompt", ""])
        .output()
        .unwrap();
    let (stdout, stderr) = text(&out);
    assert!(out.status.success(), "{stderr}");
    assert!(!stdout.contains("echo:"), "nothing was sent: {stdout}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_prompt_continues_the_session_it_is_given() {
    let dir = fresh_dir("surface-chat-prompt-session");
    let model = scripted(|body| {
        let users = body["messages"]
            .as_array()
            .map(|m| m.iter().filter(|x| x["role"] == "user").count())
            .unwrap_or(0);
        json!({"content": format!("users: {users}")})
    });
    let first = oscar(&dir, &model)
        .args(["chat", "--new-session-id", "omarchy-1", "--prompt", "first"])
        .output()
        .unwrap();
    assert!(text(&first).0.contains("users: 1"), "{}", text(&first).1);
    let second = oscar(&dir, &model)
        .args([
            "chat",
            "--session",
            "omarchy-1",
            "--approve",
            "auto",
            "--prompt",
            "second",
        ])
        .output()
        .unwrap();
    assert!(
        text(&second).0.contains("users: 2"),
        "the prompt joins that conversation: {}\n{}",
        text(&second).0,
        text(&second).1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_chat_with_no_provider_and_no_terminal_says_what_to_do() {
    // A fresh install without a terminal to set one up on: the message, as
    // before (on a terminal, setup is offered).
    let dir = fresh_dir("surface-chat-fresh");
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OSCAR_WORKSPACE", dir.join("ws"))
        .args(["chat", "--approve", "auto", "--prompt", "hello"])
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        text(&out).1.contains("no provider configured"),
        "{}",
        text(&out).1
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn provider_and_model_in_one_flag() {
    let dir = fresh_dir("surface-model");
    let model = echo_model();
    let v = json_run(&dir, &model, &["-m", "openai-compatible:other-model", "hi"]);
    assert_eq!(v["model"], "other-model");
    // A colon that is part of a model id stays in it.
    let v = json_run(&dir, &model, &["-m", "qwen3:8b", "hi"]);
    assert_eq!(v["model"], "qwen3:8b");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_image_goes_with_the_task() {
    let dir = fresh_dir("surface-image");
    let model = scripted(|body| {
        let last = body["messages"]
            .as_array()
            .and_then(|m| m.iter().rev().find(|x| x["role"] == "user"))
            .cloned()
            .unwrap_or_default();
        let images = last["content"]
            .as_array()
            .map(|parts| parts.iter().filter(|p| p["type"] == "image_url").count())
            .unwrap_or(0);
        json!({"content": format!("images: {images}")})
    });
    std::fs::write(
        dir.join("ws/shot.png"),
        oscar_tools::image_prep::test_png(16, 8),
    )
    .unwrap();
    let out = oscar(&dir, &model)
        .env("OSCAR_MODEL_VISION", "yes")
        .args(["run", "look", "--json", "--image", "shot.png"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out).1);
    let v: Value = serde_json::from_str(text(&out).0.trim()).unwrap();
    assert_eq!(v["text"], "images: 1");
    // In a chat it goes with the first message.
    let out = oscar(&dir, &model)
        .env("OSCAR_MODEL_VISION", "yes")
        .args([
            "--line",
            "chat",
            "-q",
            "what is this?",
            "--image",
            "shot.png",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out).1);
    assert!(text(&out).0.contains("images: 1"), "{}", text(&out).0);
    let out = oscar(&dir, &model)
        .args(["run", "look", "--image", "missing.png"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).1.contains("--image"), "{}", text(&out).1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn quiet_keeps_info_off_stderr_but_in_the_log() {
    let dir = fresh_dir("surface-quiet");
    let model = echo_model();
    let out = oscar(&dir, &model).args(["run", "hi"]).output().unwrap();
    assert!(text(&out).1.contains("run complete"), "{}", text(&out).1);
    let out = oscar(&dir, &model)
        .args(["-q", "run", "hi"])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(!text(&out).1.contains("run complete"), "{}", text(&out).1);
    let out = oscar(&dir, &model)
        .args(["run", "hi", "--quiet"])
        .output()
        .unwrap();
    assert!(!text(&out).1.contains("run complete"), "{}", text(&out).1);
    let log = std::fs::read_to_string(dir.join("home/logs/agent.log")).unwrap_or_default();
    assert!(log.matches("run complete").count() >= 3, "{log}");
    // A reasoning level that does not exist is refused.
    let out = oscar(&dir, &model)
        .args(["--reasoning", "extreme", "run", "hi"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ignore_rules_and_safe_mode_leave_things_out() {
    let dir = fresh_dir("surface-switches");
    let model = echo_model();
    std::fs::create_dir_all(dir.join("home/tools")).unwrap();
    std::fs::write(
        dir.join("ws/AGENTS.md"),
        "# Project notes\n\nBuild with cargo. Run the tests before committing a change.\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "[[hooks]]\nevent = \"turn_start\"\ncommand = \"true\"\n",
    )
    .unwrap();
    let size = |extra: &[&str]| -> Value {
        let out = oscar(&dir, &model)
            .args(extra)
            .args(["prompt-size", "--json"])
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out).1);
        serde_json::from_str(&text(&out).0).unwrap()
    };
    let normal = size(&[]);
    let has_agents = |v: &Value| {
        v["system_prompt"]["parts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"].as_str().unwrap_or("").contains("AGENTS.md"))
    };
    assert!(has_agents(&normal), "{normal}");
    assert!(normal["tools"]["count"].as_u64().unwrap() > 3);
    assert!(normal["total_tokens"].as_u64().unwrap() > 100);
    let ignored = size(&["--ignore-rules"]);
    assert!(!has_agents(&ignored), "{ignored}");
    assert!(
        ignored["system_prompt"]["tokens"].as_u64() < normal["system_prompt"]["tokens"].as_u64()
    );

    let out = oscar(&dir, &model)
        .args(["hooks", "list"])
        .output()
        .unwrap();
    assert!(text(&out).0.contains("turn_start"), "{}", text(&out).0);
    let out = oscar(&dir, &model)
        .args(["--safe-mode", "hooks", "list"])
        .output()
        .unwrap();
    assert!(text(&out).0.contains("--safe-mode"), "{}", text(&out).0);
    // Safe mode changes nothing about approvals.
    let out = oscar(&dir, &model)
        .args(["--safe-mode", "approvals", "list"])
        .output()
        .unwrap();
    let plain = oscar(&dir, &model)
        .args(["approvals", "list"])
        .output()
        .unwrap();
    assert_eq!(text(&out).0, text(&plain).0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn ignore_user_config_keeps_only_the_strict_settings_and_writes_nothing() {
    let dir = fresh_dir("surface-ignore-config");
    let model = echo_model();
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "approve = \"never\"\ntheme = \"gruvbox\"\nmax_turns = \"7\"\ndeny = [\"git push *\"]\n",
    )
    .unwrap();
    let out = oscar(&dir, &model)
        .args(["--ignore-user-config", "doctor"])
        .output()
        .unwrap();
    let (stdout, _) = text(&out);
    assert!(stdout.contains("--ignore-user-config"), "{stdout}");
    assert!(
        !stdout.lines().any(|l| l.starts_with("theme       gruvbox")),
        "config.toml was read: {stdout}"
    );
    // The approval settings still apply: the flag never loosens them.
    assert!(
        stdout.lines().any(|l| l.starts_with("approve     never")),
        "{stdout}"
    );
    let out = oscar(&dir, &model)
        .args(["--ignore-user-config", "approvals", "list"])
        .output()
        .unwrap();
    assert!(text(&out).0.contains("git push *"), "{}", text(&out).0);
    let out = oscar(&dir, &model)
        .args(["--ignore-user-config", "model", "set", "other"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out).1.contains("not written"), "{}", text(&out).1);
    assert!(
        std::fs::read_to_string(dir.join("home/config.toml"))
            .unwrap()
            .contains("gruvbox")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn last_user_is_shared_with_the_support_module() {
    // Keeps the helper in use for this file's model scripts.
    assert_eq!(last_user(&json!({"messages": []})), "");
}

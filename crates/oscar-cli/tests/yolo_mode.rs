//! The `yolo` approval mode, through the real binary with a scripted model
//! and nobody attached (no terminal):
//!
//! - a dangerous command runs under `--yolo` and is refused under
//!   `--approve auto`, and the audit log tells the two apart;
//! - what the policy refuses stays refused, and a change to Oscar's own
//!   settings still needs a person;
//! - the mode is chosen by the flag or `approve` in config.toml, never
//!   from the environment, and a chat nobody sits at cannot switch it on;
//! - an Oscar that one of Oscar's tools started never runs in it.

mod chat_support;

use chat_support::{fresh_dir, last_user, run, scripted, work_folder};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Environment variables for one run, as `(name, value)`.
type Env<'a> = &'a [(&'a str, &'a str)];

/// A model address nothing answers at, for commands that ask no model.
const NOWHERE: &str = "http://127.0.0.1:9";

/// Runs one command for what it is asked ("build": a recursive delete,
/// "folder": a `mkdir`, "disk": a command the policy refuses, "settings":
/// Oscar's own approval mode), then says what the tool said.
fn worker() -> String {
    scripted(|body: &Value| {
        if body["tools"].as_array().is_none_or(|t| t.is_empty()) {
            return json!({"content": "Working"});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        if let Some(last) = messages.last().filter(|m| m["role"] == "tool") {
            return json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )});
        }
        let command = match last_user(body) {
            asked if asked.contains("build") => "rm -rf build",
            asked if asked.contains("folder") => "mkdir made",
            // Refused by its name alone; with this option it would only
            // print its version.
            asked if asked.contains("disk") => "shred --version",
            asked if asked.contains("settings") => "oscar config set approve never",
            asked => return json!({"content": format!("echo: {asked}")}),
        };
        json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
            "function": {"name": "bash",
                "arguments": json!({"command": command}).to_string()}}]})
    })
}

/// `oscar run <task> --json <args>` with `env` set: the answer, and what
/// went to the terminal.
fn task(dir: &Path, model: &str, env: Env, args: &[&str], what: &str) -> (String, String) {
    let mut vars = vec![
        ("OPENAI_BASE_URL", model.to_string()),
        ("OSCAR_REVIEW", "0".to_string()),
    ];
    vars.extend(env.iter().map(|(k, v)| (*k, v.to_string())));
    let mut all = vec!["run", what, "--json"];
    all.extend(args);
    let (_, stdout, stderr) = run(dir, &vars, &all);
    let answer: Value =
        serde_json::from_str(stdout.trim()).unwrap_or_else(|e| panic!("{e}: {stdout}\n{stderr}"));
    (
        answer["text"].as_str().unwrap_or_default().to_string(),
        stderr,
    )
}

/// The audit lines of `dir`'s home whose event is `event`.
fn audited(dir: &Path, event: &str) -> Vec<Value> {
    std::fs::read_to_string(dir.join("home/audit/approvals.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|entry| entry["event"] == event)
        .collect()
}

#[test]
fn a_dangerous_command_runs_under_yolo_and_is_refused_under_auto() {
    let model = worker();
    let dir = fresh_dir("yolo-run");

    // Auto, with nobody to ask: refused, as it always was.
    let build = work_folder(&dir, "build");
    let (said, stderr) = task(&dir, &model, &[], &["--approve", "auto"], "clean the build");
    assert!(said.contains("denied"), "{said}");
    assert!(build.join("out.o").exists(), "auto ran it");
    assert!(
        stderr.contains("[approve:auto] refused dangerous"),
        "{stderr}"
    );
    assert!(audited(&dir, "yolo_approved").is_empty());

    // Yolo: it runs, nobody is asked, and it is said and on record as an
    // event of its own, apart from what auto approves.
    let (said, stderr) = task(&dir, &model, &[], &["--yolo"], "clean the build");
    assert!(!said.contains("denied"), "{said}");
    assert!(!build.exists(), "yolo did not run it: {stderr}");
    assert!(
        stderr.contains("⚡ bash: recursive delete, not asked (approvals yolo)"),
        "{stderr}"
    );
    let yolo = audited(&dir, "yolo_approved");
    assert_eq!(yolo.len(), 1, "{yolo:?}");
    assert_eq!(yolo[0]["detail"], "rm -rf build");
    assert_eq!(yolo[0]["dangerous"], true);
    assert_eq!(yolo[0]["by"], "yolo mode");
    assert!(
        audited(&dir, "approved").is_empty(),
        "no person approved anything"
    );
    assert!(audited(&dir, "auto_approved").is_empty());

    // What is not dangerous is approved as in auto.
    let (_, stderr) = task(&dir, &model, &[], &["--yolo"], "make a folder");
    assert!(dir.join("ws/made").is_dir(), "{stderr}");
    assert!(stderr.contains("[approve:yolo] bash"), "{stderr}");
    assert_eq!(audited(&dir, "auto_approved").len(), 1);
    assert_eq!(audited(&dir, "yolo_approved").len(), 1);
}

#[test]
fn the_refused_tier_and_oscars_own_settings_are_not_yolos() {
    let model = worker();
    let dir = fresh_dir("yolo-floor");

    // Refused by the policy: refused in yolo too, and nothing is asked
    // or recorded as approved.
    let (said, _) = task(&dir, &model, &[], &["--yolo"], "wipe the disk");
    assert!(said.contains("denied by policy"), "{said}");

    // Oscar's own settings: a person's in every mode, so with nobody
    // attached it is refused, and the setting is unchanged.
    let (said, stderr) = task(&dir, &model, &[], &["--yolo"], "change the settings");
    assert!(said.contains("denied"), "{said}");
    assert!(said.contains("every approval mode"), "{said}");
    assert!(
        stderr.contains("[approve:yolo] refused dangerous"),
        "{stderr}"
    );
    let config = std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default();
    assert!(!config.contains("never"), "{config}");
    assert!(audited(&dir, "yolo_approved").is_empty());
    assert!(audited(&dir, "auto_approved").is_empty());
}

/// The `approve` line of `oscar doctor` in `dir` with `env` and `args`.
fn doctor_line(dir: &Path, env: Env, args: &[&str]) -> String {
    let mut vars: Vec<(&str, String)> = env.iter().map(|(k, v)| (*k, v.to_string())).collect();
    vars.push(("OPENAI_BASE_URL", NOWHERE.to_string()));
    let mut all = args.to_vec();
    all.push("doctor");
    let (_, stdout, _) = run(dir, &vars, &all);
    stdout
        .lines()
        .find(|l| l.starts_with("approve"))
        .unwrap_or_else(|| panic!("{stdout}"))
        .to_string()
}

#[test]
fn yolo_is_chosen_by_flag_or_config() {
    let model = worker();
    let cases: [(&str, Env, &[&str], &str); 4] = [
        ("flag", &[], &["--approve", "yolo"], ""),
        ("config", &[], &[], "approve = \"yolo\"\n"),
        // The flag beside the variable: the flag's choice.
        (
            "flag-and-env",
            &[("OSCAR_APPROVE", "yolo")],
            &["--approve", "yolo"],
            "",
        ),
        (
            "yolo-flag-and-env",
            &[("OSCAR_APPROVE", "auto")],
            &["--yolo"],
            "",
        ),
    ];
    for (tag, env, args, config) in cases {
        let dir = fresh_dir(&format!("yolo-chosen-{tag}"));
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::write(dir.join("home/config.toml"), config).unwrap();
        let build = work_folder(&dir, "build");
        let (said, stderr) = task(&dir, &model, env, args, "clean the build");
        assert!(!build.exists(), "{tag}: {said}\n{stderr}");
        assert_eq!(audited(&dir, "yolo_approved").len(), 1, "{tag}");
    }
    // A word that is no mode is an error in the config, and names yolo.
    let dir = fresh_dir("yolo-chosen-typo");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(dir.join("home/config.toml"), "approve = \"yolo!\"\n").unwrap();
    let vars = [("OPENAI_BASE_URL", model.clone())];
    let (ok, _, stderr) = run(&dir, &vars, &["run", "hello", "--json"]);
    assert!(!ok);
    assert!(stderr.contains("smart, never or yolo"), "{stderr}");
}

/// Yolo is not taken from the environment: whatever starts an Oscar can
/// set a variable for it. `OSCAR_APPROVE=yolo` runs as auto (the
/// dangerous command is refused with nobody attached), `doctor` says
/// why, and the same holds for the policy of unattended runs.
#[test]
fn yolo_is_not_taken_from_the_environment() {
    let model = worker();
    let dir = fresh_dir("yolo-env");
    let build = work_folder(&dir, "build");
    let env: Env = &[("OSCAR_APPROVE", "yolo")];
    let (said, stderr) = task(&dir, &model, env, &[], "clean the build");
    assert!(said.contains("denied"), "{said}");
    assert!(build.join("out.o").exists(), "it ran\n{stderr}");
    assert!(
        stderr.contains("[approve:auto] refused dangerous"),
        "{stderr}"
    );
    assert!(audited(&dir, "yolo_approved").is_empty());
    let line = doctor_line(&dir, env, &[]);
    assert!(
        line.contains("auto")
            && line.contains("OSCAR_APPROVE=yolo")
            && line.contains("not taken from the environment"),
        "{line}"
    );
    // The other modes come from the variable as they did.
    let line = doctor_line(&dir, &[("OSCAR_APPROVE", "never")], &[]);
    assert!(
        line.contains("never") && line.contains("env OSCAR_APPROVE"),
        "{line}"
    );

    let unattended = |env: Env| {
        let mut vars: Vec<(&str, String)> = env.iter().map(|(k, v)| (*k, v.to_string())).collect();
        vars.push(("OPENAI_BASE_URL", NOWHERE.to_string()));
        let (_, stdout, _) = run(&dir, &vars, &["doctor"]);
        stdout
            .lines()
            .find(|l| l.starts_with("unattended"))
            .unwrap_or_else(|| panic!("{stdout}"))
            .to_string()
    };
    let line = unattended(&[("OSCAR_UNATTENDED_APPROVE", "yolo")]);
    assert!(
        line.starts_with("unattended  auto") && line.contains("not taken from the environment"),
        "{line}"
    );
    let line = unattended(&[("OSCAR_UNATTENDED_APPROVE", "smart")]);
    assert!(line.starts_with("unattended  smart"), "{line}");
}

/// Yolo is a person's choice: an Oscar started from one of Oscar's tool
/// shells (`OSCAR_TOOL_SHELL` is set there) does not run in it, however it
/// was chosen. It runs in auto, as it did when `--yolo` meant auto.
#[test]
fn an_oscar_a_tool_started_never_runs_in_yolo() {
    let model = worker();
    let marker = ("OSCAR_TOOL_SHELL", "1");

    // From a flag or the config it counts as auto there: the dangerous
    // command is refused, what auto runs still runs, and `doctor` says
    // why.
    let cases: [(&str, &[&str], &str); 4] = [
        ("config", &[], "approve = \"yolo\"\n"),
        ("yolo", &["--yolo"], ""),
        ("approve", &["--approve", "yolo"], ""),
        ("approve-eq", &["--approve=yolo"], ""),
    ];
    for (tag, args, config) in cases {
        let dir = fresh_dir(&format!("yolo-nested-{tag}"));
        std::fs::create_dir_all(dir.join("home")).unwrap();
        std::fs::write(dir.join("home/config.toml"), config).unwrap();
        let build = work_folder(&dir, "build");
        let (said, stderr) = task(&dir, &model, &[marker], args, "clean the build");
        assert!(said.contains("denied"), "{tag}: {said}");
        assert!(build.join("out.o").exists(), "{tag}: it ran\n{stderr}");
        assert!(
            stderr.contains("[approve:auto] refused dangerous"),
            "{tag}: {stderr}"
        );
        assert!(audited(&dir, "yolo_approved").is_empty(), "{tag}");
        let (_, stderr) = task(&dir, &model, &[marker], args, "make a folder");
        assert!(dir.join("ws/made").is_dir(), "{tag}: {stderr}");
        assert!(stderr.contains("[approve:auto] bash"), "{tag}: {stderr}");
        let line = doctor_line(&dir, &[marker], args);
        assert!(
            line.contains("auto") && line.contains("counts as auto"),
            "{tag}: {line}"
        );
    }

    // And the unattended policy: `unattended_approve = "yolo"` is auto in
    // an Oscar a tool started.
    let dir = fresh_dir("yolo-nested-unattended");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "unattended_approve = \"yolo\"\n",
    )
    .unwrap();
    let unattended = |env: &[(&str, String)]| {
        let mut vars = env.to_vec();
        vars.push(("OPENAI_BASE_URL", NOWHERE.to_string()));
        let (_, stdout, _) = run(&dir, &vars, &["doctor"]);
        stdout
            .lines()
            .find(|l| l.starts_with("unattended"))
            .unwrap_or_else(|| panic!("{stdout}"))
            .to_string()
    };
    let line = unattended(&[]);
    assert!(line.starts_with("unattended  yolo"), "{line}");
    let line = unattended(&[("OSCAR_TOOL_SHELL", "1".to_string())]);
    assert!(
        line.starts_with("unattended  auto") && line.contains("counts as auto"),
        "{line}"
    );
}

/// The line chat fed `input` from a pipe (nobody at a terminal), started
/// with `args` and `env`: everything it printed.
fn chat(dir: &Path, model: &str, env: Env, args: &[&str], input: &str) -> String {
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
        .envs(env.iter().copied())
        .args(args)
        .args(["--line", "chat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    drop(child.stdin.take());
    let out = child.wait_with_output().unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn config(dir: &Path) -> String {
    std::fs::read_to_string(dir.join("home/config.toml")).unwrap_or_default()
}

/// A chat started in yolo runs the dangerous command; `/yolo off`
/// switches it back to auto for the session, and nothing is saved.
#[test]
fn a_chat_started_in_yolo_runs_it_and_yolo_off_goes_back_to_auto() {
    let model = worker();
    let dir = fresh_dir("yolo-chat");
    let build = work_folder(&dir, "build");
    let all = chat(
        &dir,
        &model,
        &[],
        &["--yolo"],
        "/approvals\nclean the build\n",
    );
    assert!(
        all.contains("approvals yolo for this session (yolo:"),
        "{all}"
    );
    assert!(!build.exists(), "yolo did not run it: {all}");
    assert_eq!(audited(&dir, "yolo_approved").len(), 1, "{all}");

    // Switched off before the message: auto, and with nobody at a
    // terminal the dangerous command is refused.
    let build = work_folder(&dir, "build");
    let input = "/yolo off\n/approvals\nclean the build\n";
    let all = chat(&dir, &model, &[], &["--yolo"], input);
    assert!(all.contains("approvals auto for this session:"), "{all}");
    assert!(
        all.contains("approvals auto for this session (auto:"),
        "{all}"
    );
    assert!(build.join("out.o").exists(), "auto ran it: {all}");
    assert_eq!(audited(&dir, "yolo_approved").len(), 1, "{all}");
    // `/approvals yolo off` is the same way back.
    let all = chat(&dir, &model, &[], &["--yolo"], "/approvals yolo off\n");
    assert!(all.contains("approvals auto for this session:"), "{all}");
    // Not saved: a new chat starts in the default, and asks.
    assert!(!config(&dir).contains("yolo"), "{}", config(&dir));
    let all = chat(&dir, &model, &[], &[], "clean the build\n");
    assert!(build.join("out.o").exists(), "{all}");
}

/// Switching to yolo in a chat is a person's: read from a pipe, with
/// nobody at a terminal, `/yolo` and `/approvals yolo` are refused
/// however they are written, the dangerous command after them does not
/// run, and nothing is saved. The other modes switch as before.
#[test]
fn a_chat_nobody_sits_at_is_not_switched_to_yolo() {
    let model = worker();
    for (n, switch) in [
        "/yolo",
        "/yolo save",
        "/yolo --SAVE",
        "/approvals yolo",
        "/approvals yolo save",
        "/approvals --SAVE yolo",
        "/approvals save YOLO",
    ]
    .into_iter()
    .enumerate()
    {
        let dir = fresh_dir(&format!("yolo-chat-piped-{n}"));
        let build = work_folder(&dir, "build");
        let input = format!("{switch}\n/approvals\nclean the build\n");
        let all = chat(&dir, &model, &[], &[], &input);
        assert!(all.contains("nobody is at a terminal"), "{switch}: {all}");
        assert!(all.contains("--yolo"), "{switch}: {all}");
        assert!(
            all.contains("approvals auto for this session (auto:"),
            "{switch}: {all}"
        );
        assert!(build.join("out.o").exists(), "{switch}: it ran\n{all}");
        assert!(audited(&dir, "yolo_approved").is_empty(), "{switch}");
        assert!(!config(&dir).contains("yolo"), "{switch}: {}", config(&dir));
    }
    let dir = fresh_dir("yolo-chat-piped-other");
    let all = chat(&dir, &model, &[], &[], "/approvals never\n/approvals\n");
    assert!(all.contains("approvals never for this session:"), "{all}");
    assert!(
        all.contains("approvals never for this session (never:"),
        "{all}"
    );
}

/// A chat that one of Oscar's tools started and feeds is never in yolo:
/// the switch is refused and not saved, a `--yolo` start runs in auto,
/// and the dangerous command is refused either way.
#[test]
fn a_chat_a_tool_started_is_not_switched_to_yolo() {
    let model = worker();
    let marker: Env = &[("OSCAR_TOOL_SHELL", "1")];
    for (n, (args, input)) in [
        (&[][..], "/yolo save\nclean the build\n"),
        (&[][..], "/approvals --SAVE yolo\nclean the build\n"),
        (&["--yolo"][..], "clean the build\n"),
        (&["--yolo"][..], "/yolo save\nclean the build\n"),
        (&["--approve", "yolo"][..], "/approvals\nclean the build\n"),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = fresh_dir(&format!("yolo-chat-nested-{n}"));
        let build = work_folder(&dir, "build");
        let all = chat(&dir, &model, marker, args, input);
        assert!(
            build.join("out.o").exists(),
            "{args:?} {input}: it ran\n{all}"
        );
        assert!(
            audited(&dir, "yolo_approved").is_empty(),
            "{args:?} {input}"
        );
        assert!(!config(&dir).contains("yolo"), "{}", config(&dir));
        assert!(!all.contains("approvals yolo"), "{args:?} {input}: {all}");
    }
}

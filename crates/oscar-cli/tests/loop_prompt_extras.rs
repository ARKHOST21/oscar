//! Loop and prompt extras through the real binary: the ephemeral system
//! prompt and prefilled messages (sent, never saved), coding instructions
//! for a code repository, a configured personality, `--yolo` as
//! `--approve auto`, verify-on-stop and the doctor's report. Scripted model
//! servers; nothing leaves the machine.

mod chat_support;

use chat_support::{fresh_dir, run, scripted};
use serde_json::{Value, json};

/// Says what the request carried: the system prompt's extras and the
/// messages before the user's.
fn reporter(body: &Value) -> Value {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let system = messages
        .first()
        .filter(|m| m["role"] == "system")
        .and_then(|m| m["content"].as_str())
        .unwrap_or("");
    let has = |text: &str| system.contains(text);
    let prefill: Vec<String> = messages
        .iter()
        .skip(1)
        .take_while(|m| m["content"] != "go")
        .filter_map(|m| m["content"].as_str().map(str::to_string))
        .collect();
    // The prefill said by its shape only, so the saved reply does not
    // repeat its words.
    let shape: Vec<String> = prefill
        .iter()
        .map(|p| p.replace("Example ", "ex-").to_lowercase())
        .collect();
    json!({"content": format!(
        "ephemeral={} coding={} personality={} prefill={}",
        has("Answer only in French."),
        has("# Working on code"),
        has("Personality for this conversation: teacher"),
        shape.join("|")
    )})
}

fn answer(stdout: &str) -> String {
    let v: Value = serde_json::from_str(stdout.trim()).unwrap_or_else(|_| panic!("{stdout}"));
    v["text"].as_str().unwrap_or_default().to_string()
}

fn session_of(stdout: &str) -> String {
    let v: Value = serde_json::from_str(stdout.trim()).unwrap();
    v["session"].as_str().unwrap().to_string()
}

#[test]
fn the_ephemeral_prompt_and_the_prefill_are_sent_and_never_saved() {
    let model = scripted(reporter);
    let dir = fresh_dir("ephemeral");
    let prefill = dir.join("prefill.jsonl");
    std::fs::write(
        &prefill,
        "{\"role\": \"user\", \"content\": \"Example Q\"}\n{\"role\": \"assistant\", \"content\": \"Example A\"}\n",
    )
    .unwrap();
    let prompt = dir.join("prompt.txt");
    std::fs::write(&prompt, "Answer only in French.\n").unwrap();
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", model.clone()),
            ("OSCAR_REVIEW", "0".into()),
        ],
        &[
            "run",
            "go",
            "--json",
            "--system-ephemeral",
            &format!("@{}", prompt.display()),
            "--prefill-file",
            &prefill.to_string_lossy(),
        ],
    );
    assert!(ok, "{stderr}");
    let text = answer(&stdout);
    assert!(text.contains("ephemeral=true"), "{text}");
    assert!(text.contains("prefill=ex-q|ex-a"), "{text}");
    // The session holds the conversation only.
    let session = session_of(&stdout);
    let store = oscar_state::Store::open(dir.join("home").join("oscar.db")).unwrap();
    let saved = store.messages(&session).unwrap();
    assert_eq!(saved.len(), 2, "{saved:?}");
    assert!(saved.iter().all(|m| !m.content.contains("Example")));
    assert!(saved.iter().all(|m| !m.content.contains("French")));

    // The configured prompt applies too; a bad prefill fails early.
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", model.clone()),
            ("OSCAR_REVIEW", "0".into()),
            (
                "OSCAR_EPHEMERAL_SYSTEM_PROMPT",
                "Answer only in French.".into(),
            ),
        ],
        &["run", "go", "--json"],
    );
    assert!(ok, "{stderr}");
    assert!(answer(&stdout).contains("ephemeral=true"));
    std::fs::write(&prefill, "[{\"role\": \"system\", \"content\": \"x\"}]").unwrap();
    let (ok, _, stderr) = run(
        &dir,
        &[("OPENAI_BASE_URL", model)],
        &["run", "go", "--prefill-file", &prefill.to_string_lossy()],
    );
    assert!(!ok);
    assert!(stderr.contains("--system-ephemeral"), "{stderr}");
}

#[test]
fn coding_instructions_follow_the_workspace_and_the_setting() {
    let model = scripted(reporter);
    let dir = fresh_dir("coding");
    std::fs::write(
        dir.join("ws").join("Cargo.toml"),
        "[package]\nname = \"x\"\n",
    )
    .unwrap();
    let base = [
        ("OPENAI_BASE_URL", model.clone()),
        ("OSCAR_REVIEW", "0".into()),
    ];
    let (ok, stdout, stderr) = run(&dir, &base, &["run", "go", "--json"]);
    assert!(ok, "{stderr}");
    assert!(answer(&stdout).contains("coding=true"), "{stdout}");
    let mut off = base.to_vec();
    off.push(("OSCAR_CODING_INSTRUCTIONS", "off".into()));
    let (ok, stdout, _) = run(&dir, &off, &["run", "go", "--json"]);
    assert!(ok);
    assert!(answer(&stdout).contains("coding=false"), "{stdout}");
    // Not a code folder: nothing, unless it is on.
    let plain = fresh_dir("coding-plain");
    let (ok, stdout, _) = run(&plain, &base, &["run", "go", "--json"]);
    assert!(ok);
    let inside_git = plain.ancestors().any(|d| d.join(".git").exists());
    if !inside_git {
        assert!(answer(&stdout).contains("coding=false"), "{stdout}");
    }
    let mut on = base.to_vec();
    on.push(("OSCAR_CODING_INSTRUCTIONS", "on".into()));
    let (ok, stdout, _) = run(&plain, &on, &["run", "go", "--json"]);
    assert!(ok);
    assert!(answer(&stdout).contains("coding=true"), "{stdout}");
}

#[test]
fn a_configured_personality_is_layered_after_soul() {
    let model = scripted(reporter);
    let dir = fresh_dir("personality");
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", model),
            ("OSCAR_REVIEW", "0".into()),
            ("OSCAR_PERSONALITY", "teacher".into()),
        ],
        &["run", "go", "--json"],
    );
    assert!(ok, "{stderr}");
    assert!(answer(&stdout).contains("personality=true"), "{stdout}");
}

#[test]
fn yolo_is_approve_yolo_and_says_so() {
    let dir = fresh_dir("yolo");
    let model = [("OPENAI_BASE_URL", "http://127.0.0.1:9".to_string())];
    let (_, stdout, stderr) = run(&dir, &model, &["--yolo", "doctor"]);
    let line = stdout
        .lines()
        .find(|l| l.starts_with("approve"))
        .unwrap_or_else(|| panic!("{stdout}\n{stderr}"));
    assert!(line.contains("yolo") && line.contains("--yolo"), "{line}");
    // Another mode with it is an error, `auto` too: it is not the same.
    for other in ["ask", "auto"] {
        let (ok, _, stderr) = run(&dir, &model, &["--yolo", "--approve", other, "doctor"]);
        assert!(!ok, "{other}");
        assert!(stderr.contains("--yolo is --approve yolo"), "{stderr}");
    }
    // `--approve yolo` with it is fine, and is the same alone.
    for args in [
        &["--yolo", "--approve", "yolo", "doctor"][..],
        &["--approve", "yolo", "doctor"],
    ] {
        let (_, stdout, _) = run(&dir, &model, args);
        assert!(
            stdout
                .lines()
                .any(|l| l.starts_with("approve") && l.contains("yolo")),
            "{args:?}: {stdout}"
        );
    }
    // The yolo of the sessions a person watches is auto where nobody
    // does: what runs dangerous commands there is a setting of its own.
    let unattended = |stdout: &str| {
        stdout
            .lines()
            .find(|l| l.starts_with("unattended"))
            .unwrap_or_else(|| panic!("{stdout}"))
            .to_string()
    };
    let (_, stdout, _) = run(&dir, &model, &["--yolo", "doctor"]);
    let line = unattended(&stdout);
    assert!(
        line.contains("auto (from approve = yolo") && line.contains("refused there"),
        "{line}"
    );
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "unattended_approve = \"yolo\"\n",
    )
    .unwrap();
    let (_, stdout, _) = run(&dir, &model, &["doctor"]);
    let line = unattended(&stdout);
    assert!(
        line.starts_with("unattended  yolo") && line.contains("yolo_approved"),
        "{line}"
    );
}

/// Writes `src/lib.rs`, says it is done; asked to verify, runs the tests
/// (a harmless command here), then answers. Says which step it was at.
fn editor(body: &Value) -> Value {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let nudged = messages.iter().any(|m| {
        m["role"] == "user"
            && m["content"]
                .as_str()
                .is_some_and(|c| c.contains("ran no test or build command"))
    });
    let tools = messages.iter().filter(|m| m["role"] == "tool").count();
    match (tools, nudged) {
        (0, _) => json!({"tool_calls": [{"index": 0, "id": "w1", "function": {
            "name": "write_file", "arguments": "{\"path\":\"src/lib.rs\",\"content\":\"pub fn a() {}\\n\"}"}}]}),
        (1, false) => json!({"content": "Changed src/lib.rs."}),
        (1, true) => json!({"tool_calls": [{"index": 0, "id": "t1", "function": {
            "name": "bash", "arguments": "{\"command\":\"true && make --version >/dev/null 2>&1; echo checked\"}"}}]}),
        _ => json!({"content": "Verified after the nudge."}),
    }
}

#[test]
fn verify_on_stop_asks_once_when_code_changed_without_a_check() {
    let model = scripted(editor);
    let dir = fresh_dir("verify");
    std::fs::create_dir_all(dir.join("ws").join("src")).unwrap();
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", model.clone()),
            ("OSCAR_REVIEW", "0".into()),
            ("OSCAR_VERIFY_ON_STOP", "on".into()),
        ],
        &["run", "fix it", "--json", "--approve", "auto"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(answer(&stdout), "Verified after the nudge.", "{stdout}");
    // Off (the default): the first answer stands.
    let (ok, stdout, stderr) = run(
        &dir,
        &[("OPENAI_BASE_URL", model), ("OSCAR_REVIEW", "0".into())],
        &["run", "fix it", "--json", "--approve", "auto"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(answer(&stdout), "Changed src/lib.rs.", "{stdout}");
}

#[test]
fn doctor_reports_the_extras_and_provider_settings() {
    let dir = fresh_dir("doctor-extras");
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::write(
        dir.join("home").join("config.toml"),
        "[provider_settings.openai-compatible]\nrequest_timeout = 300\nstreaming = false\n",
    )
    .unwrap();
    let (ok, stdout, stderr) = run(
        &dir,
        &[
            ("OPENAI_BASE_URL", "http://127.0.0.1:9".into()),
            ("OSCAR_VERIFY_ON_STOP", "on".into()),
            ("OSCAR_IDLE_COMPACT_AFTER_SECONDS", "1800".into()),
            ("OSCAR_HELPER_STALL_SECONDS", "120".into()),
        ],
        &["doctor"],
    );
    assert!(ok, "{stdout}\n{stderr}");
    let extras = stdout
        .lines()
        .find(|l| l.starts_with("extras"))
        .unwrap_or_else(|| panic!("{stdout}"));
    assert!(extras.contains("verify on stop on"), "{extras}");
    assert!(extras.contains("idle compaction after 1800s"), "{extras}");
    assert!(extras.contains("helper stall 120s"), "{extras}");
    assert!(
        stdout.contains("[provider_settings.openai-compatible]: 300s request timeout"),
        "{stdout}"
    );
}

/// Writes summaries when asked; says how large the fixed part of a request
/// is (the system prompt and the tools) when told to measure; otherwise
/// says whether the conversation it was sent holds a summary.
fn compactor(body: &Value) -> Value {
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    let system = messages
        .first()
        .and_then(|m| m["content"].as_str())
        .unwrap_or("");
    if system.starts_with("You condense") {
        return json!({"content": "SUMMARY OF THE EARLIER TALK"});
    }
    if chat_support::last_user(body) == "measure" {
        let tools = body.get("tools").map(|t| t.to_string().len()).unwrap_or(0);
        return json!({"content": format!("size={}", system.len() + tools)});
    }
    let summarized = messages.iter().any(|m| {
        m["content"]
            .as_str()
            .is_some_and(|c| c.contains("SUMMARY OF THE EARLIER TALK"))
    });
    json!({"content": format!("summarized={summarized}")})
}

#[test]
fn a_session_picked_up_after_the_idle_time_is_compacted_before_its_reply() {
    let model = scripted(compactor);
    let dir = fresh_dir("idle");
    let base = [
        ("OPENAI_BASE_URL", model.clone()),
        ("OSCAR_REVIEW", "0".to_string()),
    ];
    let (ok, stdout, stderr) = run(&dir, &base, &["run", "measure", "--json"]);
    assert!(ok, "{stderr}");
    let session = session_of(&stdout);
    let fixed: u64 = answer(&stdout).trim_start_matches("size=").parse().unwrap();
    // A window where the conversation below stays under the threshold (half
    // the window) but over what compaction would leave (a quarter of that).
    let history_tokens = 4 * 1_100;
    let window = (4 * (fixed / 4 + history_tokens)).max(70_000);
    let sized = |extra: &[(&'static str, String)]| {
        let mut env = base.to_vec();
        env.push(("OSCAR_CONTEXT_WINDOW", window.to_string()));
        env.push(("OSCAR_COMPRESSION_THRESHOLD", "0.5".to_string()));
        env.extend(extra.iter().cloned());
        env
    };
    let long = "a fairly long message about the walrus migration plan ".repeat(75);
    for _ in 0..4 {
        let (ok, stdout, stderr) = run(
            &dir,
            &sized(&[]),
            &["run", "--session", &session, &long, "--json"],
        );
        assert!(ok, "{stderr}");
        assert_eq!(answer(&stdout), "summarized=false", "no compaction yet");
    }
    // Picked up again without the setting: as it was.
    let (ok, stdout, _) = run(
        &dir,
        &sized(&[]),
        &["run", "--session", &session, "next", "--json"],
    );
    assert!(ok);
    assert_eq!(answer(&stdout), "summarized=false");
    // With it, after more than that idle time: compacted first.
    std::thread::sleep(std::time::Duration::from_millis(2_100));
    let (ok, stdout, stderr) = run(
        &dir,
        &sized(&[("OSCAR_IDLE_COMPACT_AFTER_SECONDS", "1".to_string())]),
        &["run", "--session", &session, "after a break", "--json"],
    );
    assert!(ok, "{stderr}");
    assert_eq!(answer(&stdout), "summarized=true", "{stderr}");
}

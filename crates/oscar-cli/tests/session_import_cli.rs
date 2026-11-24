//! `oscar sessions import claude-code|codex` and `-r @claude:<id>` through
//! the real binary, over fake transcript folders made here (never the real
//! ~/.claude or ~/.codex): messages come over redacted, tool calls as text,
//! injected context and reasoning stay behind, credential files are never
//! read, and a second import finds the first.

use serde_json::{Value, json};
use std::path::Path;
use std::process::Command;

const SECRET: &str = "sk-or-v1-abcdefghijklmnopqrstuvwxyz0123456789";
const CLAUDE_ID: &str = "11111111-2222-4333-8444-555555555555";
const CODEX_ID: &str = "0199a1b2-c3d4-4e5f-8a9b-0c1d2e3f4a5b";

fn root(tag: &str) -> oscar_testkit::TempDir {
    let root = oscar_testkit::TempDir::new(&format!("session-import-{tag}"));
    std::fs::create_dir_all(root.join("home")).unwrap();
    std::fs::create_dir_all(root.join("ws")).unwrap();
    root
}

fn jsonl(path: &Path, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: Vec<String> = lines.iter().map(Value::to_string).collect();
    std::fs::write(path, text.join("\n") + "\n").unwrap();
}

/// A fake `.claude` folder: one session, and a credentials file that must
/// never be read.
fn claude(root: &Path) -> std::path::PathBuf {
    let dir = root.join("fake-claude");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(".credentials.json"),
        "{\"claudeAiOauth\": {\"accessToken\": \"NEVER-READ-THIS\"}}",
    )
    .unwrap();
    let base = |kind: &str, message: Value| {
        json!({"type": kind, "sessionId": CLAUDE_ID, "cwd": "/no/such/project",
               "isSidechain": false, "message": message})
    };
    jsonl(
        &dir.join(format!("projects/-no-such-project/{CLAUDE_ID}.jsonl")),
        &[
            json!({"type": "summary", "summary": "Fix the login bug"}),
            base(
                "user",
                json!({"role": "user", "content": "<system-reminder>injected</system-reminder>"}),
            ),
            base(
                "user",
                json!({"role": "user", "content": format!("my key is {SECRET}, fix login")}),
            ),
            base(
                "assistant",
                json!({"role": "assistant", "content": [
                    {"type": "thinking", "thinking": "PRIVATE-THOUGHTS"},
                    {"type": "text", "text": "Let me look."},
                    {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "grep -r login src"}}
                ]}),
            ),
            base(
                "user",
                json!({"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": "src/auth.rs: fn login()"}
                ]}),
            ),
            base(
                "assistant",
                json!({"role": "assistant", "content": [{"type": "text", "text": "Found it in auth.rs."}]}),
            ),
            json!({"type": "user", "isSidechain": true, "sessionId": CLAUDE_ID,
                   "message": {"role": "user", "content": "SIDECHAIN-TEXT"}}),
        ],
    );
    dir
}

/// A fake `.codex` folder with one rollout, and an auth file that must
/// never be read.
fn codex(root: &Path) -> std::path::PathBuf {
    let dir = root.join("fake-codex");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("auth.json"),
        "{\"OPENAI_API_KEY\": \"NEVER-READ-THIS\"}",
    )
    .unwrap();
    let item = |payload: Value| json!({"timestamp": "2026-08-15T10:00:00Z", "type": "response_item", "payload": payload});
    jsonl(
        &dir.join(format!(
            "sessions/2026/08/15/rollout-2026-08-15T10-00-00-{CODEX_ID}.jsonl"
        )),
        &[
            json!({"type": "session_meta", "payload": {"id": CODEX_ID, "cwd": "/no/such/repo"}}),
            item(json!({"type": "message", "role": "developer",
                        "content": [{"type": "input_text", "text": "SYSTEM-PROMPT"}]})),
            item(json!({"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "<environment_context>cwd</environment_context>"}]})),
            item(json!({"type": "message", "role": "user",
                        "content": [{"type": "input_text", "text": "run the tests"}]})),
            item(
                json!({"type": "reasoning", "summary": [{"type": "summary_text", "text": "PRIVATE-REASONING"}]}),
            ),
            item(
                json!({"type": "function_call", "name": "shell", "call_id": "c1",
                        "arguments": json!({"command": ["bash", "-lc", "cargo test"]}).to_string()}),
            ),
            item(json!({"type": "function_call_output", "call_id": "c1",
                        "output": json!({"output": "test result: ok. 3 passed", "metadata": {}}).to_string()})),
            item(json!({"type": "message", "role": "assistant",
                        "content": [{"type": "output_text", "text": "All 3 tests pass."}]})),
        ],
    );
    dir
}

fn oscar(root: &Path, args: &[&str]) -> std::process::Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", root)
        .env("OSCAR_HOME", root.join("home"))
        .env("OPENAI_API_KEY", "sk-test")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9")
        .env("OSCAR_MODEL", "fake")
        .args(["--workspace", root.join("ws").to_str().unwrap()])
        .args(args)
        .output()
        .unwrap()
}

fn text(out: &std::process::Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The stored transcript of `session`, as `oscar sessions export -f json`
/// writes it.
fn exported(root: &Path, session: &str) -> String {
    let out = oscar(root, &["sessions", "export", session, "-f", "json"]);
    assert!(out.status.success(), "{}", text(&out));
    String::from_utf8_lossy(&out.stdout).to_string()
}

#[test]
fn claude_code_sessions_are_listed_and_imported_redacted() {
    let root = root("claude");
    let from = claude(&root);
    let from = from.to_str().unwrap();
    // Without --session: a list, nothing imported.
    let out = oscar(
        &root,
        &["sessions", "import", "claude-code", "--from", from],
    );
    let listed = text(&out);
    assert!(out.status.success(), "{listed}");
    assert!(listed.contains(CLAUDE_ID), "{listed}");
    assert!(listed.contains("Fix the login bug"), "{listed}");
    assert!(listed.contains("--session"), "{listed}");

    let out = oscar(
        &root,
        &[
            "sessions",
            "import",
            "claude",
            "--from",
            from,
            "--session",
            "1111",
        ],
    );
    let said = text(&out);
    assert!(out.status.success(), "{said}");
    let session = format!("imp-claude-{CLAUDE_ID}");
    assert!(said.contains(&session), "{said}");

    let stored = exported(&root, &session);
    assert!(stored.contains("fix login"), "{stored}");
    assert!(
        stored.contains("[tool Bash: grep -r login src]"),
        "{stored}"
    );
    assert!(
        stored.contains("[result: src/auth.rs: fn login()]"),
        "{stored}"
    );
    assert!(stored.contains("Found it in auth.rs."), "{stored}");
    for gone in [
        "abcdefghijklmnopqrstuvwxyz0123456789",
        "PRIVATE-THOUGHTS",
        "SIDECHAIN-TEXT",
        "injected",
        "NEVER-READ-THIS",
    ] {
        assert!(!stored.contains(gone), "{gone}: {stored}");
    }
    let shown = text(&oscar(&root, &["sessions", "show", &session]));
    assert!(
        shown.contains("Imported from Claude Code: Fix the login bug"),
        "{shown}"
    );

    // Again: found, not duplicated; --force imports it afresh.
    let again = text(&oscar(
        &root,
        &[
            "sessions",
            "import",
            "claude",
            "--from",
            from,
            "--session",
            CLAUDE_ID,
        ],
    ));
    assert!(again.contains("imported before"), "{again}");
    let forced = oscar(
        &root,
        &[
            "sessions",
            "import",
            "claude",
            "--from",
            from,
            "--session",
            CLAUDE_ID,
            "--force",
        ],
    );
    assert!(forced.status.success(), "{}", text(&forced));
    let list = text(&oscar(&root, &["sessions", "list", "--json"]));
    assert_eq!(list.matches(&session).count(), 1, "{list}");

    // An unknown id, an unknown agent.
    let out = oscar(
        &root,
        &[
            "sessions",
            "import",
            "claude",
            "--from",
            from,
            "--session",
            "9999",
        ],
    );
    assert!(!out.status.success());
    let out = oscar(&root, &["sessions", "import", "cursor", "--from", from]);
    assert!(!out.status.success());
    assert!(text(&out).contains("claude-code or codex"));
}

#[test]
fn codex_rollouts_are_imported_and_resumed_with_a_shortcut() {
    let root = root("codex");
    let from = codex(&root);
    let out = oscar(
        &root,
        &[
            "sessions",
            "import",
            "codex",
            "--from",
            from.to_str().unwrap(),
            "--all",
            "--dry-run",
        ],
    );
    let said = text(&out);
    assert!(said.contains("would import"), "{said}");
    let session = format!("imp-codex-{CODEX_ID}");
    let list = text(&oscar(&root, &["sessions", "list", "--json"]));
    assert!(!list.contains(&session), "{list}");

    // `-r @codex:<id>` imports from $CODEX_HOME and resumes; the turn
    // itself fails here (no model), the import stays.
    let out = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &root)
        .env("OSCAR_HOME", root.join("home"))
        .env("CODEX_HOME", &from)
        .env("OPENAI_API_KEY", "sk-test")
        .env("OPENAI_BASE_URL", "http://127.0.0.1:9")
        .env("OSCAR_MODEL", "fake")
        .env("OSCAR_PROVIDER_RETRIES", "0")
        .env("OSCAR_AUTO_RECOVERY_CYCLES", "0")
        .args(["--workspace", root.join("ws").to_str().unwrap()])
        .args(["-r", &format!("@codex:{}", &CODEX_ID[..8]), "run", "go on"])
        .output()
        .unwrap();
    let said = text(&out);
    assert!(said.contains(&session), "{said}");
    let stored = exported(&root, &session);
    assert!(stored.contains("run the tests"), "{stored}");
    assert!(
        stored.contains("[tool shell: bash -lc cargo test]"),
        "{stored}"
    );
    assert!(
        stored.contains("[result: test result: ok. 3 passed]"),
        "{stored}"
    );
    assert!(stored.contains("All 3 tests pass."), "{stored}");
    for gone in [
        "SYSTEM-PROMPT",
        "PRIVATE-REASONING",
        "environment_context",
        "NEVER-READ-THIS",
    ] {
        assert!(!stored.contains(gone), "{gone}: {stored}");
    }
    let list = text(&oscar(&root, &["sessions", "list", "--json"]));
    assert!(list.contains(&session), "{list}");
}

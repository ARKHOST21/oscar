//! The skill lifecycle through the real binary: pin and lock, the change
//! ledger with per-change rollback, adopt, the curator's thresholds,
//! protections, status and purge, bundles, journey commands, the create
//! folder, `.agents/skills` with the project override, and the skill index
//! honouring `platforms` and conditions.

use serde_json::{Value, json};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<Value>>>;

/// An OpenAI-compatible server answering with `script(body)`'s deltas, one
/// thread per connection; every request body is kept.
fn serve<F>(script: F) -> (String, Seen)
where
    F: Fn(&Value) -> Vec<Value> + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let kept = seen.clone();
    let script = Arc::new(script);
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (kept, script) = (kept.clone(), script.clone());
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 65536];
                loop {
                    let n = stream.read(&mut tmp).unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                    if let Some(pos) = find(&buf, b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&buf[..pos]).to_lowercase();
                        let len: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse().ok())
                            .unwrap_or(0);
                        if buf.len() >= pos + 4 + len {
                            break;
                        }
                    }
                }
                let pos = find(&buf, b"\r\n\r\n").unwrap_or(0);
                let body: Value =
                    serde_json::from_slice(&buf[(pos + 4).min(buf.len())..]).unwrap_or(Value::Null);
                kept.lock().unwrap().push(body.clone());
                let mut out =
                    String::from("HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n");
                for delta in script(&body) {
                    out.push_str(&format!(
                        "data: {}\n\n",
                        json!({"choices":[{"delta": delta}]})
                    ));
                }
                out.push_str("data: [DONE]\n\n");
                let _ = stream.write_all(out.as_bytes());
                let _ = stream.flush();
            });
        }
    });
    (addr, seen)
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

fn system(body: &Value) -> String {
    body["messages"][0]["content"]
        .as_str()
        .unwrap_or("")
        .to_string()
}

fn root(name: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("lifecycle-{name}"));
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home/skills")).unwrap();
    dir
}

fn oscar(dir: &Path, url: &str, env: &[(&str, &str)], args: &[&str]) -> (bool, String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_oscar"));
    cmd.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir)
        .env("OSCAR_HOME", dir.join("home"))
        .env("OPENAI_API_KEY", "sk-test-key-not-real")
        .env("OPENAI_BASE_URL", url)
        .env("OSCAR_MODEL", "main-model")
        .env("OSCAR_REVIEW", "0")
        .env("OSCAR_WEB_KEYLESS", "off")
        .args(["--workspace", dir.join("ws").to_str().unwrap()]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).to_string(),
        String::from_utf8_lossy(&out.stderr).to_string(),
    )
}

/// A skill in `root`: agent-managed when `agent`.
fn skill(root: &Path, name: &str, extra_front: &str, agent: bool) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let marker = if agent {
        "metadata:\n  oscar:\n    created_by: agent\n"
    } else {
        ""
    };
    std::fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: Does a thing for tests.\nauthor: Oscar\n{extra_front}{marker}---\n# {name}\n\n## When to Use\n\n- in tests\n"
        ),
    )
    .unwrap();
}

/// Usage records: each skill last used `days` ago.
fn used(home: &Path, skills: &[(&str, i64)]) {
    let mut map = serde_json::Map::new();
    for (name, days) in skills {
        let at = chrono::Utc::now() - chrono::Duration::days(*days);
        map.insert(
            name.to_string(),
            json!({"uses": 3, "last_used": at.to_rfc3339(), "agent_managed": true, "stale": false}),
        );
    }
    std::fs::write(
        home.join("skills/.usage.json"),
        serde_json::to_string(&Value::Object(map)).unwrap(),
    )
    .unwrap();
}

#[test]
fn the_curator_respects_pins_locks_and_jobs_and_every_change_rolls_back() {
    let dir = root("curator");
    let (url, _) = serve(|_| vec![json!({"content": "ok"})]);
    let skills = dir.join("home/skills");
    for name in [
        "old-a",
        "old-locked",
        "old-pinned",
        "old-job",
        "old-loaded",
        "fresh",
    ] {
        skill(&skills, name, "", true);
    }
    used(
        &dir.join("home"),
        &[
            ("old-a", 40),
            ("old-locked", 40),
            ("old-pinned", 40),
            ("old-job", 40),
            ("old-loaded", 40),
            ("fresh", 1),
        ],
    );
    std::fs::write(
        dir.join("home/config.toml"),
        "curator_archive_after_days = \"35\"\ncurator_stale_after_days = \"20\"\n",
    )
    .unwrap();
    let run = |args: &[&str]| oscar(&dir, &url, &[], args);
    assert!(run(&["skills", "lock", "old-locked"]).0);
    assert!(run(&["skills", "pin", "old-pinned"]).0);
    let (ok, _, err) = run(&[
        "cron",
        "add",
        "every day at 9am",
        "/old-job summarize the day",
        "--paused",
    ]);
    assert!(ok, "{err}");
    // A job's `skills` list protects too, without the prompt naming them.
    let (ok, _, err) = run(&[
        "cron",
        "add",
        "every day at 10am",
        "check the inbox",
        "--skills",
        "old-loaded",
        "--paused",
    ]);
    assert!(ok, "{err}");

    let (ok, out, err) = run(&["curator", "run", "--now"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains("archived old-a"), "{out}");
    assert!(out.contains("locked: old-locked"), "{out}");
    assert!(out.contains("used by scheduled jobs: old-job"), "{out}");
    assert!(out.contains("old-loaded"), "{out}");
    assert!(out.contains("pinned: old-pinned"), "{out}");
    assert!(!skills.join("old-a").exists());
    for kept in ["old-locked", "old-pinned", "old-job", "old-loaded", "fresh"] {
        assert!(skills.join(kept).join("SKILL.md").is_file(), "{kept}");
    }

    let (ok, status, _) = run(&["curator", "status"]);
    assert!(ok);
    assert!(status.contains("archived after 35"), "{status}");
    assert!(status.contains("Locked: old-locked"), "{status}");
    assert!(
        status.contains("Used by scheduled jobs: old-job"),
        "{status}"
    );

    let (ok, history, _) = run(&["skills", "history", "old-a"]);
    assert!(ok);
    assert!(
        history.contains("archive") && history.contains("curator"),
        "{history}"
    );
    let (ok, out, err) = run(&["skills", "rollback", "old-a"]);
    assert!(ok, "{out}{err}");
    assert!(skills.join("old-a/SKILL.md").is_file(), "{out}");
    let (_, history, _) = run(&["skills", "history", "old-a"]);
    assert!(history.contains("rolled back"), "{history}");

    // A skill archived long ago is purged (backed up) and rolls back into
    // the archive.
    let ancient = skills.join(".archive/ancient");
    skill(&skills.join(".archive"), "ancient", "", true);
    let touched = Command::new("touch")
        .args(["-d", "100 days ago"])
        .arg(&ancient)
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if touched {
        let (_, out, _) = run(&["curator", "purge", "--days", "30", "--dry-run"]);
        assert!(out.contains("would purge ancient"), "{out}");
        assert!(ancient.exists());
        let (ok, out, err) = run(&["curator", "purge", "--days", "30"]);
        assert!(ok, "{out}{err}");
        assert!(!ancient.exists(), "{out}");
        let (ok, out, err) = run(&["skills", "rollback", "ancient"]);
        assert!(ok, "{out}{err}");
        assert!(ancient.join("SKILL.md").is_file());
    }

    // Adopt: the marker goes, so the curator leaves it alone.
    let (ok, out, _) = run(&["skills", "adopt", "old-a"]);
    assert!(ok, "{out}");
    let text = std::fs::read_to_string(skills.join("old-a/SKILL.md")).unwrap();
    assert!(!text.contains("created_by: agent"), "{text}");
    let (_, out, _) = run(&["curator", "run", "--now"]);
    assert!(!out.contains("archived old-a"), "{out}");
    let (ok, out, _) = run(&["skills", "rollback", "old-a"]);
    assert!(ok, "{out}");
    let text = std::fs::read_to_string(skills.join("old-a/SKILL.md")).unwrap();
    assert!(text.contains("created_by: agent"), "adopt undone: {text}");

    // A bundled name is not the user's to pin.
    assert!(!run(&["skills", "pin", "oscar-agent"]).0);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_skill_index_follows_platforms_conditions_bundles_and_the_create_folder() {
    let dir = root("index");
    let made = Arc::new(Mutex::new(false));
    let flag = made.clone();
    let (url, seen) = serve(move |body| {
        let tools_done = body["messages"]
            .as_array()
            .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
        if first_user_has(body, "make a skill") && !tools_done {
            *flag.lock().unwrap() = true;
            let content = "---\nname: brand-new\ndescription: Made by the model in a test.\nauthor: Oscar\n---\n# x\n\n## When to Use\n\n- now\n";
            return vec![json!({"tool_calls":[{"index":0,"id":"c1","function":{
                "name": "skill_manage",
                "arguments": json!({"action":"create","name":"brand-new","content":content}).to_string()}}]})];
        }
        vec![json!({"content": "done"})]
    });
    let skills = dir.join("home/skills");
    skill(&skills, "everywhere", "", false);
    skill(&skills, "mac-only", "platforms: [macos]\n", false);
    skill(&skills, "telegram-only", "platforms: [telegram]\n", false);
    skill(
        &skills,
        "needs-ghost",
        "requires_tools: [ghost_tool]\n",
        false,
    );
    skill(
        &skills,
        "curl-search",
        "metadata:\n  oscar:\n    fallback_for_toolsets:\n      - web\n",
        false,
    );
    std::fs::write(
        dir.join("home/config.toml"),
        "skills_create_dir = \"made\"\n\n[bundles.ship]\nskills = [\"everywhere\", \"gone\"]\ndescription = \"Ship it.\"\n",
    )
    .unwrap();
    let (ok, out, err) = oscar(&dir, &url, &[], &["run", "make a skill"]);
    assert!(ok, "{out}{err}");
    assert!(*made.lock().unwrap());
    let prompt = system(&seen.lock().unwrap()[0]);
    assert!(prompt.contains("- everywhere:"), "{prompt}");
    for hidden in ["mac-only", "telegram-only", "needs-ghost", "curl-search"] {
        assert!(
            !prompt.contains(&format!("- {hidden}:")),
            "{hidden} in {prompt}"
        );
    }
    // New skills go to the create folder, and are read from there.
    assert!(
        dir.join("home/made/brand-new/SKILL.md").is_file(),
        "{out}{err}"
    );
    let (_, list, _) = oscar(&dir, &url, &[], &["skills", "list"]);
    assert!(list.contains("brand-new"), "{list}");
    let (_, history, _) = oscar(&dir, &url, &[], &["skills", "history", "brand-new"]);
    assert!(
        history.contains("create") && history.contains("agent"),
        "{history}"
    );

    let (ok, out, _) = oscar(&dir, &url, &[], &["skills", "bundle", "list"]);
    assert!(ok);
    assert!(out.contains("- ship: everywhere, gone — Ship it."), "{out}");
    let (ok, out, _) = oscar(&dir, &url, &[], &["skills", "bundle", "show", "ship"]);
    assert!(ok);
    assert!(out.contains("gone (not there; left out)"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

fn first_user_has(body: &Value, needle: &str) -> bool {
    body["messages"]
        .as_array()
        .and_then(|m| m.iter().find(|m| m["role"] == "user"))
        .and_then(|m| m["content"].as_str())
        .is_some_and(|c| c.contains(needle))
}

#[test]
fn agents_skills_are_a_project_folder_and_the_override_lets_them_win() {
    let dir = root("project");
    let (url, _) = serve(|_| vec![json!({"content": "ok"})]);
    let project = dir.join("ws/.agents/skills");
    skill(&project, "deploy", "", false);
    skill(&project, "lint-all", "", false);
    skill(&dir.join("home/skills"), "deploy", "", false);
    let (ok, out, err) = oscar(&dir, &url, &[], &["skills", "trust"]);
    assert!(ok, "{out}{err}");
    assert!(out.contains(".agents/skills"), "{out}");
    let (_, list, _) = oscar(&dir, &url, &[], &["skills", "list"]);
    assert!(list.contains("lint-all"), "{list}");
    assert!(list.contains("(not used: project skill deploy"), "{list}");
    std::fs::write(
        dir.join("home/config.toml"),
        "project_skills_override = \"on\"\n",
    )
    .unwrap();
    let (_, list, _) = oscar(&dir, &url, &[], &["skills", "list"]);
    assert!(
        list.lines()
            .any(|l| l.starts_with("deploy") && l.contains("[project")),
        "{list}"
    );
    assert!(list.contains("(not used: user skill deploy"), "{list}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn journey_lists_shows_deletes_and_edits_skills_and_memory() {
    let dir = root("journey");
    let (url, _) = serve(|_| vec![json!({"content": "ok"})]);
    skill(&dir.join("home/skills"), "notes-skill", "", true);
    let run = |args: &[&str], env: &[(&str, &str)]| oscar(&dir, &url, env, args);
    assert!(run(&["memory", "add", "Prefers short answers.", "--user"], &[]).0);
    let (ok, out, _) = run(&["journey", "list"], &[]);
    assert!(ok);
    assert!(out.contains("notes-skill"), "{out}");
    assert!(
        out.contains("user:0") && out.contains("Prefers short answers."),
        "{out}"
    );
    let (ok, out, _) = run(&["journey", "show", "notes-skill"], &[]);
    assert!(ok);
    assert!(out.contains("## When to Use"), "{out}");
    // An "editor" that rewrites the file it is given.
    let editor = dir.join("edit.sh");
    oscar_testkit::write_executable(
        &editor,
        "#!/bin/sh\nprintf 'Prefers very short answers.' > \"$1\"\n",
    );
    let editor = editor.display().to_string();
    let (ok, out, err) = run(&["journey", "edit", "user:0"], &[("EDITOR", &editor)]);
    assert!(ok, "{out}{err}");
    let user = std::fs::read_to_string(dir.join("home/USER.md")).unwrap();
    assert!(user.contains("Prefers very short answers."), "{user}");
    let (ok, out, err) = run(&["journey", "delete", "notes-skill", "--yes"], &[]);
    assert!(ok, "{out}{err}");
    assert!(dir.join("home/skills/.archive/notes-skill").is_dir());
    let (ok, _, _) = run(&["journey", "delete", "user:0", "--yes"], &[]);
    assert!(ok);
    let user = std::fs::read_to_string(dir.join("home/USER.md")).unwrap_or_default();
    assert!(!user.contains("short answers"), "{user}");
    let _ = std::fs::remove_dir_all(&dir);
}

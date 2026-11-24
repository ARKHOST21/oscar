//! Sessions end to end with the real binary and a scripted model: titles
//! written after the first reply, `/rewind`, `/branch`, `/save`,
//! `/resume`, `oscar chat -c`, `oscar sessions …` housekeeping and export,
//! and `oscar insights`.

mod chat_support;

use chat_support::{fresh_dir, last_user, run, scripted};
use serde_json::{Value, json};
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

/// Titles the session "Walrus trip plan"; everything else is echoed.
fn titling_model() -> String {
    scripted(|body| {
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        if system.contains("You name chat sessions") {
            json!({"content": "{\"title\": \"Walrus trip plan\"}"})
        } else {
            json!({"content": format!("echo: {}", last_user(body))})
        }
    })
}

/// A model that remembers whether it was ever asked for a title.
fn counting_model() -> String {
    scripted(|body| {
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        if system.contains("You name chat sessions") {
            // Never expected when titles are off.
            json!({"content": "{\"title\": \"Should not be used\"}"})
        } else {
            json!({"content": format!("echo: {}", last_user(body))})
        }
    })
}

/// `oscar --line chat <args>` fed `lines`: (stdout, stderr).
fn line_chat(
    dir: &Path,
    model: &str,
    env: &[(&str, &str)],
    args: &[&str],
    lines: &[&str],
) -> (String, String) {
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
        .env("OSCAR_REVIEW", "0");
    for (k, v) in env {
        command.env(k, v);
    }
    let mut child = command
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

fn oscar(dir: &Path, model: &str, args: &[&str]) -> (bool, String, String) {
    run(dir, &[("OPENAI_BASE_URL", model.to_string())], args)
}

fn sessions_json(dir: &Path, model: &str, extra: &[&str]) -> Vec<Value> {
    let mut args = vec!["sessions", "list", "--json"];
    args.extend_from_slice(extra);
    let (ok, out, err) = oscar(dir, model, &args);
    assert!(ok, "{err}");
    serde_json::from_str(&out).unwrap()
}

#[test]
fn the_line_chat_titles_rewinds_branches_saves_and_resumes() {
    let dir = fresh_dir("sessions-line");
    let model = titling_model();
    let (out, err) = line_chat(
        &dir,
        &model,
        &[],
        &[],
        &[
            "plan a trip with my walrus",
            "second question",
            "/rewind",
            "/branch By train",
            "third, in the branch",
            "/save",
            "/save json",
        ],
    );
    assert!(out.contains("echo: plan a trip with my walrus"), "{out}");
    assert!(err.contains("Rewound 1 exchange: second question"), "{err}");
    assert!(err.contains("branched s-"), "{err}");
    assert!(err.contains("(2 messages copied)"), "{err}");
    assert!(out.contains("echo: third, in the branch"), "{out}");
    assert!(out.contains("Saved this session to"), "{out}");

    // Two sessions: the original, titled in the background after its first
    // reply, and the branch, titled by hand.
    let list = sessions_json(&dir, &model, &[]);
    assert_eq!(list.len(), 2, "{list:?}");
    let branch = &list[0];
    let original = &list[1];
    assert_eq!(branch["title"], "By train");
    assert_eq!(original["title"], "Walrus trip plan");
    assert_eq!(branch["parent"], original["id"]);
    assert_eq!(original["messages"], 2, "the rewound exchange is gone");
    assert_eq!(branch["messages"], 4);

    // `/save` wrote Markdown and JSON into the workspace.
    let saved: Vec<std::path::PathBuf> = std::fs::read_dir(dir.join("ws"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    let md = saved
        .iter()
        .find(|p| p.extension().is_some_and(|e| e == "md"))
        .expect("a Markdown file");
    let text = std::fs::read_to_string(md).unwrap();
    assert!(text.starts_with("# By train"), "{text}");
    assert!(text.contains("third, in the branch"));
    assert!(
        !text.contains("second question"),
        "rewound before the branch"
    );
    let json_file = saved
        .iter()
        .find(|p| p.extension().is_some_and(|e| e == "json"))
        .expect("a JSON file");
    let value: Value = serde_json::from_str(&std::fs::read_to_string(json_file).unwrap()).unwrap();
    assert_eq!(value["messages"].as_array().unwrap().len(), 4);
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(md).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    // `-c` continues the most recent session of this workspace.
    let (out, err) = line_chat(&dir, &model, &[], &["-c"], &["/title"]);
    assert!(
        err.contains(&format!("session {}", branch["id"].as_str().unwrap())),
        "{err}"
    );
    assert!(out.contains("Title: By train"), "{out}");

    // `/sessions` numbers them; `/resume <n>` and `/resume <title>` pick.
    let (out, err) = line_chat(
        &dir,
        &model,
        &[],
        &[],
        &[
            "/sessions",
            "/resume 2",
            "/title",
            "/resume by train",
            "/title",
        ],
    );
    assert!(out.contains("1. By train"), "{out}");
    assert!(out.contains("2. Walrus trip plan"), "{out}");
    assert!(err.contains("resumed s-"), "{err}");
    let first = out.find("Title: Walrus trip plan").expect(&out);
    let second = out.find("Title: By train").expect(&out);
    assert!(first < second, "{out}");
}

#[test]
fn titles_can_be_turned_off_and_set_by_hand() {
    let dir = fresh_dir("sessions-off");
    let model = counting_model();
    let (out, _) = line_chat(
        &dir,
        &model,
        &[("OSCAR_SESSION_TITLES", "off")],
        &[],
        &["hello there", "/title", "/title  My own  title ", "/title"],
    );
    assert!(out.contains("no title yet"), "{out}");
    assert!(out.contains("Title set: My own title"), "{out}");
    assert!(out.contains("Title: My own title"), "{out}");
    let list = sessions_json(&dir, &model, &[]);
    assert_eq!(list[0]["title"], "My own title");
    // On again: a session that already has a title keeps it.
    let id = list[0]["id"].as_str().unwrap().to_string();
    line_chat(&dir, &model, &[], &["--session", &id], &["more"]);
    assert_eq!(sessions_json(&dir, &model, &[])[0]["title"], "My own title");
}

#[test]
fn oscar_sessions_lists_shows_exports_and_keeps_house() {
    let dir = fresh_dir("sessions-cli");
    let model = titling_model();
    line_chat(&dir, &model, &[], &[], &["first walrus question"]);
    line_chat(
        &dir,
        &model,
        &[],
        &[],
        &["<b>bold</b> and key sk-abcdefghijklmnopqrstuvwxyz0123"],
    );
    let list = sessions_json(&dir, &model, &[]);
    assert_eq!(list.len(), 2);
    let (newer, older) = (
        list[0]["id"].as_str().unwrap().to_string(),
        list[1]["id"].as_str().unwrap().to_string(),
    );

    // Plain `oscar sessions` lists, with titles.
    let (ok, out, err) = oscar(&dir, &model, &["sessions"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(&newer) && out.contains("Walrus trip plan"),
        "{out}"
    );

    // Rename, then find by the new name.
    let (ok, out, _) = oscar(
        &dir,
        &model,
        &["sessions", "rename", &newer, "Secret", "stuff"],
    );
    assert!(ok && out.contains("Secret stuff"), "{out}");
    let (ok, out, err) = oscar(&dir, &model, &["sessions", "show", "secret stuff"]);
    assert!(ok, "{err}");
    assert!(
        out.contains(&newer) && out.contains("last messages:"),
        "{out}"
    );
    assert!(!out.contains("abcdefghijklmnopqrstuvwxyz0123"), "{out}");
    let (ok, _, err) = oscar(&dir, &model, &["sessions", "show", "nothing like it"]);
    assert!(!ok && err.contains("no session matches"), "{err}");

    // Export: HTML to a file (escaped, private, no secret), JSON to stdout.
    let html = dir.join("out.html");
    let (ok, _, err) = oscar(
        &dir,
        &model,
        &[
            "sessions",
            "export",
            "Secret stuff",
            "--format",
            "html",
            "--out",
            html.to_str().unwrap(),
        ],
    );
    assert!(ok, "{err}");
    let page = std::fs::read_to_string(&html).unwrap();
    assert!(page.contains("&lt;b&gt;bold&lt;/b&gt;"), "{page}");
    assert!(!page.contains("abcdefghijklmnopqrstuvwxyz0123"));
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&html).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let (ok, out, _) = oscar(&dir, &model, &["sessions", "export", &older, "-f", "json"]);
    assert!(ok);
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["session"]["title"], "Walrus trip plan");

    // Archive hides it; --archived shows it; unarchive brings it back.
    assert!(oscar(&dir, &model, &["sessions", "archive", &older]).0);
    assert_eq!(sessions_json(&dir, &model, &[]).len(), 1);
    assert_eq!(sessions_json(&dir, &model, &["--archived"]).len(), 1);
    assert!(oscar(&dir, &model, &["sessions", "unarchive", &older]).0);
    assert_eq!(sessions_json(&dir, &model, &[]).len(), 2);
    // Search reaches the messages.
    assert_eq!(
        sessions_json(&dir, &model, &["--search", "walrus"]).len(),
        1
    );

    // Pinned: never deleted; without a terminal, delete needs --yes.
    assert!(oscar(&dir, &model, &["sessions", "pin", &older]).0);
    let (ok, _, err) = oscar(&dir, &model, &["sessions", "delete", &older, "--yes"]);
    assert!(!ok && err.contains("pinned"), "{err}");
    assert!(oscar(&dir, &model, &["sessions", "unpin", &older]).0);
    let (ok, _, err) = oscar(&dir, &model, &["sessions", "delete", &older]);
    assert!(!ok && err.contains("--yes"), "{err}");
    let (ok, out, _) = oscar(&dir, &model, &["sessions", "delete", &older, "--yes"]);
    assert!(ok && out.contains("deleted"), "{out}");
    assert_eq!(sessions_json(&dir, &model, &[]).len(), 1);

    // Prune: back-date the rest; a session a kanban card links to is kept.
    line_chat(&dir, &model, &[], &[], &["one more"]);
    let ids: Vec<String> = sessions_json(&dir, &model, &[])
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(ids.len(), 2);
    let db = dir.join("home").join("oscar.db");
    {
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "UPDATE sessions SET updated_at = '2020-01-01T00:00:00+00:00'",
            [],
        )
        .unwrap();
    }
    {
        let store = oscar_state::Store::open(&db).unwrap();
        let card = store
            .create_kanban_card(&oscar_state::NewCard {
                title: "Keep this".into(),
                created_by: "user".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .link_kanban_card(card.id, "session", &ids[0], "user")
            .unwrap();
    }
    let (ok, out, err) = oscar(
        &dir,
        &model,
        &["sessions", "prune", "--older-than", "30", "--dry-run"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("would delete 1"), "{out}");
    assert!(out.contains("kept 1 that something refers to"), "{out}");
    let (ok, _, err) = oscar(&dir, &model, &["sessions", "prune", "--older-than", "30"]);
    assert!(!ok && err.contains("--yes"), "{err}");
    let (ok, out, _) = oscar(
        &dir,
        &model,
        &["sessions", "prune", "--older-than", "30", "--yes"],
    );
    assert!(ok && out.contains("deleted 1"), "{out}");
    let left = sessions_json(&dir, &model, &[]);
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["id"], ids[0].as_str());

    // Stats and optimize.
    let (ok, out, err) = oscar(&dir, &model, &["sessions", "stats"]);
    assert!(ok, "{err}");
    assert!(
        out.contains("sessions   1") && out.contains("database"),
        "{out}"
    );
    let (ok, out, err) = oscar(&dir, &model, &["sessions", "optimize"]);
    assert!(ok && out.contains("optimized"), "{err}");
}

#[test]
fn tidy_applies_the_configured_policy_and_insights_report() {
    let dir = fresh_dir("sessions-tidy");
    let model = titling_model();
    line_chat(&dir, &model, &[], &[], &["old talk"]);
    line_chat(&dir, &model, &[], &[], &["new talk"]);
    let ids: Vec<String> = sessions_json(&dir, &model, &[])
        .iter()
        .map(|s| s["id"].as_str().unwrap().to_string())
        .collect();
    let db = dir.join("home").join("oscar.db");
    rusqlite::Connection::open(&db)
        .unwrap()
        .execute(
            "UPDATE sessions SET updated_at = '2020-01-01T00:00:00+00:00' WHERE id = ?1",
            [&ids[1]],
        )
        .unwrap();

    let (ok, out, _) = oscar(&dir, &model, &["sessions", "tidy"]);
    assert!(ok && out.contains("nothing to do"), "{out}");
    // Settings are checked when set.
    let (ok, _, err) = oscar(
        &dir,
        &model,
        &["config", "set", "session_retention_days", "soon"],
    );
    assert!(!ok, "{err}");
    let (ok, _, err) = oscar(
        &dir,
        &model,
        &["config", "set", "session_archive_after_days", "7"],
    );
    assert!(ok, "{err}");
    let (ok, out, err) = oscar(&dir, &model, &["sessions", "tidy", "--dry-run"]);
    assert!(ok, "{err}");
    assert!(out.contains("would archive 1"), "{out}");
    let (ok, out, _) = oscar(&dir, &model, &["sessions", "tidy"]);
    assert!(ok && out.contains("archived 1"), "{out}");
    assert_eq!(sessions_json(&dir, &model, &[]).len(), 1);
    assert_eq!(sessions_json(&dir, &model, &["--all"]).len(), 2);

    let (ok, out, err) = oscar(&dir, &model, &["insights", "--days", "7", "--json"]);
    assert!(ok, "{err}");
    let report: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(report["days"], 7);
    assert_eq!(report["sessions"]["active"], 2);
    assert_eq!(report["messages"]["user"], 2);
    assert!(report["models"][0]["model"].is_string(), "{report}");
    let (ok, out, _) = oscar(&dir, &model, &["insights"]);
    assert!(ok && out.contains("Oscar over the last 30 day(s)"), "{out}");
    assert!(out.contains("approvals"), "{out}");
    let (out, _) = line_chat(&dir, &model, &[], &[], &["/insights 7"]);
    assert!(out.contains("Oscar over the last 7 day(s)"), "{out}");
}

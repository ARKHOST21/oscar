//! The inbox through the real binary: a job run filed there is listed
//! unread, shown in full (and read then), marked unread, read or removed;
//! `oscar inbox reply` continues the run's own conversation, the model
//! seeing what the run did. Jobs made on the command line deliver there.

mod chat_support;

use chat_support::{fresh_dir, last_user, run, scripted};
use oscar_core::Message;
use oscar_state::{NewJob, RunFinish, Store};
use serde_json::{Value, json};
use std::path::Path;

/// A job that delivers to the inbox and one filed run of it, with the
/// run's conversation stored; returns the run's number.
fn seed(dir: &Path) -> i64 {
    std::fs::create_dir_all(dir.join("home")).unwrap();
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let store = Store::open(dir.join("home/oscar.db")).unwrap();
    store
        .insert_job(&NewJob {
            id: "jdisk01".into(),
            name: "Disk report".into(),
            prompt: "Check the disk".into(),
            schedule: "every 1h".into(),
            origin: Some("cli".into()),
            deliver: Some("inbox".into()),
            next_run: Some(1_000),
            max_runs: None,
            catch_up: true,
            enabled: true,
            created_session: None,
        })
        .unwrap();
    let session = "cron-jdisk01-1000";
    let run = store
        .claim_job_run("jdisk01", 1_000, Some(4_600), 1_000, session)
        .unwrap()
        .unwrap();
    store
        .create_session_with_id(session, "fake", &dir.join("ws").display().to_string())
        .unwrap();
    store
        .append(session, &Message::user("[Scheduled job] Check the disk"))
        .unwrap();
    store
        .append(session, &Message::assistant("Disk at 81% on /var", vec![]))
        .unwrap();
    store
        .finish_job_run(
            run,
            "jdisk01",
            1_030,
            &RunFinish {
                status: "ok".into(),
                output: "Disk at 81% on /var".into(),
                delivery: "none".into(),
                inbox: true,
                ..Default::default()
            },
        )
        .unwrap();
    run
}

/// Says whether it saw the run's answer before the reply.
fn reply_model() -> String {
    scripted(|body: &Value| {
        let saw = body["messages"].as_array().into_iter().flatten().any(|m| {
            m["role"] == "assistant" && m["content"].as_str() == Some("Disk at 81% on /var")
        });
        let user = last_user(body);
        json!({"content": format!(
            "{} {}",
            if saw { "SAW-RUN-CONTEXT" } else { "NO-CONTEXT" },
            if user.contains("why so full") { "REPLY-ARRIVED" } else { "" }
        )})
    })
}

#[test]
fn the_inbox_lists_shows_marks_and_removes_results() {
    let dir = fresh_dir("inbox-cli");
    let id = seed(&dir);
    let n = id.to_string();

    let (ok, out, err) = run(&dir, &[], &["inbox"]);
    assert!(ok, "{err}");
    assert!(out.contains("Inbox: 1 unread"), "{out}");
    assert!(
        out.contains(&format!("● #{id}")) && out.contains("Disk report"),
        "{out}"
    );
    assert!(out.contains("Disk at 81% on /var"), "the preview: {out}");

    let (_, out, _) = run(&dir, &[], &["inbox", "--json"]);
    let value: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(value["unread"], 1);
    assert_eq!(value["items"][0]["title"], "Disk report");
    assert_eq!(value["items"][0]["session"], "cron-jdisk01-1000");

    let (ok, out, _) = run(&dir, &[], &["inbox", "show", &format!("#{n}")]);
    assert!(ok && out.contains("Disk report (job jdisk01)"), "{out}");
    assert!(
        out.contains(&format!("`oscar inbox reply {id}` continues it")),
        "{out}"
    );
    let (_, out, _) = run(&dir, &[], &["inbox", "list", "--unread"]);
    assert!(out.contains("No unread results"), "read by show: {out}");

    let (ok, out, _) = run(&dir, &[], &["inbox", "unread", &n]);
    assert!(ok && out.contains(&format!("unread again: #{id}")), "{out}");
    let (_, out, _) = run(&dir, &[], &["inbox", "read", "--all"]);
    assert!(out.contains("1 marked read"), "{out}");

    let (ok, _, err) = run(&dir, &[], &["inbox", "show", "999"]);
    assert!(!ok && err.contains("no result #999"), "{err}");
    let (ok, _, err) = run(&dir, &[], &["inbox", "read"]);
    assert!(!ok && err.contains("--all"), "{err}");

    let (ok, out, _) = run(&dir, &[], &["inbox", "remove", &n]);
    assert!(ok && out.contains("oscar cron runs"), "{out}");
    let (_, out, _) = run(&dir, &[], &["inbox"]);
    assert!(out.contains("The inbox is empty"), "{out}");
    let (_, out, _) = run(&dir, &[], &["cron", "runs", "jdisk01"]);
    assert!(
        out.contains("Disk at 81%"),
        "the job's history keeps it: {out}"
    );
}

#[test]
fn a_reply_continues_the_runs_own_conversation() {
    let dir = fresh_dir("inbox-reply");
    let id = seed(&dir);
    let env = [("OPENAI_BASE_URL", reply_model())];
    let (ok, out, err) = run(
        &dir,
        &env,
        &["--line", "inbox", "reply", &id.to_string(), "why so full?"],
    );
    assert!(ok, "{out}{err}");
    assert!(
        out.contains("SAW-RUN-CONTEXT") && out.contains("REPLY-ARRIVED"),
        "the model saw the run, then the reply: {out}\n{err}"
    );
    let (_, out, _) = run(&dir, &[], &["inbox", "list", "--unread"]);
    assert!(
        out.contains("No unread results"),
        "replying reads it: {out}"
    );
}

#[test]
fn jobs_made_on_the_command_line_deliver_to_the_inbox() {
    let dir = fresh_dir("inbox-add");
    let (ok, out, err) = run(&dir, &[], &["cron", "add", "every 2h", "Check the disk"]);
    assert!(ok, "{err}");
    assert!(out.contains("→ inbox"), "{out}");
    let (ok, out, err) = run(
        &dir,
        &[],
        &["cron", "add", "every 2h", "Quiet one", "--deliver", "none"],
    );
    assert!(ok, "{err}");
    assert!(out.contains("→ stored"), "{out}");
}

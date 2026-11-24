//! A `kill -9` mid-session does not lose committed messages.

use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};

#[test]
fn transcript_survives_sigkill() {
    let bin = env!("CARGO_BIN_EXE_oscar");
    let dir = oscar_testkit::TempDir::new("crash");
    let db = dir.join("crash.db");

    // Its own home: never the real one (startup reads config.toml, syncs the
    // bundled skills and writes logs there).
    let mut child = Command::new(bin)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &dir)
        .env("OSCAR_HOME", dir.join("home"))
        .current_dir(&dir)
        .arg("crash-test")
        .arg(&db)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn oscar");

    let stdout = child.stdout.take().unwrap();
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).unwrap();
    let session = line.trim().to_string();
    assert!(!session.is_empty(), "crash-test did not report a session");

    // SIGKILL: no destructors, no flush, no cleanup.
    child.kill().expect("kill -9");
    let _ = child.wait();

    let store = oscar_state::Store::open(&db).expect("reopen db");
    let msgs = store.messages(&session).expect("read messages");
    assert_eq!(msgs.len(), 5, "committed messages were lost: {msgs:?}");
    assert_eq!(msgs[0].content, "message-0");
    assert_eq!(msgs[4].content, "message-4");

    let _ = std::fs::remove_dir_all(&dir);
}

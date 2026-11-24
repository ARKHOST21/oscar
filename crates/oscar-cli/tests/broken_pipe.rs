//! `oscar … | head`: a reader that stops early ends Oscar quietly with the
//! shell's broken-pipe status, not a panic report (and a core dump).

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};

#[test]
fn a_closed_pipe_ends_output_quietly() {
    let dir = oscar_testkit::TempDir::new("broken-pipe");
    let mut child = Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", dir.path())
        .env("OSCAR_HOME", dir.join("home"))
        .current_dir(dir.path())
        // Far more than a pipe holds, so it is still writing when the
        // reader goes away.
        .args(["completion", "bash"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn oscar");

    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut first = String::new();
    stdout.read_line(&mut first).unwrap();
    assert!(!first.is_empty(), "no output at all");
    drop(stdout);

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(141), "{status:?}\n{stderr}");
    assert!(!stderr.contains("panicked"), "{stderr}");
}

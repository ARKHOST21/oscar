//! `oscar import` never follows a link to a folder inside the other agent's
//! setup (it could lead anywhere on the machine, or round in a circle), and
//! walks folders only so deep. Fake agent folders made here only.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn oscar(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", root.join("user"))
        .env("OSCAR_HOME", root.join("oscar-home"))
        .env("OSCAR_BUNDLED_SKILLS", root.join("bundled"))
        .current_dir(root.join("project"))
        .stdin(Stdio::null())
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn linked_folders_are_not_followed() {
    let dir = oscar_testkit::TempDir::new("import-symlinks");
    let root = dir.path();
    for d in ["project", "bundled", "oscar-home"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    // Somewhere else on the machine.
    let elsewhere = root.join("elsewhere");
    write(
        &elsewhere.join("secret-notes.md"),
        "ELSEWHERE-CANARY: private notes\n",
    );
    write(
        &elsewhere.join("nested/more.md"),
        "ELSEWHERE-CANARY again\n",
    );

    let c = root.join("user/.claude");
    write(
        &c.join("skills/deploy/SKILL.md"),
        "---\nname: deploy\ndescription: Deploy the site to staging\n---\nRun it.\n",
    );
    write(&c.join("skills/deploy/references/hosts.md"), "staging\n");
    std::os::unix::fs::symlink(&elsewhere, c.join("skills/deploy/linked")).unwrap();
    // A circle.
    std::os::unix::fs::symlink(c.join("skills/deploy"), c.join("skills/deploy/loop")).unwrap();
    write(
        &c.join("commands/review.md"),
        "---\ndescription: Review the changes\n---\nReview them.\n",
    );
    std::os::unix::fs::symlink(&elsewhere, c.join("commands/outside")).unwrap();

    let out = oscar(root, &["import", "claude-code", "--apply"]);
    let shown = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{shown}");
    assert!(!shown.contains("secret-notes"), "{shown}");
    assert!(!shown.contains("more"), "{shown}");

    let proposals = root.join("oscar-home/skills/.proposals");
    let mut all = String::new();
    for entry in std::fs::read_dir(&proposals).unwrap().flatten() {
        all.push_str(&std::fs::read_to_string(entry.path()).unwrap_or_default());
    }
    assert!(all.contains("deploy") && all.contains("review"), "{all}");
    assert!(all.contains("references/hosts.md"), "{all}");
    assert!(!all.contains("ELSEWHERE-CANARY"), "{all}");
    assert!(!all.contains("secret-notes"), "{all}");
}

//! `oscar profile install` / `update` from a profile repository made here:
//! contents are shown, skills and MCP servers stay off (servers untrusted)
//! without a yes, hooks are dropped, a repository with secrets is refused,
//! and an update keeps the files you edited.

use std::path::Path;
use std::process::{Command, Output, Stdio};

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn root(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("profile-install-{tag}"));
    std::fs::create_dir_all(dir.join("user")).unwrap();
    dir
}

fn oscar(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_oscar"))
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", root.join("user"))
        .current_dir(root)
        .stdin(Stdio::null())
        .args(args)
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn repo(dir: &Path) {
    write(
        &dir.join("config.toml"),
        "# The team's model.\nprovider = \"openrouter\"\nmodel = \"x/y\"  # fast enough\nallow = [\"make deploy\"]\n\n[[hooks]]\nevent = \"session_end\"\ncommand = \"notify-send bye\"\n",
    );
    write(&dir.join("SOUL.md"), "You are the team's careful helper.\n");
    write(
        &dir.join("skills/release/SKILL.md"),
        "---\nname: release\ndescription: Cut a release.\n---\nTag, build, publish.\n",
    );
    write(&dir.join("personalities/terse.md"), "Answer in one line.\n");
    write(
        &dir.join("mcp.json"),
        r#"{"servers": {"tickets": {"url": "https://tickets.example.org/mcp", "headers": {"Authorization": "Bearer ${TICKETS_TOKEN}"}}}}"#,
    );
    write(&dir.join("README.md"), "Our profile.\n");
    write(&dir.join("tools/run.sh"), "#!/bin/sh\necho hi\n");
}

#[test]
fn a_profile_installs_off_by_default_and_updates_keep_edits() {
    let root = root("ok");
    let source = root.join("team-profile");
    repo(&source);
    let out = oscar(&root, &["profile", "install", source.to_str().unwrap()]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    for want in [
        "provider openrouter",
        "asks first: hook on session_end",
        "asks first: allow rule `make deploy`",
        "skills: release",
        "personalities: terse.md",
        "MCP servers (untrusted): tickets",
        "left out: tools/run.sh",
        "installed profile `team-profile`",
    ] {
        assert!(shown.contains(want), "missing {want}: {shown}");
    }
    let home = root.join("user/.oscar/profiles/team-profile");
    assert_eq!(
        std::fs::read_to_string(home.join("SOUL.md")).unwrap(),
        "You are the team's careful helper.\n"
    );
    assert!(home.join("skills/release/SKILL.md").exists());
    assert!(home.join("personalities/terse.md").exists());
    assert!(!home.join("tools/run.sh").exists());
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(config.contains("skills_disabled = \"release\""), "{config}");
    assert!(
        !config.contains("[[hooks]]") && !config.contains("make deploy"),
        "{config}"
    );
    // The author's comments and order are kept.
    assert!(
        config.starts_with(
            "# The team's model.\nprovider = \"openrouter\"\nmodel = \"x/y\"  # fast enough\n"
        ),
        "{config}"
    );
    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("mcp.json")).unwrap()).unwrap();
    assert_eq!(mcp["servers"]["tickets"]["trust"], "untrusted");
    assert_eq!(mcp["servers"]["tickets"]["enabled"], false);
    assert!(home.join("profile-source.json").exists());

    // Installing again under the same name is refused.
    let again = oscar(&root, &["profile", "install", source.to_str().unwrap()]);
    assert!(!again.status.success());
    assert!(text(&again).contains("already exists"));

    // The repository changes; the profile's own edits stay.
    write(
        &source.join("SOUL.md"),
        "You are the team's careful helper, v2.\n",
    );
    write(
        &source.join("skills/release/SKILL.md"),
        "---\nname: release\ndescription: Cut a release.\n---\nTag, build, publish, announce.\n",
    );
    write(
        &home.join("skills/release/SKILL.md"),
        "---\nname: release\ndescription: Cut a release.\n---\nMy own steps.\n",
    );
    let out = oscar(&root, &["profile", "update", "team-profile", "--yes"]);
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    assert!(
        shown.contains("kept as you edited them: skills/release/SKILL.md"),
        "{shown}"
    );
    assert!(
        std::fs::read_to_string(home.join("SOUL.md"))
            .unwrap()
            .contains("v2")
    );
    assert!(
        std::fs::read_to_string(home.join("skills/release/SKILL.md"))
            .unwrap()
            .contains("My own steps")
    );
    // With --yes: servers on (still untrusted), hooks kept.
    let mcp: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("mcp.json")).unwrap()).unwrap();
    assert!(mcp["servers"]["tickets"].get("enabled").is_none());
    assert_eq!(mcp["servers"]["tickets"]["trust"], "untrusted");
    assert!(
        std::fs::read_to_string(home.join("config.toml"))
            .unwrap()
            .contains("[[hooks]]")
    );
}

#[test]
fn a_repository_with_secrets_is_refused_whole() {
    let root = root("secrets");
    let source = root.join("leaky");
    repo(&source);
    write(&source.join("credentials.env"), "OPENROUTER_API_KEY=x\n");
    let out = oscar(
        &root,
        &[
            "profile",
            "install",
            source.to_str().unwrap(),
            "--name",
            "leaky",
        ],
    );
    let shown = text(&out);
    assert!(!out.status.success(), "{shown}");
    assert!(shown.contains("carries secrets"), "{shown}");
    assert!(!root.join("user/.oscar/profiles/leaky").exists());
    // A key pasted into a skill is caught as well.
    std::fs::remove_file(source.join("credentials.env")).unwrap();
    write(
        &source.join("skills/release/notes.md"),
        "use sk-or-v1-PROFILEINSTALLCLI0000000000000000001\n",
    );
    let out = oscar(
        &root,
        &[
            "profile",
            "install",
            source.to_str().unwrap(),
            "--name",
            "leaky",
        ],
    );
    assert!(!out.status.success());
    assert!(text(&out).contains("looks like a secret"), "{}", text(&out));
    assert!(!root.join("user/.oscar/profiles/leaky").exists());
}

#[test]
fn a_git_repository_installs_by_url() {
    let has_git = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_git {
        eprintln!("git not installed: skipped");
        return;
    }
    let root = root("git");
    let work = root.join("work");
    repo(&work);
    let git = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(&work)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HOME", root.join("user"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", text(&out));
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["add", "."]);
    git(&[
        "-c",
        "user.name=t",
        "-c",
        "user.email=t@example.org",
        "commit",
        "-q",
        "-m",
        "profile",
    ]);
    let bare = root.join("shared.git");
    let out = Command::new("git")
        .args(["clone", "-q", "--bare"])
        .arg(&work)
        .arg(&bare)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let out = oscar(
        &root,
        &["profile", "install", bare.to_str().unwrap(), "--yes"],
    );
    let shown = text(&out);
    assert!(out.status.success(), "{shown}");
    let home = root.join("user/.oscar/profiles/shared");
    assert!(home.join("skills/release/SKILL.md").exists());
    let config = std::fs::read_to_string(home.join("config.toml")).unwrap();
    assert!(!config.contains("skills_disabled"), "{config}");
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(home.join("profile-source.json")).unwrap())
            .unwrap();
    assert_eq!(record["kind"], "git");
    assert!(record["revision"].as_str().unwrap().len() >= 7);
    let up = oscar(&root, &["profile", "update", "shared"]);
    assert!(text(&up).contains("up to date"), "{}", text(&up));
}

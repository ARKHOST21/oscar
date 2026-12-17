//! Host reach: the machine is reachable, Oscar's own data is not, commands
//! are audited and a timeout stops everything a command started.

use oscar_core::{Reach, ToolContext};
use oscar_tools::host::HostShell;
use oscar_tools::resolve_for;
use std::path::PathBuf;
use std::time::Duration;

fn dirs(tag: &str) -> (oscar_testkit::TempDir, PathBuf, PathBuf, PathBuf) {
    let root = oscar_testkit::TempDir::new(&format!("host-{tag}"));
    let ws = root.join("ws");
    let home = root.join("oscar-home");
    let outside = root.join("elsewhere");
    for d in [&ws, &home, &outside] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(home.join("credentials.env"), "OPENROUTER_API_KEY=sk-secret").unwrap();
    std::fs::write(outside.join("notes.txt"), "outside the workspace").unwrap();
    (root, ws, home, outside)
}

#[test]
fn file_tools_reach_the_machine_but_not_oscars_home() {
    let (_root, ws, home, outside) = dirs("paths");
    let ctx = ToolContext::new(&ws).with_reach(Reach::Host {
        protected: vec![home.clone()],
        readable: vec![],
    });
    let got = resolve_for(&ctx, outside.join("notes.txt").to_str().unwrap()).unwrap();
    assert_eq!(
        std::fs::read_to_string(got).unwrap(),
        "outside the workspace"
    );
    assert!(
        resolve_for(&ctx, "new.txt")
            .unwrap()
            .starts_with(ws.canonicalize().unwrap())
    );
    for path in [home.join("credentials.env"), home.join("new-file")] {
        let err = resolve_for(&ctx, path.to_str().unwrap())
            .unwrap_err()
            .to_string();
        assert!(err.contains("Oscar's own data"), "{err}");
    }
    // A symlink inside the workspace does not lead into it.
    std::os::unix::fs::symlink(&home, ws.join("sneaky")).unwrap();
    assert!(resolve_for(&ctx, "sneaky/credentials.env").is_err());
    // The workspace reach still refuses the outside path.
    let strict = ToolContext::new(&ws);
    assert!(resolve_for(&strict, outside.join("notes.txt").to_str().unwrap()).is_err());
}

#[tokio::test]
async fn commands_run_on_the_host_in_the_workspace_and_are_audited() {
    let (_root, ws, home, outside) = dirs("exec");
    let audit = home.join("audit/commands.jsonl");
    let shell = HostShell::new(&ws, vec![home.clone()], Some(audit.clone()));
    let (out, code) = shell
        .exec(
            &format!("pwd; cat {}", outside.join("notes.txt").display()),
            Duration::from_secs(10),
        )
        .await
        .unwrap();
    assert_eq!(code, 0, "{out}");
    assert!(
        out.starts_with(ws.canonicalize().unwrap().to_str().unwrap()),
        "{out}"
    );
    assert!(out.contains("outside the workspace"));
    let log = std::fs::read_to_string(&audit).unwrap();
    assert!(
        log.contains("\"event\":\"host_command\"") && log.contains("notes.txt"),
        "{log}"
    );
}

#[tokio::test]
async fn commands_naming_oscars_home_are_refused() {
    let (_root, ws, home, _) = dirs("protected");
    let shell = HostShell::new(&ws, vec![home.clone()], None);
    for cmd in [
        format!("cat {}/credentials.env", home.display()),
        "cat $OSCAR_HOME/credentials.env".to_string(),
        format!("ls {}* {}", home.display(), home.display()),
    ] {
        let err = shell.exec(&cmd, Duration::from_secs(5)).await.unwrap_err();
        assert!(err.contains("Oscar's own data"), "{cmd}: {err}");
    }
    // A folder whose name only starts the same is another folder.
    let older = format!("{}-old", home.display());
    std::fs::create_dir_all(&older).unwrap();
    let (out, code) = shell
        .exec(
            &format!("ls -d {older} {}.bak", home.display()),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert!(out.contains("-old"), "{code}: {out}");
}

#[tokio::test]
async fn a_timeout_stops_the_whole_process_group() {
    let (_root, ws, home, _) = dirs("timeout");
    let marker = ws.join("still-running");
    let shell = HostShell::new(&ws, vec![home], None);
    let started = std::time::Instant::now();
    let err = shell
        .exec(
            &format!("(sleep 3; touch {}) & sleep 30", marker.display()),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
    assert!(err.contains("timed out"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(5));
    std::thread::sleep(Duration::from_secs(4));
    assert!(
        !marker.exists(),
        "the background child survived the timeout"
    );
}

#[tokio::test]
async fn a_timeout_with_one_pipe_still_open_is_a_timeout() {
    // The command exits at once, but a child it left holds stderr open:
    // the time runs out after stdout's reader has finished.
    let (_root, ws, home, _) = dirs("held-pipe");
    let shell = HostShell::new(&ws, vec![home], None);
    let err = shell
        .exec("sleep 30 >/dev/null & echo printed", Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(err.contains("timed out"), "{err}");
}

#[test]
fn skill_folders_are_readable_in_place_but_nothing_else_in_oscars_home() {
    let (_root, ws, home, _) = dirs("skills");
    let skill = home.join("skills-bundled/research/arxiv");
    std::fs::create_dir_all(skill.join("scripts")).unwrap();
    std::fs::write(skill.join("scripts/search.py"), "print('hi')\n").unwrap();
    let ctx = ToolContext::new(&ws).with_reach(Reach::Host {
        protected: vec![home.clone()],
        readable: vec![home.join("skills"), home.join("skills-bundled")],
    });
    let script = skill.join("scripts/search.py");

    // Reading works; writing does not.
    let got = oscar_tools::resolve_for_read(&ctx, script.to_str().unwrap()).unwrap();
    assert_eq!(std::fs::read_to_string(got).unwrap(), "print('hi')\n");
    assert!(resolve_for(&ctx, script.to_str().unwrap()).is_err());

    // No way out of the skill folder: `..`, or a symlink planted inside it.
    let escape = format!("{}/../../../credentials.env", skill.display());
    assert!(oscar_tools::resolve_for_read(&ctx, &escape).is_err());
    std::os::unix::fs::symlink(home.join("credentials.env"), skill.join("scripts/key")).unwrap();
    assert!(
        oscar_tools::resolve_for_read(&ctx, skill.join("scripts/key").to_str().unwrap()).is_err()
    );
    assert!(
        oscar_tools::resolve_for_read(&ctx, home.join("credentials.env").to_str().unwrap())
            .is_err()
    );
}

#[test]
fn commands_may_name_skill_folders_only() {
    let (_root, ws, home, _) = dirs("skill-cmds");
    let shell = HostShell::new(&ws, vec![home.clone()], None)
        .with_readable(vec![home.join("skills"), home.join("skills-bundled")]);
    let h = home.display();
    for ok in [
        format!("python3 {h}/skills-bundled/research/arxiv/scripts/search.py 'q'"),
        format!("ls {h}/skills/my-skill/ && cat {h}/skills-bundled/web/x/SKILL.md"),
    ] {
        assert!(shell.names_protected(&ok).is_none(), "refused: {ok}");
    }
    for bad in [
        format!("cat {h}/credentials.env"),
        format!("cat {h}/skills/../credentials.env"),
        format!("cat {h}/skills-bundled/x/../../audit/commands.jsonl"),
        format!("python3 {h}/skills/x/run.py > {h}/oscar.db"),
        format!("ls {h}"),
        format!("ls {h}/skillsX/"),
        "cat $OSCAR_HOME/skills/x/SKILL.md".to_string(),
    ] {
        assert!(shell.names_protected(&bad).is_some(), "allowed: {bad}");
    }
}

/// Started from the folder that holds Oscar's data (the home directory):
/// relative mentions are refused like absolute ones; skill folders and
/// look-alike names are not.
#[test]
fn relative_mentions_are_refused_when_started_above_oscars_home() {
    let root = oscar_testkit::TempDir::new("host-rel");
    let home = root.join(".oscar");
    std::fs::create_dir_all(home.join("skills/x")).unwrap();
    std::fs::write(home.join("credentials.env"), "OPENROUTER_API_KEY=sk-secret").unwrap();
    let shell = HostShell::new(&root, vec![home.clone()], None)
        .with_readable(vec![home.join("skills"), home.join("skills-bundled")]);
    for bad in [
        "cat .oscar/credentials.env",
        "cat ./.oscar/credentials.env",
        "cd .oscar && cat credentials.env",
        "ls .oscar",
        "tar czf /tmp/x.tgz .oscar",
        "cat '.oscar/oscar.db'",
        "cp -r .oscar/skills/../audit /tmp/",
        "grep -r key --include=x .oscar/",
    ] {
        assert!(shell.names_protected(bad).is_some(), "allowed: {bad}");
    }
    for ok in [
        "ls -la",
        "cat .oscar/skills/x/SKILL.md",
        "python3 ./.oscar/skills/x/run.py",
        "cat notes.oscar",
        "ls projects/.oscar-site",
        "echo hello",
    ] {
        assert!(shell.names_protected(ok).is_none(), "refused: {ok}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_relative_read_of_oscars_keys_is_refused_from_the_home_directory() {
    let root = oscar_testkit::TempDir::new("host-relrun");
    let home = root.join(".oscar");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("credentials.env"), "OPENROUTER_API_KEY=sk-secret").unwrap();
    let shell = HostShell::new(&root, vec![home.clone()], None);
    let err = shell
        .exec("cat .oscar/credentials.env", Duration::from_secs(5))
        .await
        .expect_err("refused");
    assert!(err.contains("Oscar's own data"), "{err}");
    assert!(!err.contains("sk-secret"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn tool_shells_carry_the_marker_the_oscar_binary_checks() {
    let (_root, ws, home, _outside) = dirs("marker");
    let shell = HostShell::new(&ws, vec![home], None);
    let (out, code) = shell
        .exec("printf '%s' \"$OSCAR_TOOL_SHELL\"", Duration::from_secs(10))
        .await
        .unwrap();
    assert_eq!(code, 0);
    assert_eq!(out, "1");
    let mut child = shell
        .spawn_background("printf '%s' \"$OSCAR_TOOL_SHELL\"")
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut text = String::new();
    tokio::io::AsyncReadExt::read_to_string(&mut stdout, &mut text)
        .await
        .unwrap();
    let _ = child.wait().await;
    assert_eq!(text, "1");
}

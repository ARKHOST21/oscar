//! A `drafts` folder Oscar writes into inside a git repository goes on the
//! repository's local ignore list, whichever tool writes it (`write_file`,
//! `patch`, a shell command): git then shows none of its files. A `drafts`
//! folder the repository tracks, one outside any repository and one git
//! already ignores are left alone.

use oscar_core::{PathGuard, Tool, ToolContext};
use oscar_tools::host::HostShell;
use oscar_tools::shell::{Bash, Executor};
use oscar_tools::{Patch, WriteFile};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

/// A workspace, a git repository unless `repo` is false, with one commit.
fn workspace(tag: &str, repo: bool) -> (oscar_testkit::TempDir, PathBuf, PathBuf) {
    let root = oscar_testkit::TempDir::new(&format!("drafts-{tag}"));
    let ws = root.join("ws");
    let home = root.join("home");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    let ws = ws.canonicalize().unwrap();
    if repo {
        git(&ws, &["init", "-q"]);
        std::fs::write(ws.join("README.md"), "project\n").unwrap();
        git(&ws, &["add", "README.md"]);
        git(&ws, &["commit", "-q", "-m", "init"]);
    }
    (root, ws, home)
}

fn ctx(ws: &Path, home: &Path) -> ToolContext {
    ToolContext::new(ws).with_paths(PathGuard::for_home(home))
}

fn exclude(ws: &Path) -> String {
    std::fs::read_to_string(ws.join(".git/info/exclude")).unwrap_or_default()
}

fn status(ws: &Path) -> String {
    git(ws, &["status", "--porcelain", "--untracked-files=all"])
}

#[tokio::test]
async fn a_draft_written_with_write_file_stays_out_of_commits() {
    let (_root, ws, home) = workspace("write", true);
    let out = WriteFile
        .run(
            json!({"path": "drafts/reply-42.eml", "content": "To: a@example.com\nSubject: Re: hi\n\nThanks."}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(
        out.content
            .contains("drafts/ is on this git repository's local ignore list"),
        "{}",
        out.content
    );
    assert!(exclude(&ws).contains("\n/drafts/\n"), "{}", exclude(&ws));
    assert_eq!(status(&ws), "", "git shows nothing to commit");
    // `git add -A` takes nothing from it either.
    git(&ws, &["add", "-A"]);
    assert_eq!(git(&ws, &["diff", "--cached", "--name-only"]), "");
    // Another draft: no second entry, no second note.
    let out = WriteFile
        .run(
            json!({"path": "drafts/new.txt", "content": "x"}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(!out.content.contains("ignore list"), "{}", out.content);
    assert_eq!(exclude(&ws).matches("/drafts/").count(), 1);
}

#[tokio::test]
async fn a_drafts_folder_deeper_in_the_repository_is_listed_by_its_path() {
    let (_root, ws, home) = workspace("deep", true);
    WriteFile
        .run(
            json!({"path": "mail/drafts/a.txt", "content": "x"}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(
        exclude(&ws).contains("\n/mail/drafts/\n"),
        "{}",
        exclude(&ws)
    );
    assert_eq!(status(&ws), "");
}

#[tokio::test]
async fn a_shell_command_and_a_patch_that_make_drafts_are_covered_too() {
    let (_root, ws, home) = workspace("shell", true);
    let bash = Bash::with_executor(Executor::Host(HostShell::new(
        &ws,
        vec![home.clone()],
        None,
    )));
    let out = bash
        .run(
            json!({"command": "mkdir -p drafts && printf 'Subject: hi\\n\\nbody\\n' > drafts/reply.eml"}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("local ignore list"), "{}", out.content);
    assert_eq!(status(&ws), "");

    let (_root2, ws2, home2) = workspace("patch", true);
    // The patch tool adds files into folders that exist.
    std::fs::create_dir_all(ws2.join("drafts")).unwrap();
    let out = Patch
        .run(
            json!({"patch": "*** Begin Patch\n*** Add File: drafts/note.txt\n+draft\n*** End Patch"}),
            &ctx(&ws2, &home2),
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);
    assert!(out.content.contains("local ignore list"), "{}", out.content);
    assert_eq!(status(&ws2), "");
}

#[tokio::test]
async fn a_tracked_drafts_folder_an_ignored_one_and_no_repository_are_left_alone() {
    // The project's own drafts (a blog's): tracked, so new ones stay visible.
    let (_root, ws, home) = workspace("tracked", true);
    std::fs::create_dir_all(ws.join("drafts")).unwrap();
    std::fs::write(ws.join("drafts/first-post.md"), "# First\n").unwrap();
    git(&ws, &["add", "drafts/first-post.md"]);
    git(&ws, &["commit", "-q", "-m", "post"]);
    let out = WriteFile
        .run(
            json!({"path": "drafts/second-post.md", "content": "# Second\n"}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(!out.content.contains("ignore list"), "{}", out.content);
    assert!(!exclude(&ws).contains("/drafts/"));
    assert!(
        status(&ws).contains("drafts/second-post.md"),
        "still offered: {}",
        status(&ws)
    );

    // Already ignored by the project: nothing added.
    let (_root2, ws2, home2) = workspace("ignored", true);
    std::fs::write(ws2.join(".gitignore"), "drafts/\n").unwrap();
    WriteFile
        .run(
            json!({"path": "drafts/a.txt", "content": "x"}),
            &ctx(&ws2, &home2),
        )
        .await
        .unwrap();
    assert!(!exclude(&ws2).contains("/drafts/"));

    // No repository: nothing to keep it out of.
    let (_root3, ws3, home3) = workspace("norepo", false);
    let out = WriteFile
        .run(
            json!({"path": "drafts/a.txt", "content": "x"}),
            &ctx(&ws3, &home3),
        )
        .await
        .unwrap();
    assert!(!out.content.contains("ignore list"), "{}", out.content);
    assert!(!ws3.join(".git").exists());
}

#[tokio::test]
async fn files_outside_a_drafts_folder_are_not_affected() {
    let (_root, ws, home) = workspace("plain", true);
    WriteFile
        .run(
            json!({"path": "src/main.rs", "content": "fn main() {}\n"}),
            &ctx(&ws, &home),
        )
        .await
        .unwrap();
    assert!(!exclude(&ws).contains("Oscar"));
    assert!(status(&ws).contains("src/main.rs"));
}

//! What a shell command changes goes into the turn's automatic checkpoint,
//! however it is changed; a command that only reads leaves nothing.

use oscar_core::{PathGuard, Reach, Tool, ToolContext};
use oscar_tools::shell::Executor;
use oscar_tools::{
    AutoCheckpoints, Bash, CheckpointStore, CheckpointTool, Checkpointed, EditFile, host::HostShell,
};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Arc;

struct Place {
    ws: PathBuf,
    home: PathBuf,
    dir: PathBuf,
    store: CheckpointStore,
    auto: Arc<AutoCheckpoints>,
    bash: Bash,
    _root: oscar_testkit::TempDir,
}

fn place(tag: &str) -> Place {
    let root = oscar_testkit::TempDir::canonical(&format!("shellckpt-{tag}"));
    let (ws, home) = (root.join("ws"), root.join("home"));
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::create_dir_all(home.join(".oscar")).unwrap();
    let dir = root.join("checkpoints");
    let auto = Arc::new(AutoCheckpoints::new(CheckpointStore::new(&dir), &ws));
    let shell = HostShell::new(&ws, vec![home.join(".oscar")], None);
    Place {
        bash: Bash::with_executor(Executor::Host(shell)).with_checkpoints(Some(auto.clone())),
        store: CheckpointStore::new(&dir),
        dir,
        auto,
        ws,
        home,
        _root: root,
    }
}

impl Place {
    fn ctx(&self, turn: u64) -> ToolContext {
        let mut ctx = ToolContext::new(&self.ws).with_paths(PathGuard::for_home(&self.home));
        ctx.reach = Reach::Host {
            protected: vec![self.home.join(".oscar")],
            readable: Vec::new(),
        };
        ctx.turn = turn;
        ctx
    }

    fn write(&self, name: &str, text: &str) {
        let path = self.ws.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn read(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.ws.join(name)).ok()
    }

    async fn sh(&self, turn: u64, command: &str) {
        let out = self
            .bash
            .run(json!({"command": command}), &self.ctx(turn))
            .await
            .unwrap();
        assert!(!out.is_error, "{command}: {}", out.content);
    }

    /// The files of the newest checkpoint, relative to the workspace.
    fn saved(&self) -> Vec<String> {
        let Some(newest) = self.store.recent(1).unwrap().into_iter().next() else {
            return Vec::new();
        };
        let ws = format!("{}/", self.ws.display());
        let mut files: Vec<String> = newest
            .files
            .iter()
            .map(|f| f.strip_prefix(&ws).unwrap_or(f).to_string())
            .collect();
        files.sort();
        files
    }

    async fn roll_back(&self) -> String {
        let id = self.store.recent(1).unwrap()[0].id.clone();
        CheckpointTool::new(CheckpointStore::new(&self.dir))
            .run(json!({"action": "restore", "id": id}), &self.ctx(99))
            .await
            .unwrap()
            .content
    }
}

#[tokio::test]
async fn every_way_a_command_changes_a_file_can_be_taken_back() {
    let script = "python3 - <<'PY'\nfrom pathlib import Path\np = Path('src/a.py')\n\
                  p.write_text(p.read_text().replace('one', 'two'))\nPY";
    let patch = "git apply --unsafe-paths - <<'E' || patch -p1 <<'E2'\nE\n--- a/src/a.py\n\
                 +++ b/src/a.py\n@@ -1 +1 @@\n-one\n+two\nE2";
    for (tag, command) in [
        ("sed", "sed -i 's/one/two/' src/a.py"),
        ("glob", "sed -i 's/one/two/' src/*.py"),
        ("cd", "cd src && sed -i s/one/two/ a.py"),
        ("var", "D=src; echo two > $D/a.py"),
        ("heredoc", "cat > src/a.py <<'EOF'\ntwo\nEOF"),
        ("tee", "echo two | tee src/a.py"),
        ("python", script),
        (
            "joined",
            "python3 -c \"from pathlib import Path; (Path('src') / 'a.py').write_text('two')\"",
        ),
        ("move", "echo two > src/new.py && mv src/new.py src/a.py"),
        ("patch", patch),
    ] {
        let place = place(tag);
        place.write("src/a.py", "one\n");
        place.write("src/b.py", "other\n");
        if tag == "python" || tag == "joined" {
            let found = std::process::Command::new("python3").arg("-V").output();
            if found.is_err() {
                continue;
            }
        }
        if tag == "patch"
            && std::process::Command::new("patch")
                .arg("-v")
                .output()
                .is_err()
        {
            continue;
        }
        place.sh(5, command).await;
        assert!(place.read("src/a.py").unwrap().starts_with("two"), "{tag}");
        assert_eq!(place.saved(), ["src/a.py"], "{tag}");
        place.roll_back().await;
        assert_eq!(place.read("src/a.py").unwrap(), "one\n", "{tag}");
        assert_eq!(place.read("src/b.py").unwrap(), "other\n", "{tag}");
        // And the rollback back again.
        place.roll_back().await;
        assert!(place.read("src/a.py").unwrap().starts_with("two"), "{tag}");
    }
}

#[tokio::test]
async fn made_and_deleted_files_and_folders_are_put_right() {
    use std::os::unix::fs::PermissionsExt;
    let place = place("made");
    place.write("tools/run.sh", "echo hi\n");
    place.write("name with space.txt", "kept\n");
    let script = place.ws.join("tools/run.sh");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o750)).unwrap();
    place
        .sh(
            3,
            "mkdir -p docs/x && echo new > docs/x/one.md && rm tools/run.sh && rmdir tools && \
             rm 'name with space.txt'",
        )
        .await;
    assert_eq!(
        place.saved(),
        ["docs/x/one.md", "name with space.txt", "tools/run.sh"]
    );
    place.roll_back().await;
    assert_eq!(place.read("docs/x/one.md"), None);
    assert_eq!(place.read("name with space.txt").unwrap(), "kept\n");
    assert_eq!(place.read("tools/run.sh").unwrap(), "echo hi\n");
    let mode = std::fs::metadata(&script).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o750);
}

#[tokio::test]
async fn a_command_that_changes_nothing_leaves_no_checkpoint() {
    let place = place("reads");
    place.write("src/a.py", "one\n");
    for command in [
        "cat src/a.py",
        "grep -n one src/a.py; ls src",
        "sed -n 1p src/a.py > /dev/null",
        "sed -i s/absent/x/ src/a.py",
        "touch src/a.py",
    ] {
        place.sh(4, command).await;
        assert_eq!(place.saved(), Vec::<String>::new(), "{command}");
    }
}

#[tokio::test]
async fn a_turn_has_one_checkpoint_whatever_changes_the_file() {
    let place = place("one");
    place.write("src/a.py", "one\n");
    let edit = Checkpointed::new(EditFile, place.auto.clone());
    edit.run(
        json!({"path": "src/a.py", "old": "one", "new": "two"}),
        &place.ctx(6),
    )
    .await
    .unwrap();
    place
        .sh(6, "echo three > src/a.py; echo b > src/b.py")
        .await;
    assert_eq!(place.store.recent(9).unwrap().len(), 1);
    assert_eq!(place.saved(), ["src/a.py", "src/b.py"]);
    place.roll_back().await;
    assert_eq!(place.read("src/a.py").unwrap(), "one\n");
    assert_eq!(place.read("src/b.py"), None);
}

#[tokio::test]
async fn secrets_git_and_unkeepable_files_are_not_copied() {
    let place = place("secrets");
    place.write(".env", "KEY=one\n");
    place.write(".git/config", "[core]\n");
    std::fs::write(place.ws.join("data.bin"), b"a\0b").unwrap();
    place
        .sh(
            2,
            "echo KEY=two > .env; echo x >> .git/config; echo more >> data.bin; \
             printf 'a\\0b' > made.bin",
        )
        .await;
    let newest = &place.store.recent(1).unwrap()[0];
    // Said to be there, never copied; a new file it could not give back
    // after a rollback is not in it at all.
    assert_eq!(place.saved(), ["data.bin"]);
    assert_eq!(newest.skipped.len(), 1, "{newest:?}");
    let said = place.roll_back().await;
    assert!(said.contains("not restored"), "{said}");
    assert!(place.ws.join("made.bin").exists());
    assert_eq!(place.read(".env").unwrap(), "KEY=two\n");
}

#[tokio::test]
async fn a_command_that_is_stopped_or_fails_is_covered_too() {
    let place = place("stopped");
    place.write("src/a.py", "one\n");
    let ctx = place.ctx(8);
    let args = json!({"command": "echo two > src/a.py; sleep 30"});
    let run = place.bash.run(args, &ctx);
    let stopped = tokio::time::timeout(std::time::Duration::from_secs(2), run).await;
    assert!(stopped.is_err());
    assert_eq!(place.saved(), ["src/a.py"]);
    place.roll_back().await;
    assert_eq!(place.read("src/a.py").unwrap(), "one\n");

    let out = place
        .bash
        .run(
            json!({"command": "echo b > src/b.py; exit 3"}),
            &place.ctx(9),
        )
        .await
        .unwrap();
    assert!(out.is_error);
    assert_eq!(place.saved(), ["src/b.py"]);
}

#[tokio::test]
async fn a_long_command_line_is_looked_through_quickly() {
    let place = place("long");
    for i in 0..300 {
        place.write(&format!("src/f{i}.txt"), &"text ".repeat(200));
    }
    let words: String = (0..8_000).map(|i| format!("w{i}/x.y ")).collect();
    let started = std::time::Instant::now();
    place
        .sh(
            2,
            &format!("cat src/*.txt > all.txt; true <<'E'\n{words}\nE"),
        )
        .await;
    assert!(started.elapsed().as_secs() < 5, "{:?}", started.elapsed());
    assert_eq!(place.saved(), ["all.txt"]);
}

/// In the workspace sandbox a command sees the workspace at `/work`.
#[tokio::test]
async fn the_sandbox_is_covered_by_either_name() {
    let mut place = place("jail");
    place.write("src/a.py", "one\n");
    let jail = oscar_tools::Jail::detect(&place.ws);
    if !jail.available() {
        return;
    }
    place.bash = Bash::new(jail).with_checkpoints(Some(place.auto.clone()));
    let mut ctx = place.ctx(4);
    ctx.reach = Reach::Workspace;
    let command = "echo two > /work/src/a.py; echo b > src/b.py";
    let out = place.bash.run(json!({"command": command}), &ctx).await;
    assert!(!out.unwrap().is_error);
    assert_eq!(place.saved(), ["src/a.py", "src/b.py"]);
}

#[tokio::test]
async fn commands_that_run_together_share_the_turns_checkpoint() {
    let place = place("together");
    for i in 0..8 {
        place.write(&format!("f{i}.txt"), "one\n");
    }
    let commands: Vec<String> = (0..8).map(|i| format!("echo two > f{i}.txt")).collect();
    futures_util::future::join_all(commands.iter().map(|c| place.sh(7, c))).await;
    assert_eq!(place.store.recent(9).unwrap().len(), 1);
    assert_eq!(place.saved().len(), 8);
    place.roll_back().await;
    for i in 0..8 {
        assert_eq!(place.read(&format!("f{i}.txt")).unwrap(), "one\n");
    }
}

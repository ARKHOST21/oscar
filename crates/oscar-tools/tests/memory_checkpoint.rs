use oscar_core::{Tool, ToolContext};
use oscar_tools::memory::Scope;
use oscar_tools::{CheckpointStore, MemoryStore};

fn tmp(name: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(name)
}

#[test]
fn memory_add_list_replace_remove() {
    let root = tmp("mem");
    let store = MemoryStore::new(&root);

    let i = store
        .add(Scope::Memory, "the deploy command is ./ship.sh")
        .unwrap();
    assert_eq!(i, 0);
    store
        .add(Scope::Memory, "staging host is stage.example")
        .unwrap();
    store.add(Scope::User, "prefers short answers").unwrap();

    assert_eq!(store.load(Scope::Memory).unwrap().len(), 2);
    assert_eq!(store.load(Scope::User).unwrap().len(), 1);

    store
        .replace(Scope::Memory, 0, "the deploy command is ./deploy.sh")
        .unwrap();
    assert!(store.load(Scope::Memory).unwrap()[0].contains("deploy.sh"));

    let removed = store.remove(Scope::Memory, 1).unwrap();
    assert!(removed.contains("staging"));
    assert_eq!(store.load(Scope::Memory).unwrap().len(), 1);

    // On disk, human-editable, blank-line separated.
    let raw = std::fs::read_to_string(root.join("MEMORY.md")).unwrap();
    assert!(raw.contains("./deploy.sh"));
}

#[test]
fn memory_is_idempotent_and_rejects_credentials() {
    let root = tmp("mem-dup");
    let store = MemoryStore::new(&root);
    store.add(Scope::Memory, "same thing").unwrap();
    store.add(Scope::Memory, "same thing").unwrap();
    assert_eq!(store.load(Scope::Memory).unwrap().len(), 1);

    let err = store
        .add(Scope::Memory, "-----BEGIN PRIVATE KEY-----")
        .unwrap_err();
    assert!(format!("{err}").contains("credential"));
}

#[test]
fn memory_renders_for_prompt_and_respects_limit() {
    let root = tmp("mem-render");
    let store = MemoryStore::new(&root);
    store.add(Scope::Memory, "alpha").unwrap();
    store.add(Scope::User, "beta").unwrap();
    let rendered = store.render_for_prompt(10_000);
    assert!(rendered.contains("alpha"));
    assert!(rendered.contains("beta"));

    let tight = store.render_for_prompt(12);
    assert!(tight.contains("truncated"));
}

#[tokio::test]
async fn memory_tool_round_trip() {
    let root = tmp("mem-tool");
    let tool = oscar_tools::MemoryTool::new(MemoryStore::new(&root));
    let ctx = ToolContext::new(root.to_path_buf());
    tool.run(
        serde_json::json!({"action":"add","text":"fact one","scope":"user"}),
        &ctx,
    )
    .await
    .unwrap();
    let listed = tool
        .run(serde_json::json!({"action":"list","scope":"user"}), &ctx)
        .await
        .unwrap();
    assert!(listed.content.contains("fact one"));
}

#[test]
fn checkpoint_create_then_restore() {
    let base = tmp("ckpt");
    let ws = base.join("ws");
    std::fs::create_dir_all(ws.join("src")).unwrap();
    std::fs::write(ws.join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(ws.join("notes.txt"), "keep me\n").unwrap();
    std::fs::create_dir_all(ws.join("target")).unwrap();
    std::fs::write(ws.join("target/junk"), "skip").unwrap();

    let store = CheckpointStore::new(base.join("checkpoints"));
    let n = store.create("before", &ws).unwrap();
    assert_eq!(n, 2, "target/ must be skipped");

    // Mutate, then restore.
    std::fs::write(ws.join("notes.txt"), "clobbered\n").unwrap();
    std::fs::remove_file(ws.join("src/main.rs")).unwrap();

    let restored = store.restore("before", &ws).unwrap();
    assert_eq!(restored, 2);
    assert_eq!(
        std::fs::read_to_string(ws.join("notes.txt")).unwrap(),
        "keep me\n"
    );
    assert_eq!(
        std::fs::read_to_string(ws.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert_eq!(store.list().unwrap(), vec!["before".to_string()]);
}

#[test]
fn checkpoint_refuses_corruption_and_duplicates() {
    let base = tmp("ckpt-bad");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a.txt"), "original").unwrap();

    let store = CheckpointStore::new(base.join("checkpoints"));
    store.create("one", &ws).unwrap();
    assert!(store.create("one", &ws).is_err(), "duplicate id allowed");

    std::fs::write(store.dir("one").join("files/a.txt"), "tampered").unwrap();
    let err = store.restore("one", &ws).unwrap_err();
    assert!(format!("{err}").contains("hash"), "{err}");
    // Workspace untouched after a refused restore.
    assert_eq!(
        std::fs::read_to_string(ws.join("a.txt")).unwrap(),
        "original"
    );
}

#[tokio::test]
async fn checkpoint_tool_create_restore() {
    let base = tmp("ckpt-tool");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("f.txt"), "v1").unwrap();

    let tool = oscar_tools::CheckpointTool::new(CheckpointStore::new(base.join("cp")));
    let ctx = ToolContext::new(ws.to_path_buf());
    tool.run(serde_json::json!({"action":"create","id":"snap"}), &ctx)
        .await
        .unwrap();
    std::fs::write(ws.join("f.txt"), "v2").unwrap();
    tool.run(serde_json::json!({"action":"restore","id":"snap"}), &ctx)
        .await
        .unwrap();
    assert_eq!(std::fs::read_to_string(ws.join("f.txt")).unwrap(), "v1");
}

#[test]
fn checkpoint_rejects_path_like_ids() {
    let base = tmp("ckpt-id");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a"), "x").unwrap();
    let store = CheckpointStore::new(base.join("cp"));

    for id in ["../escape", "/abs", "UPPER", "with space", ""] {
        assert!(store.create(id, &ws).is_err(), "accepted id {id:?}");
        assert!(store.restore(id, &ws).is_err(), "accepted id {id:?}");
    }
    store.create("valid-id", &ws).unwrap();
}

#[test]
fn restore_refuses_manifest_paths_that_escape() {
    let base = tmp("ckpt-manifest");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("a.txt"), "ok").unwrap();
    let store = CheckpointStore::new(base.join("cp"));
    store.create("snap", &ws).unwrap();

    // Rewrite the manifest to point outside, keeping a valid hash requirement
    // moot: validation must happen before any copy.
    let manifest_path = store.dir("snap").join("manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest["files"] = serde_json::json!([{"path": "../outside.txt", "size": 1, "hash": 0}]);
    std::fs::write(&manifest_path, serde_json::to_string(&manifest).unwrap()).unwrap();

    let err = store.restore("snap", &ws).unwrap_err();
    assert!(format!("{err}").contains("plain relative"), "{err}");
    assert!(!base.join("outside.txt").exists());
}

#[test]
fn restore_refuses_a_symlink_destination() {
    let base = tmp("ckpt-symlink");
    let ws = base.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::write(ws.join("evil"), "payload").unwrap();
    let store = CheckpointStore::new(base.join("cp"));
    store.create("snap", &ws).unwrap();

    let outside = base.join("outside.txt");
    std::fs::write(&outside, "original").unwrap();

    // Swap the restored file for a symlink pointing outside.
    std::fs::remove_file(ws.join("evil")).unwrap();
    std::os::unix::fs::symlink(&outside, ws.join("evil")).unwrap();

    let err = store.restore("snap", &ws).unwrap_err();
    assert!(format!("{err}").contains("symlink"), "{err}");
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "original");
}

#[test]
fn a_full_memory_file_refuses_and_asks_to_consolidate() {
    use oscar_tools::memory::{USER_CHAR_LIMIT, used_chars};
    let root = tmp("mem-budget");
    let store = MemoryStore::new(&root);
    let entry = "u".repeat(600);
    store.add(Scope::User, &entry).unwrap();
    store.add(Scope::User, &entry.replace('u', "v")).unwrap();
    let err = store
        .add(Scope::User, &entry.replace('u', "w"))
        .unwrap_err()
        .to_string();
    assert!(
        err.contains("USER.md is full") && err.contains("Consolidate"),
        "{err}"
    );
    let entries = store.load(Scope::User).unwrap();
    assert!(used_chars(&entries) <= USER_CHAR_LIMIT);

    // Growing an entry past the budget is refused; consolidating is not.
    assert!(store.replace(Scope::User, 0, &"u".repeat(900)).is_err());
    store.replace(Scope::User, 0, "short summary").unwrap();
    store.add(Scope::User, "fits again").unwrap();

    // A file grown past its budget by hand still loads whole, says so in
    // the prompt, and can always shrink.
    std::fs::write(
        root.join("USER.md"),
        format!("{}\n\n{}\n", "a".repeat(1000), "b".repeat(1000)),
    )
    .unwrap();
    let rendered = store.render_for_prompt(10_000);
    assert!(rendered.contains("over budget: consolidate"), "{rendered}");
    assert!(
        rendered.contains(&"b".repeat(1000)),
        "never truncated by the budget"
    );
    store.replace(Scope::User, 1, "b-summary").unwrap();
}

/// Started from the folder above Oscar's data (e.g. the home directory), a
/// checkpoint of the workspace leaves Oscar's own data out, whatever the
/// folder is called, so a restore can never overwrite keys or settings.
#[test]
fn a_checkpoint_never_includes_oscars_own_data() {
    let root = oscar_testkit::TempDir::new("ckpt-home");
    let home = root.join("oscar-data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("credentials.env"), "OPENROUTER_API_KEY=sk-secret").unwrap();
    std::fs::write(root.join("notes.txt"), "mine").unwrap();
    let store = oscar_tools::checkpoint::CheckpointStore::new(home.join("checkpoints"));
    assert_eq!(store.create("before", &root).unwrap(), 1, "only notes.txt");
    let manifest = std::fs::read_to_string(home.join("checkpoints/before/manifest.json")).unwrap();
    assert!(manifest.contains("notes.txt"));
    assert!(!manifest.contains("credentials.env"), "{manifest}");
    let _ = std::fs::remove_dir_all(&root);
}

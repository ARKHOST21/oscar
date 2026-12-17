//! `skill_manage` and the user's say: a locked skill is never changed, a
//! pinned one never deleted; every change is in the ledger (rollback
//! undoes it); new skills go to the create folder.

use oscar_core::{Tool, ToolContext};
use oscar_skills::{Flags, Library};
use oscar_tools::skill_manage::SkillManage;
use serde_json::{Value, json};
use std::sync::Arc;

fn root(tag: &str) -> oscar_testkit::TempDir {
    let dir = oscar_testkit::TempDir::new(&format!("skillflags-{tag}"));
    std::fs::create_dir_all(dir.join("user")).unwrap();
    dir
}

fn md(name: &str, line: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: Keeps a test honest.\nauthor: Oscar\n---\n# {name}\n\n## When to Use\n{line}\n"
    )
}

async fn manage(lib: &Arc<Library>, actor: &str, args: Value) -> Result<String, String> {
    SkillManage::new(lib.clone())
        .with_actor(actor)
        .run(args, &ToolContext::new("/tmp"))
        .await
        .map(|o| o.content)
        .map_err(|e| e.to_string())
}

#[tokio::test]
async fn locked_and_pinned_skills_are_refused_and_changes_are_ledgered() {
    let dir = root("flags");
    let lib = Arc::new(Library::new(dir.join("user")));
    manage(
        &lib,
        "agent",
        json!({"action":"create","name":"guarded","content":md("guarded","first")}),
    )
    .await
    .unwrap();
    manage(
        &lib,
        "review",
        json!({"action":"patch","name":"guarded","old":"first","new":"second"}),
    )
    .await
    .unwrap();
    let ledger = oscar_skills::ledger::Ledger::of(&lib);
    let history = ledger.history(Some("guarded"));
    let actions: Vec<(&str, &str)> = history
        .iter()
        .map(|c| (c.action.as_str(), c.actor.as_str()))
        .collect();
    assert_eq!(actions, [("create", "agent"), ("patch", "review")]);
    ledger.rollback(&lib, "guarded", None).unwrap();
    let text = std::fs::read_to_string(dir.join("user/guarded/SKILL.md")).unwrap();
    assert!(text.contains("first") && !text.contains("second"), "{text}");

    lib.set_flags(
        "guarded",
        Flags {
            pinned: true,
            locked: false,
        },
    )
    .unwrap();
    let refused = manage(&lib, "agent", json!({"action":"delete","name":"guarded"}))
        .await
        .unwrap_err();
    assert!(refused.contains("pinned"), "{refused}");
    // Pinned: edits still go through.
    manage(
        &lib,
        "agent",
        json!({"action":"patch","name":"guarded","old":"first","new":"third"}),
    )
    .await
    .unwrap();

    lib.set_flags(
        "guarded",
        Flags {
            pinned: false,
            locked: true,
        },
    )
    .unwrap();
    for args in [
        json!({"action":"edit","name":"guarded","content":md("guarded","x")}),
        json!({"action":"patch","name":"guarded","old":"third","new":"y"}),
        json!({"action":"write_file","name":"guarded","file":"references/a.md","content":"a"}),
        json!({"action":"delete","name":"guarded"}),
    ] {
        let refused = manage(&lib, "review", args).await.unwrap_err();
        assert!(refused.contains("locked"), "{refused}");
    }
    let text = std::fs::read_to_string(dir.join("user/guarded/SKILL.md")).unwrap();
    assert!(text.contains("third"), "unchanged: {text}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn new_skills_go_to_the_create_folder_and_stay_changeable_there() {
    let dir = root("create");
    let lib = Arc::new(Library::new(dir.join("user")).with_create_dir(dir.join("made")));
    manage(
        &lib,
        "agent",
        json!({"action":"create","name":"over-there","content":md("over-there","a")}),
    )
    .await
    .unwrap();
    assert!(dir.join("made/over-there/SKILL.md").is_file());
    manage(
        &lib,
        "agent",
        json!({"action":"patch","name":"over-there","old":"\na\n","new":"\nb\n"}),
    )
    .await
    .unwrap();
    manage(
        &lib,
        "agent",
        json!({"action":"delete","name":"over-there"}),
    )
    .await
    .unwrap();
    assert!(dir.join("user/.archive/over-there/SKILL.md").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

/// What `run` refuses, the tool says before anyone is asked, in the same
/// words; what it would do, it does not refuse.
#[tokio::test]
async fn what_run_refuses_is_refused_before_asking_in_the_same_words() {
    let dir = root("refuses");
    let lib = Arc::new(Library::new(dir.join("user")));
    manage(
        &lib,
        "agent",
        json!({"action":"create","name":"guarded","content":md("guarded","first")}),
    )
    .await
    .unwrap();
    let tool = SkillManage::new(lib.clone());
    let ctx = ToolContext::new("/tmp");
    let edit = json!({"action":"patch","name":"guarded","old":"first","new":"second"});
    assert_eq!(tool.refuses(&edit, &ctx), None, "its own skill");
    assert_eq!(
        tool.refuses(
            &json!({"action":"create","name":"fresh","content":"x"}),
            &ctx
        ),
        None
    );
    assert_eq!(
        tool.refuses(
            &json!({"action":"note","name":"guarded","content":"x"}),
            &ctx
        ),
        None
    );
    lib.set_flags(
        "guarded",
        Flags {
            pinned: true,
            locked: true,
        },
    )
    .unwrap();
    for args in [
        edit.clone(),
        json!({"action":"delete","name":"guarded"}),
        json!({"action":"edit","name":"missing","content":"x"}),
        json!({"action":"rename","name":"guarded"}),
    ] {
        let before = tool
            .refuses(&args, &ctx)
            .unwrap_or_else(|| panic!("{args}"));
        let ran = manage(&lib, "agent", args.clone()).await.unwrap_err();
        assert_eq!(before, ran, "{args}");
    }
}

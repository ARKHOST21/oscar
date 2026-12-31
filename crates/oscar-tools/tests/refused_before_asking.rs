//! Nobody is asked to approve a call the tool would refuse whatever the
//! answer: the gate asks the tool first, and the tool answers with the
//! check it makes when it runs. The approver hears why
//! (`ToolContext::refused_ahead`) and, where it would put the question
//! before a person, refuses instead (the surfaces' approvers in
//! `oscar-cli`). Calls the tool would run carry no such reason.

use async_trait::async_trait;
use oscar_core::tool::Registry;
use oscar_core::{ApprovalPrompt, Approver, Decision, PathGuard, ToolCall, ToolContext};
use oscar_tools::host::HostShell;
use oscar_tools::shell::{Bash, Executor};
use oscar_tools::{EditFile, Patch, WriteFile};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// A person's approver: refuses what the gate says the tool would refuse
/// (as a surface does where a person would be asked), says yes to the
/// rest, and counts the questions that reached the person.
#[derive(Default)]
struct Person(Mutex<Vec<String>>);

#[async_trait]
impl Approver for Person {
    async fn ask(&self, prompt: &ApprovalPrompt) -> Decision {
        self.0.lock().unwrap().push(prompt.detail.clone());
        Decision::Allow
    }
    async fn ask_in(&self, prompt: &ApprovalPrompt, ctx: &ToolContext) -> Decision {
        match &ctx.refused_ahead {
            Some(why) => Decision::Deny(why.clone()),
            None => self.ask(prompt).await,
        }
    }
}

impl Person {
    fn asked(&self) -> usize {
        self.0.lock().unwrap().len()
    }
}

/// A workspace and an Oscar home beside it.
fn dirs(tag: &str) -> (oscar_testkit::TempDir, PathBuf, PathBuf) {
    let root = oscar_testkit::TempDir::new(&format!("refused-before-asking-{tag}"));
    let ws = root.join("ws");
    let home = root.join("oscar-home");
    std::fs::create_dir_all(&ws).unwrap();
    std::fs::create_dir_all(home.join("logs")).unwrap();
    (root, ws, home)
}

fn call(tool: &str, arguments: Value) -> ToolCall {
    ToolCall {
        id: "1".into(),
        name: tool.into(),
        arguments,
    }
}

fn ctx(ws: &Path, home: &Path) -> ToolContext {
    ToolContext::new(ws).with_paths(PathGuard::for_home(home))
}

/// What the gate makes of `call`: `Err(why)` when it was refused.
async fn gate(
    tools: &Registry,
    person: &Person,
    call: &ToolCall,
    ctx: &ToolContext,
) -> Result<(), String> {
    oscar_core::gate::authorize(tools, person, call, ctx)
        .await
        .map_err(|r| {
            assert!(r.is_denial(), "{}", r.message);
            r.message
                .strip_prefix("denied: ")
                .unwrap_or(&r.message)
                .to_string()
        })
}

#[tokio::test]
async fn a_change_to_oscars_own_settings_is_refused_without_asking() {
    let (_root, ws, home) = dirs("settings");
    let tools = Registry::new().with(Bash::with_executor(Executor::Host(HostShell::new(
        &ws,
        vec![home.clone()],
        None,
    ))));
    let person = Person::default();
    let ctx = ctx(&ws, &home);
    // The binary refuses the change in a tool shell, so the question could
    // only end in a refusal: alone, with a look at what it did, or beside
    // other work (which can be run without it).
    for line in [
        "oscar config set approve ask 2>&1; echo \"now: $(oscar config get approve 2>&1)\"",
        "oscar config set approve ask && oscar config get approve && oscar config check",
        "oscar config set approve ask 2>&1 | tail -3",
        "oscar config set approve ask; systemctl restart foo",
    ] {
        let change = call("bash", json!({"command": line}));
        let why = gate(&tools, &person, &change, &ctx).await.unwrap_err();
        assert!(
            why.contains("`oscar config set approve` changes a setting that only a person"),
            "{why}"
        );
        assert!(why.contains("in their own terminal"), "{why}");
    }
    assert_eq!(person.asked(), 0, "nobody was asked");

    // The rest of such a line without the change is asked as ever.
    let rest = call("bash", json!({"command": "systemctl restart foo"}));
    assert_eq!(gate(&tools, &person, &rest, &ctx).await, Ok(()));
    assert_eq!(person.asked(), 1);

    // The user's own shell carries no marker: its commands change the
    // settings, so they are asked, not refused.
    let users = Registry::new().with(Bash::with_executor(Executor::Host(
        HostShell::new(&ws, vec![home.clone()], None).as_users_own(),
    )));
    let own = call("bash", json!({"command": "oscar config set approve ask"}));
    assert_eq!(gate(&users, &person, &own, &ctx).await, Ok(()));
    assert_eq!(person.asked(), 2);
}

#[tokio::test]
async fn a_command_that_names_oscars_home_is_refused_without_asking() {
    let (_root, ws, home) = dirs("home");
    let tools = Registry::new().with(Bash::with_executor(Executor::Host(HostShell::new(
        &ws,
        vec![home.clone()],
        None,
    ))));
    let person = Person::default();
    let ctx = ctx(&ws, &home);
    // Dangerous, so asked in every mode: and refused when it runs.
    let wipe = call(
        "bash",
        json!({"command": format!("rm -rf {}/logs", home.display())}),
    );
    let why = gate(&tools, &person, &wipe, &ctx).await.unwrap_err();
    assert!(
        why.starts_with("refusing to run: the command names ") && why.contains("Oscar's own data"),
        "{why}"
    );
    assert_eq!(person.asked(), 0);
    assert!(home.join("logs").is_dir(), "nothing ran");
    // The same command elsewhere is asked.
    std::fs::create_dir_all(ws.join("build")).unwrap();
    let elsewhere = call(
        "bash",
        json!({"command": format!("rm -rf {}/build", ws.display())}),
    );
    assert_eq!(gate(&tools, &person, &elsewhere, &ctx).await, Ok(()));
    assert_eq!(person.asked(), 1);
}

#[tokio::test]
async fn a_file_the_file_tools_may_not_write_is_refused_without_asking() {
    let (_root, ws, home) = dirs("files");
    std::fs::create_dir_all(ws.join(".git/hooks")).unwrap();
    std::fs::write(ws.join("notes.txt"), "old\n").unwrap();
    let tools = Registry::new().with(WriteFile).with(EditFile).with(Patch);
    let person = Person::default();
    let ctx = ctx(&ws, &home);
    let refused = [
        call(
            "write_file",
            json!({"path": ".git/hooks/pre-commit", "content": "#!/bin/sh\n"}),
        ),
        call(
            "write_file",
            json!({"path": "notes.txt", "content": "key <redacted:api_key>"}),
        ),
        call(
            "edit_file",
            json!({"path": ".git/config", "old": "a", "new": "b"}),
        ),
        call(
            "patch",
            json!({"patch": "*** Begin Patch\n*** Add File: .git/hooks/post-merge\n+x\n*** End Patch"}),
        ),
    ];
    for c in &refused {
        let why = gate(&tools, &person, c, &ctx).await.unwrap_err();
        assert!(
            why.contains("refusing to write inside .git")
                || why.contains("refusing to edit inside .git")
                || why.contains("refusing to write a masked secret"),
            "{why}"
        );
    }
    assert_eq!(person.asked(), 0);
    // An ordinary write is asked.
    let fine = call(
        "write_file",
        json!({"path": "notes.txt", "content": "new\n"}),
    );
    assert_eq!(gate(&tools, &person, &fine, &ctx).await, Ok(()));
    let edit = call(
        "edit_file",
        json!({"path": "notes.txt", "old": "old", "new": "new"}),
    );
    assert_eq!(gate(&tools, &person, &edit, &ctx).await, Ok(()));
    assert_eq!(person.asked(), 2);
}

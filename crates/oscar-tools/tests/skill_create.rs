use oscar_core::{Tool, ToolContext};
use oscar_tools::SkillCreate;
use serde_json::json;

#[tokio::test]
async fn skill_create_only_writes_a_proposal() {
    let dir = oscar_testkit::TempDir::new("skillcreate");
    let home = dir.join("home");
    let skills = home.join("skills");

    let tool = SkillCreate::new(oscar_learn::ProposalStore::new(skills.join(".proposals")));
    let ctx = ToolContext::new(&dir);
    let out = tool
        .run(
            json!({
                "name":"demo-skill",
                "description":"Demonstrate the skill format.",
                "body":"## When to Use\n- testing\n"
            }),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!out.is_error, "{}", out.content);

    // No skill exists yet.
    assert!(!skills.join("demo-skill").exists());
    let proposals = oscar_learn::ProposalStore::new(skills.join(".proposals"));
    let list = proposals.list().unwrap();
    assert_eq!(list.len(), 1);

    // Accepting is what writes it.
    proposals
        .accept(&list[0].id, &oscar_skills::Library::new(&skills))
        .unwrap();
    assert!(skills.join("demo-skill/SKILL.md").exists());
}

#[tokio::test]
async fn skill_view_reads_files_inside_the_skill_and_nowhere_else() {
    use oscar_core::Tool;
    let root = oscar_testkit::TempDir::new("skillfile");
    let skill = root.join("skills/demo");
    std::fs::create_dir_all(skill.join("references")).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: demo\ndescription: Show how skill files load.\nversion: 1.0.0\nauthor: Oscar\n---\n# Demo\nbody\n",
    )
    .unwrap();
    std::fs::write(skill.join("references/guide.md"), "the guide").unwrap();
    std::fs::write(root.join("secret.txt"), "outside").unwrap();
    std::os::unix::fs::symlink(root.join("secret.txt"), skill.join("references/escape.md"))
        .unwrap();
    let tool = oscar_tools::SkillView::new(std::sync::Arc::new(oscar_skills::Library::new(
        root.join("skills"),
    )));
    let ctx = oscar_core::ToolContext::new(&root);

    let main = tool
        .run(serde_json::json!({"name": "demo"}), &ctx)
        .await
        .unwrap();
    assert!(
        main.content.contains("references/guide.md"),
        "{}",
        main.content
    );
    let guide = tool
        .run(
            serde_json::json!({"name": "demo", "file": "references/guide.md"}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(guide.content, "the guide");
    for bad in [
        "../../secret.txt",
        "/etc/passwd",
        "references/escape.md",
        "nope.md",
    ] {
        let out = tool
            .run(serde_json::json!({"name": "demo", "file": bad}), &ctx)
            .await
            .unwrap();
        assert!(out.is_error, "{bad} must be refused: {}", out.content);
        assert!(!out.content.contains("outside"), "{bad}");
    }
}

#[tokio::test]
async fn skill_view_names_the_folder_in_host_mode_only() {
    use oscar_core::{Reach, Tool, ToolContext};
    let root = oscar_testkit::TempDir::new("skill-folder");
    let dir = root.join("skills/demo");
    std::fs::create_dir_all(dir.join("scripts")).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        "---\nname: demo\ndescription: Demonstrate a skill folder.\n---\n\n# Demo\nRun the script.\n",
    )
    .unwrap();
    std::fs::write(dir.join("scripts/run.py"), "print(1)\n").unwrap();
    let tool = oscar_tools::SkillView::new(std::sync::Arc::new(oscar_skills::Library::new(
        root.join("skills"),
    )));

    let host = ToolContext::new(&root).with_reach(Reach::Host {
        protected: vec![],
        readable: vec![],
    });
    let out = tool
        .run(serde_json::json!({"name": "demo"}), &host)
        .await
        .unwrap();
    assert!(out.content.contains("Skill folder:"), "{}", out.content);
    assert!(out.content.contains("scripts/run.py"));

    let sandbox = ToolContext::new(&root);
    let out = tool
        .run(serde_json::json!({"name": "demo"}), &sandbox)
        .await
        .unwrap();
    assert!(
        !out.content.contains("Skill folder:"),
        "the sandbox cannot see it"
    );
}

#[tokio::test]
async fn skill_create_refuses_what_no_one_could_accept() {
    let dir = oscar_testkit::TempDir::new("skillcreate-private");
    let skills = dir.join("home/skills");
    let tool = SkillCreate::new(oscar_learn::ProposalStore::new(skills.join(".proposals")));
    let out = tool
        .run(
            json!({
                "name": "deploy-keys",
                "description": "Deploy with the right key.",
                "body": "## When to Use\n- deploys\n\nUse ghp_abcdefghijklmnopqrstuvwx for the API.\n"
            }),
            &ToolContext::new(&dir),
        )
        .await
        .unwrap();
    assert!(out.is_error, "{}", out.content);
    assert!(
        out.content
            .contains("not proposed: the skill contains what looks like a credential"),
        "{}",
        out.content
    );
    assert!(
        !out.content.contains("abcdefghijklmnop"),
        "the key is not repeated"
    );
    let proposals = oscar_learn::ProposalStore::new(skills.join(".proposals"));
    assert!(proposals.list().unwrap().is_empty(), "nothing offered");
}

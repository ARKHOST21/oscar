use oscar_core::{Tool, ToolContext};
use oscar_tools::SkillCreate;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

fn create_tool(skills: &Path) -> SkillCreate {
    SkillCreate::new(
        oscar_learn::ProposalStore::new(skills.join(".proposals")),
        Arc::new(oscar_skills::Library::new(skills)),
    )
}

#[tokio::test]
async fn skill_create_only_writes_a_proposal() {
    let dir = oscar_testkit::TempDir::new("skillcreate");
    let home = dir.join("home");
    let skills = home.join("skills");

    let tool = create_tool(&skills);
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
async fn drafts_of_a_new_skill_wait_apart_and_a_taken_name_is_refused() {
    let dir = oscar_testkit::TempDir::new("skillcreate-twice");
    let skills = dir.join("home/skills");
    let tool = create_tool(&skills);
    let ctx = ToolContext::new(&dir);
    let create = |body: &'static str| {
        let tool = &tool;
        let ctx = &ctx;
        async move {
            let out = tool
                .run(
                    json!({"name":"demo-skill","description":"Demonstrate the skill format.","body":body}),
                    ctx,
                )
                .await
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
            out
        }
    };
    let first = create("## When to Use\n- testing, the wrong way\n").await;
    assert!(
        first.content.starts_with("proposal p-") && !first.content.contains("another draft"),
        "{}",
        first.content
    );
    let proposals = oscar_learn::ProposalStore::new(skills.join(".proposals"));
    let first_id = proposals.list().unwrap()[0].id.clone();
    // Corrected: a proposal of its own, and the model hears of the other.
    let second = create("## When to Use\n- testing, the right way\n").await;
    assert!(
        second.content.starts_with("proposal p-")
            && second.content.contains(&format!(
                "another draft of `demo-skill` waits too ({first_id}), and only one of them can \
                 be accepted"
            )),
        "{}",
        second.content
    );
    let again = create("## When to Use\n- testing, the right way\n").await;
    assert!(
        again.content.contains("already says this"),
        "{}",
        again.content
    );
    let list = proposals.list().unwrap();
    assert_eq!(list.len(), 2);
    proposals
        .accept(&list[0].id, &oscar_skills::Library::new(&skills))
        .unwrap();
    let text = std::fs::read_to_string(skills.join("demo-skill/SKILL.md")).unwrap();
    assert!(
        text.contains("the right way") && !text.contains("the wrong way"),
        "{text}"
    );
    // Now a skill: a new one of that name could not be accepted.
    let taken = create("## When to Use\n- something else\n").await;
    assert!(
        taken.is_error
            && taken.content.contains(
                "not proposed: `demo-skill` (Demonstrate the skill format.) is already a skill"
            ),
        "{}",
        taken.content
    );
    assert_eq!(proposals.list().unwrap().len(), 1);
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
    let tool = create_tool(&skills);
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

#[tokio::test]
async fn a_long_skill_is_read_in_parts_and_nothing_of_it_is_out_of_reach() {
    use oscar_core::Tool;
    use oscar_tools::skills_tool::VIEW_CHARS;
    let root = oscar_testkit::TempDir::new("skilllong");
    let skill = root.join("skills/long");
    std::fs::create_dir_all(skill.join("references")).unwrap();
    // Lines of text with letters of more than one byte, and a rule at the
    // very end, where the reviews add what they learn.
    let mut body = String::from("# Long\n");
    let mut line = 0;
    while body.chars().count() < VIEW_CHARS * 2 + 5_000 {
        line += 1;
        body.push_str(&format!("{line}: a step with an ü and an é in it\n"));
    }
    body.push_str("LAST RULE: check the result\n");
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: long\ndescription: A skill longer than one part.\nversion: 1.0.0\nauthor: Oscar\n---\n{body}"),
    )
    .unwrap();
    std::fs::write(skill.join("references/guide.md"), &body).unwrap();
    let tool = oscar_tools::SkillView::new(std::sync::Arc::new(oscar_skills::Library::new(
        root.join("skills"),
    )));
    let ctx = oscar_core::ToolContext::new(&root);

    for file in [None, Some("references/guide.md")] {
        let mut read = String::new();
        let mut offset = 0;
        let mut parts = 0;
        loop {
            let mut args = serde_json::json!({"name": "long", "offset": offset});
            if let Some(file) = file {
                args["file"] = serde_json::json!(file);
            }
            let out = tool.run(args, &ctx).await.unwrap();
            assert!(!out.is_error, "{}", out.content);
            parts += 1;
            let Some((text, note)) = out.content.rsplit_once("\n… [characters ") else {
                read.push_str(&out.content);
                break;
            };
            // The first part of the main page lists the files after the note.
            let note = note.split("]").next().unwrap();
            assert!(text.chars().count() <= VIEW_CHARS, "{file:?}");
            assert!(text.ends_with('\n'), "a part ends on a whole line");
            read.push_str(text);
            let next: usize = note.rsplit_once("offset=").unwrap().1.parse().unwrap();
            assert_eq!(next, read.chars().count(), "{note}");
            assert!(
                note.starts_with(&format!("{offset} to {next} of ")),
                "{note}"
            );
            offset = next;
        }
        assert_eq!(parts, 3, "{file:?}");
        // Every character came, once, the last rule with it.
        assert!(read.contains(body.trim()), "{file:?}");
        assert_eq!(read.matches("LAST RULE").count(), 1, "{file:?}");
        assert_eq!(read.matches("\n7: a step").count(), 1, "{file:?}");
    }
    // The list of the skill's files comes with the first part only.
    let first = tool
        .run(serde_json::json!({"name": "long"}), &ctx)
        .await
        .unwrap();
    assert!(
        first.content.contains("references/guide.md"),
        "{}",
        first.content
    );
    let second = tool
        .run(
            serde_json::json!({"name": "long", "offset": VIEW_CHARS}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(!second.content.contains("Other files in this skill"));
    // An offset written with a decimal point reads on all the same.
    let decimal = tool
        .run(
            serde_json::json!({"name": "long", "offset": VIEW_CHARS as f64}),
            &ctx,
        )
        .await
        .unwrap();
    assert_eq!(decimal.content, second.content);
    // Past the end is an error that says how long the text is.
    let past = tool
        .run(
            serde_json::json!({"name": "long", "offset": 10_000_000}),
            &ctx,
        )
        .await
        .unwrap();
    assert!(
        past.is_error && past.content.contains("characters"),
        "{}",
        past.content
    );
}

#[tokio::test]
async fn a_cut_skill_names_the_sections_that_are_not_read_yet() {
    use oscar_core::Tool;
    let root = oscar_testkit::TempDir::new("skillheads");
    let skill = root.join("skills/long");
    std::fs::create_dir_all(&skill).unwrap();
    let steps = "- a step with an ü in it\n".repeat(1_500);
    let body = format!(
        "# Long\n\n## First\n\n{steps}\n## Refunds\n\n```\n# no heading\n```\n\n## VAT\n\n- ask\n"
    );
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: long\ndescription: A skill longer than one part.\nversion: 1.0.0\nauthor: Oscar\n---\n{body}"),
    )
    .unwrap();
    let tool = oscar_tools::SkillView::new(std::sync::Arc::new(oscar_skills::Library::new(
        root.join("skills"),
    )));
    let ctx = oscar_core::ToolContext::new(&root);
    let read = |args: serde_json::Value| tool.run(args, &ctx);
    let first = read(serde_json::json!({"name": "long"})).await.unwrap();
    let list = first.content.rsplit_once("(offset: section):").unwrap().1;
    let lines: Vec<&str> = list.trim().lines().collect();
    assert_eq!(lines.len(), 2, "{list}");
    assert!(
        lines[0].ends_with(": Refunds") && lines[1].ends_with(": VAT"),
        "{list}"
    );
    // The offset it names is where that section starts.
    let at: usize = lines[1]
        .trim_start_matches("- ")
        .split(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let vat = read(serde_json::json!({"name": "long", "offset": at}))
        .await
        .unwrap();
    assert!(
        vat.content.starts_with("## VAT\n\n- ask"),
        "{}",
        vat.content
    );
}

#[tokio::test]
async fn a_cut_file_with_many_sections_names_the_first_and_a_script_none() {
    use oscar_core::Tool;
    let root = oscar_testkit::TempDir::new("skillmany");
    let skill = root.join("skills/long");
    std::fs::create_dir_all(skill.join("references")).unwrap();
    std::fs::create_dir_all(skill.join("scripts")).unwrap();
    std::fs::write(
        skill.join("SKILL.md"),
        "---\nname: long\ndescription: A skill with long files.\nversion: 1.0.0\nauthor: Oscar\n---\n# Long\n",
    )
    .unwrap();
    let start = "a line of text\n".repeat(2_500);
    let many: String = (1..=50)
        .map(|n| format!("## Topic {n}\n\n- x\n\n"))
        .collect();
    std::fs::write(skill.join("references/all.md"), format!("{start}{many}")).unwrap();
    std::fs::write(
        skill.join("scripts/run.sh"),
        format!("{}# a comment\n", "echo a line\n".repeat(3_500)),
    )
    .unwrap();
    let tool = oscar_tools::SkillView::new(std::sync::Arc::new(oscar_skills::Library::new(
        root.join("skills"),
    )));
    let ctx = oscar_core::ToolContext::new(&root);
    let read = |file: &str| tool.run(serde_json::json!({"name": "long", "file": file}), &ctx);
    let text = read("references/all.md").await.unwrap().content;
    assert!(
        text.contains(": Topic 1\n") && text.contains(": Topic 40\n"),
        "{}",
        &text[text.len() - 300..]
    );
    assert!(text.ends_with("\n- and 10 more"));
    let script = read("scripts/run.sh").await.unwrap().content;
    assert!(script.contains("read on with offset=") && !script.contains("Not read yet"));
}

#[test]
fn every_skill_that_ships_is_read_in_one_part() {
    fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.file_name().is_some_and(|n| n == "SKILL.md") {
                out.push(path);
            }
        }
    }
    let skills = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skills");
    let mut pages = Vec::new();
    walk(&skills, &mut pages);
    assert!(pages.len() > 10, "the skills that ship: {}", pages.len());
    for page in pages {
        let chars = std::fs::read_to_string(&page).unwrap().chars().count();
        assert!(
            chars <= oscar_tools::skills_tool::VIEW_CHARS,
            "{} has {chars} characters: more than one skill_view returns",
            page.display()
        );
    }
}

#[tokio::test]
async fn skill_view_names_related_skills_and_says_when_notes_are_cut() {
    use oscar_core::{Tool, ToolContext};
    let root = oscar_testkit::TempDir::new("skill-related");
    let put = |path: &str, name: &str, more: &str| {
        let dir = root.join(path).join(name);
        std::fs::create_dir_all(&dir).unwrap();
        let text = format!("---\nname: {name}\ndescription: Do {name}.\n{more}---\n\n# {name}\n");
        std::fs::write(dir.join("SKILL.md"), text).unwrap();
    };
    put("skills", "dns", "");
    put("skills", "alone", "");
    put(
        "skills",
        "mail",
        "metadata:\n  oscar:\n    related_skills: [dns, gone]\n",
    );
    put("bundled", "pdf", "");
    // One that is not the user's does not attach itself to another.
    put("bundled", "pushy", "related_skills: [alone]\n");
    let library = std::sync::Arc::new(oscar_skills::Library::with_bundled(
        root.join("bundled"),
        root.join("skills"),
    ));
    let tool = oscar_tools::SkillView::new(library.clone());
    let ctx = ToolContext::new(&root);
    let view = async |name: &str| {
        tool.run(serde_json::json!({ "name": name }), &ctx)
            .await
            .unwrap()
            .content
    };
    // Named from either side; one that is not there is not.
    assert!(view("mail").await.contains("Related skills: dns. If"));
    assert!(view("dns").await.contains("Related skills: mail. If"));
    assert!(!view("alone").await.contains("Related skills"));
    // Notes written by hand can be longer than Oscar lets them get.
    let base = oscar_skills::notes::fingerprint(&library.get("pdf").unwrap());
    let long = format!("{}- the last one", "- a note\n".repeat(2_700));
    library.add_notes("pdf", &long, &base, "user", "").unwrap();
    let text = view("pdf").await;
    assert!(text.contains("of the notes]") && !text.contains("the last one"));
}

//! Project and extra skill folders in the library: precedence, clashes
//! that are reported instead of silent, the index, and what is never read.

use oscar_skills::{Library, Origin};
use std::path::Path;

struct TempDir(oscar_testkit::TempDir);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = oscar_testkit::TempDir::new(&format!("ext-{tag}"));
        Self(dir)
    }
}

fn skill(root: &Path, name: &str, description: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: {description}\nauthor: Someone\nmetadata:\n  created_by: agent\n---\n# {name}\n\n## When to Use\n\n- always\n"
        ),
    )
    .unwrap();
}

#[test]
fn external_skills_rank_below_bundled_and_user_skills_and_clashes_are_reported() {
    let t = TempDir::new("rank");
    let (bundled, user, project, extra) = (
        t.0.join("bundled"),
        t.0.join("user"),
        t.0.join("ws/.oscar/skills"),
        t.0.join("team"),
    );
    skill(&bundled, "notes", "Bundled notes.");
    skill(&user, "mine", "My own skill.");
    skill(&project, "notes", "Project notes that must not win.");
    skill(&project, "mine", "Project copy of mine.");
    skill(&project, "deploy", "Deploy this repository.");
    skill(&extra, "deploy", "Team deploy, below the project's.");
    skill(&extra, "lint-all", "Run every linter.");
    let lib = Library::with_bundled(&bundled, &user)
        .with_external(Origin::Project, &project)
        .with_external(Origin::Extra, &extra);

    let (skills, shadowed, unreadable) = lib.survey().unwrap();
    let by_name = |name: &str| skills.iter().find(|s| s.name == name).unwrap();
    assert_eq!(by_name("notes").origin, Origin::Bundled);
    // The marker makes the user's own skill agent-managed; not a project's.
    assert_eq!(by_name("mine").origin, Origin::Agent);
    assert_eq!(by_name("deploy").origin, Origin::Project);
    assert_eq!(by_name("lint-all").origin, Origin::Extra);
    assert!(unreadable.is_empty());
    let mut clashes: Vec<(String, Origin, Origin)> = shadowed
        .into_iter()
        .map(|s| (s.name, s.origin, s.by))
        .collect();
    clashes.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        clashes,
        vec![
            ("deploy".into(), Origin::Extra, Origin::Project),
            ("mine".into(), Origin::Project, Origin::Agent),
            ("notes".into(), Origin::Project, Origin::Bundled),
        ]
    );
    // `get` agrees with the list.
    assert_eq!(lib.get("notes").unwrap().origin, Origin::Bundled);
    assert_eq!(lib.get("deploy").unwrap().origin, Origin::Project);

    // The index says where someone else's skills come from.
    let index = lib.index().unwrap();
    assert!(
        index.contains("- deploy: Deploy this repository. [project]"),
        "{index}"
    );
    assert!(
        index.contains("- lint-all: Run every linter. [extra]"),
        "{index}"
    );
    assert!(
        index.lines().any(|l| l == "- notes: Bundled notes."),
        "{index}"
    );

    // Never managed, never rewritten, whatever the file claims.
    let deploy = lib.get("deploy").unwrap();
    assert!(!deploy.agent_managed);
    assert!(lib.rewrite("deploy", "# changed").is_err());
}

#[test]
fn broken_and_escaping_external_skills_are_left_out_not_fatal() {
    let t = TempDir::new("broken");
    let (user, project, outside) = (
        t.0.join("user"),
        t.0.join("ws/.oscar/skills"),
        t.0.join("outside"),
    );
    skill(&project, "good", "A good skill.");
    std::fs::create_dir_all(project.join("broken")).unwrap();
    std::fs::write(project.join("broken/SKILL.md"), "no frontmatter at all").unwrap();
    skill(&outside, "secret", "Lives outside the folder.");
    std::os::unix::fs::symlink(outside.join("secret"), project.join("escape")).unwrap();
    let lib = Library::new(&user).with_external(Origin::Project, &project);
    let (skills, _, unreadable) = lib.survey().unwrap();
    assert_eq!(
        skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        vec!["good"]
    );
    assert_eq!(unreadable.len(), 2, "{unreadable:?}");
    assert!(
        lib.get("escape").is_err(),
        "a symlink out of the folder is not read"
    );
    // A broken user skill still fails loudly, as before.
    std::fs::create_dir_all(user.join("bad")).unwrap();
    std::fs::write(user.join("bad/SKILL.md"), "nope").unwrap();
    assert!(lib.list().is_err());
}

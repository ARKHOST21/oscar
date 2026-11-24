//! Skills the owner turned off (`skills_disabled`): still listed and kept on
//! disk, but left out of the index and refused when loaded.

use oscar_skills::Library;
use std::path::Path;

fn skill(root: &Path, name: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: about {name}\n---\n# {name}\n\nBody.\n"),
    )
    .unwrap();
}

#[test]
fn a_disabled_skill_is_listed_but_not_indexed_or_loaded() {
    let root = oscar_testkit::TempDir::new("skills-off");
    skill(&root, "alpha");
    skill(&root, "beta");
    let lib = Library::new(&root).with_disabled(vec!["beta".into()]);
    assert!(lib.is_disabled("beta") && !lib.is_disabled("alpha"));
    let names: Vec<String> = lib.list().unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(names, vec!["alpha", "beta"], "still listed");
    let index = lib.index().unwrap();
    assert!(
        index.contains("alpha") && !index.contains("beta"),
        "{index}"
    );
    assert!(lib.get("beta").is_ok(), "still readable for the owner");
    let err = lib.get_enabled("beta").unwrap_err().to_string();
    assert!(err.contains("turned off"), "{err}");
    assert!(lib.get_enabled("alpha").is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

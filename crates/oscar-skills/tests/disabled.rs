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

fn skill_with(root: &Path, name: &str, extra: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: about {name}\n{extra}---\n# {name}\n\nBody.\n"),
    )
    .unwrap();
}

/// `skills_disabled_<surface>`: off on that surface only. The index there
/// leaves it out and loading it there is refused, naming the setting;
/// every other surface, and a view of no surface, still has it.
#[test]
fn a_skill_off_on_one_surface_is_only_left_out_there() {
    use oscar_skills::{Off, View};
    let root = oscar_testkit::TempDir::new("skills-off-surface");
    skill(&root, "alpha");
    skill(&root, "beta");
    let lib = Library::new(&root).with_disabled_on("telegram", vec!["beta".into()]);
    let on = |surface: &str| lib.index_in(&View::here().on(surface)).unwrap();
    assert!(!on("telegram").contains("beta"), "{}", on("telegram"));
    assert!(on("telegram").contains("alpha"));
    assert!(on("matrix").contains("beta") && on("tui").contains("beta"));
    assert!(
        lib.index().unwrap().contains("beta"),
        "no surface: everywhere's list only"
    );

    let telegram = Library::new(&root)
        .with_disabled_on("telegram", vec!["beta".into()])
        .on_surface(Some("telegram"));
    let err = telegram.get_enabled("beta").unwrap_err().to_string();
    assert!(err.contains("skills_disabled_telegram"), "{err}");
    assert!(telegram.is_disabled("beta") && !telegram.is_disabled("alpha"));
    let matrix = Library::new(&root)
        .with_disabled_on("telegram", vec!["beta".into()])
        .on_surface(Some("matrix"));
    assert!(matrix.get_enabled("beta").is_ok());
    assert_eq!(
        lib.disabled_where("beta"),
        Off {
            everywhere: false,
            surfaces: vec!["telegram".into()]
        }
    );
    assert!(!lib.disabled_where("alpha").any());
    let _ = std::fs::remove_dir_all(&root);
}

/// Off everywhere is off on every surface too, whatever a surface's own
/// list says; the refusal names the list for everywhere.
#[test]
fn off_everywhere_holds_on_every_surface() {
    use oscar_skills::View;
    let root = oscar_testkit::TempDir::new("skills-off-everywhere");
    skill(&root, "beta");
    let lib = Library::new(&root)
        .with_disabled(vec!["beta".into()])
        .with_disabled_on("tui", vec![])
        .on_surface(Some("tui"));
    for surface in ["tui", "telegram", "cli"] {
        assert!(
            !lib.index_in(&View::here().on(surface))
                .unwrap()
                .contains("beta"),
            "{surface}"
        );
    }
    let err = lib.get_enabled("beta").unwrap_err().to_string();
    assert!(err.contains("(skills_disabled)"), "{err}");
    let _ = std::fs::remove_dir_all(&root);
}

/// `oscar-agent` is how Oscar knows itself: no list turns it off.
#[test]
fn the_essential_skill_is_never_off() {
    use oscar_skills::View;
    let root = oscar_testkit::TempDir::new("skills-off-essential");
    skill(&root, "oscar-agent");
    let lib = Library::new(&root)
        .with_disabled(vec!["oscar-agent".into()])
        .with_disabled_on("tui", vec!["oscar-agent".into()])
        .on_surface(Some("tui"));
    assert!(!lib.is_disabled("oscar-agent"));
    assert!(!lib.is_disabled_on("oscar-agent", Some("tui")));
    assert!(!lib.disabled_where("oscar-agent").any());
    assert!(
        lib.index_in(&View::here().on("tui"))
            .unwrap()
            .contains("oscar-agent")
    );
    assert!(lib.get_enabled("oscar-agent").is_ok());
    let _ = std::fs::remove_dir_all(&root);
}

/// A skill's category: its frontmatter's (top level or under `metadata`),
/// else the repository folder of a bundled skill, else `other`.
#[test]
fn categories_come_from_the_frontmatter_or_the_bundled_folder() {
    use oscar_skills::bundled;
    let root = oscar_testkit::TempDir::new("skills-categories");
    let shipped = oscar_testkit::TempDir::new("skills-categories-bundled");
    skill_with(&root, "notes", "category: Writing\n");
    skill_with(
        &root,
        "deploy",
        "metadata:\n  category: devops\n  tags: [ssh]\n",
    );
    skill(&root, "plain");
    // A bundled skill this binary ships in `productivity/pdf`.
    skill(&shipped, "pdf");
    let lib = Library::with_bundled(&shipped, &root);
    let category = |name: &str| lib.category(&lib.get(name).unwrap());
    assert_eq!(category("notes"), "writing");
    assert_eq!(category("deploy"), "devops");
    assert_eq!(category("plain"), "other");
    assert_eq!(category("pdf"), "productivity");

    let files: &[(&str, &[u8])] = &[
        ("research/arxiv/SKILL.md", b""),
        ("research/arxiv/scripts/x.py", b""),
        ("top/SKILL.md", b""),
    ];
    assert_eq!(bundled::category_in(files, "arxiv"), Some("research"));
    assert_eq!(bundled::category_in(files, "top"), None);
    assert_eq!(bundled::category_in(files, "missing"), None);
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_dir_all(&shipped);
}

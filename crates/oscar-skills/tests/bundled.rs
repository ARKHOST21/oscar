//! Bundled skills: installed and updated without overwriting the user's
//! edits; every skill shipped in the binary passes the lint.

use oscar_skills::bundled::{MANIFEST, Shipped, group, shipped, sync_from};
use oscar_skills::{Origin, Severity, lint, parse};
use std::path::PathBuf;

fn dest(tag: &str) -> oscar_testkit::TempPath {
    oscar_testkit::TempPath::new(&format!("bundled-{tag}"), "skills")
}

fn skill<'a>(name: &str, body: &'a [u8]) -> Shipped<'a> {
    Shipped {
        name: name.into(),
        files: vec![("SKILL.md".into(), body)],
    }
}

#[test]
fn new_skills_install_unchanged_copies_update_and_edits_are_kept() {
    let d = dest("rules");
    let v1 = [skill("alpha", b"v1"), skill("beta", b"v1")];
    let r = sync_from(&v1, &d).unwrap();
    assert_eq!(r.installed, vec!["alpha", "beta"]);
    assert!(
        std::fs::read_to_string(d.join(MANIFEST))
            .unwrap()
            .contains("alpha:")
    );

    // The user edits beta; a release changes both.
    std::fs::write(d.join("beta/SKILL.md"), "my own version").unwrap();
    let v2 = [skill("alpha", b"v2"), skill("beta", b"v2")];
    let r = sync_from(&v2, &d).unwrap();
    assert_eq!(r.updated, vec!["alpha"]);
    assert_eq!(r.kept_user_changes, vec!["beta"]);
    assert_eq!(
        std::fs::read_to_string(d.join("alpha/SKILL.md")).unwrap(),
        "v2"
    );
    assert_eq!(
        std::fs::read_to_string(d.join("beta/SKILL.md")).unwrap(),
        "my own version"
    );

    // Running again changes nothing.
    let r = sync_from(&v2, &d).unwrap();
    assert!(r.installed.is_empty() && r.updated.is_empty());
}

#[test]
fn deleted_skills_stay_deleted_except_the_essential_one() {
    let d = dest("deleted");
    let v1 = [skill("alpha", b"v1"), skill("oscar-agent", b"v1")];
    sync_from(&v1, &d).unwrap();
    std::fs::remove_dir_all(d.join("alpha")).unwrap();
    std::fs::remove_dir_all(d.join("oscar-agent")).unwrap();
    let r = sync_from(&v1, &d).unwrap();
    assert_eq!(r.left_deleted, vec!["alpha"]);
    assert_eq!(
        r.installed,
        vec!["oscar-agent"],
        "essential: always restored"
    );
    assert!(!d.join("alpha").exists());
    assert!(d.join("oscar-agent/SKILL.md").exists());
}

#[test]
fn a_skill_no_longer_shipped_is_forgotten_once_its_copy_is_gone() {
    let d = dest("removed");
    sync_from(&[skill("alpha", b"v1"), skill("old", b"v1")], &d).unwrap();
    sync_from(&[skill("alpha", b"v1")], &d).unwrap();
    assert!(
        std::fs::read_to_string(d.join(MANIFEST))
            .unwrap()
            .contains("old:"),
        "copy still there"
    );
    std::fs::remove_dir_all(d.join("old")).unwrap();
    sync_from(&[skill("alpha", b"v1")], &d).unwrap();
    assert!(
        !std::fs::read_to_string(d.join(MANIFEST))
            .unwrap()
            .contains("old:")
    );
}

#[test]
fn a_directory_oscar_never_installed_is_not_touched() {
    let d = dest("foreign");
    std::fs::create_dir_all(d.join("alpha")).unwrap();
    std::fs::write(d.join("alpha/SKILL.md"), "someone else's").unwrap();
    let r = sync_from(&[skill("alpha", b"v1")], &d).unwrap();
    assert_eq!(r.kept_user_changes, vec!["alpha"]);
    assert_eq!(
        std::fs::read_to_string(d.join("alpha/SKILL.md")).unwrap(),
        "someone else's"
    );
}

#[test]
fn categories_only_organise_the_repository() {
    let files: [(&str, &[u8]); 3] = [
        ("dev/debugging/SKILL.md", b"a"),
        ("dev/debugging/references/notes.md", b"b"),
        ("oscar/oscar-agent/SKILL.md", b"c"),
    ];
    let skills = group(&files);
    assert_eq!(skills.len(), 2);
    let debugging = skills.iter().find(|s| s.name == "debugging").unwrap();
    let rels: Vec<&str> = debugging.files.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(rels, vec!["SKILL.md", "references/notes.md"]);
}

/// Every skill in the binary must pass the lint (failures, not warnings),
/// and none may be named twice or mention another agent project.
#[test]
fn every_shipped_skill_passes_the_lint() {
    let skills = shipped();
    assert!(
        skills.iter().any(|s| s.name == "oscar-agent"),
        "oscar-agent is shipped"
    );
    let mut names = std::collections::BTreeSet::new();
    for s in &skills {
        assert!(
            names.insert(s.name.clone()),
            "skill name used twice: {}",
            s.name
        );
        let (_, body) = s.files.iter().find(|(p, _)| p == "SKILL.md").unwrap();
        let text = std::str::from_utf8(body).unwrap();
        let parsed = parse(
            text,
            &PathBuf::from(format!("skills/{}/SKILL.md", s.name)),
            Origin::Bundled,
        )
        .unwrap_or_else(|e| panic!("{}: {e}", s.name));
        assert_eq!(
            parsed.name, s.name,
            "frontmatter name matches the directory"
        );
        let failures: Vec<String> = lint(&parsed)
            .into_iter()
            .filter(|l| l.severity == Severity::Fail)
            .map(|l| format!("{}: {}", l.field, l.message))
            .collect();
        assert!(failures.is_empty(), "{}: {failures:?}", s.name);
        for (path, bytes) in &s.files {
            let lower = String::from_utf8_lossy(bytes).to_lowercase();
            assert!(
                !lower.contains("hermes"),
                "{}/{path} mentions another agent",
                s.name
            );
        }
    }
}

/// The oscar-agent routing table points at references that ship with it:
/// the user documentation in docs/ is embedded as those references.
#[test]
fn oscar_agent_references_are_the_shipped_documentation() {
    let skills = shipped();
    let agent = skills.iter().find(|s| s.name == "oscar-agent").unwrap();
    let files: Vec<&str> = agent.files.iter().map(|(p, _)| p.as_str()).collect();
    let (_, body) = agent.files.iter().find(|(p, _)| p == "SKILL.md").unwrap();
    let body = std::str::from_utf8(body).unwrap();
    let mut referenced = 0;
    for part in body.split('`') {
        if part.starts_with("references/") && part.ends_with(".md") {
            referenced += 1;
            assert!(
                files.contains(&part),
                "{part} is routed to but not shipped: {files:?}"
            );
        }
    }
    assert!(
        referenced >= 8,
        "routing table found {referenced} references"
    );
    assert!(files.contains(&"references/harness.md"));
}

#[test]
fn byte_code_caches_from_running_scripts_are_not_edits() {
    let d = dest("pycache");
    sync_from(&[skill("gamma", b"v1")], &d).unwrap();
    // A script ran in place and Python left its cache behind.
    std::fs::create_dir_all(d.join("gamma/scripts/__pycache__")).unwrap();
    std::fs::write(
        d.join("gamma/scripts/__pycache__/x.cpython-313.pyc"),
        b"\0\x01",
    )
    .unwrap();
    std::fs::write(d.join("gamma/scripts/old.pyc"), b"\0").unwrap();
    let r = sync_from(&[skill("gamma", b"v2")], &d).unwrap();
    assert_eq!(r.updated, vec!["gamma"], "still updated: {r:?}");
    assert_eq!(
        std::fs::read_to_string(d.join("gamma/SKILL.md")).unwrap(),
        "v2"
    );
}

#[test]
fn processes_starting_together_after_an_update_leave_no_skill_marked_edited() {
    let d = dest("together");
    let names: Vec<String> = (0..12).map(|i| format!("skill{i}")).collect();
    let v1: Vec<Shipped> = names.iter().map(|n| skill(n, b"v1")).collect();
    sync_from(&v1, &d).unwrap();
    std::thread::scope(|s| {
        for _ in 0..6 {
            s.spawn(|| {
                let v2: Vec<Shipped> = names.iter().map(|n| skill(n, b"v2")).collect();
                sync_from(&v2, &d).unwrap();
            });
        }
    });
    let v2: Vec<Shipped> = names.iter().map(|n| skill(n, b"v2")).collect();
    let r = sync_from(&v2, &d).unwrap();
    assert!(r.kept_user_changes.is_empty(), "{:?}", r.kept_user_changes);
    let v3: Vec<Shipped> = names.iter().map(|n| skill(n, b"v3")).collect();
    assert_eq!(sync_from(&v3, &d).unwrap().updated.len(), names.len());
}

#[test]
fn a_copy_that_is_what_ships_is_not_an_edit_whatever_the_record_says() {
    let d = dest("stale-record");
    sync_from(&[skill("alpha", b"v1")], &d).unwrap();
    // A record that does not match the untouched copy (an interrupted sync).
    let manifest = d.join(MANIFEST);
    let text = std::fs::read_to_string(&manifest).unwrap();
    std::fs::write(
        &manifest,
        format!("{}:0000\n", text.split(':').next().unwrap()),
    )
    .unwrap();
    let r = sync_from(&[skill("alpha", b"v1")], &d).unwrap();
    assert!(r.kept_user_changes.is_empty(), "{:?}", r.kept_user_changes);
    let r = sync_from(&[skill("alpha", b"v2")], &d).unwrap();
    assert_eq!(r.updated, vec!["alpha"]);

    // No record at all (the first sync stopped before writing it).
    std::fs::remove_file(&manifest).unwrap();
    let r = sync_from(&[skill("alpha", b"v2")], &d).unwrap();
    assert!(r.kept_user_changes.is_empty(), "{:?}", r.kept_user_changes);
    let r = sync_from(&[skill("alpha", b"v3")], &d).unwrap();
    assert_eq!(r.updated, vec!["alpha"]);
}

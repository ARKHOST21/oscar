//! The full learn → reuse → stale → archive → restore chain.

use chrono::{Duration, Utc};
use oscar_skills::curator::{Config, apply, plan};
use oscar_skills::{Library, Origin, Skill, UsageEntry};
use std::collections::BTreeMap;

fn make() -> Skill {
    Skill {
        name: "read-demo-files".into(),
        description: "Read a demo file and report its contents.".into(),
        version: "0.1.0".into(),
        author: "Oscar".into(),
        platforms: vec![],
        origin: Origin::Agent,
        agent_managed: true,
        pinned: false,
        body: "# Demo\n\n## When to Use\n- reading demos\n".into(),
        path: std::path::PathBuf::new(),
    }
}

fn usage_with_age(days: i64) -> BTreeMap<String, UsageEntry> {
    let mut map = BTreeMap::new();
    map.insert(
        "read-demo-files".into(),
        UsageEntry {
            uses: 4,
            last_used: Some(Utc::now() - Duration::days(days)),
            agent_managed: true,
            stale: false,
            split: None,
        },
    );
    map
}

#[test]
fn wf3_learn_reuse_stale_archive_restore() {
    let dir = oscar_testkit::TempDir::new("wf3");
    let lib = Library::new(dir.join("skills"));

    // 1. learn: the skill exists as an agent-managed skill.
    lib.create(&make()).unwrap();
    assert_eq!(lib.get("read-demo-files").unwrap().origin, Origin::Agent);

    // 2. reuse: using it bumps usage and clears any stale mark.
    lib.record_use("read-demo-files", true);
    lib.set_stale("read-demo-files", true).unwrap();
    lib.record_use("read-demo-files", true);
    let usage = lib.usage().unwrap();
    assert_eq!(usage["read-demo-files"].uses, 2);
    assert!(!usage["read-demo-files"].stale, "use must revive the skill");

    // 3. stale after the threshold.
    let config = Config::default();
    let report = plan(
        &lib.list().unwrap(),
        &usage_with_age(config.stale_after_days),
        &config,
        Utc::now(),
    );
    assert_eq!(report.transitions.len(), 1);
    apply(&lib, &report).unwrap();
    assert!(lib.usage().unwrap()["read-demo-files"].stale);
    assert_eq!(lib.list().unwrap().len(), 1, "stale stays loadable");

    // 4. archive after the longer threshold.
    let report = plan(
        &lib.list().unwrap(),
        &usage_with_age(config.archive_after_days),
        &config,
        Utc::now(),
    );
    apply(&lib, &report).unwrap();
    assert!(lib.list().unwrap().is_empty());
    assert_eq!(lib.archived().unwrap(), vec!["read-demo-files"]);

    // 5. restore: reversible, and the clock resets so it is not re-archived.
    lib.restore("read-demo-files").unwrap();
    lib.touch("read-demo-files").unwrap();
    assert_eq!(lib.list().unwrap().len(), 1);
    let fresh = plan(
        &lib.list().unwrap(),
        &lib.usage().unwrap(),
        &config,
        Utc::now(),
    );
    assert!(
        fresh.transitions.is_empty(),
        "restore did not reset the clock"
    );
}

#[test]
fn a_long_skill_is_looked_at_again_only_when_its_length_changed() {
    let dir = oscar_testkit::TempDir::new("split-seen");
    let lib = Library::new(dir.join("skills"));
    let body = |n: usize| format!("# Mail\n\n{}", "- line\n".repeat(n));
    let mut skill = make();
    skill.name = "mail".into();
    skill.body = body(2_000);
    lib.create(&skill).unwrap();
    let seen = || lib.split_seen(&lib.get("mail").unwrap());
    assert!(!seen());
    lib.mark_split(&lib.get("mail").unwrap()).unwrap();
    assert!(seen());
    lib.rewrite("mail", &body(1_900)).unwrap();
    assert!(seen());
    lib.rewrite("mail", &body(1_400)).unwrap();
    assert!(!seen());
}

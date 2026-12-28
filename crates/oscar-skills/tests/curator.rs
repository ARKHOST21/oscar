use chrono::{Duration, Utc};
use oscar_skills::curator::{Config, State, Transition, apply, plan, should_run};
use oscar_skills::{Library, Skill, UsageEntry};
use std::collections::BTreeMap;

fn skill(name: &str, agent: bool, pinned: bool) -> Skill {
    Skill {
        name: name.into(),
        description: "Search arXiv papers by keyword.".into(),
        version: "0.1.0".into(),
        author: "Oscar".into(),
        platforms: vec![],
        origin: if agent {
            oscar_skills::Origin::Agent
        } else {
            oscar_skills::Origin::User
        },
        agent_managed: agent,
        pinned,
        body: "## When to Use\n- x\n".into(),
        path: "SKILL.md".into(),
    }
}

fn usage(name: &str, days_ago: i64, agent: bool) -> (String, UsageEntry) {
    (
        name.into(),
        UsageEntry {
            uses: 3,
            last_used: Some(Utc::now() - Duration::days(days_ago)),
            agent_managed: agent,
            stale: false,
            split: None,
        },
    )
}

#[test]
fn thresholds_move_active_to_stale_to_archive() {
    let cfg = Config::default();
    let now = Utc::now();
    let skills = vec![
        skill("fresh", true, false),
        skill("old", true, false),
        skill("ancient", true, false),
    ];
    let mut usage_map = BTreeMap::new();
    usage_map.insert(usage("fresh", 1, true).0, usage("fresh", 1, true).1);
    usage_map.insert(usage("old", 15, true).0, usage("old", 15, true).1);
    usage_map.insert(usage("ancient", 31, true).0, usage("ancient", 31, true).1);

    let report = plan(&skills, &usage_map, &cfg, now);
    assert_eq!(
        report.transitions,
        vec![
            Transition::Stale { name: "old".into() },
            Transition::Archive {
                name: "ancient".into()
            },
        ]
    );
}

#[test]
fn pinned_never_transitions_and_unmanaged_is_ignored() {
    let cfg = Config::default();
    let now = Utc::now();
    let skills = vec![skill("pinned", true, true), skill("by-hand", false, false)];
    let mut usage_map = BTreeMap::new();
    usage_map.insert(usage("pinned", 90, true).0, usage("pinned", 90, true).1);
    usage_map.insert(usage("by-hand", 90, false).0, usage("by-hand", 90, false).1);

    let report = plan(&skills, &usage_map, &cfg, now);
    assert!(report.transitions.is_empty(), "{:?}", report.transitions);
    assert_eq!(report.skipped_pinned, vec!["pinned"]);
    assert_eq!(report.skipped_unmanaged, vec!["by-hand"]);
}

#[test]
fn never_used_is_not_stale_evidence() {
    let cfg = Config::default();
    let now = Utc::now();
    let skills = vec![skill("never", true, false)];
    let report = plan(&skills, &BTreeMap::new(), &cfg, now);
    assert!(report.transitions.is_empty());
}

#[test]
fn apply_archives_by_moving_and_stale_is_reversible_by_use() {
    let dir = oscar_testkit::TempDir::new("curator");
    let lib = Library::new(&dir);
    lib.create(&skill("ancient", true, false)).unwrap();
    lib.create(&skill("old", true, false)).unwrap();

    let report = oscar_skills::curator::Report {
        transitions: vec![
            Transition::Stale { name: "old".into() },
            Transition::Archive {
                name: "ancient".into(),
            },
        ],
        skipped_pinned: vec![],
        skipped_unmanaged: vec![],
    };
    let applied = apply(&lib, &report).unwrap();
    assert_eq!(applied.len(), 2);

    assert_eq!(lib.list().unwrap().len(), 1, "ancient should be archived");
    assert_eq!(lib.archived().unwrap(), vec!["ancient".to_string()]);
    assert!(lib.usage().unwrap()["old"].stale);

    lib.record_use("old", true);
    assert!(
        !lib.usage().unwrap()["old"].stale,
        "use should revive a skill"
    );
}

#[test]
fn inactivity_gates_the_run() {
    let cfg = Config::default();
    let now = Utc::now();
    let fresh_state = State::default();

    assert!(!should_run(&fresh_state, &cfg, now, None), "no idle signal");
    assert!(
        !should_run(&fresh_state, &cfg, now, Some(now - Duration::minutes(30))),
        "not idle long enough"
    );
    assert!(should_run(
        &fresh_state,
        &cfg,
        now,
        Some(now - Duration::hours(3))
    ));

    let recent = State {
        last_run_at: Some(now - Duration::hours(2)),
        ..Default::default()
    };
    assert!(
        !should_run(&recent, &cfg, now, Some(now - Duration::hours(3))),
        "ran too recently"
    );
}

#[test]
fn bundled_skills_are_never_curated() {
    let base = oscar_testkit::TempDir::new("curator-bundled");
    let bundled = base.join("bundled");
    let user = base.join("user");
    std::fs::create_dir_all(bundled.join("builtin")).unwrap();
    std::fs::write(
        bundled.join("builtin/SKILL.md"),
        "---\nname: builtin\ndescription: Built-in behaviour.\nversion: 0.1.0\nauthor: Oscar\nmetadata:\n  oscar:\n    created_by: agent\n---\n# Builtin\n\n## When to Use\n- x\n",
    )
    .unwrap();
    let lib = Library::with_bundled(&bundled, &user);

    let mut usage_map = BTreeMap::new();
    let mut entry = usage("builtin", 90, true);
    entry.1.agent_managed = true;
    usage_map.insert(entry.0, entry.1);

    let report = plan(
        &lib.list().unwrap(),
        &usage_map,
        &Config::default(),
        Utc::now(),
    );
    assert!(
        report.transitions.is_empty(),
        "bundled skill was transitioned"
    );
}

#[test]
fn sidecar_flag_cannot_keep_a_skill_managed_after_the_marker_is_removed() {
    let cfg = Config::default();
    let now = Utc::now();
    let mut user_skill = skill("handed-back", false, false);
    user_skill.origin = oscar_skills::Origin::User;
    user_skill.agent_managed = false;

    // The usage sidecar still claims it was agent-managed from before.
    let mut usage_map = BTreeMap::new();
    let (_, mut entry) = usage("handed-back", 90, true);
    entry.agent_managed = true;
    usage_map.insert("handed-back".to_string(), entry);

    let report = plan(&[user_skill], &usage_map, &cfg, now);
    assert!(
        report.transitions.is_empty(),
        "sticky flag still archived it"
    );
    assert_eq!(report.skipped_unmanaged, vec!["handed-back"]);
}

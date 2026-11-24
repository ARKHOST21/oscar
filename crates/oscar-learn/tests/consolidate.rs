use oscar_learn::consolidate::{apply, plan};
use oscar_skills::{Library, Origin, Skill};

fn tmp(name: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("consol-{name}"))
}

fn make(name: &str, desc: &str, body: &str, origin: Origin) -> Skill {
    Skill {
        name: name.into(),
        description: desc.into(),
        version: "0.1.0".into(),
        author: "Oscar".into(),
        platforms: vec![],
        origin,
        agent_managed: origin == Origin::Agent,
        pinned: false,
        body: body.into(),
        path: std::path::PathBuf::new(),
    }
}

#[test]
fn similar_agent_skills_merge_into_the_first_and_archive_the_rest() {
    let dir = tmp("merge");
    let lib = Library::new(dir.join("skills"));
    lib.create(&make(
        "deploy-checklist-staging",
        "Deploy the service with the checklist on staging.",
        "# Staging\n\n## When to Use\n- staging deploys\n",
        Origin::Agent,
    ))
    .unwrap();
    lib.create(&make(
        "deploy-checklist-production",
        "Deploy the service with the checklist on production.",
        "# Production\n\n## When to Use\n- production deploys\n",
        Origin::Agent,
    ))
    .unwrap();

    let clusters = plan(&lib, 0.6);
    assert_eq!(clusters.len(), 1, "{clusters:?}");
    // Alphabetically first survives.
    assert_eq!(clusters[0].target, "deploy-checklist-production");
    assert_eq!(clusters[0].absorbed, vec!["deploy-checklist-staging"]);

    let reports = dir.join("reports");
    let path = apply(&lib, &clusters[0], &reports).unwrap();
    assert!(path.exists());

    let names: Vec<String> = lib.list().unwrap().into_iter().map(|s| s.name).collect();
    assert_eq!(names, vec!["deploy-checklist-production"]);
    assert_eq!(
        lib.archived().unwrap(),
        vec!["deploy-checklist-staging".to_string()]
    );

    let merged = lib.get("deploy-checklist-production").unwrap();
    assert!(merged.body.contains("staging deploys"));
    assert!(
        merged
            .body
            .contains("Absorbed from deploy-checklist-staging")
    );
    assert!(merged.body.contains("staging deploys"));

    let report: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(
        report["absorbed_into"]["deploy-checklist-staging"],
        "deploy-checklist-production"
    );
}

#[test]
fn bundled_and_user_skills_are_never_clustered() {
    let dir = tmp("scoped");
    let bundled = dir.join("bundled");
    let user = dir.join("skills");
    std::fs::create_dir_all(&bundled).unwrap();
    let lib = Library::with_bundled(&bundled, &user);

    lib.create(&make(
        "deploy-a",
        "Deploy the service with the checklist on staging.",
        "## When to Use\n- x\n",
        Origin::User,
    ))
    .unwrap();
    lib.create(&make(
        "deploy-b",
        "Deploy the service with the checklist on production.",
        "## When to Use\n- y\n",
        Origin::Agent,
    ))
    .unwrap();

    assert!(plan(&lib, 0.6).is_empty(), "user skill must not be merged");
}

#[test]
fn journey_shows_states_and_absorbed_edges() {
    let dir = tmp("journey");
    let lib = Library::new(dir.join("skills"));
    lib.create(&make(
        "deploy-checklist-staging",
        "Deploy the service with the checklist on staging.",
        "## When to Use\n- staging\n",
        Origin::Agent,
    ))
    .unwrap();
    lib.create(&make(
        "deploy-checklist-production",
        "Deploy the service with the checklist on production.",
        "## When to Use\n- production\n",
        Origin::Agent,
    ))
    .unwrap();
    lib.record_use("deploy-checklist-production", true);

    let clusters = plan(&lib, 0.6);
    apply(
        &lib,
        &clusters[0],
        &dir.join("skills").join(".curator_reports"),
    )
    .unwrap();

    let journey = oscar_skills::journey::build(&lib);
    let production = journey
        .nodes
        .iter()
        .find(|n| n.name == "deploy-checklist-production")
        .unwrap();
    assert_eq!(production.state, oscar_skills::journey::State::Active);
    assert_eq!(production.uses, 1);

    let staging = journey
        .nodes
        .iter()
        .find(|n| n.name == "deploy-checklist-staging")
        .unwrap();
    assert_eq!(staging.state, oscar_skills::journey::State::Archived);

    assert_eq!(
        journey.edges,
        vec![(
            "deploy-checklist-staging".to_string(),
            "deploy-checklist-production".to_string()
        )]
    );

    let rendered = oscar_skills::journey::render(&journey);
    assert!(rendered.contains("archived"), "{rendered}");
    assert!(rendered.contains("→"), "{rendered}");
}

#[test]
fn pinned_skills_are_not_absorbed_and_reports_do_not_collide() {
    let dir = tmp("pinned");
    let lib = Library::new(dir.join("skills"));
    let mut pinned = make(
        "deploy-a",
        "Deploy the service with the checklist on staging.",
        "## When to Use\n- x\n",
        Origin::Agent,
    );
    pinned.pinned = true;
    lib.create(&pinned).unwrap();
    lib.create(&make(
        "deploy-b",
        "Deploy the service with the checklist on production.",
        "## When to Use\n- y\n",
        Origin::Agent,
    ))
    .unwrap();
    lib.create(&make(
        "deploy-c",
        "Deploy the service with the checklist on edge.",
        "## When to Use\n- z\n",
        Origin::Agent,
    ))
    .unwrap();

    let clusters = plan(&lib, 0.6);
    for cluster in &clusters {
        assert!(!cluster.absorbed.contains(&"deploy-a".to_string()));
        assert_ne!(cluster.target, "deploy-a");
    }

    let reports = dir.join("reports");
    let mut paths = Vec::new();
    for cluster in &clusters {
        paths.push(apply(&lib, cluster, &reports).unwrap());
    }
    let mut unique = paths.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(unique.len(), paths.len(), "report filenames collided");
}

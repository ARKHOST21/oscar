use oscar_learn::proposal::{Kind, ProposalStore, apply};
use oscar_learn::{parse, to_proposal};
use oscar_skills::{Library, Origin, Skill};

fn tmp(name: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("learn-{name}"))
}

fn skill(name: &str, description: &str, body: &str, origin: Origin) -> Skill {
    Skill {
        name: name.into(),
        description: description.into(),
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

fn review_json(scores: (u8, u8, u8, u8), name: &str, description: &str, body: &str) -> String {
    let body = body
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n");
    format!(
        "```json\n{{\"scores\":{{\"reusability\":{},\"generality\":{},\"verifiability\":{},\"novelty\":{}}},\
         \"skill\":{{\"name\":\"{name}\",\"description\":\"{description}\",\"body\":\"{body}\"}},\
         \"rationale\":\"recurring deploy procedure\"}}\n```",
        scores.0, scores.1, scores.2, scores.3
    )
}

#[test]
fn parses_json_from_a_fenced_reply() {
    let review = parse(&review_json(
        (5, 4, 5, 4),
        "deploy",
        "Run the deploy checklist.",
        "## When to Use\n- deploy",
    ))
    .unwrap();
    assert_eq!(review.scores.reusability, 5);
    assert!(review.should_create());
}

#[test]
fn low_scores_produce_no_proposal() {
    let dir = tmp("low");
    let lib = Library::new(dir.path());
    let review = parse(&review_json(
        (2, 5, 5, 5),
        "deploy",
        "Run the deploy checklist.",
        "## When to Use\n- x",
    ))
    .unwrap();
    assert!(!review.should_create());
    assert!(to_proposal(&review, &lib).is_none());
}

#[test]
fn null_skill_produces_no_proposal() {
    let dir = tmp("null");
    let lib = Library::new(dir.path());
    let review = parse("{\"scores\":{\"reusability\":5,\"generality\":5,\"verifiability\":5,\"novelty\":5},\"skill\":null,\"rationale\":\"nothing generic\"}").unwrap();
    assert!(to_proposal(&review, &lib).is_none());
}

#[test]
fn near_duplicate_becomes_a_patch_not_a_new_skill() {
    let dir = tmp("dupe");
    let lib = Library::new(&dir);
    lib.create(&skill(
        "deploy-runbook",
        "Run the deploy checklist for staging.",
        "# Deploy\n\n## When to Use\n- staging deploys\n",
        Origin::Agent,
    ))
    .unwrap();

    let review = parse(&review_json(
        (5, 4, 5, 3),
        "deploy-runbook-production",
        "Run the deploy checklist for production.",
        "## Production notes\n\n- drain first\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).expect("proposal");
    assert!(matches!(proposal.kind, Kind::Patch { .. }));
    assert_eq!(proposal.name, "deploy-runbook");
    assert!(proposal.body.contains("staging deploys"));
    assert!(proposal.body.contains("Production notes"));
    assert!(proposal.diff.contains("+ "));
}

#[test]
fn create_applies_only_through_accept_and_lands_in_the_queue() {
    let dir = tmp("create");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("proposals"));

    let review = parse(&review_json(
        (5, 5, 5, 5),
        "arxiv-search",
        "Search arXiv papers by keyword.",
        "## When to Use\n- find a paper\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).unwrap();
    store.save(&proposal).unwrap();
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(lib.get("arxiv-search").is_err(), "reviewer must not mutate");

    store.accept(&proposal.id, &lib).unwrap();
    assert_eq!(lib.get("arxiv-search").unwrap().origin, Origin::Agent);
    assert!(
        store.list().unwrap().is_empty(),
        "accepted proposal not dequeued"
    );
}

#[test]
fn patch_refuses_when_the_skill_changed_since_review() {
    let dir = tmp("stale");
    let lib = Library::new(dir.join("skills"));
    lib.create(&skill(
        "deploy-runbook",
        "Run the deploy checklist for staging.",
        "# Deploy\n\n## When to Use\n- staging\n",
        Origin::Agent,
    ))
    .unwrap();

    let review = parse(&review_json(
        (5, 4, 5, 3),
        "deploy-runbook-production",
        "Run the deploy checklist for production.",
        "## Production\n\n- drain\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).unwrap();

    // Someone edited the skill after the proposal was written.
    lib.rewrite(
        "deploy-runbook",
        "# Deploy\n\n## When to Use\n- staging\n- blue/green\n",
    )
    .unwrap();

    let err = apply(&proposal, &lib).unwrap_err();
    assert!(err.contains("changed since"), "{err}");
    let current = lib.get("deploy-runbook").unwrap();
    assert!(
        !current.body.contains("Production"),
        "stale patch was applied"
    );
}

#[test]
fn patch_refuses_user_and_bundled_skills() {
    let dir = tmp("untouchable");
    let bundled = dir.join("bundled");
    let user = dir.join("skills");
    std::fs::create_dir_all(bundled.join("builtin")).unwrap();
    std::fs::write(
        bundled.join("builtin/SKILL.md"),
        "---\nname: builtin\ndescription: Built-in behaviour for deploys.\nversion: 0.1.0\nauthor: Oscar\n---\n# Builtin\n\n## When to Use\n- x\n",
    )
    .unwrap();
    let lib = Library::with_bundled(&bundled, &user);

    // A create proposal cannot take a bundled name.
    let review = parse(&review_json(
        (5, 5, 5, 5),
        "builtin",
        "Built-in behaviour for deploys.",
        "## When to Use\n- y\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).unwrap();
    let err = apply(&proposal, &lib).unwrap_err();
    assert!(err.contains("bundled"), "{err}");

    // A patch proposal against a user-authored skill is refused.
    lib.create(&skill(
        "my-notes",
        "My own deploy notes.",
        "# Notes\n\n## When to Use\n- mine\n",
        Origin::User,
    ))
    .unwrap();
    let review = parse(&review_json(
        (5, 5, 5, 5),
        "my-notes",
        "My own deploy notes.",
        "## Extra\n- injected\n",
    ))
    .unwrap();
    let patch = to_proposal(&review, &lib).unwrap();
    assert!(matches!(patch.kind, Kind::Patch { .. }));
    let err = apply(&patch, &lib).unwrap_err();
    assert!(err.contains("not agent-managed"), "{err}");
}

#[test]
fn reject_removes_the_queue_entry() {
    let dir = tmp("reject");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("proposals"));
    let review = parse(&review_json(
        (5, 5, 5, 5),
        "something",
        "Do something reusable.",
        "## When to Use\n- x\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).unwrap();
    store.save(&proposal).unwrap();
    store.reject(&proposal.id).unwrap();
    assert!(store.list().unwrap().is_empty());
    assert!(lib.get("something").is_err());
}

#[test]
fn accepted_and_rejected_proposals_are_kept() {
    let dir = tmp("keep");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("proposals"));

    let make = |name: &str| {
        let review = parse(&review_json(
            (5, 5, 5, 5),
            name,
            "Do something reusable.",
            "## When to Use\n- x\n",
        ))
        .unwrap();
        to_proposal(&review, &lib).unwrap()
    };

    let a = make("kept-one");
    store.save(&a).unwrap();
    store.accept(&a.id, &lib).unwrap();
    assert!(
        dir.join("proposals/applied")
            .join(format!("{}.json", a.id))
            .exists()
    );

    let b = make("kept-two");
    store.save(&b).unwrap();
    store.reject(&b.id).unwrap();
    assert!(
        dir.join("proposals/rejected")
            .join(format!("{}.json", b.id))
            .exists()
    );
    let log = std::fs::read_to_string(dir.join("proposals/rejected.jsonl")).unwrap();
    assert!(log.contains("rejected"));
}

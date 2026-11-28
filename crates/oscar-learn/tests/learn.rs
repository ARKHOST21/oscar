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

/// A built-in skill, as the binary ships it: read-only for Oscar.
fn bundled(dir: &std::path::Path, name: &str, description: &str) {
    let folder = dir.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: {description}\nversion: 1.0.0\nauthor: Oscar\n---\n\n\
             # {name}\n\n## When to Use\n- always\n"
        ),
    )
    .unwrap();
}

/// The duplicate check aims only at skills Oscar may change: a near-duplicate
/// of a built-in skill is a new skill that waits for the user, saying so; a
/// changeable one still gets the text when a built-in one is closer; a
/// locked one stops it.
#[test]
fn a_near_duplicate_oscar_may_not_change_is_never_patched() {
    let dir = tmp("dupe-readonly");
    let (built_in, user) = (dir.join("bundled"), dir.join("skills"));
    // The same words as the review's skill: as close as can be.
    bundled(
        &built_in,
        "runbook-production",
        "Run the deploy checklist for production.",
    );
    let lib = Library::with_bundled(&built_in, &user);
    let review = || {
        parse(&review_json(
            (5, 4, 5, 3),
            "deploy-runbook-production",
            "Run the deploy checklist for production.",
            "## Production notes\n\n- drain first\n",
        ))
        .unwrap()
    };

    // Only the built-in skill is close: a separate skill, flagged.
    let proposal = to_proposal(&review(), &lib).expect("proposal");
    assert!(matches!(proposal.kind, Kind::Create), "{:?}", proposal.kind);
    assert_eq!(proposal.name, "deploy-runbook-production");
    assert_eq!(proposal.overlaps.as_deref(), Some("runbook-production"));
    assert!(
        proposal.rationale.starts_with(
            "Close to the read-only skill `runbook-production` (Run the deploy checklist for \
             production), so this would be a separate skill; it waits for your yes."
        ),
        "{}",
        proposal.rationale
    );
    assert!(proposal.rationale.ends_with("recurring deploy procedure"));
    // Kept with the proposal, and read back.
    let store = ProposalStore::new(dir.join("proposals"));
    store.save(&proposal).unwrap();
    assert_eq!(
        store.load(&proposal.id).unwrap().overlaps.as_deref(),
        Some("runbook-production")
    );

    // A skill of the user's folder close enough (if less close than the
    // built-in one) gets the text.
    lib.create(&skill(
        "deploy-runbook",
        "Run the deploy checklist for staging.",
        "# Deploy\n\n## When to Use\n- staging deploys\n",
        Origin::Agent,
    ))
    .unwrap();
    let proposal = to_proposal(&review(), &lib).expect("proposal");
    assert!(matches!(proposal.kind, Kind::Patch { .. }));
    assert_eq!(proposal.name, "deploy-runbook");
    assert!(proposal.body.contains("staging deploys") && proposal.body.contains("drain first"));
    assert_eq!(proposal.overlaps, None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A lesson named after a built-in skill (the model meant to extend it) is a
/// new skill under a name of its own, its description saying what it adds
/// to, and accepting it works; the list the review reads marks read-only
/// skills.
#[test]
fn a_lesson_named_after_a_built_in_skill_gets_a_name_of_its_own() {
    let dir = tmp("dupe-same-name");
    let (built_in, user) = (dir.join("bundled"), dir.join("skills"));
    bundled(
        &built_in,
        "himalaya",
        "Read, search, and send IMAP/SMTP email from the CLI.",
    );
    let lib = Library::with_bundled(&built_in, &user);
    let review = parse(&review_json(
        (5, 4, 5, 4),
        "himalaya",
        "Read, search, and send IMAP/SMTP email from the CLI.",
        "## Account and folder selection\n\n- -a and -f go before the query\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).expect("proposal");
    assert!(matches!(proposal.kind, Kind::Create));
    assert_eq!(proposal.name, "himalaya-notes");
    assert_eq!(proposal.overlaps.as_deref(), Some("himalaya"));
    assert!(
        proposal
            .description
            .starts_with("More on himalaya: Read, search"),
        "{}",
        proposal.description
    );
    assert!(proposal.description.chars().count() <= oscar_skills::DESCRIPTION_MAX);
    // Accepting it works (the old proposal, named `himalaya`, never could).
    let path = apply(&proposal, &lib).expect("accepted");
    assert!(path.starts_with(&user), "{}", path.display());
    assert!(lib.get("himalaya-notes").is_ok());
    // A second one does not take that name either.
    let again = to_proposal(&review, &lib).expect("proposal");
    assert!(matches!(again.kind, Kind::Patch { .. }), "{:?}", again.kind);
    assert_eq!(again.name, "himalaya-notes", "the notes now get the text");

    // The review's list marks what Oscar may not change.
    let index = oscar_learn::review::mark_read_only(&lib, &lib.index().unwrap());
    assert!(
        index.contains(
            "- himalaya: Read, search, and send IMAP/SMTP email from the CLI. [read-only]"
        ),
        "{index}"
    );
    assert!(
        !index.contains(
            "himalaya-notes: More on himalaya: Read, search, and send IMAP/SMTP email. [read-only]"
        ),
        "{index}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// A skill of the user's with the very name the review gives (and another
/// description) gets the text; a locked one stops it.
#[test]
fn a_lesson_named_like_a_skill_of_the_users_goes_to_that_skill() {
    let dir = tmp("dupe-user-name");
    let lib = Library::new(dir.join("skills"));
    lib.create(&skill(
        "deploy-runbook",
        "Ship releases to every region in order.",
        "# Deploy\n\n## When to Use\n- regional releases\n",
        Origin::User,
    ))
    .unwrap();
    let review = parse(&review_json(
        (5, 4, 5, 3),
        "deploy-runbook",
        "Drain traffic before a database migration.",
        "## Draining\n\n- drain first\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).expect("proposal");
    assert!(
        matches!(proposal.kind, Kind::Patch { .. }),
        "{:?}",
        proposal.kind
    );
    assert_eq!(proposal.name, "deploy-runbook");
    assert!(proposal.body.contains("regional releases") && proposal.body.contains("drain first"));
    lib.set_flags(
        "deploy-runbook",
        oscar_skills::Flags {
            locked: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(to_proposal(&review, &lib).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The closest skill is locked: not the review's to change, nor to copy.
#[test]
fn a_locked_near_duplicate_means_no_proposal() {
    let dir = tmp("dupe-locked");
    let lib = Library::new(dir.join("skills"));
    lib.create(&skill(
        "deploy-runbook",
        "Run the deploy checklist for staging.",
        "# Deploy\n\n## When to Use\n- staging deploys\n",
        Origin::User,
    ))
    .unwrap();
    lib.set_flags(
        "deploy-runbook",
        oscar_skills::Flags {
            locked: true,
            ..Default::default()
        },
    )
    .unwrap();
    let review = parse(&review_json(
        (5, 4, 5, 3),
        "deploy-runbook-production",
        "Run the deploy checklist for production.",
        "## Production notes\n\n- drain first\n",
    ))
    .unwrap();
    assert!(to_proposal(&review, &lib).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Far from every skill: a new skill as before, nothing flagged.
#[test]
fn a_new_skill_far_from_the_others_is_not_flagged() {
    let dir = tmp("dupe-far");
    let (built_in, user) = (dir.join("bundled"), dir.join("skills"));
    bundled(
        &built_in,
        "systematic-debugging",
        "Find the root cause with a tight repro.",
    );
    let lib = Library::with_bundled(&built_in, &user);
    let review = parse(&review_json(
        (5, 4, 5, 3),
        "deploy-runbook-production",
        "Run the deploy checklist for production.",
        "## Production notes\n\n- drain first\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).expect("proposal");
    assert!(matches!(proposal.kind, Kind::Create));
    assert_eq!(proposal.overlaps, None);
    assert_eq!(proposal.rationale, "recurring deploy procedure");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_new_skills_description_is_fitted_so_accepting_never_fails_on_its_form() {
    let dir = tmp("fitted");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("proposals"));
    // Over the index's 60 characters, and no full stop: the lint refuses
    // both as written.
    let review = parse(&review_json(
        (5, 5, 5, 5),
        "systemd-sandbox-debugging",
        "Debug services under systemd sandboxing that fail on a read-only tmp directory",
        "## When to Use\n- an agent reports nothing\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).unwrap();
    assert_eq!(
        proposal.description, "Debug services under systemd sandboxing that fail.",
        "cut after a whole word, not on a dangling one"
    );
    assert!(proposal.description.chars().count() <= oscar_skills::DESCRIPTION_MAX);
    store.save(&proposal).unwrap();
    store.accept(&proposal.id, &lib).unwrap();
    assert_eq!(
        lib.get("systemd-sandbox-debugging").unwrap().description,
        proposal.description,
        "what the proposal showed is what was written"
    );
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
fn patch_refuses_bundled_skills_and_locked_user_skills() {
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

    // A review never proposes a bundled name: its skill gets one of its own,
    // and accepting it leaves the bundled skill as it was.
    let review = parse(&review_json(
        (5, 5, 5, 5),
        "builtin",
        "Built-in behaviour for deploys.",
        "## When to Use\n- y\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).unwrap();
    assert_eq!(proposal.name, "builtin-notes");
    // And a create proposal under a bundled name, however made, is refused.
    let named_so = oscar_learn::Proposal {
        name: "builtin".into(),
        ..proposal.clone()
    };
    let err = apply(&named_so, &lib).unwrap_err();
    assert!(err.contains("bundled"), "{err}");
    apply(&proposal, &lib).unwrap();
    assert!(lib.get("builtin-notes").is_ok());
    assert_eq!(
        lib.get("builtin").unwrap().description,
        "Built-in behaviour for deploys."
    );

    // A patch proposal against a user-authored skill applies only while the
    // skill is unlocked: locking it is what keeps changes off it.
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
    lib.set_flags(
        "my-notes",
        oscar_skills::Flags {
            locked: true,
            ..Default::default()
        },
    )
    .unwrap();
    let err = apply(&patch, &lib).unwrap_err();
    assert!(err.contains("locked"), "{err}");
    assert!(!lib.get("my-notes").unwrap().body.contains("injected"));
    lib.set_flags("my-notes", oscar_skills::Flags::default())
        .unwrap();
    apply(&patch, &lib).unwrap();
    assert!(lib.get("my-notes").unwrap().body.contains("## Extra"));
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
fn an_id_never_reaches_outside_the_proposals_folder() {
    let dir = tmp("outside");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("proposals"));
    let review = parse(&review_json(
        (5, 5, 5, 5),
        "outside",
        "Do something reusable.",
        "## When to Use\n- x\n",
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).unwrap();
    // A valid proposal file one folder up: still not one of the queue's.
    let path = store.save(&proposal).unwrap();
    let outside = dir.join("elsewhere.json");
    std::fs::copy(&path, &outside).unwrap();
    for id in ["../elsewhere", "/etc/passwd", ".hidden", "", "a/b"] {
        assert!(store.load(id).is_err(), "{id:?} was loaded");
        assert!(store.reject(id).is_err(), "{id:?} was rejected");
        assert!(store.accept(id, &lib).is_err(), "{id:?} was accepted");
    }
    assert!(outside.exists());
    assert!(lib.get("outside").is_err());
    assert!(store.load(&proposal.id).is_ok());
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

/// A review that extends `target` (or makes a new skill when `None`), with
/// an optional support file.
fn extending(target: Option<&str>, name: &str, body: &str, file: Option<(&str, &str)>) -> String {
    serde_json::json!({
        "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
        "skill": {
            "name": name,
            "description": "Ship the web tier safely.",
            "body": body,
            "extends": target,
            "file": file.map(|(path, content)| serde_json::json!({"path": path, "content": content})),
        },
        "rationale": "the user corrected the rollout order"
    })
    .to_string()
}

#[test]
fn the_skill_in_play_is_extended_with_a_support_file_and_a_pointer() {
    let dir = tmp("extend");
    let lib = Library::new(dir.join("skills"));
    lib.create(&skill(
        "web-rollout",
        "Roll out the web tier.",
        "# Rollout\n\n## When to Use\n- web deploys\n",
        Origin::Agent,
    ))
    .unwrap();
    let review = parse(&extending(
        Some("web-rollout"),
        "web-rollout",
        "## Pitfalls\n\n- drain the old pool first",
        Some(("references/rollback.md", "1. switch the pool back\n")),
    ))
    .unwrap();
    let proposal = to_proposal(&review, &lib).expect("an update");
    assert!(matches!(proposal.kind, Kind::Patch { .. }));
    assert_eq!(proposal.name, "web-rollout");
    assert_eq!(proposal.description, "Roll out the web tier.");
    assert!(proposal.body.starts_with("# Rollout"), "{}", proposal.body);
    assert!(proposal.body.contains("drain the old pool first"));
    assert!(
        proposal.body.contains("More in `references/rollback.md`."),
        "{}",
        proposal.body
    );
    assert_eq!(proposal.files.len(), 1);
    assert_eq!(proposal.files[0].path, "references/rollback.md");
    assert!(proposal.diff.contains("references/rollback.md"));
}

#[test]
fn a_locked_skill_is_never_extended_and_odd_files_are_dropped() {
    let dir = tmp("extend-locked");
    let lib = Library::new(dir.join("skills"));
    lib.create(&skill(
        "web-rollout",
        "Roll out the web tier.",
        "# Rollout\n\n## When to Use\n- web deploys\n",
        Origin::Agent,
    ))
    .unwrap();
    lib.set_flags(
        "web-rollout",
        oscar_skills::Flags {
            locked: true,
            ..Default::default()
        },
    )
    .unwrap();
    let review = parse(&extending(
        Some("web-rollout"),
        "web-rollout",
        "## Pitfalls\n\n- drain first",
        None,
    ))
    .unwrap();
    assert!(to_proposal(&review, &lib).is_none(), "locked: no proposal");

    // A file outside references/ never goes with a new skill.
    let review = parse(&extending(
        None,
        "invoice-export",
        "# Invoices\n\n## When to Use\n- exporting invoices\n",
        Some(("../../etc/passwd", "x")),
    ))
    .unwrap();
    let empty = Library::new(dir.join("empty"));
    let proposal = to_proposal(&review, &empty).unwrap();
    assert!(matches!(proposal.kind, Kind::Create));
    assert!(proposal.files.is_empty());
    assert!(!proposal.body.contains("passwd"));
}

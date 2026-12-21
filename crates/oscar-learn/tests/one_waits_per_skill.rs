//! One proposal waits per skill: a later lesson for a skill that already
//! has a proposal waiting is added to that one, so accepting never refuses
//! one for another, and nothing learned is lost on the way.

use oscar_learn::proposal::{Kind, Offered, Proposal, ProposalFile, ProposalStore, apply};
use oscar_learn::{parse, to_proposal};
use oscar_skills::{Flags, Library, Origin, Skill};

fn tmp(name: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("one-waits-{name}"))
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

/// What the skill review answers: a lesson for the skill `name`.
fn review(name: &str, description: &str, body: &str) -> oscar_learn::Review {
    let json = serde_json::json!({
        "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
        "skill": {"name": name, "description": description, "body": body},
        "rationale": format!("lesson {}", body.lines().next().unwrap_or("")),
    });
    parse(&json.to_string()).unwrap()
}

/// [`review`] with a supporting file.
fn review_with_file(name: &str, body: &str, path: &str, content: &str) -> oscar_learn::Review {
    let json = serde_json::json!({
        "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
        "skill": {
            "name": name,
            "description": "Run the deploy checklist.",
            "body": body,
            "file": {"path": path, "content": content},
        },
        "rationale": "a recipe",
    });
    parse(&json.to_string()).unwrap()
}

const RUNBOOK: &str = "# Deploy\n\n## When to Use\n\n- before a deploy\n";

/// A library with the user's own skill `deploy-runbook`, and its proposals.
fn setup(name: &str) -> (oscar_testkit::TempDir, Library, ProposalStore) {
    let dir = tmp(name);
    let lib = Library::new(dir.join("skills"));
    lib.create(&skill(
        "deploy-runbook",
        "Run the deploy checklist.",
        RUNBOOK,
        Origin::Agent,
    ))
    .unwrap();
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    (dir, lib, store)
}

fn update(lib: &Library, body: &str) -> Proposal {
    let p = to_proposal(
        &review("deploy-runbook", "Run the deploy checklist.", body),
        lib,
    )
    .unwrap();
    assert!(matches!(p.kind, Kind::Patch { .. }), "{p:?}");
    // Ids are made from the clock: two made at once must still differ.
    std::thread::sleep(std::time::Duration::from_millis(3));
    p
}

fn count(text: &str, part: &str) -> usize {
    text.matches(part).count()
}

#[test]
fn a_second_update_for_a_skill_joins_the_one_waiting_and_one_yes_takes_both() {
    let (_dir, lib, store) = setup("two-updates");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let second = update(&lib, "## Canary\n\n- ship to one host first\n");

    assert_eq!(store.offer(&first).unwrap(), Offered::New);
    assert_eq!(
        store.offer(&second).unwrap(),
        Offered::Joined {
            id: first.id.clone(),
            lessons: 2
        }
    );
    let waiting = store.list().unwrap();
    assert_eq!(waiting.len(), 1, "one waits per skill: {waiting:?}");
    let joined = &waiting[0];
    assert_eq!(joined.id, first.id);
    assert_eq!(joined.joined, vec![second.id.clone()]);
    assert_eq!(joined.lessons(), 2);
    // What it would write, and the diff the person reads, hold both.
    assert!(
        joined.body.starts_with(RUNBOOK.trim_end()),
        "{}",
        joined.body
    );
    for part in ["## Rollback", "## Canary"] {
        assert_eq!(count(&joined.body, part), 1, "{}", joined.body);
        assert!(
            joined.diff.contains(&format!("+ {part}")),
            "{}",
            joined.diff
        );
    }
    // Both reasons are kept.
    assert!(
        joined.rationale.contains("lesson ## Rollback")
            && joined
                .rationale
                .contains(&format!("Added from {}: lesson ## Canary", second.id)),
        "{}",
        joined.rationale
    );
    let line = oscar_learn::proposal::lessons_line(joined).unwrap();
    assert!(
        line.contains("2 lessons") && line.contains(&second.id),
        "{line}"
    );
    // The later id says where its lesson went.
    let err = store.load(&second.id).unwrap_err();
    assert!(err.contains(&first.id), "{err}");

    store.accept(&first.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(body.starts_with(RUNBOOK.trim_end()), "{body}");
    assert_eq!(count(&body, "## Rollback"), 1, "{body}");
    assert_eq!(count(&body, "## Canary"), 1, "{body}");
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn the_same_lesson_again_adds_nothing() {
    let (_dir, lib, store) = setup("same-again");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let again = update(&lib, "## Rollback\n\n- keep the previous release\n");
    assert_eq!(store.offer(&first).unwrap(), Offered::New);
    assert_eq!(
        store.offer(&again).unwrap(),
        Offered::Already {
            id: first.id.clone()
        }
    );
    let waiting = store.list().unwrap();
    assert_eq!(waiting.len(), 1);
    assert!(waiting[0].joined.is_empty());
    assert_eq!(count(&waiting[0].body, "## Rollback"), 1);
}

#[test]
fn proposals_kept_side_by_side_before_are_joined_by_tidy() {
    // The proposals of a version that kept each on its own.
    let (_dir, lib, store) = setup("tidy");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let second = update(&lib, "## Canary\n\n- ship to one host first\n");
    store.save(&first).unwrap();
    store.save(&second).unwrap();
    assert_eq!(store.list().unwrap().len(), 2);

    assert_eq!(
        store.tidy().unwrap(),
        vec![(second.id.clone(), first.id.clone())]
    );
    assert_eq!(store.tidy().unwrap(), vec![], "nothing left to join");
    let waiting = store.list().unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].lessons(), 2);
    store.accept(&first.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(
        body.contains("## Rollback") && body.contains("## Canary"),
        "{body}"
    );

    // A later offer joins them too, on its way in.
    let (_dir, lib, store) = setup("tidy-on-offer");
    let a = update(&lib, "## A\n\n- a\n");
    let b = update(&lib, "## B\n\n- b\n");
    let c = update(&lib, "## C\n\n- c\n");
    store.save(&a).unwrap();
    store.save(&b).unwrap();
    assert_eq!(
        store.offer(&c).unwrap(),
        Offered::Joined {
            id: a.id.clone(),
            lessons: 3
        }
    );
    store.accept(&a.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    for part in ["## A", "## B", "## C"] {
        assert_eq!(count(&body, part), 1, "{body}");
    }
}

#[test]
fn an_update_written_against_an_earlier_text_goes_at_the_end_of_the_text_now() {
    let (_dir, lib, store) = setup("stale-append");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let second = update(&lib, "## Canary\n\n- ship to one host first\n");
    store.save(&first).unwrap();
    store.save(&second).unwrap();

    // The later one accepted first (by id, no tidy): the earlier one no
    // longer matches the text, and is added at its end, not refused.
    store.accept(&second.id, &lib).unwrap();
    store.accept(&first.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert_eq!(count(&body, "## Canary"), 1, "{body}");
    assert_eq!(count(&body, "## Rollback"), 1, "{body}");

    // An edit made meanwhile (by hand, or written at once) is kept.
    let waiting = update(&lib, "## Smoke test\n\n- curl the health page\n");
    store.offer(&waiting).unwrap();
    let edited = format!("{}\n\n## Owner\n\n- the on-call person\n", body.trim_end());
    lib.rewrite("deploy-runbook", &edited).unwrap();
    store.accept(&waiting.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(body.starts_with(edited.trim_end()), "{body}");
    assert!(
        body.trim_end().ends_with("- curl the health page"),
        "{body}"
    );

    // What the skill already says is not added again.
    let repeat = Proposal {
        id: "p-repeat".into(),
        kind: Kind::Patch {
            base_body: RUNBOOK.into(),
        },
        body: format!(
            "{}\n\n## Canary\n\n- ship to one host first\n",
            RUNBOOK.trim_end()
        ),
        ..waiting.clone()
    };
    store.save(&repeat).unwrap();
    let before = lib.get("deploy-runbook").unwrap().body;
    store.accept("p-repeat", &lib).unwrap();
    assert_eq!(lib.get("deploy-runbook").unwrap().body, before);
    assert!(
        store.list().unwrap().is_empty(),
        "accepted, not left waiting"
    );
}

#[test]
fn a_stale_change_that_is_not_an_addition_at_the_end_is_still_refused() {
    let (_dir, lib, store) = setup("stale-rewrite");
    // A change in the middle of the text: accepting it now would
    // overwrite what changed since.
    let rewrite = Proposal {
        kind: Kind::Patch {
            base_body: RUNBOOK.into(),
        },
        body: RUNBOOK.replace("- before a deploy", "- before any deploy"),
        ..update(&lib, "## x\n\n- x\n")
    };
    assert_eq!(oscar_learn::appended(&rewrite), None);
    store.save(&rewrite).unwrap();
    lib.rewrite("deploy-runbook", &format!("{RUNBOOK}\n- and a hotfix\n"))
        .unwrap();
    let err = store.accept(&rewrite.id, &lib).unwrap_err();
    assert!(err.contains("changed since"), "{err}");
    assert!(
        lib.get("deploy-runbook")
            .unwrap()
            .body
            .contains("- and a hotfix")
    );
    assert_eq!(store.list().unwrap().len(), 1, "it still waits");

    // Nor is it joined with an addition: each stays as it is.
    let addition = update(&lib, "## Canary\n\n- one host first\n");
    assert_eq!(store.offer(&addition).unwrap(), Offered::New);
    assert_eq!(store.list().unwrap().len(), 2);
}

#[test]
fn a_locked_skill_takes_nothing() {
    let (_dir, lib, store) = setup("locked");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    store.offer(&first).unwrap();
    lib.set_flags(
        "deploy-runbook",
        Flags {
            locked: true,
            ..Flags::default()
        },
    )
    .unwrap();
    let err = store.accept(&first.id, &lib).unwrap_err();
    assert!(err.contains("locked"), "{err}");
    assert_eq!(
        lib.get("deploy-runbook").unwrap().body.trim(),
        RUNBOOK.trim()
    );
}

#[test]
fn supporting_files_join_and_none_is_overwritten() {
    let (_dir, lib, store) = setup("files");
    let a = to_proposal(
        &review_with_file(
            "deploy-runbook",
            "Rollback steps.",
            "references/rollback.md",
            "# Rollback\n\nStep one.\n",
        ),
        &lib,
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    let b = to_proposal(
        &review_with_file(
            "deploy-runbook",
            "Canary steps.",
            "references/canary.md",
            "# Canary\n\nOne host.\n",
        ),
        &lib,
    )
    .unwrap();
    store.offer(&a).unwrap();
    assert!(matches!(
        store.offer(&b).unwrap(),
        Offered::Joined { lessons: 2, .. }
    ));
    let joined = store.load(&a.id).unwrap();
    let paths: Vec<&str> = joined.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["references/rollback.md", "references/canary.md"]);
    assert!(
        joined.diff.contains("+ references/rollback.md (")
            && joined.diff.contains("+ references/canary.md ("),
        "{}",
        joined.diff
    );
    let path = store.accept(&a.id, &lib).unwrap();
    let dir = path.parent().unwrap();
    assert!(dir.join("references/rollback.md").is_file());
    assert!(dir.join("references/canary.md").is_file());

    // A file of the same name with other contents: the two are not
    // joined (neither replaces the other) …
    std::thread::sleep(std::time::Duration::from_millis(3));
    let c = to_proposal(
        &review_with_file(
            "deploy-runbook",
            "More rollback.",
            "references/notes.md",
            "First version.\n",
        ),
        &lib,
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(3));
    let d = to_proposal(
        &review_with_file(
            "deploy-runbook",
            "Even more rollback.",
            "references/notes.md",
            "Second version.\n",
        ),
        &lib,
    )
    .unwrap();
    assert_eq!(store.offer(&c).unwrap(), Offered::New);
    assert_eq!(store.offer(&d).unwrap(), Offered::New);
    assert_eq!(store.list().unwrap().len(), 2);
    // … and accepting both keeps both texts of the file, and both lessons.
    store.accept(&c.id, &lib).unwrap();
    store.accept(&d.id, &lib).unwrap();
    let notes = std::fs::read_to_string(dir.join("references/notes.md")).unwrap();
    assert!(
        notes.contains("First version.") && notes.contains("Second version."),
        "{notes}"
    );
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(
        body.contains("More rollback.") && body.contains("Even more rollback."),
        "{body}"
    );
}

/// A built-in (read-only) skill `mailer`: lessons about it are notes.
fn with_builtin(name: &str) -> (oscar_testkit::TempDir, Library, ProposalStore) {
    let dir = tmp(name);
    let bundled = dir.join("bundled");
    std::fs::create_dir_all(bundled.join("mailer")).unwrap();
    std::fs::write(
        bundled.join("mailer/SKILL.md"),
        "---\nname: mailer\ndescription: Read and send mail from the shell.\nversion: 1.0.0\n\
         author: Oscar\n---\n# Mailer\n\n## When to Use\n- mail\n",
    )
    .unwrap();
    let lib = Library::with_bundled(&bundled, dir.join("skills"));
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    (dir, lib, store)
}

fn notes(lib: &Library, text: &str) -> Proposal {
    let p = Proposal::notes(
        &lib.get("mailer").unwrap(),
        text,
        "why",
        Default::default(),
        "review",
    );
    std::thread::sleep(std::time::Duration::from_millis(3));
    p
}

#[test]
fn notes_for_a_built_in_skill_wait_as_one() {
    let (_dir, lib, store) = with_builtin("notes");
    let first = notes(&lib, "## Threading\n\n- set In-Reply-To\n");
    let second = notes(&lib, "## Drafts\n\n- read the draft back\n");
    let again = notes(&lib, "## Drafts\n\n- read the draft back\n");
    assert_eq!(store.offer(&first).unwrap(), Offered::New);
    assert_eq!(
        store.offer(&second).unwrap(),
        Offered::Joined {
            id: first.id.clone(),
            lessons: 2
        }
    );
    assert_eq!(
        store.offer(&again).unwrap(),
        Offered::Already {
            id: first.id.clone()
        }
    );
    assert_eq!(store.list().unwrap().len(), 1);
    store.accept(&first.id, &lib).unwrap();
    let kept = lib.notes("mailer").unwrap().text;
    assert_eq!(count(&kept, "## Threading"), 1, "{kept}");
    assert_eq!(count(&kept, "## Drafts"), 1, "{kept}");
}

#[test]
fn a_newer_comparison_of_the_notes_takes_the_place_of_a_waiting_one() {
    let (_dir, lib, store) = with_builtin("trims");
    let skill = lib.get("mailer").unwrap();
    let revision = |kept: &str| {
        let p = Proposal::notes_revision(
            &skill,
            "## Old\n\n- a\n\n## Older\n\n- b",
            kept,
            "- ## Old\n".into(),
            1,
            2,
            "covered",
        );
        std::thread::sleep(std::time::Duration::from_millis(3));
        p
    };
    let older = revision("## Older\n\n- b");
    let newer = revision("");
    assert_eq!(store.offer(&older).unwrap(), Offered::New);
    assert_eq!(store.offer(&newer).unwrap(), Offered::New);
    let waiting = store.list().unwrap();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].id, newer.id);
    let err = store.load(&older.id).unwrap_err();
    assert!(
        err.contains("replaced by") && err.contains(&newer.id),
        "{err}"
    );

    // Notes to add and a trim are different changes: each waits.
    let added = notes(&lib, "## Drafts\n\n- read the draft back\n");
    assert_eq!(store.offer(&added).unwrap(), Offered::New);
    assert_eq!(store.list().unwrap().len(), 2);
}

fn new_skill(name: &str, body: &str) -> Proposal {
    let dir = tmp("empty-lib");
    let lib = Library::new(dir.join("skills"));
    let p = to_proposal(&review(name, "Deploy the web tier.", body), &lib).unwrap();
    assert!(matches!(p.kind, Kind::Create), "{p:?}");
    std::thread::sleep(std::time::Duration::from_millis(3));
    p
}

#[test]
fn new_skills_of_one_name_wait_as_one() {
    let dir = tmp("creates");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    let first = new_skill(
        "deploy-web",
        "# Deploy web\n\n## When to Use\n\n- web deploys\n",
    );
    let second = new_skill("deploy-web", "## Health check\n\n- curl /health\n");
    let other = new_skill("backup-db", "# Backups\n\n## When to Use\n\n- nightly\n");
    assert_eq!(store.offer(&first).unwrap(), Offered::New);
    assert_eq!(
        store.offer(&second).unwrap(),
        Offered::Joined {
            id: first.id.clone(),
            lessons: 2
        }
    );
    assert_eq!(store.offer(&other).unwrap(), Offered::New, "another skill");
    assert_eq!(store.list().unwrap().len(), 2);
    store.accept(&first.id, &lib).unwrap();
    let body = lib.get("deploy-web").unwrap().body;
    assert!(
        body.contains("- web deploys") && body.contains("curl /health"),
        "{body}"
    );
}

#[test]
fn a_new_skill_whose_name_was_taken_meanwhile_is_added_to_that_skill() {
    let dir = tmp("taken");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    let waiting = new_skill("deploy-web", "## Health check\n\n- curl /health\n");
    store.offer(&waiting).unwrap();
    // Written at once by a later review, or by hand.
    lib.create(&skill(
        "deploy-web",
        "Deploy the web tier.",
        "# Deploy web\n\n## When to Use\n\n- web deploys\n",
        Origin::Agent,
    ))
    .unwrap();
    store.accept(&waiting.id, &lib).unwrap();
    let after = lib.get("deploy-web").unwrap();
    assert_eq!(after.description, "Deploy the web tier.");
    assert!(
        after.body.starts_with("# Deploy web") && after.body.contains("curl /health"),
        "{}",
        after.body
    );
    // In the ledger as an edit (a rollback restores the skill as it was).
    let ledger = oscar_skills::ledger::Ledger::of(&lib);
    let last = ledger.history(Some("deploy-web")).pop().unwrap();
    assert_eq!(last.action, "edit");
    ledger.rollback(&lib, "deploy-web", None).unwrap();
    assert!(!lib.get("deploy-web").unwrap().body.contains("curl /health"));

    // Taken by a skill that is not the user's: refused, nothing changed.
    let (_dir, lib, store) = with_builtin("taken-builtin");
    let named = Proposal {
        name: "mailer".into(),
        ..new_skill("mailer", "## x\n\n- x\n")
    };
    store.save(&named).unwrap();
    assert!(store.accept(&named.id, &lib).is_err());
    assert!(apply(&named, &lib).is_err());
}

#[test]
fn an_import_run_again_adds_nothing_twice() {
    let dir = tmp("import");
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    let imported = |id: &str| Proposal {
        id: id.into(),
        source: Some("import:claude-code".into()),
        ..new_skill(
            "deploy-web",
            "# Deploy web\n\n## When to Use\n\n- web deploys\n",
        )
    };
    assert_eq!(store.offer(&imported("p-1-1")).unwrap(), Offered::New);
    assert_eq!(
        store.offer(&imported("p-2-1")).unwrap(),
        Offered::Already { id: "p-1-1".into() }
    );
}

#[test]
fn a_proposal_written_before_this_reads_as_one_lesson() {
    let dir = tmp("old-file");
    let store = ProposalStore::new(dir.join("p"));
    std::fs::create_dir_all(dir.join("p")).unwrap();
    std::fs::write(
        dir.join("p/p-20261221-104840-955.json"),
        r#"{"id":"p-20261221-104840-955","kind":{"Patch":{"base_body":"x"}},"name":"s",
            "description":"d","body":"x\n\ny","diff":"+ y\n",
            "scores":{"reusability":4,"generality":4,"verifiability":4,"novelty":4},
            "rationale":"r","created_at":"2026-12-21T10:48:40.954714477Z","source":"review"}"#,
    )
    .unwrap();
    let p = store.load("p-20261221-104840-955").unwrap();
    assert_eq!(p.lessons(), 1);
    assert!(oscar_learn::proposal::lessons_line(&p).is_none());
    assert_eq!(oscar_learn::appended(&p), Some("y"));
}

#[test]
fn lessons_offered_at_once_from_several_processes_all_land_in_one() {
    let (dir, lib, _store) = setup("at-once");
    let root = dir.join("skills/.proposals");
    let proposals: Vec<Proposal> = (0..8)
        .map(|n| {
            let mut p = update(&lib, &format!("## Lesson {n}\n\n- step {n}\n"));
            p.id = format!("p-at-once-{n}");
            p
        })
        .collect();
    std::thread::scope(|s| {
        for p in &proposals {
            let root = root.clone();
            // A store of its own each, as separate processes have.
            s.spawn(move || ProposalStore::new(root).offer(p).unwrap());
        }
    });
    let store = ProposalStore::new(&root);
    let waiting = store.list().unwrap();
    assert_eq!(waiting.len(), 1, "{waiting:?}");
    assert_eq!(waiting[0].lessons(), 8);
    store.accept(&waiting[0].id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    for n in 0..8 {
        assert_eq!(count(&body, &format!("## Lesson {n}\n")), 1, "{body}");
    }
}

#[test]
fn a_file_the_skill_has_keeps_its_text_when_an_update_brings_one_of_that_name() {
    let (_dir, lib, store) = setup("file-kept");
    let file = lib.get("deploy-runbook").unwrap().path;
    let refs = file.parent().unwrap().join("references");
    std::fs::create_dir_all(&refs).unwrap();
    std::fs::write(refs.join("rollback.md"), "Written by hand.\n").unwrap();
    let p = Proposal {
        files: vec![ProposalFile {
            path: "references/rollback.md".into(),
            content: "From the review.\n".into(),
        }],
        ..update(&lib, "## Rollback\n\nMore in `references/rollback.md`.\n")
    };
    store.offer(&p).unwrap();
    store.accept(&p.id, &lib).unwrap();
    let text = std::fs::read_to_string(refs.join("rollback.md")).unwrap();
    assert!(
        text.starts_with("Written by hand.") && text.contains("From the review."),
        "{text}"
    );
}

#[test]
fn a_trim_accepted_after_notes_were_added_keeps_those_notes() {
    let (_dir, lib, store) = with_builtin("trim-after-add");
    let skill = lib.get("mailer").unwrap();
    let base = oscar_skills::notes::fingerprint(&skill);
    let was = "## Old\n\n- a\n\n## Older\n\n- b";
    lib.add_notes("mailer", was, &base, "accept", "").unwrap();
    let trim = |kept: &str| {
        let p = Proposal::notes_revision(&skill, was, kept, "- ## Old\n".into(), 1, 2, "covered");
        std::thread::sleep(std::time::Duration::from_millis(3));
        p
    };
    // Proposed after the trim, accepted before it.
    let r = trim("## Older\n\n- b");
    let n = notes(&lib, "## New\n\n- c\n");
    store.offer(&r).unwrap();
    store.offer(&n).unwrap();
    store.accept(&n.id, &lib).unwrap();
    store.accept(&r.id, &lib).unwrap();
    let kept = lib.notes("mailer").unwrap();
    assert_eq!(
        kept.text.trim(),
        "## Older\n\n- b\n\n## New\n\n- c",
        "{}",
        kept.text
    );
    assert!(
        kept.compared.is_empty(),
        "compared again, as ## New was not"
    );

    // A trim that drops all keeps what was added since.
    lib.clear_notes("mailer", "test").unwrap();
    lib.add_notes("mailer", was, &base, "accept", "").unwrap();
    let r = trim("");
    let n = notes(&lib, "## Newer\n\n- d\n");
    store.offer(&r).unwrap();
    store.offer(&n).unwrap();
    store.accept(&n.id, &lib).unwrap();
    store.accept(&r.id, &lib).unwrap();
    assert_eq!(lib.notes("mailer").unwrap().text.trim(), "## Newer\n\n- d");

    // Notes changed otherwise: the trim is refused, nothing lost.
    lib.clear_notes("mailer", "test").unwrap();
    lib.add_notes("mailer", was, &base, "accept", "").unwrap();
    let r = trim("## Older\n\n- b");
    store.offer(&r).unwrap();
    lib.clear_notes("mailer", "test").unwrap();
    lib.add_notes("mailer", "## Rewritten\n\n- e", &base, "accept", "")
        .unwrap();
    let err = store.accept(&r.id, &lib).unwrap_err();
    assert!(err.contains("changed since"), "{err}");
    assert_eq!(
        lib.notes("mailer").unwrap().text.trim(),
        "## Rewritten\n\n- e"
    );
}

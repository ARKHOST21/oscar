//! A lesson worked into the skill it belongs to: which section it replaces,
//! what the person sees of it, and what happens when the skill changed.

use oscar_learn::{
    Kind, Offered, Proposal, ProposalStore, Shown, ShownSkill, parse, settle, to_proposal_shown,
};
use oscar_skills::{AUTHOR, Library, Origin, Skill, sections};

const RUNBOOK: &str = "# Runbook\n\n## When to Use\n\n- before a deploy\n\n## Steps\n\n1. build\n\
                       2. restart by hand\n\n## Checks\n\n- open the site\n\n## Rollback\n\n\
                       - switch back\n";

fn setup(name: &str, body: &str) -> (oscar_testkit::TempDir, Library, ProposalStore) {
    let dir = oscar_testkit::TempDir::new(name);
    let lib = Library::new(dir.join("skills"));
    lib.create(&Skill {
        name: "deploy-runbook".into(),
        description: "Deploy the web tier step by step.".into(),
        version: "0.1.0".into(),
        author: AUTHOR.into(),
        platforms: vec![],
        origin: Origin::Agent,
        agent_managed: true,
        pinned: false,
        body: body.into(),
        path: Default::default(),
    })
    .unwrap();
    let store = ProposalStore::new(dir.join("proposals"));
    (dir, lib, store)
}

fn shown(lib: &Library, limit: usize) -> Shown {
    let body = lib.get("deploy-runbook").unwrap().body;
    let whole = sections::numbered(&body, limit).whole;
    Shown::from([("deploy-runbook".to_string(), ShownSkill { body, whole })])
}

fn review(replaces: serde_json::Value, body: &str) -> oscar_learn::Review {
    parse(
        &serde_json::json!({
            "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
            "skill": {
                "name": "deploy-runbook", "description": "Deploy the web tier step by step.",
                "body": body, "extends": "deploy-runbook", "replaces": replaces, "file": null
            },
            "rationale": "restarting by hand is not needed"
        })
        .to_string(),
    )
    .unwrap()
}

fn propose(lib: &Library, replaces: serde_json::Value, body: &str) -> Proposal {
    to_proposal_shown(&review(replaces, body), lib, &shown(lib, 50_000))
        .unwrap()
        .unwrap()
}

fn body(lib: &Library) -> String {
    lib.get("deploy-runbook")
        .unwrap()
        .body
        .trim_end()
        .to_string()
}

#[test]
fn a_lesson_replaces_the_section_it_corrects_and_the_change_shows_only_that() {
    let (_dir, lib, store) = setup("rework", RUNBOOK);
    let p = propose(
        &lib,
        serde_json::json!([3]),
        "[3] ## Steps\n\n1. build\n2. run the deploy script, which restarts",
    );
    assert_eq!(
        p.diff,
        "@@ Steps\n- 2. restart by hand\n+ 2. run the deploy script, which restarts\n"
    );
    assert!(p.rewrites());
    assert_eq!(p.about(), "reworks “Steps” (1 line out, 1 in)");
    assert_eq!(store.offer(&p).unwrap(), Offered::New);
    // The same change once more is not a second proposal.
    let again = Proposal {
        id: "p-again".into(),
        ..p.clone()
    };
    assert_eq!(
        store.offer(&again).unwrap(),
        Offered::Already { id: p.id.clone() }
    );
    store.accept(&p.id, &lib).unwrap();
    assert_eq!(
        body(&lib),
        RUNBOOK
            .trim_end()
            .replace("restart by hand", "run the deploy script, which restarts")
    );
}

#[test]
fn several_sections_fold_into_one() {
    let (_dir, lib, _store) = setup("fold", RUNBOOK);
    let p = propose(
        &lib,
        serde_json::json!(["4", 5]),
        "## Checks\n\n- open the site; if it fails, switch back",
    );
    assert!(
        p.body.trim_end().ends_with(
            "2. restart by hand\n\n## Checks\n\n- open the site; if it fails, switch back"
        )
    );
    assert!(
        p.about().starts_with("reworks “Checks” and “Rollback”"),
        "{}",
        p.about()
    );
    // Without its heading, the text keeps the one it stands in place of.
    let p = propose(
        &lib,
        serde_json::json!(5),
        "- switch back and tell the team",
    );
    assert!(
        p.body
            .trim_end()
            .ends_with("## Rollback\n\n- switch back and tell the team")
    );
}

#[test]
fn a_change_that_cannot_be_made_says_what_is_wrong() {
    let long = format!("{RUNBOOK}\n## Long\n\n{}", "- a line of it\n".repeat(100));
    let (_dir, lib, _store) = setup("wrong", &long);
    let why = |replaces: serde_json::Value| {
        to_proposal_shown(&review(replaces, "## X\n\n- x"), &lib, &shown(&lib, 600)).unwrap_err()
    };
    assert!(why(serde_json::json!([9])).contains("no section [9]"));
    // Not shown whole: what it says would be lost unseen.
    assert!(why(serde_json::json!([6])).contains("no section [6]"));
    assert!(why(serde_json::json!("Steps")).contains("list of section numbers"));
    // Asked again in vain, it is dropped, never added at the end.
    assert!(
        settle(
            &review(serde_json::json!([9]), "## X\n\n- x"),
            &lib,
            &shown(&lib, 600)
        )
        .is_err()
    );
    // Not shown at all.
    assert!(
        to_proposal_shown(&review(serde_json::json!([1]), "## X"), &lib, &Shown::new()).is_err()
    );
    // The skill changed while the review was written: its numbers may mean
    // other sections now.
    let before = shown(&lib, 50_000);
    lib.rewrite("deploy-runbook", &format!("## New\n\n- n\n\n{long}"))
        .unwrap();
    let err = to_proposal_shown(
        &review(serde_json::json!([3]), "## Steps\n\n- s"),
        &lib,
        &before,
    )
    .unwrap_err();
    assert!(err.contains("changed meanwhile"), "{err}");
}

#[test]
fn a_new_section_goes_to_the_end_and_one_with_a_heading_it_has_goes_there() {
    let (_dir, lib, _store) = setup("new-section", RUNBOOK);
    let p = propose(
        &lib,
        serde_json::json!([]),
        "## When to Use\n\n- before a hotfix\n\n## Canary\n\n- one host first",
    );
    assert_eq!(p.body.matches("## When to Use").count(), 1);
    assert!(
        p.body
            .contains("- before a deploy\n- before a hotfix\n\n## Steps")
    );
    assert!(
        p.body
            .trim_end()
            .ends_with("- switch back\n\n## Canary\n\n- one host first")
    );
    assert!(!p.rewrites(), "nothing of the skill goes");
    assert!(
        p.about().starts_with("adds to “When to Use”"),
        "{}",
        p.about()
    );
    // Said already: no proposal.
    let same = review(serde_json::json!([]), "## Rollback\n\n- switch back");
    assert!(
        to_proposal_shown(&same, &lib, &shown(&lib, 50_000))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_skill_with_no_room_does_not_grow() {
    let long = format!("{RUNBOOK}\n## Long\n\n{}", "- a line of it\n".repeat(900));
    assert!(long.chars().count() > sections::ROOM);
    let (_dir, lib, store) = setup("room", &long);
    let lesson = format!(
        "## Mail Queue: Stuck\n\n{}",
        "- look at the queue\n".repeat(40)
    );
    let more = review(serde_json::json!([]), &lesson);
    let all = shown(&lib, 50_000);
    let err = to_proposal_shown(&more, &lib, &all).unwrap_err();
    assert!(
        err.contains("characters long") && err.contains("\"file\""),
        "{err}"
    );
    // A rework that makes it longer is refused both times; one that makes
    // it shorter is fine, however long the skill is.
    let grown = review(serde_json::json!([5]), &format!("## Rollback\n\n{lesson}"));
    assert!(to_proposal_shown(&grown, &lib, &all).is_err());
    assert!(settle(&grown, &lib, &all).is_err());
    let shorter = review(
        serde_json::json!([6]),
        "## Long\n\n- a line of it, 900 times",
    );
    let p = to_proposal_shown(&shorter, &lib, &all).unwrap().unwrap();
    assert_eq!(p.about(), "reworks “Long” (900 lines out, 1 in)");

    // Asked again in vain, a new section goes to a file with a pointer.
    let p = settle(&more, &lib, &all).unwrap().unwrap();
    assert_eq!(p.files.len(), 1);
    assert_eq!(p.files[0].path, "references/mail-queue-stuck.md");
    assert_eq!(p.files[0].content.trim(), lesson.trim());
    assert!(
        p.body.trim_end().ends_with(
            "## Mail Queue: Stuck\n\nRead `references/mail-queue-stuck.md` before this."
        )
    );
    store.save(&p).unwrap();
    let path = store.accept(&p.id, &lib).unwrap();
    assert!(
        path.with_file_name("references")
            .join("mail-queue-stuck.md")
            .is_file()
    );
}

#[test]
fn a_rework_keeps_what_changed_elsewhere_since_and_never_overwrites_it() {
    let (_dir, lib, store) = setup("stale", RUNBOOK);
    let steps = propose(
        &lib,
        serde_json::json!([3]),
        "## Steps\n\n1. build\n2. deploy.sh",
    );
    let checks = propose(
        &lib,
        serde_json::json!([4]),
        "## Checks\n\n- open the site\n- and the shop",
    );
    let also_steps = Proposal {
        id: "p-also".into(),
        ..propose(
            &lib,
            serde_json::json!([3]),
            "## Steps\n\n1. build\n2. ask Anna",
        )
    };
    let canary = Proposal {
        id: "p-canary".into(),
        ..propose(&lib, serde_json::json!([]), "## Canary\n\n- one host first")
    };
    for (id, p) in [("p-steps", &steps), ("p-checks", &checks)] {
        store
            .save(&Proposal {
                id: id.into(),
                ..p.clone()
            })
            .unwrap();
    }
    store.save(&also_steps).unwrap();
    store.save(&canary).unwrap();
    // In any order, each does exactly what it showed.
    for id in ["p-canary", "p-checks", "p-steps"] {
        store.accept(id, &lib).unwrap();
    }
    assert_eq!(
        body(&lib),
        "# Runbook\n\n## When to Use\n\n- before a deploy\n\n## Steps\n\n1. build\n2. \
         deploy.sh\n\n## Checks\n\n- open the site\n- and the shop\n\n## Rollback\n\n- switch \
         back\n\n## Canary\n\n- one host first"
    );
    // The same line reworked twice: the second is refused and still waits.
    let before = body(&lib);
    let err = store.accept("p-also", &lib).unwrap_err();
    assert!(
        err.contains("changed since") && err.contains("same place"),
        "{err}"
    );
    assert_eq!(body(&lib), before);
    assert_eq!(store.list().unwrap().len(), 1);
    assert!(matches!(store.list().unwrap()[0].kind, Kind::Patch { .. }));
}

#[test]
fn a_point_for_the_last_section_stays_there_when_another_came_after_it() {
    for replaces in [serde_json::json!([]), serde_json::json!([5])] {
        let (_dir, lib, store) = setup("last-section", RUNBOOK);
        let copied = replaces.as_array().is_some_and(|r| !r.is_empty());
        let text = if copied { "- switch back\n" } else { "" };
        let p = propose(
            &lib,
            replaces,
            &format!("## Rollback\n\n{text}- tell the team"),
        );
        assert!(!p.rewrites());
        assert_eq!(p.diff, "@@ Rollback\n+ - tell the team\n");
        assert_eq!(p.about(), "adds to “Rollback” (0 lines out, 1 in)");
        store.offer(&p).unwrap();
        // The same lesson, written after the skill changed, waits once.
        lib.rewrite(
            "deploy-runbook",
            &format!("{RUNBOOK}\n## Pitfalls\n\n- dns\n"),
        )
        .unwrap();
        store.accept(&p.id, &lib).unwrap();
        assert!(
            body(&lib)
                .ends_with("## Rollback\n\n- switch back\n- tell the team\n\n## Pitfalls\n\n- dns"),
            "{}",
            body(&lib)
        );
    }
}

#[test]
fn two_new_sections_of_one_name_become_one() {
    let (_dir, lib, store) = setup("same-section", RUNBOOK);
    let a = propose(&lib, serde_json::json!([]), "## Pitfalls\n\n- dns");
    let mut b = propose(
        &lib,
        serde_json::json!([]),
        "## Pitfalls\n\n- dns\n- the cache",
    );
    b.id = "p-other".into();
    for p in [&a, &b] {
        store.save(p).unwrap();
        store.accept(&p.id, &lib).unwrap();
    }
    assert!(body(&lib).ends_with("- switch back\n\n## Pitfalls\n\n- dns\n- the cache"));
}

#[test]
fn a_section_is_never_there_twice() {
    let (_dir, lib, _store) = setup("doubled", RUNBOOK);
    // The whole skill given as its title's section, and a section brought
    // along that the skill has further down.
    for (replaces, text) in [
        (serde_json::json!([1]), RUNBOOK.to_string()),
        (
            serde_json::json!([4]),
            "## Checks\n\n- open the site\n\n## Rollback\n\n- ask first".to_string(),
        ),
    ] {
        let review = review(replaces, &text);
        let why = to_proposal_shown(&review, &lib, &shown(&lib, 50_000)).unwrap_err();
        assert!(why.contains("twice"), "{why}");
        assert!(settle(&review, &lib, &shown(&lib, 50_000)).is_err());
    }
}

#[test]
fn a_long_skill_does_not_grow_by_small_steps_either() {
    let long = format!("{RUNBOOK}\n## Log\n\n{}", "- a line of text\n".repeat(800));
    let (_dir, lib, _store) = setup("small-steps", &long);
    let review = review(
        serde_json::json!([]),
        "## Rollback\n\n- tell the team first",
    );
    assert!(to_proposal_shown(&review, &lib, &shown(&lib, 50_000)).is_err());
    let p = settle(&review, &lib, &shown(&lib, 50_000))
        .unwrap()
        .unwrap();
    assert_eq!(p.files[0].path, "references/rollback.md");
    assert!(p.body.len() < long.len() + 200);
}

/// Lessons written against one text, accepted in any order: each stands
/// once, under its heading, and nothing the skill said is lost.
#[test]
fn lessons_accepted_in_any_order_each_land_where_they_belong() {
    let mut seed = 7u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    let base = format!("{RUNBOOK}\n### Database\n\n- restore it\n");
    // The section, and its number in the text (0: a new one).
    let places = [
        ("## Steps", 3),
        ("## Checks", 4),
        ("## Rollback", 5),
        ("### Database", 6),
        ("## Pitfalls", 0),
        ("## Contacts", 0),
    ];
    let (mut taken, mut refused) = (0, 0);
    for round in 0..60 {
        let (_dir, lib, store) = setup("any-order", &base);
        let mut waiting = Vec::new();
        for n in 0..5 {
            let (heading, number) = places[next(places.len())];
            let lesson = format!("- lesson {round}-{n}");
            let found = sections::sections(&base);
            let p = if number > 0 && next(2) == 0 {
                let section = &found[number - 1];
                let said = base[section.start..section.end].trim_end();
                propose(
                    &lib,
                    serde_json::json!([number]),
                    &format!("{said}\n{lesson}"),
                )
            } else {
                propose(
                    &lib,
                    serde_json::json!([]),
                    &format!("{heading}\n\n{lesson}"),
                )
            };
            assert!(!p.rewrites());
            let p = Proposal {
                id: format!("p-{round}-{n}"),
                ..p
            };
            store.save(&p).unwrap();
            waiting.insert(next(waiting.len() + 1), (p.id, heading, lesson));
        }
        for (id, heading, lesson) in waiting {
            let before = body(&lib);
            if store.accept(&id, &lib).is_err() {
                assert_eq!(body(&lib), before);
                refused += 1;
                continue;
            }
            taken += 1;
            let now = body(&lib);
            for line in before.lines() {
                assert!(now.lines().any(|l| l == line), "{line} is gone from\n{now}");
            }
            let under = sections::sections(&now)
                .into_iter()
                .filter(|s| now[s.start..s.end].lines().any(|l| l == lesson))
                .map(|s| format!("{} {}", "#".repeat(s.level), s.title))
                .collect::<Vec<_>>();
            assert_eq!(under, [heading], "{lesson} in\n{now}");
            assert_eq!(sections::doubled(&base, &now), None);
        }
    }
    assert_eq!((taken, refused), (300, 0));
}

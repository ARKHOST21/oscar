//! Each proposal waits on its own: a yes takes exactly what was shown for
//! it, a no refuses only that, accepting one never refuses another, and
//! nothing learned is lost on the way.

use oscar_learn::proposal::{Kind, Offered, Proposal, ProposalFile, ProposalStore, apply};
use oscar_learn::{parse, to_proposal};
use oscar_skills::{Flags, Library, Origin, Skill};
use std::path::Path;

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
fn a_yes_takes_only_what_was_shown_for_it() {
    let (_dir, lib, store) = setup("two-updates");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let second = update(&lib, "## Canary\n\n- ship to one host first\n");
    assert_eq!(store.offer(&first).unwrap(), Offered::New);
    let shown = store.load(&first.id).unwrap();
    // Proposed after the first was shown: the first stays as it was.
    assert_eq!(store.offer(&second).unwrap(), Offered::New);
    let now = store.load(&first.id).unwrap();
    assert_eq!(
        (&now.body, &now.diff, &now.rationale),
        (&shown.body, &shown.diff, &shown.rationale)
    );
    assert_eq!(store.list().unwrap().len(), 2);

    store.accept(&first.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert_eq!(count(&body, "## Rollback"), 1, "{body}");
    assert!(!body.contains("## Canary"), "never shown: {body}");
    // The other still waits, and goes under the first.
    let waiting = store.list().unwrap();
    assert_eq!(waiting.len(), 1);
    store.accept(&second.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert_eq!(
        body.trim(),
        format!(
            "{}\n\n## Rollback\n\n- keep the previous release\n\n## Canary\n\n- ship to one \
             host first",
            RUNBOOK.trim()
        )
    );
}

#[test]
fn a_no_refuses_only_that_one() {
    let (_dir, lib, store) = setup("one-no");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let second = update(&lib, "## Canary\n\n- ship to one host first\n");
    store.offer(&first).unwrap();
    store.offer(&second).unwrap();
    store.reject(&first.id).unwrap();
    store.accept(&second.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(
        body.contains("## Canary") && !body.contains("## Rollback"),
        "{body}"
    );
}

#[test]
fn an_update_says_what_it_adds_not_what_its_skill_is() {
    let (_dir, lib, _store) = setup("about");
    let p = update(&lib, "## Rollback\n\n- keep the previous release\n");
    assert_eq!(p.about(), "Rollback");
    let (_dir, lib, _store) = with_builtin("about-notes");
    let p = notes(&lib, "## Notes\n\n- set In-Reply-To\n");
    assert_eq!(p.about(), "set In-Reply-To");
}

#[test]
fn the_same_lesson_again_adds_nothing() {
    let (_dir, lib, store) = setup("same-again");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let again = update(&lib, "## Rollback\n\n- keep the previous release\n");
    assert_eq!(store.offer(&first).unwrap(), Offered::New);
    let already = Offered::Already {
        id: first.id.clone(),
    };
    assert_eq!(store.offer(&again).unwrap(), already);
    // Also after the skill changed meanwhile: the lesson counts, not the
    // text it was written against.
    lib.rewrite("deploy-runbook", &format!("{RUNBOOK}\n- and a hotfix\n"))
        .unwrap();
    let later = update(&lib, "## Rollback\n\n- keep the previous release\n");
    assert_eq!(store.offer(&later).unwrap(), already);
    assert_eq!(store.list().unwrap().len(), 1);
}

#[test]
fn a_lesson_is_not_taken_for_one_that_waits_when_it_is_not() {
    // Removed from the skill by hand, then learned again: the proposal
    // waiting was written against a text that had it, which is no reason
    // to drop it.
    let (_dir, lib, store) = setup("learned-again");
    lib.rewrite(
        "deploy-runbook",
        &format!("{RUNBOOK}\n## Rollback\n\n- keep the previous release\n"),
    )
    .unwrap();
    store
        .offer(&update(&lib, "## Canary\n\n- ship to one host first\n"))
        .unwrap();
    lib.rewrite("deploy-runbook", RUNBOOK).unwrap();
    let again = update(&lib, "## Rollback\n\n- keep the previous release\n");
    assert_eq!(store.offer(&again).unwrap(), Offered::New);

    // The start of a longer line that says otherwise.
    let (_dir, lib, store) = setup("longer-line");
    store
        .offer(&update(&lib, "- restart the proxy only when idle\n"))
        .unwrap();
    let other = update(&lib, "- restart the proxy\n");
    assert_eq!(store.offer(&other).unwrap(), Offered::New);
}

/// `into` with `parts` added to it, as Oscar 0.1.76 and 0.1.77 kept them:
/// one proposal that holds all, the others in `combined/`.
fn join_as_before(root: &Path, into: &Proposal, parts: &[&Proposal]) -> Proposal {
    std::fs::create_dir_all(root.join("combined")).unwrap();
    let mut joined = into.clone();
    for part in parts {
        let added = match &part.kind {
            Kind::Patch { .. } => oscar_learn::appended(part).unwrap(),
            _ => part.body.trim(),
        };
        joined.body = format!("{}\n\n{added}", joined.body.trim_end());
        for file in &part.files {
            if !joined.files.contains(file) {
                joined.files.push(file.clone());
            }
        }
        joined.rationale = format!(
            "{} Added from {}: {}",
            joined.rationale.trim_end(),
            part.id,
            part.rationale.trim()
        );
        joined.joined.push(part.id.clone());
        joined.joined.extend(part.joined.iter().cloned());
        let aside = serde_json::json!({"into": into.id, "how": "joined", "proposal": part});
        std::fs::write(
            root.join("combined").join(format!("{}.json", part.id)),
            aside.to_string(),
        )
        .unwrap();
        let _ = std::fs::remove_file(root.join(format!("{}.json", part.id)));
    }
    if let Kind::Patch { base_body } = &joined.kind {
        joined.diff = oscar_learn::proposal::diff(base_body, &joined.body);
    }
    ProposalStore::new(root).save(&joined).unwrap();
    joined
}

fn same(a: &Proposal, b: &Proposal) {
    let of = |p: &Proposal| {
        let mut v = serde_json::to_value(p).unwrap();
        // Trailing line breaks are nothing to a skill.
        v["body"] = p.body.trim_end().into();
        v
    };
    assert_eq!(of(a), of(b));
}

/// `p` as it waits after its joined lessons were separated from it.
fn parted(p: &Proposal) -> Proposal {
    Proposal {
        id: format!("{}-own", p.id),
        ..p.clone()
    }
}

#[test]
fn updates_joined_before_wait_on_their_own_again() {
    let (dir, lib, store) = setup("part");
    let root = dir.join("skills/.proposals");
    let mut a = update(&lib, "## A\n\n- a\n");
    let mut b = update(&lib, "## B\n\n- b\n");
    let c = update(&lib, "## C\n\n- c\n");
    a.files = vec![ProposalFile {
        path: "references/a.md".into(),
        content: "a\n".into(),
    }];
    b.files = vec![ProposalFile {
        path: "references/b.md".into(),
        content: "b\n".into(),
    }];
    a.diff.push_str("+ references/a.md (2 characters)\n");
    b.diff.push_str("+ references/b.md (2 characters)\n");
    // Each way in parts them first.
    type Way = fn(&ProposalStore, &Library, &Proposal);
    let ways: [(&str, Way); 3] = [
        ("list", |s, _, _| {
            s.list().unwrap();
        }),
        ("load", |s, _, b| {
            s.load(&b.id).unwrap();
        }),
        ("description", |s, _, b| {
            s.set_description(&b.id, &b.description).unwrap();
        }),
    ];
    for (way, run) in ways {
        join_as_before(&root, &a, &[&b, &c]);
        run(&store, &lib, &b);
        let waiting = store.list().unwrap();
        assert_eq!(waiting.len(), 3, "{way}");
        for p in [&parted(&a), &b, &c] {
            same(&store.load(&p.id).unwrap(), p);
            store.reject(&p.id).unwrap();
        }
    }

    // One inside another that was joined itself.
    let nested = join_as_before(&root, &b, &[&c]);
    join_as_before(&root, &a, &[&nested]);
    assert_eq!(store.list().unwrap().len(), 3);
    for p in [&parted(&a), &parted(&b), &c] {
        same(&store.load(&p.id).unwrap(), p);
        store.reject(&p.id).unwrap();
    }

    // A yes or no meant for the joined one (a button on an old notice)
    // decides none of them, and says why.
    join_as_before(&root, &a, &[&b, &c]);
    for err in [
        store.accept(&a.id, &lib).unwrap_err(),
        store.reject(&a.id).unwrap_err(),
    ] {
        assert!(
            err.contains("held several lessons") && err.contains("nothing was decided"),
            "{err}"
        );
    }
    assert_eq!(store.list().unwrap().len(), 3);
    assert_eq!(
        lib.get("deploy-runbook").unwrap().body.trim(),
        RUNBOOK.trim()
    );
    // Each on its own then.
    store.accept(&parted(&a).id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(
        body.contains("## A") && !body.contains("## B") && !body.contains("## C"),
        "{body}"
    );
    // A no on one leaves the rest.
    store.reject(&b.id).unwrap();
    store.accept(&c.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(body.contains("## C") && !body.contains("## B"), "{body}");
    assert!(store.list().unwrap().is_empty());
}

#[test]
fn a_new_offer_parts_joined_ones_first() {
    let (dir, lib, store) = setup("part-offer");
    let mut a = update(&lib, "## A\n\n- a, see references/x.md\n");
    let mut b = update(&lib, "## B\n\n- b\n");
    // The same file came with both, and was kept once: each has it again.
    a.files = vec![ProposalFile {
        path: "references/x.md".into(),
        content: "x\n".into(),
    }];
    b.files = a.files.clone();
    join_as_before(&dir.join("skills/.proposals"), &a, &[&b]);
    assert_eq!(store.load(&parted(&a).id).unwrap().files, a.files);
    assert_eq!(store.load(&b.id).unwrap().files, a.files);
    let again = update(&lib, "## B\n\n- b\n");
    assert_eq!(
        store.offer(&again).unwrap(),
        Offered::Already { id: b.id.clone() }
    );
    assert_eq!(store.list().unwrap().len(), 2);
}

#[test]
fn a_part_takes_its_file_along_also_when_the_skill_names_it() {
    let (dir, lib, store) = setup("part-file");
    let root = dir.join("skills/.proposals");
    lib.rewrite(
        "deploy-runbook",
        &format!("{RUNBOOK}\nMore in `references/rollback.md`.\n"),
    )
    .unwrap();
    let a = update(&lib, "## A\n\n- a\n");
    let mut b = update(&lib, "## B\n\n- b\n");
    b.files = vec![ProposalFile {
        path: "references/rollback.md".into(),
        content: "b\n".into(),
    }];
    join_as_before(&root, &a, &[&b]);
    // Another one that waited in it without being listed: it says where.
    let aside = serde_json::json!({"into": a.id, "how": "joined", "proposal": b});
    std::fs::write(root.join("combined/p-same.json"), aside.to_string()).unwrap();
    assert!(store.load(&parted(&a).id).unwrap().files.is_empty());
    assert_eq!(store.load(&b.id).unwrap().files, b.files);
    let err = store.load("p-same").unwrap_err();
    assert!(
        err.contains(&format!(
            "was added to '{}', which holds it now",
            parted(&a).id
        )),
        "{err}"
    );
}

#[test]
fn joined_notes_and_new_skills_part_too() {
    let (dir, lib, store) = with_builtin("part-notes");
    let root = dir.join("skills/.proposals");
    let a = notes(&lib, "## Threading\n\n- set In-Reply-To\n");
    let b = notes(&lib, "## Drafts\n\n- read the draft back\n");
    join_as_before(&root, &a, &[&b]);
    let draft = new_skill("deploy-web", "# Deploy web\n\n- wrong step\n");
    let fixed = new_skill("deploy-web", "# Deploy web\n\n- right step\n");
    join_as_before(&root, &draft, &[&fixed]);
    assert_eq!(store.list().unwrap().len(), 4);
    for p in [&parted(&a), &b, &parted(&draft), &fixed] {
        same(&store.load(&p.id).unwrap(), p);
    }
}

#[test]
fn a_joined_one_whose_part_is_gone_stays_whole() {
    let (dir, lib, store) = setup("part-gone");
    let root = dir.join("skills/.proposals");
    let a = update(&lib, "## A\n\n- a\n");
    let b = update(&lib, "## B\n\n- b\n");
    join_as_before(&root, &a, &[&b]);
    std::fs::remove_file(root.join("combined").join(format!("{}.json", b.id))).unwrap();
    let waiting = store.list().unwrap();
    assert_eq!(waiting.len(), 1);
    // Nothing is lost: it says all it holds, and accepting takes that.
    assert!(waiting[0].diff.contains("+ ## A") && waiting[0].diff.contains("+ ## B"));
    store.accept(&a.id, &lib).unwrap();
    let body = lib.get("deploy-runbook").unwrap().body;
    assert!(body.contains("## A") && body.contains("## B"), "{body}");
}

#[test]
fn an_update_written_against_an_earlier_text_goes_at_the_end_of_the_text_now() {
    let (_dir, lib, store) = setup("stale-append");
    let first = update(&lib, "## Rollback\n\n- keep the previous release\n");
    let second = update(&lib, "## Canary\n\n- ship to one host first\n");
    store.save(&first).unwrap();
    store.save(&second).unwrap();

    // The later one accepted first (by id): the earlier one no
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
fn a_stale_change_to_text_that_changed_too_is_still_refused() {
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
    lib.rewrite(
        "deploy-runbook",
        &RUNBOOK.replace("- before a deploy", "- before a deploy and a hotfix"),
    )
    .unwrap();
    let err = store.accept(&rewrite.id, &lib).unwrap_err();
    assert!(err.contains("changed since"), "{err}");
    assert!(
        lib.get("deploy-runbook")
            .unwrap()
            .body
            .contains("- before a deploy and a hotfix")
    );
    assert_eq!(store.list().unwrap().len(), 1, "it still waits");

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
fn supporting_files_are_kept_and_none_is_overwritten() {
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
    assert_eq!(store.offer(&b).unwrap(), Offered::New);
    let path = store.accept(&a.id, &lib).unwrap();
    store.accept(&b.id, &lib).unwrap();
    let dir = path.parent().unwrap();
    assert!(dir.join("references/rollback.md").is_file());
    assert!(dir.join("references/canary.md").is_file());

    // A file of the same name with other contents: both wait …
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
fn notes_for_a_built_in_skill_go_under_the_ones_accepted_before() {
    let (_dir, lib, store) = with_builtin("notes");
    let first = notes(&lib, "## Threading\n\n- set In-Reply-To\n");
    let second = notes(&lib, "## Drafts\n\n- read the draft back\n");
    let again = notes(&lib, "## Drafts\n\n- read the draft back\n");
    assert_eq!(store.offer(&first).unwrap(), Offered::New);
    assert_eq!(store.offer(&second).unwrap(), Offered::New);
    assert_eq!(
        store.offer(&again).unwrap(),
        Offered::Already {
            id: second.id.clone()
        }
    );
    store.accept(&first.id, &lib).unwrap();
    let kept = lib.notes("mailer").unwrap().text;
    assert_eq!(kept.trim(), "## Threading\n\n- set In-Reply-To");
    store.accept(&second.id, &lib).unwrap();
    let kept = lib.notes("mailer").unwrap().text;
    assert_eq!(
        kept.trim(),
        "## Threading\n\n- set In-Reply-To\n\n## Drafts\n\n- read the draft back"
    );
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
fn drafts_of_one_new_skill_stay_apart_and_one_becomes_it() {
    let dir = tmp("creates");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    let draft = new_skill("deploy-web", "# Deploy web\n\n- wrong step\n");
    let fixed = new_skill("deploy-web", "# Deploy web\n\n- right step\n");
    assert_eq!(store.offer(&draft).unwrap(), Offered::New);
    assert_eq!(store.offer(&fixed).unwrap(), Offered::New);
    store.accept(&fixed.id, &lib).unwrap();
    // The other is never added to it.
    let err = store.accept(&draft.id, &lib).unwrap_err();
    assert!(
        err.contains("already a skill") && err.contains("still waits"),
        "{err}"
    );
    assert_eq!(
        lib.get("deploy-web").unwrap().body.trim(),
        "# Deploy web\n\n- right step"
    );
    store.reject(&draft.id).unwrap();
}

#[test]
fn a_new_skill_never_changes_a_skill_that_took_its_name_meanwhile() {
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
    let before = std::fs::read_to_string(lib.get("deploy-web").unwrap().path).unwrap();
    let err = store.accept(&waiting.id, &lib).unwrap_err();
    assert!(err.contains("already a skill"), "{err}");
    assert_eq!(
        std::fs::read_to_string(lib.get("deploy-web").unwrap().path).unwrap(),
        before
    );
    assert_eq!(store.list().unwrap().len(), 1, "it still waits");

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
fn a_proposal_of_an_earlier_version_reads_as_it_was() {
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
    assert_eq!(oscar_learn::appended(&p), Some("y"));
}

#[test]
fn lessons_offered_at_once_from_several_processes_are_all_kept() {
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
    assert_eq!(waiting.len(), 8, "{waiting:?}");
    for p in &waiting {
        store.accept(&p.id, &lib).unwrap();
    }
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

#[test]
fn a_shorter_note_is_kept_beside_a_longer_line_that_starts_like_it() {
    let (_dir, lib, store) = with_builtin("shorter-note");
    let longer = notes(&lib, "- restart the proxy only when idle");
    let shorter = notes(&lib, "- restart the proxy");
    store.offer(&longer).unwrap();
    assert_eq!(store.offer(&shorter).unwrap(), Offered::New);
    store.accept(&longer.id, &lib).unwrap();
    store.accept(&shorter.id, &lib).unwrap();
    assert_eq!(
        lib.notes("mailer").unwrap().text.trim(),
        "- restart the proxy only when idle\n\n- restart the proxy"
    );
}

#[test]
fn a_new_skill_that_could_not_be_written_whole_leaves_no_half() {
    let dir = tmp("half");
    let lib = Library::new(dir.join("skills"));
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    let file = |path: String| ProposalFile {
        path,
        content: "steps\n".into(),
    };
    let mut p = new_skill(
        "deploy-web",
        "# Deploy web\n\n## When to Use\n\n- deploys\n",
    );
    // A name no file system takes: the skill is written, this file is not.
    p.files = vec![
        file("references/steps.md".into()),
        file(format!("references/{}.md", "a".repeat(300))),
    ];
    store.offer(&p).unwrap();
    assert!(store.accept(&p.id, &lib).is_err());
    assert!(!dir.join("skills/deploy-web").exists());
    assert_eq!(store.list().unwrap().len(), 1, "it still waits");
    // Its name is free: accepted once the file can be written.
    p.files.pop();
    store.save(&p).unwrap();
    store.accept(&p.id, &lib).unwrap();
    assert!(dir.join("skills/deploy-web/references/steps.md").is_file());
}

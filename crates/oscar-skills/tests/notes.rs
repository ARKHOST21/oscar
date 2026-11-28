//! Local notes on read-only skills: kept beside the skill, loaded under its
//! text, flagged when the skill changed under them, in the ledger so they
//! roll back like any change.

use oscar_skills::ledger::Ledger;
use oscar_skills::notes::{fingerprint, takes_notes};
use oscar_skills::{Library, Origin, Skill};

fn built_in(dir: &std::path::Path, name: &str, body: &str, version: &str) {
    let folder = dir.join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        format!(
            "---\nname: {name}\ndescription: Read and send mail from the CLI.\nversion: {version}\nauthor: Oscar\n---\n\n{body}"
        ),
    )
    .unwrap();
}

fn library(tag: &str) -> (oscar_testkit::TempDir, Library) {
    let dir = oscar_testkit::TempDir::new(&format!("notes-{tag}"));
    built_in(
        &dir.join("bundled"),
        "himalaya",
        "# Himalaya\n\n## When to Use\n\n- mail\n",
        "2.0.0",
    );
    let lib = Library::with_bundled(dir.join("bundled"), dir.join("skills"));
    (dir, lib)
}

#[test]
fn notes_sit_under_a_built_in_skill_wherever_it_loads() {
    let (dir, lib) = library("load");
    let skill = lib.get("himalaya").unwrap();
    assert!(takes_notes(&skill));
    assert_eq!(lib.notes("himalaya"), None);
    assert_eq!(
        lib.get_enabled("himalaya").unwrap().body,
        skill.body,
        "none yet"
    );

    lib.add_notes(
        "himalaya",
        "## Accounts\n\n- `-a <account>` is an option, never part of a query",
        &fingerprint(&skill),
        "accept",
        "proposal p-1",
    )
    .unwrap();
    let loaded = lib.get_enabled("himalaya").unwrap();
    assert!(
        loaded.body.starts_with(skill.body.trim_end()),
        "the skill's text first"
    );
    assert!(loaded.body.contains("## Local notes"), "{}", loaded.body);
    assert!(loaded.body.contains("approved by the user"));
    assert!(loaded.body.contains("`-a <account>` is an option"));
    assert!(!loaded.body.contains("earlier version"));
    // The skill itself is untouched, and its notes are not a skill.
    assert_eq!(lib.get("himalaya").unwrap().body, skill.body);
    assert!(lib.list().unwrap().iter().all(|s| s.name != ".notes"));
    assert_eq!(lib.noted(), vec!["himalaya".to_string()]);

    // The same notes again add nothing.
    lib.add_notes(
        "himalaya",
        "## Accounts\n\n- `-a <account>` is an option, never part of a query",
        "x",
        "accept",
        "",
    )
    .unwrap();
    assert_eq!(
        lib.notes("himalaya")
            .unwrap()
            .text
            .matches("## Accounts")
            .count(),
        1
    );
    // More notes go under the first.
    lib.add_notes(
        "himalaya",
        "## Folders\n\n- `-m` picks the mailbox",
        "x",
        "accept",
        "",
    )
    .unwrap();
    let text = lib.notes("himalaya").unwrap().text;
    assert!(text.find("## Accounts").unwrap() < text.find("## Folders").unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn notes_are_for_skills_oscar_does_not_change() {
    let (dir, lib) = library("own");
    lib.create(&Skill {
        name: "mine".into(),
        description: "Personal deploy steps.".into(),
        version: "0.1.0".into(),
        author: "Oscar".into(),
        platforms: vec![],
        origin: Origin::User,
        agent_managed: false,
        pinned: false,
        body: "# Mine\n\n## When to Use\n\n- always\n".into(),
        path: Default::default(),
    })
    .unwrap();
    assert!(!takes_notes(&lib.get("mine").unwrap()));
    let err = lib.add_notes("mine", "x", "y", "accept", "").unwrap_err();
    assert!(err.to_string().contains("change its text instead"), "{err}");
    assert!(lib.add_notes("../etc", "x", "y", "accept", "").is_err());

    // A project's skill is unique only in its folder: no notes by name.
    let project = dir.join("project");
    built_in(
        &project,
        "deploy",
        "# Deploy\n\n## When to Use\n\n- here\n",
        "1.0.0",
    );
    let lib = Library::with_bundled(dir.join("bundled"), dir.join("skills"))
        .with_external(Origin::Project, project);
    assert!(!takes_notes(&lib.get("deploy").unwrap()));
    assert!(lib.add_notes("deploy", "x", "y", "accept", "").is_err());

    // Notes on a bundled skill whose name a skill of the user's takes: they
    // do not load into the user's skill.
    let base = fingerprint(&lib.get("himalaya").unwrap());
    lib.add_notes("himalaya", "- bundled notes", &base, "accept", "")
        .unwrap();
    // (Made by hand: the library refuses a bundled name.)
    let own = dir.join("skills").join("himalaya");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(
        own.join("SKILL.md"),
        "---\nname: himalaya\ndescription: Personal mail steps.\nauthor: Oscar\n---\n\n# Mail\n\n## When to Use\n\n- mail\n",
    )
    .unwrap();
    let loaded = lib.get_enabled("himalaya").unwrap();
    assert_eq!(loaded.origin, Origin::User);
    assert!(!loaded.body.contains("Local notes"), "{}", loaded.body);
    assert!(!lib.notes_stale(&loaded));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn notes_written_for_an_earlier_text_mark_the_notes_for_a_check() {
    let (dir, lib) = library("older");
    let current = fingerprint(&lib.get("himalaya").unwrap());
    lib.add_notes("himalaya", "- first", &current, "accept", "")
        .unwrap();
    assert!(!lib.notes_stale(&lib.get("himalaya").unwrap()));
    // A proposal made against an earlier text, accepted now.
    lib.add_notes("himalaya", "- older", "1.0.0/00000000", "accept", "")
        .unwrap();
    assert!(lib.notes_stale(&lib.get("himalaya").unwrap()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_update_of_the_skill_flags_its_notes_until_they_are_checked() {
    let (dir, lib) = library("stale");
    let before = lib.get("himalaya").unwrap();
    lib.add_notes(
        "himalaya",
        "- use `-m` for the mailbox",
        &fingerprint(&before),
        "accept",
        "",
    )
    .unwrap();
    assert!(!lib.notes_stale(&before));

    // A release brings a new text of the skill.
    built_in(
        &dir.join("bundled"),
        "himalaya",
        "# Himalaya\n\n## When to Use\n\n- mail, version 3\n",
        "3.0.0",
    );
    let after = lib.get("himalaya").unwrap();
    assert!(lib.notes_stale(&after));
    let loaded = lib.get_enabled("himalaya").unwrap();
    assert!(loaded.body.contains("version 3"), "the new text loads");
    assert!(
        loaded
            .body
            .contains("written for an earlier version of it: check that they still hold"),
        "{}",
        loaded.body
    );
    // Notes added now keep the flag: the old ones still need a look.
    lib.add_notes("himalaya", "- another", &fingerprint(&after), "accept", "")
        .unwrap();
    assert!(lib.notes_stale(&after));
    assert!(lib.check_notes("himalaya", "user").unwrap());
    assert!(!lib.notes_stale(&after));
    assert!(
        !lib.get_enabled("himalaya")
            .unwrap()
            .body
            .contains("earlier version")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn notes_are_in_the_ledger_and_roll_back() {
    let (dir, lib) = library("ledger");
    let base = fingerprint(&lib.get("himalaya").unwrap());
    lib.add_notes("himalaya", "- first", &base, "accept", "proposal p-1")
        .unwrap();
    lib.add_notes("himalaya", "- second", &base, "accept", "proposal p-2")
        .unwrap();
    assert!(lib.clear_notes("himalaya", "user").unwrap());
    assert_eq!(lib.notes("himalaya"), None);
    assert!(!lib.clear_notes("himalaya", "user").unwrap(), "none left");

    let ledger = Ledger::of(&lib);
    let history = ledger.history(Some("himalaya"));
    let actions: Vec<&str> = history.iter().map(|c| c.action.as_str()).collect();
    assert_eq!(actions, vec!["notes", "notes", "notes-clear"]);
    assert!(history.iter().all(|c| c.from.as_deref() == Some("notes")));

    // Undo the clear: both notes are back.
    let said = ledger.rollback(&lib, "himalaya", None).unwrap();
    assert!(said.contains("back as they were"), "{said}");
    let text = lib.notes("himalaya").unwrap().text;
    assert!(
        text.contains("- first") && text.contains("- second"),
        "{text}"
    );
    // The skill itself was never touched.
    assert!(lib.get("himalaya").unwrap().body.contains("- mail"));

    // Undo the second note, then the first: none left.
    ledger.rollback(&lib, "himalaya", None).unwrap();
    assert_eq!(lib.notes("himalaya").unwrap().text, "- first");
    let said = ledger.rollback(&lib, "himalaya", None).unwrap();
    assert!(said.contains("had no notes before that change"), "{said}");
    assert_eq!(lib.notes("himalaya"), None);

    // A rollback is rolled back too.
    let last = ledger
        .history(Some("himalaya"))
        .into_iter()
        .rev()
        .find(|c| c.action == "rollback")
        .unwrap();
    ledger.rollback(&lib, "himalaya", Some(&last.id)).unwrap();
    assert_eq!(lib.notes("himalaya").unwrap().text, "- first");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn notes_an_update_overtook_are_compared_once_then_trimmed_or_cleared() {
    let (dir, lib) = library("overtaken");
    let old = lib.get("himalaya").unwrap();
    let notes = "## Accounts\n\n- `-a work` goes before the query\n- the inbox is `INBOX`";
    lib.add_notes(
        "himalaya",
        notes,
        &fingerprint(&old),
        "accept",
        "proposal p-1",
    )
    .unwrap();
    assert!(!lib.notes_overtaken(&old), "written for this text");

    // An update: overtaken until compared with the new text, once.
    built_in(
        &dir.join("bundled"),
        "himalaya",
        "# Himalaya\n\n## When to Use\n\n- mail\n\n## Accounts\n\n- `-a <account>` goes first\n",
        "2.1.0",
    );
    let new = lib.get("himalaya").unwrap();
    let now = fingerprint(&new);
    assert!(lib.notes_overtaken(&new) && lib.notes_stale(&new));
    assert!(lib.mark_compared("himalaya", &now).unwrap());
    assert!(!lib.notes_overtaken(&new), "compared once per version");
    assert!(lib.notes_stale(&new), "still flagged until decided");
    assert_eq!(
        lib.notes("himalaya").unwrap().text,
        notes,
        "the notes as they were"
    );
    let file = std::fs::read_to_string(lib.notes_dir("himalaya").join("NOTES.md")).unwrap();
    assert!(file.contains(&format!("compared: {now}")), "{file}");
    // Forgotten (a trim refused): compared again.
    lib.mark_compared("himalaya", "").unwrap();
    assert!(lib.notes_overtaken(&new));
    assert!(!lib.mark_compared("nothing-here", &now).unwrap());

    // What the new text lacks stays, checked against it.
    // Notes that changed since the comparison are left as they are.
    let err = lib
        .revise_notes(
            "himalaya",
            "- x",
            &now,
            "notes as they were then",
            "accept",
            "",
        )
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("changed since this proposal was made"),
        "{err}"
    );
    assert_eq!(lib.notes("himalaya").unwrap().text, notes, "untouched");
    let path = lib
        .revise_notes(
            "himalaya",
            "## Accounts\n\n- the inbox is `INBOX`",
            &now,
            notes,
            "accept",
            "proposal p-2",
        )
        .unwrap();
    assert!(path.ends_with("NOTES.md"));
    assert_eq!(
        lib.notes("himalaya").unwrap().text,
        "## Accounts\n\n- the inbox is `INBOX`"
    );
    assert!(!lib.notes_stale(&new) && !lib.notes_overtaken(&new));
    // Nothing left: they go.
    lib.revise_notes(
        "himalaya",
        "  ",
        &now,
        "## Accounts\n\n- the inbox is `INBOX`",
        "accept",
        "proposal p-3",
    )
    .unwrap();
    assert_eq!(lib.notes("himalaya"), None);
    assert!(
        lib.revise_notes("himalaya", "- x", &now, "", "accept", "")
            .is_err(),
        "none to revise"
    );

    // In the ledger: rolled back, the notes come back as they were.
    let ledger = Ledger::of(&lib);
    let actions: Vec<String> = ledger
        .history(Some("himalaya"))
        .iter()
        .map(|c| c.action.clone())
        .collect();
    assert_eq!(actions, ["notes", "notes-trim", "notes-clear"]);
    ledger.rollback(&lib, "himalaya", None).unwrap();
    assert_eq!(
        lib.notes("himalaya").unwrap().text,
        "## Accounts\n\n- the inbox is `INBOX`"
    );
    ledger.rollback(&lib, "himalaya", None).unwrap();
    assert_eq!(lib.notes("himalaya").unwrap().text, notes);
    assert!(lib.notes_stale(&new), "flagged again");

    // A locked skill: no proposal changes its notes (the user's own
    // commands still do).
    lib.set_flags(
        "himalaya",
        oscar_skills::Flags {
            locked: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        lib.revise_notes("himalaya", "- y", &now, notes, "accept", "")
            .is_err()
    );
    assert!(
        lib.add_notes("himalaya", "- y", &now, "accept", "")
            .is_err()
    );
    assert!(lib.check_notes("himalaya", "user").unwrap());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_writers_at_once_lose_nothing() {
    let (dir, lib) = library("writers");
    let base = fingerprint(&lib.get("himalaya").unwrap());
    lib.add_notes("himalaya", "- the first note", &base, "accept", "")
        .unwrap();
    let lib = std::sync::Arc::new(lib);
    let mut writers = Vec::new();
    for w in 0..4 {
        let lib = lib.clone();
        let base = base.clone();
        writers.push(std::thread::spawn(move || {
            for i in 0..15 {
                lib.add_notes("himalaya", &format!("- note {w}-{i}"), &base, "accept", "")
                    .unwrap();
            }
        }));
    }
    // The comparison's mark, beside them.
    let marker = {
        let lib = lib.clone();
        std::thread::spawn(move || {
            for i in 0..60 {
                lib.mark_compared("himalaya", &format!("x/{i}")).unwrap();
            }
        })
    };
    for w in writers {
        w.join().unwrap();
    }
    marker.join().unwrap();
    let text = lib.notes("himalaya").unwrap().text;
    assert!(text.contains("- the first note"), "{text}");
    for w in 0..4 {
        for i in 0..15 {
            assert!(
                text.contains(&format!("- note {w}-{i}")),
                "note {w}-{i} lost"
            );
        }
    }
    // Nothing but the notes in their folder (the ledger copies it whole).
    let names: Vec<String> = std::fs::read_dir(lib.notes_dir("himalaya"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(names, ["NOTES.md"]);
    assert_eq!(lib.noted(), ["himalaya"]);
    let _ = std::fs::remove_dir_all(&*dir);
}

#[test]
fn an_older_lesson_after_a_comparison_is_compared_again() {
    let (dir, lib) = library("older-after");
    let v1 = fingerprint(&lib.get("himalaya").unwrap());
    lib.add_notes("himalaya", "- the first note", &v1, "accept", "")
        .unwrap();
    built_in(
        &dir.join("bundled"),
        "himalaya",
        "# Himalaya\n\n## When to Use\n\n- mail, version 3\n",
        "3.0.0",
    );
    let v3 = lib.get("himalaya").unwrap();
    // Compared, covering none: checked against version 3.
    lib.mark_compared("himalaya", &fingerprint(&v3)).unwrap();
    lib.check_notes("himalaya", "review").unwrap();
    assert!(!lib.notes_stale(&v3) && !lib.notes_overtaken(&v3));
    // A lesson that waited since version 1 is accepted now: written for an
    // earlier text, the notes want a comparison with this one again.
    lib.add_notes("himalaya", "- an older lesson", &v1, "accept", "")
        .unwrap();
    assert!(lib.notes_stale(&v3));
    assert!(
        lib.notes_overtaken(&v3),
        "compared again, not flagged for good"
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

#[test]
fn checking_notes_that_do_not_load_is_refused() {
    let (dir, lib) = library("check-shadowed");
    let base = fingerprint(&lib.get("himalaya").unwrap());
    lib.add_notes("himalaya", "- bundled notes", &base, "accept", "")
        .unwrap();
    // A skill of the user's takes the name (made by hand: the library
    // refuses a bundled name).
    let own = dir.join("skills").join("himalaya");
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(
        own.join("SKILL.md"),
        "---\nname: himalaya\ndescription: Personal mail steps.\nauthor: Oscar\n---\n\n# Mail\n\n## When to Use\n\n- mail\n",
    )
    .unwrap();
    let err = lib.check_notes("himalaya", "user").unwrap_err();
    assert!(err.to_string().contains("do not load now"), "{err}");
    assert_eq!(lib.notes("himalaya").unwrap().base, base, "untouched");
    let _ = std::fs::remove_dir_all(&*dir);
}

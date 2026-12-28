//! Every text of a skill is kept the same way: its SKILL.md, the notes beside
//! a read-only one and its files take a lesson in the section it belongs to,
//! within one length; a skill that got too long gives parts to files, word
//! for word.

use oscar_learn::split::{self, Part, Plan};
use oscar_learn::{Proposal, ProposalFile, Rework, Shown, ShownText, apply, parse, unseen};
use oscar_skills::{Library, sections};

const PDF: &str = "---\nname: pdf\ndescription: Work with PDF files.\nversion: 1.0.0\nauthor: \
                   Oscar\n---\n\n# PDF\n\n## When to Use\n- PDFs\n";
const MAIL: &str = "---\nname: mail-care\ndescription: Look after the mail server.\nversion: \
                    2.0.0\nauthor: Someone\nlicense: MIT\nmetadata:\n  tags: [mail]\n  \
                    related_skills: [dns]\n---\n\n# Mail\n\n## When to Use\n\n- mail\n\n## \
                    Topics\n\n- `references/queue.md` when mail waits\n";
const QUEUE: &str = "# Queue\n\n## Look\n\n- list it\n\n## Retry\n\n- retry all\n";

fn setup(name: &str) -> (oscar_testkit::TempDir, Library) {
    let dir = oscar_testkit::TempDir::new(name);
    let put = |path: &str, text: &str| {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    put("bundled/pdf/SKILL.md", PDF);
    put("skills/mail-care/SKILL.md", MAIL);
    put("skills/mail-care/references/queue.md", QUEUE);
    let lib = Library::with_bundled(dir.join("bundled"), dir.join("skills"));
    (dir, lib)
}

fn review(
    name: &str,
    body: &str,
    replaces: serde_json::Value,
    file: serde_json::Value,
) -> oscar_learn::Review {
    parse(
        &serde_json::json!({
            "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
            "skill": {"name": name, "description": "Something.", "body": body, "extends": name,
                      "replaces": replaces, "file": file},
            "rationale": "it worked"
        })
        .to_string(),
    )
    .unwrap()
}

fn show(shown: &mut Shown, key: &str, text: &str) {
    shown.insert(
        key.to_string(),
        ShownText {
            body: text.to_string(),
            whole: sections::numbered(text, 50_000).whole,
        },
    );
}

fn change(lib: &Library, review: &oscar_learn::Review) -> Result<Proposal, String> {
    let mut shown = Shown::new();
    let notes = lib.notes("pdf").map(|n| n.text).unwrap_or_default();
    show(&mut shown, "pdf", &notes);
    show(&mut shown, "mail-care", &lib.get("mail-care").unwrap().body);
    if let Ok(text) = std::fs::read_to_string(queue(lib)) {
        show(&mut shown, "mail-care/references/queue.md", &text);
    }
    assert_eq!(unseen(review, lib, &shown), None);
    oscar_learn::to_proposal_shown(review, lib, &shown).map(|p| p.expect("a change"))
}

fn queue(lib: &Library) -> std::path::PathBuf {
    lib.skill_dir("mail-care").join("references/queue.md")
}

fn notes(lib: &Library) -> String {
    lib.notes("pdf").map(|n| n.text).unwrap_or_default()
}

fn null() -> serde_json::Value {
    serde_json::Value::Null
}

/// As a file on disk has it, and back.
fn stored(p: &Proposal) -> Proposal {
    serde_json::from_str(&serde_json::to_string(p).unwrap()).unwrap()
}

#[test]
fn a_correction_takes_the_place_of_the_note_it_corrects() {
    let (_dir, lib) = setup("texts-notes");
    let first = change(
        &lib,
        &review("pdf", "- shrink with /ebook\n- 300 dpi", null(), null()),
    );
    apply(&first.unwrap(), &lib).unwrap();
    // The notes have no heading: they are number 0.
    let p = change(
        &lib,
        &review(
            "pdf",
            "[0] - shrink with /printer\n- 300 dpi",
            [0].into(),
            null(),
        ),
    )
    .unwrap();
    assert!(p.rewrites());
    assert_eq!(
        p.notes_shown(),
        "- - shrink with /ebook\n+ - shrink with /printer\n"
    );
    apply(&stored(&p), &lib).unwrap();
    assert_eq!(notes(&lib), "- shrink with /printer\n- 300 dpi");
    // The skill's own text is as it shipped, and the notes say they hold.
    let loaded = lib.get_enabled("pdf").unwrap().body;
    assert!(loaded.starts_with("# PDF\n\n## When to Use\n- PDFs"));
    assert!(loaded.contains("Where they differ from the text above, they hold."));
}

#[test]
fn notes_changed_since_keep_both_changes_or_refuse() {
    let (_dir, lib) = setup("texts-notes-race");
    let start = "## Shrink\n\n- /ebook\n\n## Images\n\n- 300 dpi";
    apply(
        &change(&lib, &review("pdf", start, null(), null())).unwrap(),
        &lib,
    )
    .unwrap();
    let shrink = change(
        &lib,
        &review("pdf", "## Shrink\n\n- /printer", [1].into(), null()),
    );
    let images = change(
        &lib,
        &review("pdf", "## Images\n\n- 400 dpi", [2].into(), null()),
    );
    let other = change(
        &lib,
        &review("pdf", "## Shrink\n\n- /screen", [1].into(), null()),
    );
    apply(&shrink.unwrap(), &lib).unwrap();
    apply(&images.unwrap(), &lib).unwrap();
    let both = "## Shrink\n\n- /printer\n\n## Images\n\n- 400 dpi";
    assert_eq!(notes(&lib), both);
    let other = other.unwrap();
    assert!(apply(&other, &lib).unwrap_err().contains("same place"));
    assert_eq!(notes(&lib), both, "refused: nothing is written");
    // Cleared since: the lesson alone.
    lib.clear_notes("pdf", "user").unwrap();
    apply(&other, &lib).unwrap();
    assert_eq!(notes(&lib), "## Shrink\n\n- /screen");
}

#[test]
fn notes_never_outgrow_the_limit() {
    let (_dir, lib) = setup("texts-notes-room");
    let long = format!("## A\n\n{}", "- a line of notes\n".repeat(600));
    apply(
        &change(&lib, &review("pdf", &long, null(), null())).unwrap(),
        &lib,
    )
    .unwrap();
    let more = format!("## B\n\n{}", "- another line\n".repeat(200));
    let why = change(&lib, &review("pdf", &more, null(), null())).unwrap_err();
    assert!(
        why.contains("the notes on `pdf`") && why.contains("12000"),
        "{why}"
    );
    assert!(change(&lib, &review("pdf", "## A\n\n- short", [1].into(), null())).is_ok());
}

#[test]
fn a_lesson_is_worked_into_the_file_that_has_its_subject() {
    let (_dir, lib) = setup("texts-file");
    let file = serde_json::json!({"path": "references/queue.md",
        "content": "## Retry\n\n- retry per domain, never all", "replaces": [3]});
    let p = change(&lib, &review("mail-care", "", null(), file)).unwrap();
    assert!(p.rewrites(), "it takes a line out: it waits for a yes");
    assert_eq!(
        p.diff,
        "@@ references/queue.md\n@@ Retry\n- - retry all\n+ - retry per domain, never all\n"
    );
    assert_eq!(p.about(), "changes references/queue.md");
    let before = std::fs::read_to_string(lib.skill_dir("mail-care").join("SKILL.md")).unwrap();
    // The file got a line elsewhere meanwhile: both stay.
    std::fs::write(
        queue(&lib),
        QUEUE.replace("- list it", "- list it\n- and count"),
    )
    .unwrap();
    apply(&stored(&p), &lib).unwrap();
    assert_eq!(
        std::fs::read_to_string(queue(&lib)).unwrap(),
        "# Queue\n\n## Look\n\n- list it\n- and count\n\n## Retry\n\n- retry per domain, never \
         all\n"
    );
    let after = std::fs::read_to_string(lib.skill_dir("mail-care").join("SKILL.md")).unwrap();
    assert_eq!(before, after, "the skill has its pointer already");
}

#[test]
fn a_file_changed_in_the_same_place_refuses_before_anything_is_written() {
    let (_dir, lib) = setup("texts-file-race");
    let file = serde_json::json!({"path": "references/queue.md",
        "content": "## Retry\n\n- per domain", "replaces": [3]});
    let p = change(&lib, &review("mail-care", "## More\n\n- new", null(), file)).unwrap();
    std::fs::write(queue(&lib), QUEUE.replace("- retry all", "- wait")).unwrap();
    assert!(apply(&p, &lib).unwrap_err().contains("same place"));
    assert!(!lib.get("mail-care").unwrap().body.contains("## More"));
    // Gone since: the lesson alone.
    std::fs::remove_file(queue(&lib)).unwrap();
    apply(&p, &lib).unwrap();
    assert_eq!(
        std::fs::read_to_string(queue(&lib)).unwrap(),
        "## Retry\n\n- per domain\n"
    );
}

#[test]
fn a_file_only_added_to_says_nothing_twice_and_stays_within_its_length() {
    let (_dir, lib) = setup("texts-file-add");
    let file =
        |content: &str| serde_json::json!({"path": "references/queue.md", "content": content});
    let p = change(
        &lib,
        &review(
            "mail-care",
            "",
            null(),
            file("## Look\n\n- list it\n- sort by age"),
        ),
    )
    .unwrap();
    assert!(!p.rewrites());
    apply(&p, &lib).unwrap();
    let text = std::fs::read_to_string(queue(&lib)).unwrap();
    assert!(
        text.contains("## Look\n\n- list it\n- sort by age\n\n## Retry"),
        "{text}"
    );
    // A section written again with a line more takes nothing out.
    let again = serde_json::json!({"path": "references/queue.md", "replaces": [2],
        "content": "## Look\n\n- list it\n- sort by age\n- count"});
    let p = change(&lib, &review("mail-care", "", null(), again)).unwrap();
    assert!(p.files[0].rework.is_some() && !p.rewrites());
    // Said already: no proposal at all.
    let again = review("mail-care", "", null(), file("## Look\n\n- list it"));
    assert!(oscar_learn::to_proposal(&again, &lib).is_none());
    let long = review(
        "mail-care",
        "",
        null(),
        file(&"- more of it\n".repeat(1_100)),
    );
    let why = change(&lib, &long).unwrap_err();
    assert!(
        why.contains("`references/queue.md` of `mail-care`"),
        "{why}"
    );
}

#[test]
fn what_was_not_shown_is_asked_for_first() {
    let (_dir, lib) = setup("texts-unseen");
    let file = serde_json::json!({"path": "references/queue.md", "content": "x"});
    let on_file = review("mail-care", "", null(), file);
    let mut shown = Shown::new();
    let queue = Some("references/queue.md".to_string());
    assert_eq!(
        unseen(&on_file, &lib, &shown),
        Some(("mail-care".into(), queue.clone()))
    );
    show(&mut shown, "mail-care", &lib.get("mail-care").unwrap().body);
    assert_eq!(
        unseen(&on_file, &lib, &shown),
        Some(("mail-care".into(), queue))
    );
    // A new file, and a skill that was shown: nothing to ask.
    let new = serde_json::json!({"path": "references/dkim.md", "content": "x"});
    assert_eq!(
        unseen(&review("mail-care", "", null(), new), &lib, &shown),
        None
    );
    assert_eq!(
        unseen(&review("pdf", "- a note", null(), null()), &lib, &shown),
        Some(("pdf".into(), None))
    );
}

#[test]
fn accepting_keeps_the_rest_of_the_frontmatter() {
    let (_dir, lib) = setup("texts-front");
    let p = change(
        &lib,
        &review("mail-care", "## Limits\n\n- 100 an hour", null(), null()),
    );
    apply(&p.unwrap(), &lib).unwrap();
    let text = std::fs::read_to_string(lib.skill_dir("mail-care").join("SKILL.md")).unwrap();
    let front = MAIL.split("\n---").next().unwrap();
    assert!(text.starts_with(front), "{text}");
    assert!(text.ends_with("## Limits\n\n- 100 an hour\n"));
}

#[test]
fn proposals_from_before_apply_as_they_did() {
    let (_dir, lib) = setup("texts-old");
    let mut old = change(
        &lib,
        &review("pdf", "## Shrink\n\n- /printer", null(), null()),
    )
    .unwrap();
    old.files = vec![ProposalFile::new("references/x.md", "y")];
    let mut json = serde_json::to_value(&old).unwrap();
    assert!(json["kind"]["Notes"].get("rework").is_none());
    assert!(json["files"][0].get("rework").is_none());
    json["files"] = serde_json::json!([]);
    apply(&serde_json::from_value(json).unwrap(), &lib).unwrap();
    assert_eq!(notes(&lib), "## Shrink\n\n- /printer");
}

// --- A skill that got too long ---

fn long_body() -> String {
    let mut body =
        "# Mail\n\n## When to Use\n\n- mail\n\n## Rules\n\n- tell the team\n".to_string();
    for (name, n) in [("Queue", 140), ("Greylisting", 90), ("Certificates", 160)] {
        body.push_str(&format!(
            "\n## {name}\n\nIntro of {name}.\n\n### Details\n\n"
        ));
        for i in 0..n {
            body.push_str(&format!("- {name} point {i}, with enough words to count\n"));
        }
        body.push_str("\n```sh\n# not a heading\nrun it\n```\n");
    }
    body
}

fn part(path: &str, sections: &[usize]) -> Part {
    Part {
        path: path.into(),
        sections: sections.to_vec(),
        when: "when it is about that.".into(),
    }
}

fn plan(files: Vec<Part>) -> Plan {
    Plan {
        files,
        why: "each is one case".into(),
    }
}

fn lengthened(name: &str) -> (oscar_testkit::TempDir, Library) {
    let (dir, lib) = setup(name);
    lib.rewrite("mail-care", &long_body()).unwrap();
    assert!(split::too_long(&lib.get("mail-care").unwrap()));
    (dir, lib)
}

fn none(_: &str) -> Option<String> {
    None
}

#[test]
fn a_long_skill_gives_parts_to_files_word_for_word_and_can_be_put_back() {
    let (_dir, lib) = lengthened("texts-split");
    let skill = lib.get("mail-care").unwrap();
    let before = std::fs::read(&skill.path).unwrap();
    // 1 Mail, 2 When, 3 Rules, 4 Queue (5), 6 Greylisting (7), 8 Certificates (9)
    let plan = plan(vec![
        part("references/delivery.md", &[4, 5, 6]),
        part("references/certificates.md", &[8]),
    ]);
    let p = split::to_proposal(&skill, &plan, 80_000, &none)
        .unwrap()
        .unwrap();
    assert!(p.rewrites() && p.is_split());
    assert!(
        p.about().starts_with("shorter, nothing lost: "),
        "{}",
        p.about()
    );
    apply(&stored(&p), &lib).unwrap();
    let now = lib.get("mail-care").unwrap();
    assert!(!split::too_long(&now));
    assert!(now.body.contains(
        "## Rules\n\n- tell the team\n\n## Read when it applies\n\n- Read \
         `references/delivery.md` when it is about that. In it: Queue; Greylisting.\n"
    ));
    let read = |f: &str| std::fs::read_to_string(lib.skill_dir("mail-care").join(f)).unwrap();
    let all = format!(
        "{}\n{}\n{}",
        now.body,
        read("references/delivery.md"),
        read("references/certificates.md")
    );
    for line in long_body().lines().filter(|l| !l.is_empty()) {
        assert!(all.lines().any(|l| l == line), "lost: {line}");
    }
    assert!(
        read("references/delivery.md").starts_with("# Delivery\n\n## Queue\n\nIntro of Queue.")
    );
    oscar_skills::ledger::Ledger::of(&lib)
        .rollback(&lib, "mail-care", None)
        .unwrap();
    assert_eq!(std::fs::read(&skill.path).unwrap(), before);
    assert!(
        !lib.skill_dir("mail-care")
            .join("references/delivery.md")
            .exists()
    );
}

#[test]
fn a_plan_that_cannot_be_done_or_does_not_help_is_refused() {
    let (_dir, lib) = lengthened("texts-split-bad");
    let skill = lib.get("mail-care").unwrap();
    let why =
        |files: Vec<Part>| split::to_proposal(&skill, &plan(files), 80_000, &none).unwrap_err();
    assert!(why(vec![part("notes/x.md", &[4])]).contains("references/"));
    assert!(why(vec![part("references/a.md", &[1])]).contains("stays"));
    assert!(why(vec![part("references/a.md", &[2])]).contains("stays"));
    assert!(why(vec![part("references/a.md", &[4000])]).contains("no section [4000]"));
    assert!(why(vec![part("references/a.md", &[0])]).contains("no section [0]"));
    assert!(why(vec![part("references/a.md", &[3])]).contains("still be"));
    let two = vec![part("references/a.md", &[4]), part("references/b.md", &[4])];
    assert!(why(two).contains("two files"));
    // One below it for another file: that one goes there.
    let two = vec![
        part("references/a.md", &[4, 8]),
        part("references/b.md", &[5]),
    ];
    let p = split::to_proposal(&skill, &plan(two), 80_000, &none)
        .unwrap()
        .unwrap();
    assert!(
        p.files[0].content.contains("Intro of Queue.")
            && !p.files[0].content.contains("- Queue point 3,")
    );
    assert!(
        p.files[1].content.contains("### Details")
            && p.files[1].content.contains("- Queue point 3,")
    );
    assert!(p.body.contains("In it: Queue; Certificates.") && p.body.contains("In it: Details."));
    assert!(
        split::to_proposal(&skill, &plan(vec![]), 80_000, &none)
            .unwrap()
            .is_none()
    );
    assert!(split::parse("no").is_err() && split::parse("{\"files\": 3}").is_err());
}

#[test]
fn a_split_and_a_lesson_accepted_before_it_go_together_or_it_is_refused() {
    let (_dir, lib) = lengthened("texts-split-race");
    let skill = lib.get("mail-care").unwrap();
    let plan = plan(vec![part("references/queue-care.md", &[4])]);
    let p = split::to_proposal(&skill, &plan, 80_000, &none);
    let p = p.unwrap_or_else(|e| panic!("{e}")).unwrap();
    // A lesson at the end, and one in what stays.
    let edited = long_body().replace("- tell the team", "- tell the team\n- and the customer")
        + "\n## New\n\n- a lesson\n";
    lib.rewrite("mail-care", &edited).unwrap();
    apply(&p, &lib).unwrap();
    let body = lib.get("mail-care").unwrap().body;
    assert!(body.contains("- and the customer") && body.contains("## New\n\n- a lesson"));
    assert!(!body.contains("Queue point 3,"));
    // One in what moves: refused, and nothing is lost.
    let edited = long_body().replace("- Queue point 3,", "- Queue point three,");
    lib.rewrite("mail-care", &edited).unwrap();
    assert!(apply(&p, &lib).unwrap_err().contains("same place"));
    assert!(
        lib.get("mail-care")
            .unwrap()
            .body
            .contains("Queue point three,")
    );
}

#[test]
fn a_split_adds_to_a_file_the_skill_has() {
    let (_dir, lib) = lengthened("texts-split-into");
    let skill = lib.get("mail-care").unwrap();
    let plan = plan(vec![part("references/queue.md", &[6])]);
    let had = |path: &str| std::fs::read_to_string(lib.skill_dir("mail-care").join(path)).ok();
    // It stays far too long that way: with the largest one moved too.
    let mut plan = plan;
    plan.files.push(part("references/certificates.md", &[8]));
    let p = split::to_proposal(&skill, &plan, 80_000, &had)
        .unwrap()
        .unwrap();
    apply(&p, &lib).unwrap();
    let text = std::fs::read_to_string(queue(&lib)).unwrap();
    assert!(text.starts_with(QUEUE.trim_end()) && text.contains("- Greylisting point 89,"));
}

#[test]
fn a_change_is_carried_into_the_text_as_it_is_now() {
    let carried = oscar_learn::proposal::carried;
    assert_eq!(carried("a\nb", "a\nb\n", "a\nc").as_deref(), Some("a\nc"));
    assert_eq!(
        carried("## A\n\na", "## A\n\nx", "## A\n\na\n\n## B\n\nb").as_deref(),
        Some("## A\n\nx\n\n## B\n\nb")
    );
    assert_eq!(
        carried("a\nb\nc\nd", "a\nB\nc\nd", "a\nb\nc\nD").as_deref(),
        Some("a\nB\nc\nD")
    );
    assert_eq!(carried("a\nb", "a\nx", "a\ny"), None);
    let file = ProposalFile {
        rework: Some(Rework {
            was: "a\nb".into(),
            now: "a\ny".into(),
        }),
        ..ProposalFile::new("references/x.md", "y")
    };
    assert!(file.settled(Some("a\nx")).is_err());
    assert_eq!(file.settled(None).unwrap(), "y\n");
}

/// One heading with a long list under it: its points move one by one, and
/// each file has the heading they stood under.
#[test]
fn the_points_of_one_long_list_move_on_their_own() {
    let (_dir, lib) = setup("texts-split-list");
    let mut body = "# Mail\n\nLead.\n\n## Rules\n\nIntro.\n\n".to_string();
    for i in 0..60 {
        body.push_str(&format!(
            "- point {i}: {}\n  more of {i}\n",
            "word ".repeat(50)
        ));
    }
    body.push_str("\n### Below\n\n- short\n");
    lib.rewrite("mail-care", &body).unwrap();
    let skill = lib.get("mail-care").unwrap();
    let asked = split::prompt(&skill, &[], 80_000)[1].content.clone();
    // 3 sections; the intro is part 4, the points 5 to 64.
    assert!(
        asked.contains("[2] ## Rules\n\n[4] Intro.\n\n[5] - point 0:"),
        "{asked}"
    );
    assert!(asked.contains("[64] - point 59:") && asked.contains("[3] ### Below\n\n- short"));
    let even: Vec<usize> = (5..=64).filter(|n| n % 2 == 0).collect();
    let plan = plan(vec![part("references/even.md", &even)]);
    let p = split::to_proposal(&skill, &plan, 80_000, &none)
        .unwrap()
        .unwrap();
    apply(&p, &lib).unwrap();
    let now = lib.get("mail-care").unwrap().body;
    assert!(now.contains("Intro.\n\n- point 0: ") && now.contains("  more of 0\n- point 2: "));
    assert!(now.contains("### Below\n\n- short") && !now.contains("- point 1: "));
    assert!(now.ends_with("when it is about that.\n"));
    let even = std::fs::read_to_string(lib.skill_dir("mail-care").join("references/even.md"));
    assert!(
        even.unwrap()
            .starts_with("# Even\n\n## Rules\n\n- point 1: ")
    );
}

/// Whatever the plan: refused, or every line is still there, as often as it
/// was.
#[test]
fn no_plan_loses_a_line() {
    let (_dir, lib) = setup("texts-split-any");
    let mut body = "Before any heading.\n\n# Titel é\n\n## Same\n".to_string();
    for i in 0..9 {
        let mark = "#".repeat(2 + i % 3);
        body.push_str(&format!("{mark} Same\n\nText {i} “ü”.\n\n"));
        for j in 0..(i * 13) {
            body.push_str(&format!("- item {i}.{j} {}\n", "wörd ".repeat(12)));
            match j % 5 {
                0 => body.push_str("\n  ```sh\n  # no heading\n\n- no item\n  ```\n"),
                1 if j % 2 == 0 => body.push_str(
                    "\n```sh\n# no heading either\n\n- `x`\n```\n\n~~~\n## nor this\n~~~\n",
                ),
                1 => body.push_str("  - below it\n\n    and more\n"),
                2 => body.push_str("\nA paragraph\nof two lines\n\n"),
                3 => body.push_str("| a | b |\n|---|---|\n"),
                _ => {}
            }
        }
    }
    lib.rewrite("mail-care", &body).unwrap();
    let skill = lib.get("mail-care").unwrap();
    // Each line, and how often it is there.
    let lines = |texts: &[&str]| {
        let mut count = std::collections::HashMap::new();
        for line in texts.iter().flat_map(|t| t.lines()).map(str::trim_end) {
            *count.entry(line.to_string()).or_insert(0) += 1;
        }
        count.remove("");
        count
    };
    let had = lines(&[&skill.body]);
    // What the model is shown has the sections there are.
    let asked = split::prompt(&skill, &[], 1_000_000)[1].content.clone();
    let titles = |t: &str| {
        let all = oscar_skills::sections::sections(t);
        all.into_iter()
            .map(|s| (s.level, s.title))
            .collect::<Vec<_>>()
    };
    let asked = asked.split_once("<skill>\n").unwrap().1;
    let asked = sections::unnumbered(asked.split_once("\n</skill>").unwrap().0);
    assert_eq!(titles(&asked), titles(&skill.body));
    let mut seed = 7u64;
    let mut next = |below: usize| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) as usize % below
    };
    let mut done = 0;
    for _ in 0..3_000 {
        let files = (0..1 + next(4))
            .map(|f| {
                let numbers: Vec<usize> = (0..1 + next(40)).map(|_| 2 + next(330)).collect();
                part(&format!("references/f{f}.md"), &numbers)
            })
            .collect();
        match split::to_proposal(&skill, &plan(files), 80_000, &none) {
            Err(why) => assert!(!why.contains("lost"), "{why}"),
            Ok(p) => {
                let p = p.unwrap();
                done += 1;
                let mut texts = vec![p.body.as_str()];
                texts.extend(p.files.iter().map(|f| f.content.as_str()));
                let there = lines(&texts);
                for (line, n) in &had {
                    assert!(there.get(line).is_some_and(|m| m >= n), "{line}");
                }
            }
        }
        if done == 12 {
            break;
        }
    }
    assert!(done == 12, "only {done} plans could be done");
}

/// Answers with each reply in turn (`None`: cut off while it thought), and
/// keeps the effort it was asked for.
struct Replies(
    std::sync::Mutex<Vec<Option<String>>>,
    std::sync::Mutex<Vec<Option<oscar_core::ReasoningEffort>>>,
);

#[async_trait::async_trait]
impl oscar_core::Provider for Replies {
    fn name(&self) -> &str {
        "replies"
    }

    async fn complete(
        &self,
        request: oscar_core::CompletionRequest,
        _sink: oscar_core::DeltaSink,
    ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
        self.1.lock().unwrap().push(request.reasoning);
        let reply = self.0.lock().unwrap().remove(0);
        Ok(oscar_core::Completion {
            stop: match reply {
                Some(_) => oscar_core::StopReason::EndTurn,
                None => oscar_core::StopReason::MaxTokens,
            },
            message: oscar_core::Message::assistant(reply.unwrap_or_default(), Vec::new()),
            usage: Default::default(),
        })
    }
}

#[tokio::test]
async fn a_plan_is_asked_for_twice_at_most() {
    let (_dir, lib) = lengthened("texts-split-run");
    let skill = lib.get("mail-care").unwrap();
    let ask = async |replies: Vec<Option<String>>| {
        let model = Replies(replies.into(), Default::default());
        let split = split::run(&model, "m", &skill, &[], 80_000, &none).await;
        assert!(model.0.lock().unwrap().is_empty(), "asked too few times");
        (split.unwrap(), model.1.into_inner().unwrap())
    };
    let good = serde_json::json!({"files": [
        {"path": "references/a.md", "sections": [4, 8], "when": "when it is about that"}
    ]});
    let good = Some(good.to_string());
    let (split, asked) = ask(vec![None, good.clone()]).await;
    assert!(matches!(split, split::Split::Moves(_)));
    assert_eq!(asked, [None, Some(oscar_core::ReasoningEffort::Low)]);
    let (split, asked) = ask(vec![Some("hm".into()), good]).await;
    assert!(matches!(split, split::Split::Moves(_)));
    assert_eq!(asked, [None, None]);
    let (split, _) = ask(vec![None, None]).await;
    assert!(matches!(split, split::Split::Stays(_)));
    let (split, _) = ask(vec![Some("{\"files\": []}".into())]).await;
    assert!(matches!(split, split::Split::Stays(_)));
}

// --- What must not go wrong ---

#[cfg(unix)]
#[test]
fn a_file_that_cannot_be_written_leaves_the_skill_whole() {
    let (_dir, lib) = lengthened("texts-atomic");
    let skill = lib.get("mail-care").unwrap();
    let plan = plan(vec![part("references/a.md", &[4, 8])]);
    let p = split::to_proposal(&skill, &plan, 80_000, &none)
        .unwrap()
        .unwrap();
    let references = lib.skill_dir("mail-care").join("references");
    std::fs::remove_dir_all(&references).unwrap();
    std::fs::write(&references, "in the way").unwrap();
    assert!(apply(&p, &lib).is_err());
    assert_eq!(
        lib.get("mail-care").unwrap().body.trim(),
        long_body().trim()
    );
    // Out of the way: accepted after all.
    std::fs::remove_file(&references).unwrap();
    apply(&p, &lib).unwrap();
    assert!(references.join("a.md").is_file());
}

#[test]
fn a_file_that_is_no_text_is_never_taken_for_a_new_one() {
    let (_dir, lib) = setup("texts-latin");
    std::fs::write(queue(&lib), b"# Queue\n\nf\xfcr\n").unwrap();
    let file = serde_json::json!({"path": "references/queue.md", "content": "- a line"});
    let review = review("mail-care", "", null(), file);
    let why = oscar_learn::to_proposal_shown(&review, &lib, &Shown::new()).unwrap_err();
    assert!(why.contains("cannot be read as text"), "{why}");
    assert!(std::fs::read(queue(&lib)).unwrap().contains(&0xfc));
}

#[test]
fn a_new_skill_is_no_longer_than_one_may_be() {
    let (_dir, lib) = setup("texts-new-long");
    let new = |body: &str, file: serde_json::Value| {
        let r = review("backup-restore-drill", body, null(), file);
        oscar_learn::to_proposal_shown(&r, &lib, &Shown::new())
    };
    let long = "- a line\n".repeat(1_500);
    assert!(new(&format!("## When to Use\n\n{long}"), null()).is_err());
    let file = serde_json::json!({"path": "references/table.md", "content": long});
    assert!(new("## When to Use\n\n- drills", file).is_err());
    assert!(new("## When to Use\n\n- drills", null()).unwrap().is_some());
}

#[test]
fn a_rule_that_names_its_file_is_not_dropped_when_the_skill_is_full() {
    let (_dir, lib) = setup("texts-full-rule");
    let full = format!("# Mail\n\n## Cases\n\n{}", "- a line\n".repeat(1_330));
    lib.rewrite("mail-care", &full).unwrap();
    let file = serde_json::json!({"path": "references/refunds.md", "content": "| a | b |"});
    let rule = "## Refunds\n\n- Never more than 100 without asking; see `references/refunds.md`.";
    let review = review("mail-care", rule, null(), file);
    let why = change(&lib, &review).unwrap_err();
    assert!(why.contains("leave \"body\" empty"), "{why}");
    let p = oscar_learn::settle(&review, &lib, &Shown::new())
        .unwrap()
        .unwrap();
    assert!(p.files[0].content.contains("Never more than 100"));
    assert!(p.files[0].content.contains("| a | b |"));
}

#[test]
fn a_section_below_a_replaced_one_does_not_stay_beside_its_correction() {
    let (_dir, lib) = setup("texts-below");
    let body = "# Mail\n\n## Steps\n\n1. build\n\n### Canary\n\n- one host first\n";
    lib.rewrite("mail-care", body).unwrap();
    let new = "## Steps\n\n1. build\n\n### Canary\n\n- two hosts first";
    let why = change(&lib, &review("mail-care", new, [2].into(), null())).unwrap_err();
    assert!(
        why.contains("section [3]") && why.contains("Canary"),
        "{why}"
    );
    let p = change(&lib, &review("mail-care", new, [2, 3].into(), null())).unwrap();
    assert!(p.body.contains("two hosts") && !p.body.contains("one host first"));
}

#[test]
fn a_known_file_is_not_pointed_to_a_second_time() {
    let (_dir, lib) = setup("texts-pointer");
    lib.rewrite("mail-care", "# Mail\n\n## When to Use\n\n- mail\n")
        .unwrap();
    let file = serde_json::json!({"path": "references/queue.md",
        "content": "## Retry\n\n- per domain", "replaces": [3]});
    let p = change(&lib, &review("mail-care", "", null(), file)).unwrap();
    assert_eq!(p.body.trim(), lib.get("mail-care").unwrap().body.trim());
    assert_eq!(p.about(), "changes references/queue.md");
}

/// A slip in the answer's format does not cost the lesson.
#[tokio::test]
async fn a_review_that_cannot_be_read_is_asked_for_once_more() {
    let good = r#"{"scores":{"reusability":5,"generality":4,"verifiability":5,"novelty":4},"skill":{"name":"mail-care","description":"Mail.","body":"- a","extends":"mail-care"},"rationale":"r"}"#;
    let broken = good.trim_end_matches('}').to_string();
    let ask = async |replies: Vec<Option<String>>| {
        let model = Replies(replies.into(), Default::default());
        let review = oscar_learn::review::run(&model, "m", "t", "").await;
        assert!(model.0.lock().unwrap().is_empty());
        review
    };
    let review = ask(vec![Some(broken.clone()), Some(good.into())]).await;
    assert!(review.unwrap().should_create());
    assert!(ask(vec![Some(broken.clone()), Some(broken)]).await.is_err());
}

#[test]
fn a_split_never_takes_what_stays_or_what_was_not_read() {
    let (_dir, lib) = setup("texts-split-stays");
    let long = "- a line\n".repeat(1_500);
    let body = format!(
        "# Mail\n\n## Steps\n\n- go\n\n# Cases\n\n## When to Use\n\n- mail\n\n## Queue\n\n{long}\n\
         ### Below\n\n- too\n\n## Read when it applies\n\n- Read `references/old.md` when old.\n"
    );
    lib.rewrite("mail-care", &body).unwrap();
    let skill = lib.get("mail-care").unwrap();
    // 1 Mail, 2 Steps, 3 Cases (4 When, 5 Queue (6 Below), 7 Read)
    let split = |sections: &[usize], room: usize| {
        let plan = plan(vec![part("references/cases.md", sections)]);
        split::to_proposal(&skill, &plan, room, &none)
    };
    assert!(
        split(&[3], 80_000)
            .unwrap_err()
            .contains("section [4] stays")
    );
    assert!(split(&[7], 80_000).unwrap_err().contains("stays"));
    assert!(split(&[5], 80_000).is_ok());
    // Not shown whole: neither it nor its parts.
    assert!(split(&[5], 2_000).unwrap_err().contains("not shown to you"));
    assert!(split(&[8], 2_000).unwrap_err().contains("not shown to you"));
    // All parts, and what is below: no bare heading stays.
    let all: Vec<usize> = (6..=6).chain(8..8 + 1_500).collect();
    let p = split(&all, 80_000).unwrap().unwrap();
    assert!(!p.body.contains("## Queue") && p.body.contains("## When to Use"));
}

#[test]
fn a_text_that_would_be_refused_is_refused_before_a_file_is_written() {
    let (_dir, lib) = setup("texts-private");
    let file = serde_json::json!({"path": "references/queue.md",
        "content": "## Retry\n\n- per domain", "replaces": [3]});
    let p = change(&lib, &review("mail-care", "## More\n\n- new", null(), file)).unwrap();
    let path = lib.skill_dir("mail-care").join("SKILL.md");
    let key = ["AKIA", "ABCDEFGHIJKLMNOP"].concat();
    std::fs::write(&path, format!("{MAIL}\n## Mine\n\n{key}\n")).unwrap();
    assert!(apply(&p, &lib).is_err());
    assert_eq!(std::fs::read_to_string(queue(&lib)).unwrap(), QUEUE);
}

#[test]
fn a_full_skill_takes_a_file_without_a_line_about_it() {
    let (_dir, lib) = setup("texts-full-file");
    let full = format!("# Mail\n\n## Cases\n\n{}", "- a line\n".repeat(1_330));
    lib.rewrite("mail-care", &full).unwrap();
    let file = serde_json::json!({"path": "references/refunds.md", "content": "| a | b |"});
    let p = change(&lib, &review("mail-care", "", null(), file)).unwrap();
    assert_eq!(p.body.trim(), full.trim());
    assert_eq!(p.files[0].content.trim(), "| a | b |");
}

#[test]
fn a_heading_does_not_stay_alone_when_all_below_it_went_part_by_part() {
    let (_dir, lib) = setup("texts-split-bare");
    let long = "- a line of it\n".repeat(500);
    let body = format!("# Mail\n\n## Queue\n\n{long}\n### Below\n\n{long}\n## Rest\n\n- stays\n");
    lib.rewrite("mail-care", &body).unwrap();
    let skill = lib.get("mail-care").unwrap();
    let all: Vec<usize> = (5..1_005).collect();
    let plan = plan(vec![part("references/queue.md", &all)]);
    let p = split::to_proposal(&skill, &plan, 80_000, &none)
        .unwrap()
        .unwrap();
    assert!(
        !p.body.contains("## Queue") && !p.body.contains("### Below"),
        "{}",
        p.body
    );
    assert!(p.body.contains("## Rest\n\n- stays"));
    assert!(p.files[0].content.contains("## Queue") && p.files[0].content.contains("### Below"));
}

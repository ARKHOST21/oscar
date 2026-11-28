//! Lessons and skills that would repeat one that exists, through the real
//! binary. A lesson about a read-only (bundled) skill becomes notes kept
//! beside it: proposed in a Matrix room (never written at once), accepted
//! with `!accept`, loaded with the skill, listed with `!skills notes`,
//! flagged once the skill is updated, then checked, cleared and rolled back
//! on the command line. `oscar learn` keeps notes the same way. The agent's
//! own `skill_manage` refuses a second skill on one subject and proposes
//! notes on a bundled skill with `note`. Notes an update overtook are
//! compared with the new text once the skill is read, and the part it
//! covers is proposed to go.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{fresh_dir, last_user, run, scripted, spawn};
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

fn skill_md(name: &str, description: &str, version: &str, body: &str) -> String {
    format!(
        "---\nname: {name}\ndescription: {description}\nversion: {version}\nauthor: Oscar\n---\n\n# \
         {name}\n\n{body}"
    )
}

const CALENDAR: &str = "deploy-calendar-check";
const CALENDAR_ABOUT: &str = "Check the deploy calendar before shipping.";

/// A home with the bundled skill `deploy-calendar-check` (in a folder of
/// its own, as `OSCAR_BUNDLED_SKILLS` names) and a review after every tool
/// step.
fn calendar_home(tag: &str) -> oscar_testkit::TempDir {
    let dir = fresh_dir(tag);
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    std::fs::create_dir_all(dir.join("home/skills")).unwrap();
    let built_in = dir.join("bundled").join(CALENDAR);
    std::fs::create_dir_all(&built_in).unwrap();
    std::fs::write(
        built_in.join("SKILL.md"),
        skill_md(
            CALENDAR,
            CALENDAR_ABOUT,
            "1.0.0",
            "## When to Use\n\n- before shipping\n",
        ),
    )
    .unwrap();
    std::fs::write(
        dir.join("home/config.toml"),
        "creation_nudge_interval = \"1\"\n",
    )
    .unwrap();
    dir
}

fn bundled_env(dir: &std::path::Path) -> (&'static str, String) {
    (
        "OSCAR_BUNDLED_SKILLS",
        dir.join("bundled").display().to_string(),
    )
}

/// The chat and its review. "never on a Friday" runs a tool step; "show me
/// the calendar skill" reads it with skill_view and says what it read. The
/// review gives a lesson about the bundled skill (named after it when
/// `same_name`), but only when its list marks the skill read-only and its
/// prompt says such lessons become notes; else a name that fails the test.
fn calendar_model(same_name: bool) -> String {
    fn reply(body: &Value, same_name: bool) -> Value {
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        if system.contains("You review finished agent tasks") {
            let marked = system.contains(&format!("- {CALENDAR}: {CALENDAR_ABOUT} [read-only]"))
                && system.contains("becomes notes kept beside it");
            let name = match (marked, same_name) {
                (false, _) => "no-read-only-mark",
                (true, true) => CALENDAR,
                (true, false) => "friday-freeze",
            };
            let review = json!({
                "scores": {"reusability": 5, "generality": 4, "verifiability": 5, "novelty": 4},
                "skill": {"name": name, "description": CALENDAR_ABOUT,
                          "body": "## When to Use\n\n- shipping\n\n## Fridays\n\n- never ship on a Friday\n"},
                "rationale": "a rule that will come up again"
            });
            return json!({"content": review.to_string()});
        }
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )}),
            _ if last_user(body).contains("never on a Friday") => {
                json!({"tool_calls":[{"index":0, "id": "d1", "function":{"name":"bash",
                    "arguments": "{\"command\":\"date +%A\"}"}}]})
            }
            _ if last_user(body).contains("show me the calendar skill") => {
                json!({"tool_calls":[{"index":0, "id": "v1", "function":{"name":"skill_view",
                    "arguments": json!({"name": CALENDAR}).to_string()}}]})
            }
            _ => json!({"content": "ok"}),
        }
    }
    if same_name {
        scripted(|body| reply(body, true))
    } else {
        scripted(|body| reply(body, false))
    }
}

/// What Oscar said in the room, in order.
fn said(hs: &FakeHomeserver) -> Vec<String> {
    hs.timeline(ROOM)
        .iter()
        .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
        .filter_map(|e: &Value| e["content"]["body"].as_str().map(str::to_string))
        .collect()
}

/// The first thing said that `found` takes, waited for.
fn wait_for(
    hs: &FakeHomeserver,
    what: &str,
    log: &dyn Fn() -> String,
    found: &dyn Fn(&str) -> bool,
) -> String {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(t) = said(hs).into_iter().find(|t| found(t)) {
            return t;
        }
        assert!(
            Instant::now() < deadline,
            "{what}; said: {:?}\nlog:\n{}",
            said(hs),
            log()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
}

fn say(hs: &FakeHomeserver, text: &str) {
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": text}),
    );
}

fn proposal_id(notice: &str) -> String {
    notice
        .split("(p-")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .map(|rest| format!("p-{rest}"))
        .unwrap_or_else(|| panic!("no proposal id in {notice}"))
}

#[test]
fn a_lesson_about_a_bundled_skill_lives_as_notes_beside_it_through_an_update() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = calendar_home("notes-lifecycle");
    let shipped =
        std::fs::read_to_string(dir.join("bundled").join(CALENDAR).join("SKILL.md")).unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut gw = spawn(
        &dir,
        &calendar_model(true),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
            ("MATRIX_ADMINS", YURI.to_string()),
            ("OSCAR_REVIEW", "1".to_string()),
            bundled_env(&dir),
        ],
        &["matrix", "serve"],
    );
    let notes_file = dir
        .join("home/skills/.notes")
        .join(CALENDAR)
        .join("NOTES.md");

    // The lesson is proposed as notes on the bundled skill, never written.
    say(&hs, "ship the release, but never on a Friday");
    let notice = wait_for(&hs, "the review's notice", &|| gw.log(), &|t| {
        t.contains("📚")
    });
    assert!(
        notice.contains(&format!(
            "📚 notes proposed for the read-only skill {CALENDAR} (p-"
        )) && notice.contains(
            "kept beside the skill, which keeps its own updates; they wait for your yes."
        ),
        "{notice}"
    );
    // Summed up by what they add, not the stock heading.
    assert!(notice.contains("): shipping —"), "{notice}");
    assert!(!notes_file.exists(), "nothing written before the yes");
    let id = proposal_id(&notice);

    // Accepted: kept beside the skill, whose own text stays as shipped.
    say(&hs, &format!("!accept {id}"));
    wait_for(&hs, "the answer to !accept", &|| gw.log(), &|t| {
        t.contains(CALENDAR) && !t.contains("📚") && !t.contains("tool said")
    });
    assert!(
        std::fs::read_to_string(&notes_file)
            .unwrap()
            .contains("never ship on a Friday")
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("bundled").join(CALENDAR).join("SKILL.md")).unwrap(),
        shipped
    );
    assert!(
        !dir.join("home/skills").join(CALENDAR).exists(),
        "no copy of the skill"
    );

    // Oscar reads the skill: its notes come with it.
    say(&hs, "show me the calendar skill");
    let read = wait_for(&hs, "what skill_view gave", &|| gw.log(), &|t| {
        t.starts_with("tool said:") && t.contains(&format!("# {CALENDAR}"))
    });
    assert!(
        read.contains("before shipping"),
        "the skill's own text: {read}"
    );
    assert!(read.contains("## Local notes"), "{read}");
    assert!(read.contains("never ship on a Friday"), "{read}");

    // And the chat lists them.
    say(&hs, "!skills notes");
    let listed = wait_for(&hs, "the notes listed", &|| gw.log(), &|t| {
        t.contains(&format!("{CALENDAR}: shipping"))
    });
    assert!(!listed.contains("check them"), "{listed}");
    gw.stop();

    // An update brings a new text of the bundled skill: it loads as shipped,
    // and its notes say to check them.
    std::fs::write(
        dir.join("bundled").join(CALENDAR).join("SKILL.md"),
        skill_md(
            CALENDAR,
            CALENDAR_ABOUT,
            "2.0.0",
            "## When to Use\n\n- before shipping, and on release days\n",
        ),
    )
    .unwrap();
    let env = [bundled_env(&dir)];
    let line = |out: &str| {
        out.lines()
            .find(|l| l.starts_with(&format!("{CALENDAR} ")))
            .unwrap_or_default()
            .to_string()
    };
    let (ok, out, err) = run(&dir, &env, &["skills", "list"]);
    assert!(ok, "{err}");
    assert!(
        line(&out).ends_with("[local notes: written for an earlier version, check them]"),
        "{}",
        line(&out)
    );
    let (_, out, _) = run(&dir, &env, &["skills", "notes", CALENDAR]);
    assert!(
        out.contains("(written for an earlier version of the skill: check them)")
            && out.contains("never ship on a Friday"),
        "{out}"
    );
    let (ok, out, _) = run(&dir, &env, &["skills", "notes", CALENDAR, "--checked"]);
    assert!(ok && out.contains("marked as checked"), "{out}");
    let (_, out, _) = run(&dir, &env, &["skills", "list"]);
    assert!(line(&out).ends_with("[local notes]"), "{}", line(&out));

    // Cleared in one step, and back with a rollback.
    let (ok, out, _) = run(&dir, &env, &["skills", "notes", CALENDAR, "--clear"]);
    assert!(ok && out.contains("cleared the notes"), "{out}");
    assert!(!notes_file.exists());
    let (_, out, _) = run(&dir, &env, &["skills", "list"]);
    assert!(!line(&out).contains("local notes"), "{}", line(&out));
    let (ok, out, err) = run(&dir, &env, &["skills", "rollback", CALENDAR]);
    assert!(ok, "{out}{err}");
    assert!(
        std::fs::read_to_string(&notes_file)
            .unwrap()
            .contains("never ship on a Friday")
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

/// Comparisons of overtaken notes the model was asked for.
static COMPARED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The chat, its review (which finds nothing) and the comparison of notes
/// with the skill's new text: the first part goes, as version 2.0.0 says
/// it, but only when the comparison was given the new text and the notes
/// numbered by part.
fn overtaken_model(body: &Value) -> Value {
    let system = body["messages"][0]["content"].as_str().unwrap_or("");
    let user = body["messages"][1]["content"].as_str().unwrap_or("");
    if system.contains("You compare the notes kept beside one of Oscar's skills") {
        COMPARED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let given = user.contains("as it is now (version 2.0.0)")
            && user.contains("- never on a Friday")
            && user.contains("[1] - never ship on a Friday")
            && user.contains("[2] - tag the release first");
        let reply = if given {
            json!({"drop": [1], "why": "version 2.0.0 says never to ship on a Friday itself"})
        } else {
            json!({"drop": [], "why": "the comparison was not given what it needs"})
        };
        return json!({"content": reply.to_string()});
    }
    if system.contains("You review finished agent tasks") {
        let review = json!({
            "scores": {"reusability": 1, "generality": 1, "verifiability": 1, "novelty": 0},
            "skill": null, "rationale": "nothing new"
        });
        return json!({"content": review.to_string()});
    }
    let messages = body["messages"].as_array().cloned().unwrap_or_default();
    match messages.last() {
        Some(last) if last["role"] == "tool" => json!({"content": format!(
            "tool said: {}",
            last["content"].as_str().unwrap_or("")
        )}),
        _ if last_user(body).contains("show me the calendar skill") => {
            json!({"tool_calls":[{"index":0, "id": "v1", "function":{"name":"skill_view",
                "arguments": json!({"name": CALENDAR}).to_string()}}]})
        }
        _ => json!({"content": "ok"}),
    }
}

#[test]
fn notes_an_update_overtook_are_compared_once_the_skill_is_read() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = calendar_home("notes-overtaken");
    // Version 2.0.0 of the bundled skill now says what the first note said;
    // the notes were written for an earlier version.
    std::fs::write(
        dir.join("bundled").join(CALENDAR).join("SKILL.md"),
        skill_md(
            CALENDAR,
            CALENDAR_ABOUT,
            "2.0.0",
            "## When to Use\n\n- before shipping\n- never on a Friday\n",
        ),
    )
    .unwrap();
    let notes_file = dir
        .join("home/skills/.notes")
        .join(CALENDAR)
        .join("NOTES.md");
    std::fs::create_dir_all(notes_file.parent().unwrap()).unwrap();
    std::fs::write(
        &notes_file,
        format!(
            "---\nskill: {CALENDAR}\nbase: 1.0.0/00000000\n---\n\n## Fridays\n\n- never ship on a \
             Friday\n- tag the release first\n"
        ),
    )
    .unwrap();
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut gw = spawn(
        &dir,
        scripted(overtaken_model).as_str(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
            ("MATRIX_ADMINS", YURI.to_string()),
            ("OSCAR_REVIEW", "1".to_string()),
            bundled_env(&dir),
        ],
        &["matrix", "serve"],
    );

    // The skill is read: its notes come with it, flagged.
    say(&hs, "show me the calendar skill");
    let read = wait_for(&hs, "what skill_view gave", &|| gw.log(), &|t| {
        t.starts_with("tool said:") && t.contains(&format!("# {CALENDAR}"))
    });
    assert!(
        read.contains("written for an earlier version of it"),
        "{read}"
    );

    // Compared with the new text after the turn: the part it covers is
    // proposed to go, never dropped before the yes.
    // (A 📚 line also shows the skill_view call itself.)
    let notice = wait_for(&hs, "the comparison's notice", &|| gw.log(), &|t| {
        t.starts_with("📚 after the update") || t.starts_with("📚 compared")
    });
    let id = proposal_id(&notice);
    assert!(
        notice.starts_with(&format!(
            "📚 after the update to {CALENDAR}, 1 of the 2 parts of the notes kept on it can go \
             ({id}): version 2.0.0 says never to ship on a Friday itself — accepted, that part \
             goes and the rest stays; it waits for your yes."
        )),
        "{notice}"
    );
    assert!(
        notice.ends_with(&format!(
            "✅ accepts it · ❌ rejects it · 📄 shows it first (or type !accept {id} / !reject {id})"
        )),
        "{notice}"
    );
    assert!(
        std::fs::read_to_string(&notes_file)
            .unwrap()
            .contains("never ship on a Friday")
    );

    // What goes, among what stays.
    say(&hs, &format!("!skills diff {id}"));
    let diff = wait_for(&hs, "the diff", &|| gw.log(), &|t| {
        t.contains("trim the notes kept beside the read-only skill")
    });
    assert!(
        diff.contains("- - never ship on a Friday") && diff.contains("  - tag the release first"),
        "{diff}"
    );

    // Read again: not compared again for this version.
    say(&hs, "show me the calendar skill");
    let deadline = Instant::now() + Duration::from_secs(60);
    while said(&hs)
        .iter()
        .filter(|t| t.starts_with("tool said:"))
        .count()
        < 2
    {
        assert!(
            Instant::now() < deadline,
            "no second answer; log:\n{}",
            gw.log()
        );
        std::thread::sleep(Duration::from_millis(150));
    }
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(COMPARED.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        said(&hs)
            .iter()
            .filter(|t| t.starts_with("📚 after the update") || t.starts_with("📚 compared"))
            .count(),
        1
    );

    // Accepted: what the new version lacks stays, checked against it.
    say(&hs, &format!("!accept {id}"));
    let accepted = wait_for(&hs, "the answer to !accept", &|| gw.log(), &|t| {
        t.starts_with(&format!("Accepted `{id}`"))
    });
    assert_eq!(
        accepted,
        format!(
            "Accepted `{id}`: the notes on {CALENDAR} keep only what its new version lacks, \
             checked against it (`skills notes {CALENDAR}` shows them)."
        )
    );
    gw.stop();
    let kept = std::fs::read_to_string(&notes_file).unwrap();
    assert!(
        kept.contains("- tag the release first") && !kept.contains("never ship on a Friday"),
        "{kept}"
    );
    let env = [bundled_env(&dir)];
    let line = |out: &str| {
        out.lines()
            .find(|l| l.starts_with(&format!("{CALENDAR} ")))
            .unwrap_or_default()
            .to_string()
    };
    let (ok, out, err) = run(&dir, &env, &["skills", "list"]);
    assert!(ok, "{err}");
    assert!(line(&out).ends_with("[local notes]"), "{}", line(&out));

    // Rolled back: the notes as they were, flagged again.
    let (ok, out, err) = run(&dir, &env, &["skills", "rollback", CALENDAR]);
    assert!(ok, "{out}{err}");
    assert!(
        std::fs::read_to_string(&notes_file)
            .unwrap()
            .contains("never ship on a Friday")
    );
    let (_, out, _) = run(&dir, &env, &["skills", "list"]);
    assert!(
        line(&out).ends_with("[local notes: written for an earlier version, check them]"),
        "{}",
        line(&out)
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

/// A lesson that is merely close to a bundled skill, under a name of its
/// own, is a new skill that waits (though changes are written at once),
/// its notice saying which skill it is close to.
#[test]
fn a_lesson_merely_close_to_a_bundled_skill_waits_as_a_skill_of_its_own() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = calendar_home("notes-close");
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut gw = spawn(
        &dir,
        &calendar_model(false),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
            ("OSCAR_REVIEW", "1".to_string()),
            bundled_env(&dir),
        ],
        &["matrix", "serve"],
    );
    say(&hs, "ship the release, but never on a Friday");
    let notice = wait_for(&hs, "the review's notice", &|| gw.log(), &|t| {
        t.contains("📚")
    });
    gw.stop();
    assert!(
        notice.contains("📚 new skill proposed: friday-freeze (p-")
            && notice.contains(&format!(
                "— it is close to the read-only skill {CALENDAR}, so it waits for your yes."
            )),
        "{notice}"
    );
    assert!(
        !dir.join("home/skills/friday-freeze").exists(),
        "not written"
    );
    assert!(
        !dir.join("home/skills/.notes").join(CALENDAR).exists(),
        "no notes"
    );
    let waiting: Vec<_> = std::fs::read_dir(dir.join("home/skills/.proposals"))
        .unwrap()
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
        .collect();
    assert_eq!(waiting.len(), 1, "one proposal waits");
    let proposal: Value =
        serde_json::from_str(&std::fs::read_to_string(waiting[0].path()).unwrap()).unwrap();
    assert_eq!(proposal["kind"], "Create", "{proposal}");
    assert_eq!(proposal["overlaps"], CALENDAR);
    let _ = std::fs::remove_dir_all(&*dir);
}

/// "save the production runbook": `skill_manage create` for a skill on the
/// subject of one the user has. "note the calendar": `skill_manage note` on
/// the bundled skill. Then what the tool said.
fn skill_tool_model() -> String {
    scripted(|body| {
        let messages = body["messages"].as_array().cloned().unwrap_or_default();
        match messages.last() {
            Some(last) if last["role"] == "tool" => json!({"content": format!(
                "tool said: {}",
                last["content"].as_str().unwrap_or("")
            )}),
            _ if last_user(body).contains("save the production runbook") => {
                let content = "---\nname: deploy-runbook-production\ndescription: Run the deploy \
                               checklist for production.\nauthor: Oscar\n---\n\n# Production \
                               deploys\n\n## When to Use\n\n- production deploys\n";
                json!({"tool_calls":[{"index":0, "id": "s1", "function":{"name":"skill_manage",
                    "arguments": json!({"action": "create", "name": "deploy-runbook-production",
                        "content": content}).to_string()}}]})
            }
            _ if last_user(body).contains("note the calendar") => {
                json!({"tool_calls":[{"index":0, "id": "n1", "function":{"name":"skill_manage",
                    "arguments": json!({"action": "note", "name": CALENDAR,
                        "content": "## Holidays\n\n- no deploys on public holidays"}).to_string()}}]})
            }
            _ => json!({"content": "ok"}),
        }
    })
}

#[test]
fn the_agents_own_skill_tool_refuses_a_second_skill_and_proposes_notes() {
    let dir = calendar_home("dupes-manage");
    let existing = dir.join("home/skills/deploy-runbook");
    std::fs::create_dir_all(&existing).unwrap();
    std::fs::write(
        existing.join("SKILL.md"),
        skill_md(
            "deploy-runbook",
            "Run the deploy checklist for staging.",
            "1.0.0",
            "## When to Use\n\n- staging\n",
        ),
    )
    .unwrap();
    let model = skill_tool_model();
    let env = vec![
        ("OPENAI_BASE_URL", model.clone()),
        ("OSCAR_REVIEW", "0".to_string()),
        bundled_env(&dir),
    ];
    let ask = |prompt: &str| {
        let (ok, out, err) = run(
            &dir,
            &env,
            &["run", "--approve", "auto", "--format", "json", prompt],
        );
        let reply: Value = serde_json::from_str(out.trim()).unwrap_or_default();
        (
            ok,
            reply["text"].as_str().unwrap_or_default().to_string(),
            err,
        )
    };

    let (ok, text, err) = ask("save the production runbook");
    assert!(
        text.contains(
            "`deploy-runbook` (Run the deploy checklist for staging.) is already a skill on this \
             subject: add to it with action patch or edit instead of creating \
             `deploy-runbook-production`."
        ),
        "ok={ok}\n{text}\n{err}"
    );
    assert!(!dir.join("home/skills/deploy-runbook-production").exists());

    // Notes on the bundled skill: proposed, not written.
    let (_, text, err) = ask("note the calendar");
    assert!(
        text.contains(&format!(
            "proposed notes on the read-only skill `{CALENDAR}` as p-"
        )),
        "{text}\n{err}"
    );
    assert!(!dir.join("home/skills/.notes").join(CALENDAR).exists());
    let (_, out, _) = run(&dir, &env, &["proposals", "list"]);
    assert!(
        out.contains(&format!("notes   {CALENDAR}  Holidays")),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

/// The teacher behind `oscar learn`: a skill named and described like the
/// bundled one.
fn teacher_model() -> String {
    scripted(|body| {
        let system = body["messages"][0]["content"].as_str().unwrap_or("");
        if system.contains("You turn source material into one reusable skill") {
            let skill = json!({"name": CALENDAR, "description": CALENDAR_ABOUT,
                "body": "## Freeze week\n\n- no deploys in the freeze week\n"});
            return json!({"content": skill.to_string()});
        }
        json!({"content": "ok"})
    })
}

#[test]
fn oscar_learn_next_to_a_bundled_skill_waits_as_a_skill_of_its_own() {
    let dir = calendar_home("dupes-learn");
    std::fs::write(dir.join("ws/notes.md"), "No deploys in the freeze week.").unwrap();
    let env = [
        ("OPENAI_BASE_URL", teacher_model()),
        ("OSCAR_REVIEW", "0".to_string()),
        bundled_env(&dir),
    ];
    let (ok, out, err) = run(&dir, &env, &["learn", "notes.md"]);
    assert!(ok, "{out}{err}");
    assert!(
        out.contains(&format!("a new skill `{CALENDAR}-2`"))
            && out.contains(&format!(
                "it is close to the read-only skill `{CALENDAR}`, so it waits for your yes"
            )),
        "{out}{err}"
    );
    assert!(out.contains("Proposed as p-"), "{out}");
    assert!(!out.contains("Written at once"), "{out}");
    let id = out
        .split("Proposed as ")
        .nth(1)
        .and_then(|rest| rest.split(|c: char| c == ':' || c.is_whitespace()).next())
        .unwrap()
        .to_string();
    let (ok, out, err) = run(&dir, &env, &["proposals", "accept", &id]);
    assert!(ok, "{out}{err}");
    assert!(
        dir.join(format!("home/skills/{CALENDAR}-2/SKILL.md"))
            .is_file()
    );
    assert!(
        !dir.join("home/skills/.notes").join(CALENDAR).exists(),
        "no notes"
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

//! A proposal is shown whole wherever it is decided, through the real
//! binary: `oscar proposals show` prints a new skill's whole text and its
//! files (model text escaped), `oscar proposals list` its description; in
//! a Matrix room 📄 / `!skills diff` sends all of it, files too, never a
//! path on the server.

#[path = "../../oscar-matrix/tests/fake_homeserver/mod.rs"]
mod fake_homeserver;

mod chat_support;

use chat_support::{echo_model, fresh_dir, run, spawn};
use fake_homeserver::FakeHomeserver;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const ROOM: &str = "!room:test";
const OSCAR: &str = "@oscar:test";
const YURI: &str = "@yuri:test";

/// A new skill of about 5,000 characters (past the old 3,000 cut) ending in
/// a marker, with a reference file and a control character in its text.
fn proposal(home: &std::path::Path) -> oscar_learn::Proposal {
    let steps: String = (1..=60)
        .map(|i| format!("{i}. Check step {i} of the sandbox before the next one.\n"))
        .collect();
    let p = oscar_learn::Proposal {
        id: "p-20261127-120000-001".into(),
        kind: oscar_learn::Kind::Create,
        name: "systemd-sandbox-debugging".into(),
        description: "Debug systemd-sandboxed services failing on read-only /tmp.".into(),
        body: format!(
            "## When to Use\n\n- a sandboxed service fails \u{1b}[2J on /tmp\n\n## Steps\n\n{steps}\nEND-OF-THE-SKILL"
        ),
        diff: "+ (new skill)\n+ references/units.md (40 characters)\n".into(),
        scores: oscar_learn::Scores {
            reusability: 4,
            generality: 4,
            verifiability: 5,
            novelty: 3,
        },
        rationale: "a verified fix that will recur".into(),
        created_at: chrono::Utc::now(),
        files: vec![oscar_learn::ProposalFile {
            path: "references/units.md".into(),
            content: "ProtectSystem=strict needs PrivateTmp=yes".into(),
        }],
        source: Some("review".into()),
        overlaps: None,
        joined: Vec::new(),
    };
    oscar_learn::ProposalStore::new(home.join("skills").join(".proposals"))
        .save(&p)
        .unwrap();
    p
}

#[test]
fn the_terminal_shows_a_new_skill_whole_with_its_files() {
    let dir = fresh_dir("proposals-show");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let p = proposal(&dir.join("home"));

    let (ok, out, err) = run(&dir, &[], &["proposals", "show", &p.id]);
    assert!(ok, "{err}");
    assert!(
        out.starts_with(
            "p-20261127-120000-001 · new skill systemd-sandbox-debugging\nDebug systemd-sandboxed \
             services failing on read-only /tmp.\nWhy: a verified fix that will recur\nScores: \
             reusability 4, generality 4, verifiability 5, novelty 3 (of 5)\n\n## When to Use"
        ),
        "{out}"
    );
    assert!(out.contains("END-OF-THE-SKILL"), "the whole text: {out}");
    assert!(
        out.contains("── references/units.md ──\nProtectSystem=strict needs PrivateTmp=yes"),
        "{out}"
    );
    assert!(
        out.contains("fails \\u{001b}[2J on /tmp") && !out.contains('\u{1b}'),
        "control characters escaped: {out}"
    );
    assert!(out.contains("`oscar proposals accept p-20261127-120000-001`"));

    let (ok, out, _) = run(&dir, &[], &["proposals", "list"]);
    assert!(ok);
    assert_eq!(
        out.trim(),
        "p-20261127-120000-001  new     systemd-sandbox-debugging  Debug systemd-sandboxed \
         services failing on read-only /tmp."
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

#[test]
fn the_chat_shows_a_new_skill_whole_with_its_files() {
    let hs = FakeHomeserver::start();
    hs.create_room(ROOM, &[OSCAR, YURI], false);
    let dir = fresh_dir("proposals-chat");
    std::fs::create_dir_all(dir.join("ws")).unwrap();
    let p = proposal(&dir.join("home"));
    let token = hs.login(OSCAR, "OSCARDEV");
    let mut gw = spawn(
        &dir,
        &echo_model(),
        &[
            ("MATRIX_HOMESERVER", hs.url.clone()),
            ("MATRIX_ACCESS_TOKEN", token),
            ("MATRIX_ALLOWED_USERS", YURI.to_string()),
        ],
        &["matrix", "serve"],
    );
    hs.inject(
        ROOM,
        YURI,
        "m.room.message",
        json!({"msgtype": "m.text", "body": format!("!skills diff {}", p.id)}),
    );
    // Everything Oscar said, in order (a long reply may be in parts).
    let said = |hs: &FakeHomeserver| -> String {
        hs.timeline(ROOM)
            .iter()
            .filter(|e| e["sender"] == OSCAR && e["type"] == "m.room.message")
            .filter_map(|e: &Value| e["content"]["body"].as_str().map(str::to_string))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let deadline = Instant::now() + Duration::from_secs(40);
    while !said(&hs).contains("Accept with") {
        assert!(Instant::now() < deadline, "no answer; log:\n{}", gw.log());
        std::thread::sleep(Duration::from_millis(100));
    }
    let text = said(&hs);
    assert!(text.contains("END-OF-THE-SKILL"), "the whole text: {text}");
    assert!(
        text.contains("references/units.md")
            && text.contains("ProtectSystem=strict needs PrivateTmp=yes"),
        "the file's content: {text}"
    );
    assert!(
        !text.contains(".proposals"),
        "no path on the server: {text}"
    );
    gw.stop();
    let _ = std::fs::remove_dir_all(&*dir);
}

//! Notes an update overtook: what a comparison with the skill's new text
//! comes to. Only the parts it names go, accepting waits for a person, and
//! notes that changed since are never trimmed.

use oscar_learn::notes_check::{Check, to_proposal};
use oscar_learn::{Kind, ProposalStore};
use oscar_skills::Library;
use oscar_skills::ledger::Ledger;
use oscar_skills::notes::fingerprint;

fn built_in(dir: &std::path::Path, body: &str, version: &str) {
    let folder = dir.join("himalaya");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("SKILL.md"),
        format!(
            "---\nname: himalaya\ndescription: Read and send mail from the CLI.\nversion: \
             {version}\nauthor: Oscar\n---\n\n{body}"
        ),
    )
    .unwrap();
}

const NOTES: &str = "## Accounts\n\n- `-a work` goes before the query\n- the inbox is `INBOX`";

/// A home whose bundled himalaya has `NOTES`, written for version 1.0.0,
/// and has been updated to 1.1.0 since.
fn updated(tag: &str) -> (oscar_testkit::TempDir, Library) {
    let dir = oscar_testkit::TempDir::new(tag);
    built_in(&dir.join("bundled"), "# Himalaya\n\n- mail\n", "1.0.0");
    let lib = Library::with_bundled(dir.join("bundled"), dir.join("skills"));
    let v1 = lib.get("himalaya").unwrap();
    lib.add_notes("himalaya", NOTES, &fingerprint(&v1), "accept", "")
        .unwrap();
    built_in(
        &dir.join("bundled"),
        "# Himalaya\n\n- mail\n- `-a <account>` goes before the query\n",
        "1.1.0",
    );
    (dir, lib)
}

fn check(drop: &[usize], why: &str) -> Check {
    Check {
        drop: drop.to_vec(),
        why: why.to_string(),
        complete: true,
    }
}

#[test]
fn a_comparison_proposes_to_drop_only_what_the_update_covers() {
    let (dir, lib) = updated("notes-check-trim");
    let v2 = lib.get("himalaya").unwrap();
    assert!(
        to_proposal(&v2, NOTES, &check(&[], "")).is_none(),
        "nothing to decide"
    );

    let p = to_proposal(
        &v2,
        NOTES,
        &check(&[1], "version 1.1.0 says where `-a` goes."),
    )
    .unwrap();
    let Kind::Notes {
        base,
        replaces: Some(was),
    } = &p.kind
    else {
        panic!("{:?}", p.kind)
    };
    assert_eq!(base, &fingerprint(&v2));
    assert_eq!(was, NOTES);
    assert_eq!(p.name, "himalaya");
    assert_eq!(p.body, "## Accounts\n\n- the inbox is `INBOX`");
    assert_eq!(
        p.diff,
        "  ## Accounts\n- - `-a work` goes before the query\n  - the inbox is `INBOX`\n"
    );
    assert_eq!(
        p.description,
        "version 1.1.0 covers or changes 1 of their 2 parts"
    );
    assert!(
        p.rationale.contains(
            "compared with version 1.1.0: version 1.1.0 says where `-a` goes. Accepted, the parts \
             marked - go and the rest stays"
        ),
        "{}",
        p.rationale
    );

    // Saved, it waits; accepted, what the update lacks stays, checked
    // against the new version.
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    store.save(&p).unwrap();
    assert_eq!(
        lib.notes("himalaya").unwrap().text,
        NOTES,
        "nothing before the yes"
    );
    store.accept(&p.id, &lib).unwrap();
    assert_eq!(
        lib.notes("himalaya").unwrap().text,
        "## Accounts\n\n- the inbox is `INBOX`"
    );
    assert!(!lib.notes_stale(&v2));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn notes_that_changed_since_the_comparison_are_not_trimmed() {
    let (dir, lib) = updated("notes-check-changed");
    let v2 = lib.get("himalaya").unwrap();
    lib.mark_compared("himalaya", &fingerprint(&v2)).unwrap();
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    let all = to_proposal(&v2, NOTES, &check(&[1, 2], "")).unwrap();
    assert_eq!(all.body, "", "every part goes");
    assert_eq!(
        all.description,
        "version 1.1.0 covers or changes all of them"
    );
    assert!(
        all.rationale
            .contains("compared with version 1.1.0. Accepted, they go"),
        "{}",
        all.rationale
    );
    store.save(&all).unwrap();

    // Notes added after the comparison: they stay, after what it keeps
    // (here nothing), and are compared again the next time.
    lib.add_notes(
        "himalaya",
        "- `Sent Items` on work",
        &fingerprint(&v2),
        "accept",
        "",
    )
    .unwrap();
    store.accept(&all.id, &lib).unwrap();
    assert_eq!(
        lib.notes("himalaya").unwrap().text.trim(),
        "- `Sent Items` on work"
    );
    assert!(lib.notes_overtaken(&v2), "compared again the next time");

    // Notes that changed otherwise: the proposal no longer fits them.
    let before = lib.notes("himalaya").unwrap().text;
    let stale = to_proposal(&v2, &before, &check(&[1], "")).unwrap();
    store.save(&stale).unwrap();
    lib.clear_notes("himalaya", "test").unwrap();
    lib.add_notes(
        "himalaya",
        "- `Archive` on home",
        &fingerprint(&v2),
        "accept",
        "",
    )
    .unwrap();
    let err = store.accept(&stale.id, &lib).unwrap_err();
    assert!(
        err.contains("changed since this proposal was made"),
        "{err}"
    );
    assert!(
        lib.notes("himalaya").unwrap().text.contains("Archive"),
        "untouched"
    );

    // A fresh comparison that drops them all: they go, and come back with
    // a rollback.
    let now = lib.notes("himalaya").unwrap().text;
    let fresh = to_proposal(&v2, &now, &check(&[1], "")).unwrap();
    store.save(&fresh).unwrap();
    store.accept(&fresh.id, &lib).unwrap();
    assert_eq!(lib.notes("himalaya"), None);
    let ledger = Ledger::of(&lib);
    assert_eq!(
        ledger
            .history(Some("himalaya"))
            .last()
            .map(|c| c.action.clone()),
        Some("notes-clear".to_string())
    );
    ledger.rollback(&lib, "himalaya", None).unwrap();
    assert_eq!(lib.notes("himalaya").unwrap().text, now);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rejecting_a_trim_keeps_the_notes_checked_against_the_new_version() {
    let (dir, lib) = updated("notes-check-reject");
    let v2 = lib.get("himalaya").unwrap();
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    let trim = to_proposal(&v2, NOTES, &check(&[1], "")).unwrap();
    store.save(&trim).unwrap();
    store.reject(&trim.id).unwrap();
    assert_eq!(
        oscar_learn::notes_check::kept_after_reject(&trim, &lib).as_deref(),
        Some("the notes on himalaya stay as they are, checked against its new version")
    );
    assert_eq!(lib.notes("himalaya").unwrap().text, NOTES, "kept whole");
    assert!(!lib.notes_stale(&v2));

    // Changed since the comparison: the rejection says nothing of them.
    let (dir2, lib2) = updated("notes-check-reject-changed");
    let v2b = lib2.get("himalaya").unwrap();
    let trim = to_proposal(&v2b, NOTES, &check(&[1], "")).unwrap();
    lib2.add_notes("himalaya", "- another", &fingerprint(&v2b), "accept", "")
        .unwrap();
    assert_eq!(
        oscar_learn::notes_check::kept_after_reject(&trim, &lib2),
        None
    );
    assert!(lib2.notes_stale(&v2b), "still to be checked");
    // Not a trim at all: nothing to say.
    let add = oscar_learn::Proposal::notes(&v2b, "- x", "", Default::default(), "review");
    assert_eq!(
        oscar_learn::notes_check::kept_after_reject(&add, &lib2),
        None
    );
    let _ = std::fs::remove_dir_all(&*dir);
    let _ = std::fs::remove_dir_all(&*dir2);
}

#[test]
fn a_proposal_that_would_be_refused_says_why() {
    let (dir, lib) = updated("notes-check-privacy");
    let v2 = lib.get("himalaya").unwrap();
    let clean =
        oscar_learn::Proposal::notes(&v2, "- `-a work` first", "", Default::default(), "review");
    assert_eq!(clean.privacy_issue(), None);
    let leaky = oscar_learn::Proposal::notes(
        &v2,
        "- the key is ghp_abcdefghijklmnopqrstuvwx",
        "",
        Default::default(),
        "review",
    );
    assert!(
        leaky
            .privacy_issue()
            .is_some_and(|i| i.starts_with("contains what looks like a credential")),
        "{:?}",
        leaky.privacy_issue()
    );
    // A support file is checked too, and named.
    let mut with_file = clean.clone();
    with_file.files.push(oscar_learn::ProposalFile {
        path: "references/keys.md".into(),
        content: "AKIAABCDEFGHIJKLMNOP".into(),
    });
    assert!(
        with_file
            .privacy_issue()
            .is_some_and(|i| i.starts_with("references/keys.md: contains")),
        "{:?}",
        with_file.privacy_issue()
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

#[test]
fn a_trim_is_not_blocked_by_what_it_keeps() {
    // Notes that hold something the privacy check refuses (kept before the
    // check knew it, or edited by hand): dropping another part still works.
    let (dir, lib) = updated("notes-check-trim-kept");
    let v2 = lib.get("himalaya").unwrap();
    lib.add_notes(
        "himalaya",
        "- the old key was ghp_abcdefghijklmnopqrstuvwx",
        "1.0.0/00000000",
        "accept",
        "",
    )
    .unwrap();
    let now = lib.notes("himalaya").unwrap().text;
    let trim = to_proposal(&v2, &now, &check(&[1], "")).unwrap();
    let store = ProposalStore::new(dir.join("skills/.proposals"));
    store.save(&trim).unwrap();
    store.accept(&trim.id, &lib).unwrap();
    let kept = lib.notes("himalaya").unwrap().text;
    assert!(!kept.contains("`-a work`"), "part 1 went: {kept}");
    assert!(kept.contains("the inbox is `INBOX`"), "{kept}");
    let _ = std::fs::remove_dir_all(&*dir);
}

/// A review model that thinks `thinking` tokens before it answers
/// `answer`, its thinking counted against the request's cap, as most APIs
/// count it: a cap it spends thinking leaves an empty reply, cut off.
struct Thinks {
    thinking: u32,
    answer: &'static str,
}

#[async_trait::async_trait]
impl oscar_core::Provider for Thinks {
    fn name(&self) -> &str {
        "thinks"
    }

    async fn complete(
        &self,
        request: oscar_core::CompletionRequest,
        _sink: oscar_core::DeltaSink,
    ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
        let room = request.max_tokens >= self.thinking + 100;
        Ok(oscar_core::Completion {
            message: oscar_core::Message::assistant(
                if room { self.answer } else { "" },
                Vec::new(),
            ),
            usage: Default::default(),
            stop: if room {
                oscar_core::StopReason::EndTurn
            } else {
                oscar_core::StopReason::MaxTokens
            },
        })
    }
}

#[tokio::test]
async fn a_model_that_thinks_first_still_compares_and_a_cut_off_reply_says_so() {
    let (dir, lib) = updated("notes-check-thinks");
    let v2 = lib.get("himalaya").unwrap();
    let answer = "{\"drop\": [1], \"why\": \"version 1.1.0 says where `-a` goes\"}";
    let thinks = |thinking| Thinks { thinking, answer };
    let check = oscar_learn::notes_check::run(&thinks(2_000), "m", &v2, NOTES)
        .await
        .unwrap();
    assert_eq!(check.drop, [1]);
    let err = oscar_learn::notes_check::run(&thinks(20_000), "m", &v2, NOTES)
        .await
        .unwrap_err();
    assert_eq!(
        err,
        "the comparison was cut off at 4000 tokens before it answered"
    );
    let _ = std::fs::remove_dir_all(&*dir);
}

/// A reply that stopped at the cap, as written.
struct StoppedAtCap(&'static str);

#[async_trait::async_trait]
impl oscar_core::Provider for StoppedAtCap {
    fn name(&self) -> &str {
        "stopped"
    }

    async fn complete(
        &self,
        _request: oscar_core::CompletionRequest,
        _sink: oscar_core::DeltaSink,
    ) -> Result<oscar_core::Completion, oscar_core::ProviderError> {
        Ok(oscar_core::Completion {
            message: oscar_core::Message::assistant(self.0, Vec::new()),
            usage: Default::default(),
            stop: oscar_core::StopReason::MaxTokens,
        })
    }
}

#[tokio::test]
async fn a_reply_at_the_cap_is_read_when_it_can_be() {
    let (dir, lib) = updated("notes-check-at-cap");
    let v2 = lib.get("himalaya").unwrap();
    // Whole before the cap: it counts.
    let whole = StoppedAtCap("{\"drop\": [1], \"why\": \"version 1.1.0 covers it\"} and then");
    let check = oscar_learn::notes_check::run(&whole, "m", &v2, NOTES)
        .await
        .unwrap();
    assert_eq!(check.drop, [1]);
    // Unfinished: the reading's own error, not "cut off" (something was
    // written).
    let part = StoppedAtCap("{\"drop\": [1], \"why\": \"vers");
    let err = oscar_learn::notes_check::run(&part, "m", &v2, NOTES)
        .await
        .unwrap_err();
    assert_eq!(err, "the comparison gave no JSON");
    let _ = std::fs::remove_dir_all(&*dir);
}

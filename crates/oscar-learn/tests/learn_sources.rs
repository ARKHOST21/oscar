//! Learning from sources: a small source is one skill, a large one a
//! knowledge-base skill with capped reference files; proposals carry the
//! files and accepting writes them; the topic's agent skill is updated
//! instead of duplicated, a locked one never.

use async_trait::async_trait;
use oscar_core::{
    Completion, CompletionRequest, DeltaSink, Message, Provider, ProviderError, StopReason, Usage,
};
use oscar_learn::learn::{self, Part};
use oscar_learn::{Kind, ProposalStore};
use oscar_skills::{Flags, Library};
use std::sync::Mutex;

/// Answers like the learn prompts expect, and counts the calls.
struct Teacher {
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl Provider for Teacher {
    fn name(&self) -> &str {
        "teacher"
    }

    async fn complete(
        &self,
        request: CompletionRequest,
        _sink: DeltaSink,
    ) -> Result<Completion, ProviderError> {
        let system = request.messages[0].content.clone();
        let n = {
            let mut calls = self.calls.lock().unwrap();
            calls.push(system.clone());
            calls.len()
        };
        let reply = if system.contains("You distill one section") {
            serde_json::json!({
                "title": format!("Part {n}"),
                "slug": "chapter",
                "summary": format!("rules of part {n}"),
                "content": "- a rule\n- another rule",
            })
        } else if system.contains("You write the SKILL.md of a knowledge-base skill") {
            serde_json::json!({
                "name": "big-handbook",
                "description": "Answer questions from the handbook.",
                "body": "# Handbook\n\n## When to Use\n\n- questions about the handbook",
            })
        } else {
            serde_json::json!({
                "name": "expense-filing",
                "description": "File an expense through the portal.",
                "body": "# Expenses\n\n## When to Use\n\n- filing an expense\n\n1. Open the portal.",
            })
        };
        Ok(Completion {
            message: Message::assistant(reply.to_string(), Vec::new()),
            usage: Usage {
                prompt_tokens: 10,
                completion_tokens: 5,
                ..Usage::default()
            },
            stop: StopReason::EndTurn,
        })
    }
}

fn tmp(name: &str) -> oscar_testkit::TempDir {
    oscar_testkit::TempDir::new(&format!("learnsrc-{name}"))
}

#[tokio::test]
async fn a_small_source_becomes_one_skill() {
    let teacher = Teacher {
        calls: Mutex::default(),
    };
    let parts = [Part {
        label: "text".into(),
        text: "open the portal, New > Expense, attach the receipt, submit".into(),
    }];
    let learned = learn::run(&teacher, "m", &parts, "", "").await.unwrap();
    assert_eq!(teacher.calls.lock().unwrap().len(), 1);
    assert_eq!(learned.name, "expense-filing");
    assert!(learned.references.is_empty());
    assert_eq!(learned.usage.prompt_tokens, 10);
    let dir = tmp("small");
    let lib = Library::new(dir.join("skills"));
    let proposal = learn::to_proposal(&learned, &lib, "text");
    assert!(matches!(proposal.kind, Kind::Create));
    assert_eq!(proposal.source.as_deref(), Some("learn"));
    let store = ProposalStore::new(dir.join("proposals"));
    store.save(&proposal).unwrap();
    store.accept(&proposal.id, &lib).unwrap();
    assert!(dir.join("skills/expense-filing/SKILL.md").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_large_source_becomes_a_knowledge_base_with_reference_files() {
    let teacher = Teacher {
        calls: Mutex::default(),
    };
    let paragraph = "A paragraph of the handbook with facts and rules. ".repeat(40);
    let text = vec![paragraph.as_str(); 30].join("\n\n");
    assert!(text.chars().count() > learn::LARGE_SOURCE_CHARS);
    let parts = [Part {
        label: "handbook.md".into(),
        text,
    }];
    let learned = learn::run(&teacher, "m", &parts, "the rules", "")
        .await
        .unwrap();
    let calls = teacher.calls.lock().unwrap().clone();
    let sections = calls
        .iter()
        .filter(|c| c.contains("You distill one section"))
        .count();
    assert!(sections >= 2, "{sections}");
    assert!(
        calls.iter().all(|c| c.contains("the rules")),
        "the focus goes along"
    );
    assert_eq!(learned.name, "big-handbook");
    assert_eq!(learned.references.len(), sections);
    let paths: Vec<&str> = learned.references.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(paths[0], "references/chapter.md");
    assert_eq!(paths[1], "references/chapter-2.md");
    // The index names every reference file.
    for path in &paths {
        assert!(learned.body.contains(path), "{}", learned.body);
    }
    let dir = tmp("large");
    let lib = Library::new(dir.join("skills"));
    let proposal = learn::to_proposal(&learned, &lib, "handbook.md");
    assert_eq!(proposal.files.len(), sections);
    assert!(
        proposal.diff.contains("+ references/chapter.md"),
        "{}",
        proposal.diff
    );
    let store = ProposalStore::new(dir.join("proposals"));
    store.save(&proposal).unwrap();
    store.accept(&proposal.id, &lib).unwrap();
    let reference =
        std::fs::read_to_string(dir.join("skills/big-handbook/references/chapter.md")).unwrap();
    assert!(reference.starts_with("# Part"), "{reference}");
    let history = oscar_skills::ledger::Ledger::of(&lib).history(Some("big-handbook"));
    assert_eq!(history[0].actor, "accept");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_topics_agent_skill_is_updated_and_a_locked_one_left_alone() {
    let teacher = Teacher {
        calls: Mutex::default(),
    };
    let parts = [Part {
        label: "notes".into(),
        text: "receipts must be attached before submitting".into(),
    }];
    let learned = learn::run(&teacher, "m", &parts, "", "").await.unwrap();
    let dir = tmp("update");
    let skills = dir.join("skills");
    std::fs::create_dir_all(skills.join("expense-filing")).unwrap();
    std::fs::write(
        skills.join("expense-filing/SKILL.md"),
        "---\nname: expense-filing\ndescription: File an expense through the portal.\nauthor: Oscar\nmetadata:\n  oscar:\n    created_by: agent\n---\n# Expenses\n\n## When to Use\n\n- expenses\n",
    )
    .unwrap();
    let lib = Library::new(&skills);
    let proposal = learn::to_proposal(&learned, &lib, "notes");
    assert!(matches!(proposal.kind, Kind::Patch { .. }));
    assert_eq!(proposal.name, "expense-filing");
    lib.set_flags(
        "expense-filing",
        Flags {
            pinned: false,
            locked: true,
        },
    )
    .unwrap();
    let proposal = learn::to_proposal(&learned, &lib, "notes");
    assert!(matches!(proposal.kind, Kind::Create));
    assert_eq!(proposal.name, "expense-filing-2");
    // Next to a skill Oscar may not add to: flagged and said, as the
    // review's are, so it waits for the user.
    assert_eq!(proposal.overlaps.as_deref(), Some("expense-filing"));
    assert!(
        proposal
            .rationale
            .starts_with("Close to the read-only skill `expense-filing`"),
        "{}",
        proposal.rationale
    );
    // And accepting a change to a locked skill is refused.
    let patch = oscar_learn::Proposal {
        kind: Kind::Patch {
            base_body: lib.get("expense-filing").unwrap().body,
        },
        name: "expense-filing".into(),
        ..proposal.clone()
    };
    assert!(
        oscar_learn::apply(&patch, &lib)
            .unwrap_err()
            .contains("locked")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_users_own_skill_on_the_topic_is_updated_unless_locked() {
    let teacher = Teacher {
        calls: Mutex::default(),
    };
    let parts = [Part {
        label: "notes".into(),
        text: "receipts must be attached before submitting".into(),
    }];
    let learned = learn::run(&teacher, "m", &parts, "", "").await.unwrap();
    let dir = tmp("update-users");
    let skills = dir.join("skills");
    std::fs::create_dir_all(skills.join("expense-filing")).unwrap();
    // Written by the user: no agent marker.
    std::fs::write(
        skills.join("expense-filing/SKILL.md"),
        "---\nname: expense-filing\ndescription: File an expense through the portal.\nauthor: Me\n---\n# Expenses\n\n## When to Use\n\n- expenses\n",
    )
    .unwrap();
    let lib = Library::new(&skills);
    let proposal = learn::to_proposal(&learned, &lib, "notes");
    assert!(matches!(proposal.kind, Kind::Patch { .. }));
    assert_eq!(proposal.name, "expense-filing");
    lib.set_flags(
        "expense-filing",
        Flags {
            pinned: false,
            locked: true,
        },
    )
    .unwrap();
    let proposal = learn::to_proposal(&learned, &lib, "notes");
    assert!(matches!(proposal.kind, Kind::Create));
    assert_eq!(proposal.name, "expense-filing-2");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn proposal_files_stay_under_references() {
    use oscar_learn::proposal::valid_file_path;
    assert!(valid_file_path("references/replication.md"));
    for bad in [
        "SKILL.md",
        "references/../x.md",
        "references/a/b.md",
        "scripts/run.sh",
        "references/.hidden.md",
        "references/x.sh",
    ] {
        assert!(!valid_file_path(bad), "{bad}");
    }
}

/// `/learn` next to a bundled skill: what was learned (a whole skill) stays
/// a skill of its own, flagged, and accepting it adds it beside the bundled
/// one.
#[test]
fn learning_next_to_a_bundled_skill_waits_as_a_skill_of_its_own() {
    let dir = tmp("learn-bundled");
    let built_in = dir.join("bundled/himalaya");
    std::fs::create_dir_all(&built_in).unwrap();
    std::fs::write(
        built_in.join("SKILL.md"),
        "---\nname: himalaya\ndescription: Read, search, and send IMAP/SMTP email from the CLI.\nversion: 1.0.0\nauthor: Oscar\n---\n# Himalaya\n\n## When to Use\n\n- mail\n",
    )
    .unwrap();
    let lib = Library::with_bundled(dir.join("bundled"), dir.join("skills"));
    let mut learned = learn::Learned {
        name: "himalaya".into(),
        description: "Read, search, and send IMAP/SMTP email from the CLI.".into(),
        body: "## Another account\n\n- `-a work` before the query\n".into(),
        references: Vec::new(),
        notes: Vec::new(),
        usage: Default::default(),
    };
    let proposal = learn::to_proposal(&learned, &lib, "notes");
    assert!(matches!(proposal.kind, Kind::Create), "{:?}", proposal.kind);
    assert_ne!(proposal.name, "himalaya");
    assert_eq!(proposal.overlaps.as_deref(), Some("himalaya"));
    assert!(
        proposal.description.starts_with("More on himalaya:"),
        "{}",
        proposal.description
    );
    assert!(
        proposal
            .rationale
            .starts_with("Close to the read-only skill `himalaya`")
    );

    // With reference files: a skill of its own, flagged.
    learned.references = vec![oscar_learn::ProposalFile {
        path: "references/flags.md".into(),
        content: "- `-m`".into(),
    }];
    let proposal = learn::to_proposal(&learned, &lib, "notes");
    assert!(matches!(proposal.kind, Kind::Create));
    assert_ne!(proposal.name, "himalaya");
    assert_eq!(proposal.overlaps.as_deref(), Some("himalaya"));
    // Accepted, the first one is a skill beside the bundled one.
    let first = learn::to_proposal(
        &learn::Learned {
            references: Vec::new(),
            ..learned.clone()
        },
        &lib,
        "notes",
    );
    oscar_learn::apply(&first, &lib).expect("accepted beside the bundled one");
    assert!(lib.get(&first.name).is_ok());
    assert!(lib.notes("himalaya").is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

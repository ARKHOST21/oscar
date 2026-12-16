//! Built-in memory as configured — budgets (`memory_char_limit`,
//! `user_char_limit`), switches (`memory_enabled`, `user_profile_enabled`)
//! and write approval (`memory_write_approval = off | ask`) — and the
//! `/memory` command (`!memory` in chats): the entries, and the changes
//! waiting for approval.

use crate::connectors::Lookup;
use crate::tool_setup::switch;
use oscar_tools::memory::{Limits, Scope};
use oscar_tools::{MemoryStore, MemoryTool};
use std::path::Path;

/// Budgets are clamped to this range.
const MIN_CHARS: usize = 100;
const MAX_CHARS: usize = 100_000;

/// The configured budgets and switches.
pub fn limits(home: &Path) -> Limits {
    let lookup = Lookup::load(home);
    let chars = |var: &str, default: usize| {
        lookup
            .get(var)
            .and_then(|v| v.trim().replace('_', "").parse::<usize>().ok())
            .map(|n| n.clamp(MIN_CHARS, MAX_CHARS))
            .unwrap_or(default)
    };
    Limits {
        memory_chars: chars(
            "OSCAR_MEMORY_CHAR_LIMIT",
            oscar_tools::memory::MEMORY_CHAR_LIMIT,
        ),
        user_chars: chars(
            "OSCAR_USER_CHAR_LIMIT",
            oscar_tools::memory::USER_CHAR_LIMIT,
        ),
        memory_on: switch(&lookup, "OSCAR_MEMORY_ENABLED", true),
        user_on: switch(&lookup, "OSCAR_USER_PROFILE_ENABLED", true),
    }
}

/// The memory files with the configured budgets.
pub fn store(home: &Path) -> MemoryStore {
    MemoryStore::new(home.to_path_buf()).with_limits(limits(home))
}

/// Whether memory writes wait for the user's approval.
pub fn ask_first(home: &Path) -> bool {
    Lookup::load(home)
        .get("OSCAR_MEMORY_WRITE_APPROVAL")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("ask"))
}

/// The `memory` tool, or `None` when both files are switched off.
pub fn tool(home: &Path) -> Option<MemoryTool> {
    let limits = limits(home);
    (limits.memory_on || limits.user_on)
        .then(|| MemoryTool::new(store(home)).with_approval(ask_first(home)))
}

/// The memory text for a new session's prompt: a snapshot, stable for the
/// whole session (changes show from the next one).
pub fn for_prompt(home: &Path) -> String {
    let limits = limits(home);
    // Budgets bound memory; the cap only guards against a file grown huge
    // by hand.
    store(home).render_for_prompt(2 * (limits.memory_chars + limits.user_chars))
}

/// The system prompt each conversation started with, kept for it: a chat
/// gateway builds an agent per message, and the prompt (memory, the skill
/// index) must stay the same for the whole conversation — what memory saves
/// shows from the next one, and prompt caching keeps working.
#[derive(Debug, Default)]
pub struct Snapshots {
    kept: std::sync::Mutex<std::collections::VecDeque<(String, String)>>,
}

impl Snapshots {
    /// Conversations remembered.
    const KEEP: usize = 512;

    /// The prompt `session` started with, made by `make` the first time.
    pub fn get_or_make(&self, session: &str, make: impl FnOnce() -> String) -> String {
        let Ok(mut kept) = self.kept.lock() else {
            return make();
        };
        if let Some((_, text)) = kept.iter().find(|(id, _)| id == session) {
            return text.clone();
        }
        let text = make();
        kept.push_back((session.to_string(), text.clone()));
        while kept.len() > Self::KEEP {
            kept.pop_front();
        }
        text
    }

    /// Forget the prompt of `session`: its next turn takes a fresh one (the
    /// skill index and memory as they are now). Whether there was one.
    pub fn forget(&self, session: &str) -> bool {
        let Ok(mut kept) = self.kept.lock() else {
            return false;
        };
        let before = kept.len();
        kept.retain(|(id, _)| id != session);
        kept.len() != before
    }
}

/// `/memory [user | pending | approve <id|all> | reject <id|all>]`, with
/// `prefix` the platform's command prefix (`/` or `!`).
pub fn command(home: &Path, arg: &str, prefix: &str) -> String {
    let store = store(home);
    let mut words = arg.split_whitespace();
    let first = words.next().unwrap_or("");
    // One id, several (spaces or commas: a review can leave more than one
    // change waiting), or `all`.
    let named: Vec<String> = words
        .flat_map(|w| w.split(','))
        .filter(|w| !w.is_empty())
        .map(str::to_string)
        .collect();
    let id = named.first().map(String::as_str).unwrap_or("");
    match first {
        "" | "user" | "notes" => {
            let scope = if first == "user" {
                Scope::User
            } else {
                Scope::Memory
            };
            let entries = match store.load(scope) {
                Ok(e) => e,
                Err(e) => return format!("memory: {e}"),
            };
            let mut out = if entries.is_empty() {
                format!("Nothing saved in {} yet.", scope.file_name())
            } else {
                entries
                    .iter()
                    .enumerate()
                    .map(|(i, e)| format!("{i}. {}", crate::visible_inline(e)))
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            // The other file: notes and the user's profile are kept apart,
            // and a fact about the user is in the profile.
            let (other, how) = match scope {
                Scope::Memory => (Scope::User, format!("{prefix}memory user")),
                Scope::User => (Scope::Memory, format!("{prefix}memory")),
            };
            let others = store.load(other).map(|e| e.len()).unwrap_or(0);
            if others > 0 {
                out.push_str(&format!(
                    "\n({} has {others} entr{}: {how})",
                    other.file_name(),
                    if others == 1 { "y" } else { "ies" }
                ));
            }
            let waiting = store.pending().len();
            if waiting > 0 {
                out.push_str(&format!(
                    "\n({waiting} change(s) waiting for approval: {prefix}memory pending)"
                ));
            }
            out
        }
        "pending" => {
            let pending = store.pending();
            if pending.is_empty() {
                return "no memory changes are waiting for approval".into();
            }
            // `pending <id…>` (what a notice's 📄 asks for) shows just those;
            // the others are only counted, so one notice never dumps the
            // whole queue.
            let (shown, others): (Vec<_>, Vec<_>) = pending
                .iter()
                .partition(|p| named.is_empty() || named.contains(&p.id));
            if shown.is_empty() {
                return format!(
                    "{} is no longer waiting ({prefix}memory pending lists what is)",
                    named.join(" ")
                );
            }
            let mut out = String::new();
            for p in &shown {
                out.push_str(&format!("{} ({})\n", p.id, p.created));
                for line in store.describe_ops(&p.ops) {
                    out.push_str(&format!("  {}\n", crate::visible_inline(&line)));
                }
                // Approving checks it again against memory as it is then.
                if let Err(e) = store.check(&p.ops) {
                    out.push_str(&format!(
                        "  (it would not apply to memory as it is now: {})\n",
                        crate::visible_inline(&e.to_string())
                    ));
                }
            }
            if named.is_empty() {
                out.push_str(&format!(
                    "{prefix}memory approve <id|all> applies, {prefix}memory reject <id|all> drops"
                ));
            } else {
                let ids: Vec<&str> = shown.iter().map(|p| p.id.as_str()).collect();
                let ids = ids.join(" ");
                out.push_str(&format!(
                    "{prefix}memory approve {ids} applies, {prefix}memory reject {ids} drops"
                ));
                if let Some(oldest) = others.iter().map(|p| p.created.as_str()).min() {
                    let day = oldest.get(..10).unwrap_or(oldest);
                    out.push_str(&format!(
                        "\n({} other change(s) wait too, the oldest from {day}: {prefix}memory pending)",
                        others.len()
                    ));
                }
            }
            out
        }
        "approve" | "reject" if id.is_empty() => {
            format!("usage: {prefix}memory {first} <id|all> (see {prefix}memory pending)")
        }
        "approve" | "reject" => {
            let ids: Vec<String> = if id == "all" {
                store.pending().into_iter().map(|p| p.id).collect()
            } else {
                named.clone()
            };
            if ids.is_empty() {
                return "no memory changes are waiting for approval".into();
            }
            let mut out = Vec::new();
            for id in ids {
                let line = if first == "approve" {
                    match store.approve(&id) {
                        Ok(done) => format!("{id}: approved — {}", done.notes.join("; ")),
                        Err(e) => format!("{id}: not applied: {e}"),
                    }
                } else {
                    match store.reject(&id) {
                        Ok(()) => format!("{id}: rejected"),
                        Err(e) => format!("{id}: {e}"),
                    }
                };
                out.push(crate::visible_inline(&line));
            }
            out.join("\n")
        }
        _ => format!("usage: {prefix}memory [user | pending | approve <id|all> | reject <id|all>]"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> oscar_testkit::TempDir {
        oscar_testkit::TempDir::new(&format!("memcmd-{tag}"))
    }

    #[test]
    fn configured_limits_switches_and_approval() {
        let dir = home("config");
        std::fs::write(
            dir.join("config.toml"),
            "memory_char_limit = \"500\"\nuser_profile_enabled = \"off\"\nmemory_write_approval = \"ask\"\n",
        )
        .unwrap();
        let limits = limits(&dir);
        assert_eq!(limits.memory_chars, 500);
        assert_eq!(limits.user_chars, oscar_tools::memory::USER_CHAR_LIMIT);
        assert!(limits.memory_on && !limits.user_on);
        assert!(ask_first(&dir));
        assert!(tool(&dir).is_some());
        std::fs::write(
            dir.join("config.toml"),
            "memory_enabled = \"off\"\nuser_profile_enabled = \"off\"\nmemory_char_limit = \"5\"\n",
        )
        .unwrap();
        assert!(tool(&dir).is_none(), "both files off: no tool");
        assert_eq!(super::limits(&dir).memory_chars, MIN_CHARS);
    }

    #[test]
    fn a_conversation_keeps_the_prompt_it_started_with() {
        let dir = home("snapshot");
        let store = store(&dir);
        store.add(Scope::Memory, "first fact").unwrap();
        let snapshots = Snapshots::default();
        let a = snapshots.get_or_make("conv-a", || for_prompt(&dir));
        assert!(a.contains("first fact"));
        // Memory changes during the conversation: its prompt stays.
        store.add(Scope::Memory, "second fact").unwrap();
        let again = snapshots.get_or_make("conv-a", || for_prompt(&dir));
        assert_eq!(again, a);
        // A new conversation sees the change.
        let b = snapshots.get_or_make("conv-b", || for_prompt(&dir));
        assert!(b.contains("second fact"));
        for i in 0..600 {
            snapshots.get_or_make(&format!("c{i}"), String::new);
        }
        // The oldest are forgotten, bounded.
        assert!(snapshots.get_or_make("conv-a", || "remade".into()) == "remade");
    }

    #[test]
    fn the_listing_says_when_a_file_is_empty_and_points_to_the_other() {
        let dir = home("listing");
        assert_eq!(command(&dir, "", "!"), "Nothing saved in MEMORY.md yet.");
        store(&dir).add(Scope::User, "dog is called Max").unwrap();
        let notes = command(&dir, "", "!");
        assert!(
            notes.starts_with("Nothing saved in MEMORY.md yet."),
            "{notes}"
        );
        assert!(
            notes.contains("USER.md has 1 entry: !memory user"),
            "{notes}"
        );
        assert!(command(&dir, "user", "!").contains("0. dog is called Max"));
    }

    #[test]
    fn pending_approve_and_reject_from_the_command() {
        let dir = home("command");
        let store = store(&dir);
        let id = store
            .propose(vec![oscar_tools::memory::Op::Add {
                scope: Scope::Memory,
                text: "uses podman, not docker".into(),
            }])
            .unwrap();
        assert!(command(&dir, "", "/").contains("1 change(s) waiting"));
        let listed = command(&dir, "pending", "!");
        assert!(
            listed.contains(&id) && listed.contains("uses podman"),
            "{listed}"
        );
        assert!(listed.contains("!memory approve"), "{listed}");
        let done = command(&dir, &format!("approve {id}"), "/");
        assert!(done.contains("approved"), "{done}");
        assert!(command(&dir, "", "/").contains("0. uses podman, not docker"));
        let other = store
            .propose(vec![oscar_tools::memory::Op::Add {
                scope: Scope::User,
                text: "likes tea".into(),
            }])
            .unwrap();
        assert!(command(&dir, "reject all", "/").contains(&format!("{other}: rejected")));
        assert!(command(&dir, "pending", "/").contains("no memory changes"));
        assert!(command(&dir, "approve", "/").starts_with("usage"));
        // Several at once (what one review left waiting), the others kept.
        let propose = |text: &str| {
            store
                .propose(vec![oscar_tools::memory::Op::Add {
                    scope: Scope::Memory,
                    text: text.into(),
                }])
                .unwrap()
        };
        let (a, b, kept) = (propose("alpha fact"), propose("beta fact"), propose("kept"));
        let done = command(&dir, &format!("approve {a} {b}"), "!");
        assert!(
            done.contains(&format!("{a}: approved")) && done.contains(&format!("{b}: approved")),
            "{done}"
        );
        let waiting = command(&dir, "pending", "!");
        assert!(
            waiting.contains(&kept) && !waiting.contains(&a),
            "{waiting}"
        );
        assert!(
            command(&dir, &format!("reject {kept},"), "!").contains(&format!("{kept}: rejected"))
        );
    }

    #[test]
    fn a_pending_change_says_in_words_what_it_does_and_names_what_it_takes_away() {
        use oscar_tools::memory::{Op, Target};
        let dir = home("pending-words");
        let store = store(&dir);
        for entry in [
            "Notes in Projects/Setup (Blog).md",
            "old host web-0 at 10.0.0.7",
            "deploys with ./ship.sh",
        ] {
            store.add(Scope::Memory, entry).unwrap();
        }
        let id = store
            .propose(vec![
                // Indexes count after the changes before them: entry 1 is
                // "deploys …" once entry 0 is gone.
                Op::Remove {
                    scope: Scope::Memory,
                    target: Target::Index(0),
                },
                Op::Patch {
                    scope: Scope::Memory,
                    old_text: "./ship.sh".into(),
                    text: "./release.sh".into(),
                },
                Op::Replace {
                    scope: Scope::Memory,
                    target: Target::Index(1),
                    text: "deploys with ./release.sh on Mondays".into(),
                },
                Op::Remove {
                    scope: Scope::Memory,
                    target: Target::Text("web-0".into()),
                },
                Op::Add {
                    scope: Scope::Memory,
                    text: "new host web-1".into(),
                },
            ])
            .unwrap();
        let shown = command(&dir, &format!("pending {id}"), "!");
        let lines: Vec<&str> = shown.lines().skip(1).take(5).map(str::trim).collect();
        assert_eq!(
            lines,
            [
                "remove from MEMORY.md: Notes in Projects/Setup (Blog).md",
                "change in MEMORY.md: \"./ship.sh\" → \"./release.sh\"",
                "replace in MEMORY.md: \"deploys with ./release.sh\" → \"deploys with ./release.sh on Mondays\"",
                "remove from MEMORY.md: old host web-0 at 10.0.0.7",
                "add to MEMORY.md: new host web-1",
            ],
            "{shown}"
        );
        // As a Matrix client shows it: no line became a list bullet, so an
        // added entry and a removed one never look alike.
        let html = oscar_matrix::format::markdown_html(&shown).unwrap_or_default();
        assert!(!html.contains("<li>"), "{html}");
        // Nothing was applied by showing it.
        assert_eq!(store.load(Scope::Memory).unwrap().len(), 3);
        // An entry named by its number is pinned to its text: once memory
        // changed (here by hand), the change neither shows nor removes
        // the entry that moved into its place, and approving it fails.
        store.remove(Scope::Memory, 0).unwrap();
        let now = command(&dir, &format!("pending {id}"), "!");
        let first = now.lines().nth(1).unwrap_or_default().trim();
        assert_eq!(
            first, "remove from MEMORY.md: the entry \"Notes in Projects/Setup (Blog).md\"",
            "{now}"
        );
        assert!(
            now.contains("(it would not apply to memory as it is now:"),
            "{now}"
        );
        assert!(
            command(&dir, &format!("approve {id}"), "!").contains("no longer in memory as it was")
        );
        assert_eq!(
            store.load(Scope::Memory).unwrap(),
            ["old host web-0 at 10.0.0.7", "deploys with ./ship.sh"]
        );
    }

    #[test]
    fn changes_waiting_together_each_take_away_the_entry_they_show() {
        use oscar_tools::memory::{Op, Target};
        let dir = home("pending-pinned");
        let store = store(&dir);
        for entry in [
            "uses podman",
            "uses podman, not docker",
            "tests take 4 minutes",
        ] {
            store.add(Scope::Memory, entry).unwrap();
        }
        // One review, two changes, both numbered against the same file.
        let remove = |i| {
            store
                .propose(vec![Op::Remove {
                    scope: Scope::Memory,
                    target: Target::Index(i),
                }])
                .unwrap()
        };
        let (a, b) = (remove(0), remove(1));
        let shown = command(&dir, &format!("pending {a} {b}"), "!");
        assert!(
            shown.contains("remove from MEMORY.md: uses podman\n")
                && shown.contains("remove from MEMORY.md: uses podman, not docker\n"),
            "{shown}"
        );
        // Approved together, in either order: exactly the two shown go.
        let done = command(&dir, &format!("approve {b} {a}"), "!");
        assert!(
            !done.contains("error") && !done.contains("no entry"),
            "{done}"
        );
        assert_eq!(store.load(Scope::Memory).unwrap(), ["tests take 4 minutes"]);
    }

    #[test]
    fn a_waiting_change_never_takes_an_entry_it_did_not_show() {
        use oscar_tools::memory::{Op, Target};
        let dir = home("pending-exact");
        let store = store(&dir);
        for entry in [
            "Uses fish shell",
            "Uses Zed; never replace this",
            "old host web-0",
        ] {
            store.add(Scope::User, entry).unwrap();
        }
        let propose = |op| store.propose(vec![op]).unwrap();
        let remove = propose(Op::Remove {
            scope: Scope::User,
            target: Target::Index(0),
        });
        let replace = propose(Op::Replace {
            scope: Scope::User,
            target: Target::Text("Zed".into()),
            text: "Uses Helix".into(),
        });
        let by_text = propose(Op::Remove {
            scope: Scope::User,
            target: Target::Text("web-0".into()),
        });
        // Memory changes before they are approved: the entries they showed
        // grow, change case, or give way to one with the same piece.
        let patch = |old: &str, new: &str| {
            store
                .apply(&[Op::Patch {
                    scope: Scope::User,
                    old_text: old.into(),
                    text: new.into(),
                }])
                .unwrap()
        };
        patch(
            "Uses fish shell",
            "Uses fish shell on the laptop, zsh on servers",
        );
        patch("Uses Zed", "Uses ZED");
        store
            .apply(&[Op::Add {
                scope: Scope::User,
                text: "new host web-01, keep".into(),
            }])
            .unwrap();
        store
            .apply(&[Op::Remove {
                scope: Scope::User,
                target: Target::Text("old host web-0".into()),
            }])
            .unwrap();
        for id in [&remove, &replace, &by_text] {
            let done = command(&dir, &format!("approve {id}"), "!");
            assert!(done.contains("no longer in memory as it was"), "{done}");
        }
        assert_eq!(
            store.load(Scope::User).unwrap(),
            [
                "Uses fish shell on the laptop, zsh on servers",
                "Uses ZED; never replace this",
                "new host web-01, keep"
            ]
        );
        // Of identical entries, the first goes, as the one shown would.
        let dup = home("pending-dup");
        let store = super::store(&dup);
        store.add(Scope::Memory, "alpha").unwrap();
        std::fs::write(dup.join("MEMORY.md"), "alpha\n\nalpha\n").unwrap();
        let id = store
            .propose(vec![Op::Remove {
                scope: Scope::Memory,
                target: Target::Index(1),
            }])
            .unwrap();
        assert!(command(&dup, &format!("approve {id}"), "!").contains("approved"));
        assert_eq!(store.load(Scope::Memory).unwrap(), ["alpha"]);
    }

    #[test]
    fn a_notice_shows_only_its_own_change_and_counts_the_rest() {
        let dir = home("notice-show");
        let store = store(&dir);
        let propose = |text: &str| {
            store
                .propose(vec![oscar_tools::memory::Op::Add {
                    scope: Scope::Memory,
                    text: text.into(),
                }])
                .unwrap()
        };
        let (old1, old2, this) = (
            propose("old fact one"),
            propose("old fact two"),
            propose("this fact"),
        );
        let shown = command(&dir, &format!("pending {this}"), "!");
        assert!(
            shown.contains(&this) && shown.contains("this fact"),
            "{shown}"
        );
        assert!(
            !shown.contains(&old1) && !shown.contains("old fact"),
            "another notice's change was shown: {shown}"
        );
        assert!(
            shown.contains(&format!("!memory approve {this} applies")),
            "{shown}"
        );
        assert!(shown.contains("2 other change(s) wait too"), "{shown}");
        // The whole queue is still one command away.
        let all = command(&dir, "pending", "!");
        assert!(
            all.contains(&old1) && all.contains(&old2) && all.contains(&this),
            "{all}"
        );
        // A notice whose change was already decided says so.
        command(&dir, &format!("reject {this}"), "!");
        assert!(
            command(&dir, &format!("pending {this}"), "!").contains("no longer waiting"),
            "decided change"
        );
    }
}

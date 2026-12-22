//! Notices a person decides on in a chat gateway: a skill proposal or
//! memory changes the learning loop left waiting. The notice carries the
//! choices (buttons on Telegram, Discord and Slack, reaction pills on Matrix), and
//! what a press on it decides is kept in `gateway.db`, so it still answers
//! after a restart. A press is the presser's own `accept` / `reject` /
//! `memory approve|reject` command, with that command's rules (admins
//! only): nothing is decided here that typing could not decide.

use crate::learning::{Note, Waits};
use oscar_gateway::chat::{Offer, OfferStyle, Offers, Pick, Press, new_token};
use oscar_gateway::{Choice, Decision, Ledger, Transport};
use std::path::Path;

const SKILL: &str = "skill";
const MEMORY: &str = "memory";

/// The options under a decision notice, by the id their buttons carry.
const YES: &str = "yes";
const NO: &str = "no";
const SHOW: &str = "show";

/// Post `note` in `room`. When it waits on a person it goes out with its
/// choices, remembered so a press on it decides (after a restart too);
/// otherwise, or when the platform will not take the choices, as a notice
/// that says how to decide by typing.
pub async fn post(
    transport: &dyn Transport,
    ledger: &Ledger,
    platform: &str,
    room: &str,
    note: Note,
) {
    let p = transport.command_prefix();
    // Only ids that can be typed and stored safely are offered.
    let waits = match &note.waits {
        Some(Waits::Skill(id)) if valid_id(id) => Waits::Skill(id.clone()),
        Some(Waits::Memory(ids)) => {
            let ids: Vec<String> = ids.iter().filter(|id| valid_id(id)).cloned().collect();
            if ids.is_empty() {
                let _ = transport.notice(room, &note.text).await;
                return;
            }
            Waits::Memory(ids)
        }
        _ => {
            let _ = transport.notice(room, &note.text).await;
            return;
        }
    };
    let offers = offers_for(&waits);
    let text = format!(
        "{}\n{}",
        note.text,
        legend(&waits, p, transport.has_buttons())
    );
    match transport.send_choices(room, &text, &offers).await {
        Ok(message) => {
            let (kind, items) = match &waits {
                Waits::Skill(id) => (SKILL, vec![id.clone()]),
                Waits::Memory(ids) => (MEMORY, ids.clone()),
            };
            let decision = Decision {
                room: room.to_string(),
                token: offers.token.clone(),
                kind: kind.to_string(),
                items,
            };
            if let Err(e) = ledger.remember_decision(platform, &message, &decision) {
                tracing::warn!("{platform}: a decision notice was not kept: {e}");
            }
        }
        Err(e) => {
            tracing::warn!("{platform}: a decision notice went out without its choices: {e}");
            let typed = crate::learning::typed_choice(&waits, p);
            let _ = transport
                .notice(room, &format!("{}\n{typed}", note.text))
                .await;
        }
    }
}

/// An id as the stores make them: letters, digits and dashes.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn offers_for(waits: &Waits) -> Offers {
    let offer = |id: &str, label: &str, emoji: &str, style| Offer {
        id: id.into(),
        label: label.into(),
        emoji: Some(emoji.into()),
        style,
    };
    // A skill proposal adds a skill, an update or notes, or trims notes an
    // update overtook: "accept" says yes to whichever it is.
    let (yes, no) = match waits {
        Waits::Skill(_) => ("✅ Accept", "❌ Reject"),
        Waits::Memory(_) => ("✅ Save it", "❌ Drop it"),
    };
    Offers {
        token: new_token('d'),
        options: vec![
            offer(YES, yes, "✅", OfferStyle::Success),
            offer(NO, no, "❌", OfferStyle::Danger),
            offer(SHOW, "📄 Show it first", "📄", OfferStyle::Secondary),
        ],
    }
}

/// The line under a decision notice: what each choice does, and the same
/// by typing.
fn legend(waits: &Waits, p: &str, buttons: bool) -> String {
    let typed = match waits {
        Waits::Skill(id) => format!("{p}accept {id} / {p}reject {id}"),
        Waits::Memory(ids) => {
            let ids = ids.join(" ");
            format!("{p}memory approve {ids} / {p}memory reject {ids}")
        }
    };
    if buttons {
        return format!("Press a button, or type {typed}.");
    }
    let (yes, no) = match waits {
        Waits::Skill(_) => ("accepts it", "rejects it"),
        Waits::Memory(_) => ("saves it", "drops it"),
    };
    format!("✅ {yes} · ❌ {no} · 📄 shows it first (or type {typed})")
}

/// What a press on a decision notice comes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pressed {
    /// Run `command` (without its prefix) as the presser's own. `decides`:
    /// it accepts or rejects (an admin's); otherwise it only shows.
    Run { command: String, decides: bool },
    /// The notice names nothing that still waits.
    Gone,
    /// A pill on the notice that is none of its choices.
    Ignored,
    /// Not a press on a decision notice.
    NotOurs,
}

/// Whether a press reported in `pressed` is in a notice's `room`: that
/// room, or the room its thread is in.
pub fn in_room(room: &str, pressed: &str) -> bool {
    room == pressed
        || room
            .strip_prefix(pressed)
            .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('~'))
}

/// What `press` decides, when it is on a decision notice of `platform`.
/// `home`: Oscar's home, where the proposals and memory changes wait.
pub fn press(ledger: &Ledger, platform: &str, press: &Press, home: &Path) -> Pressed {
    let Some(decision) = ledger.decision(platform, &press.message) else {
        return Pressed::NotOurs;
    };
    if !in_room(&decision.room, &press.room) {
        return Pressed::NotOurs;
    }
    let option = match &press.pick {
        Pick::Button { token, option } if *token == decision.token => option.as_str(),
        // Another prompt's buttons, or a forged press: never this one.
        Pick::Button { .. } => return Pressed::NotOurs,
        Pick::Reaction { key } => match reaction_option(key) {
            Some(option) => option,
            None => return Pressed::Ignored,
        },
    };
    let waiting = still_waiting(home, &decision);
    if waiting.is_empty() {
        ledger.forget_decision(platform, &press.message);
        return Pressed::Gone;
    }
    let ids = waiting.join(" ");
    let (command, decides) = match (decision.kind.as_str(), option) {
        (SKILL, YES) => (format!("accept {ids}"), true),
        (SKILL, NO) => (format!("reject {ids}"), true),
        (SKILL, SHOW) => (format!("skills diff {ids}"), false),
        (MEMORY, YES) => (format!("memory approve {ids}"), true),
        (MEMORY, NO) => (format!("memory reject {ids}"), true),
        (MEMORY, SHOW) => (format!("memory pending {ids}"), false),
        _ => return Pressed::Ignored,
    };
    Pressed::Run { command, decides }
}

/// The choice a reaction pill stands for: ✅ (and the approval pills' other
/// yeses), ❌ (and its other noes), 📄 (or 👀) to see it first.
fn reaction_option(key: &str) -> Option<&'static str> {
    let bare: String = key
        .trim()
        .chars()
        .filter(|c| !matches!(c, '\u{fe0f}' | '\u{fe0e}'))
        .collect();
    if matches!(bare.as_str(), "📄" | "📃" | "👀" | "🔍") {
        return Some(SHOW);
    }
    match Choice::from_reaction(&bare)? {
        Choice::Once => Some(YES),
        Choice::Deny => Some(NO),
        Choice::Session | Choice::Always => None,
    }
}

/// Of what the notice names, what still waits.
fn still_waiting(home: &Path, decision: &Decision) -> Vec<String> {
    let named = decision.items.iter().filter(|id| valid_id(id));
    match decision.kind.as_str() {
        SKILL => {
            let store = oscar_learn::ProposalStore::new(home.join("skills").join(".proposals"));
            named.filter(|id| store.load(id).is_ok()).cloned().collect()
        }
        MEMORY => {
            let pending: Vec<String> = crate::memory_cmd::store(home)
                .pending()
                .into_iter()
                .map(|p| p.id)
                .collect();
            named.filter(|id| pending.contains(id)).cloned().collect()
        }
        _ => Vec::new(),
    }
}

/// The note shown on the notice for a press that ran (buttons: under its
/// text, the buttons removed once it decides).
pub fn ack_note(command: &str) -> &'static str {
    match command.split_whitespace().next().unwrap_or("") {
        "accept" => "✅ Accepting it…",
        "reject" => "❌ Rejecting it…",
        "memory" if command.starts_with("memory approve") => "✅ Saving it…",
        "memory" if command.starts_with("memory reject") => "❌ Dropping it…",
        _ => "📄 Shown below.",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(tag: &str) -> (oscar_testkit::TempDir, Ledger) {
        let dir = oscar_testkit::TempDir::new(&format!("decisions-{tag}"));
        let ledger = Ledger::open(dir.join("gateway.db")).unwrap();
        (dir, ledger)
    }

    fn proposal(home: &Path, id: &str) {
        let queue = home.join("skills").join(".proposals");
        std::fs::create_dir_all(&queue).unwrap();
        let p = serde_json::json!({
            "id": id, "kind": "Create", "name": "deploy-web",
            "description": "Deploy the web app with the ship script.",
            "body": "# Deploy\n\n## When to Use\n- Deploying.\n", "diff": "+ (new skill)\n",
            "scores": {"reusability": 4, "generality": 4, "verifiability": 4, "novelty": 4},
            "rationale": "repeated", "created_at": "2026-11-27T14:00:00Z"
        });
        std::fs::write(queue.join(format!("{id}.json")), p.to_string()).unwrap();
    }

    fn pressed(room: &str, message: &str, pick: Pick) -> Press {
        Press {
            room: room.into(),
            sender: "@yuri:test".into(),
            message: message.into(),
            pick,
            handle: String::new(),
            roles: Vec::new(),
        }
    }

    fn pill(key: &str) -> Pick {
        Pick::Reaction { key: key.into() }
    }

    #[test]
    fn a_press_on_a_skill_notice_is_the_command_it_stands_for() {
        let (dir, ledger) = ledger("skill");
        let home = dir.join("home");
        proposal(&home, "p-1");
        let decision = Decision {
            room: "!r:test".into(),
            token: "dtok".into(),
            kind: SKILL.into(),
            items: vec!["p-1".into()],
        };
        ledger.remember_decision("matrix", "$n", &decision).unwrap();
        let run = |pick| press(&ledger, "matrix", &pressed("!r:test", "$n", pick), &home);
        assert_eq!(
            run(pill("✅️")),
            Pressed::Run {
                command: "accept p-1".into(),
                decides: true
            },
            "Element adds a variation selector"
        );
        assert_eq!(
            run(pill("❌")),
            Pressed::Run {
                command: "reject p-1".into(),
                decides: true
            }
        );
        assert_eq!(
            run(pill("📄")),
            Pressed::Run {
                command: "skills diff p-1".into(),
                decides: false
            }
        );
        assert_eq!(run(pill("🎉")), Pressed::Ignored);
        assert_eq!(run(pill("🔁")), Pressed::Ignored, "no session grant here");
        // A button: only with the notice's own token.
        let button = |token: &str, option: &str| Pick::Button {
            token: token.into(),
            option: option.into(),
        };
        assert_eq!(
            run(button("dtok", "yes")),
            Pressed::Run {
                command: "accept p-1".into(),
                decides: true
            }
        );
        assert_eq!(run(button("dother", "yes")), Pressed::NotOurs);
        assert_eq!(run(button("dtok", "always")), Pressed::Ignored);
        // Another message, another room, another platform: not this one.
        assert_eq!(
            press(
                &ledger,
                "matrix",
                &pressed("!r:test", "$other", pill("✅")),
                &home
            ),
            Pressed::NotOurs
        );
        assert_eq!(
            press(
                &ledger,
                "matrix",
                &pressed("!elsewhere:test", "$n", pill("✅")),
                &home
            ),
            Pressed::NotOurs
        );
        assert_eq!(
            press(
                &ledger,
                "telegram",
                &pressed("!r:test", "$n", pill("✅")),
                &home
            ),
            Pressed::NotOurs
        );
        // Decided elsewhere (typed, the CLI): the notice is done with.
        std::fs::remove_file(home.join("skills/.proposals/p-1.json")).unwrap();
        assert_eq!(run(pill("✅")), Pressed::Gone);
        assert_eq!(ledger.decision("matrix", "$n"), None, "forgotten");
    }

    #[test]
    fn a_notice_in_a_thread_answers_a_press_from_its_room_and_memory_keeps_what_waits() {
        let (dir, ledger) = ledger("memory");
        let home = dir.join("home");
        let store = crate::memory_cmd::store(&home);
        let op = |text: &str| {
            vec![oscar_tools::memory::Op::Add {
                scope: oscar_tools::memory::Scope::Memory,
                text: text.into(),
            }]
        };
        let a = store.propose(op("alpha")).unwrap();
        let b = store.propose(op("beta")).unwrap();
        let decision = Decision {
            room: "!r:test/$root".into(),
            token: "dtok".into(),
            kind: MEMORY.into(),
            items: vec![a.clone(), b.clone(), "../../etc".into()],
        };
        ledger.remember_decision("matrix", "$m", &decision).unwrap();
        // One of them was decided by typing; the press takes the other.
        store.approve(&a).unwrap();
        assert_eq!(
            press(
                &ledger,
                "matrix",
                &pressed("!r:test", "$m", pill("✅")),
                &home
            ),
            Pressed::Run {
                command: format!("memory approve {b}"),
                decides: true
            },
            "what still waits, and never a malformed id"
        );
        assert_eq!(
            press(
                &ledger,
                "matrix",
                &pressed("!r:test", "$m", pill("👀")),
                &home
            ),
            Pressed::Run {
                command: format!("memory pending {b}"),
                decides: false
            },
            "📄 shows only what this notice names, never the whole queue"
        );
    }

    #[test]
    fn the_legend_says_how_to_decide_on_each_platform() {
        let skill = Waits::Skill("p-1".into());
        assert_eq!(
            legend(&skill, "!", false),
            "✅ accepts it · ❌ rejects it · 📄 shows it first (or type !accept p-1 / !reject p-1)"
        );
        assert_eq!(
            legend(&skill, "/", true),
            "Press a button, or type /accept p-1 / /reject p-1."
        );
        let memory = Waits::Memory(vec!["mem-1".into(), "mem-2".into()]);
        assert!(
            legend(&memory, "!", false)
                .contains("✅ saves it · ❌ drops it · 📄 shows it first (or type !memory approve mem-1 mem-2 / !memory reject mem-1 mem-2)")
        );
        let offers = offers_for(&skill);
        assert!(offers.token.starts_with('d'));
        let ids: Vec<&str> = offers.options.iter().map(|o| o.id.as_str()).collect();
        assert_eq!(ids, ["yes", "no", "show"]);
        // The buttons' data fits Telegram's and Discord's limits.
        for o in &offers.options {
            assert!(oscar_gateway::chat::parse_data(&offers.data(o)).is_some());
        }
        assert_eq!(ack_note("accept p-1"), "✅ Accepting it…");
        assert_eq!(ack_note("reject p-1"), "❌ Rejecting it…");
        assert_eq!(ack_note("memory reject m-1"), "❌ Dropping it…");
        assert_eq!(ack_note("skills diff p-1"), "📄 Shown below.");
        assert!(!valid_id("p-1 x") && !valid_id("../x") && valid_id("mem-1a2b"));
    }
}

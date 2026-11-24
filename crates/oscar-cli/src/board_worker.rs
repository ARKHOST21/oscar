//! The board worker: with `kanban_worker = on`, `oscar gateway serve`
//! works through the cards assigned to the agent, one at a time.
//!
//! It takes the highest-priority card in a board's ready column that is
//! assigned to `agent` and waits for nothing (its `depends_on` cards are
//! finished), moves it to `doing`, and runs an unattended turn on it — the
//! same rules as a scheduled job: no questions, approvals refused unless
//! the mode is auto (dangerous commands always), a time limit
//! (`cron_timeout`). The turn comments on the card and finishes or blocks
//! it with the `kanban` tool; its final answer is added as a comment. A card
//! the turn left in `doing` goes to `review` (where the board has one). The
//! chat the card was made in hears about it.
//!
//! A card is taken once: it leaves the ready column before the turn starts,
//! so a crash or a failed turn never repeats it on its own — moving it back
//! to ready does.

use crate::chat_gateway::Shared;
use crate::connectors::Lookup;
use crate::cron_cmd::{OutboxDeliver, Unattended, approvals_note, settings};
use crate::gateway_cmd::Service;
use crate::targets::ChatTargets;
use oscar_cron::schedule::human_duration;
use oscar_cron::{Deliver, Message, Target};
use oscar_gateway::outbox::Outbox;
use oscar_state::Card;
use std::sync::Arc;
use std::time::Duration;

/// `kanban_worker = on` turns the worker on; it is off by default.
fn worker_on(lookup: &Lookup) -> bool {
    lookup
        .get("OSCAR_KANBAN_WORKER")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "on" | "true" | "1" | "yes"))
}

/// The worker, as a service of `oscar gateway serve`; `None` unless it is
/// switched on.
pub(crate) fn service(cfg: &crate::Cfg) -> Option<Service> {
    let lookup = Lookup::load(&cfg.home);
    if !worker_on(&lookup) {
        return None;
    }
    let (_, limits) = settings(&lookup);
    let poll = Duration::from_secs(
        lookup
            .get("OSCAR_CRON_POLL")
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|s| (1..=300).contains(s))
            .unwrap_or(30),
    );
    Some(Box::new(move |outbox: Outbox, shared: Arc<Shared>| {
        Box::pin(async move {
            eprintln!(
                "kanban: board worker on (cards assigned to the agent in a ready column, one at \
                 a time, {} per card at most)",
                human_duration(limits.timeout.as_secs() as i64)
            );
            let targets = Arc::new(ChatTargets::new(
                &Lookup::load(&shared.cfg.home),
                shared.store.clone(),
            ));
            let deliver = OutboxDeliver { outbox, targets };
            loop {
                // The emergency stop: no card is picked up meanwhile.
                if crate::pause::active(&shared.cfg.home) {
                    tokio::time::sleep(poll).await;
                    continue;
                }
                let worked = work_one(&shared, &deliver, limits.timeout).await;
                if !worked {
                    tokio::time::sleep(poll).await;
                }
            }
        })
    }))
}

/// What the turn is told.
fn prompt(shared: &Shared, card: &Card) -> String {
    let store = shared.store.lock().ok();
    let comments = store
        .as_ref()
        .and_then(|s| s.kanban_comments(card.id, 20).ok())
        .unwrap_or_default();
    let mut history = String::new();
    for c in comments.iter().filter(|c| c.kind == "comment") {
        history.push_str(&format!("- {}: {}\n", c.author, c.body));
    }
    if history.is_empty() {
        history.push_str("(none)\n");
    }
    format!(
        "[Board card #{id} \"{title}\" on board {board}, picked up by the board worker. You are \
         working unattended: nobody reads along, nobody can answer questions, and nobody can \
         approve anything. {approvals} Do the work the card describes. Comment on the card \
         with the kanban tool as you go; when the work is done and verified, finish it \
         (action finish; review true if the user should check it); if you cannot go on, block \
         it with what you need. Your final answer is added to the card as a comment.]\n\n\
         Title: {title}\nDescription:\n{description}\n\nComments so far:\n{history}",
        id = card.id,
        title = card.title,
        board = card.board,
        approvals = approvals_note(&shared.cfg),
        description = if card.description.is_empty() {
            "(none)"
        } else {
            &card.description
        },
    )
}

/// Take the next card and work on it. `false` when there was none.
pub(crate) async fn work_one(shared: &Shared, deliver: &dyn Deliver, timeout: Duration) -> bool {
    let actor = "agent";
    let session = format!("card-{}", chrono::Utc::now().format("%Y%m%d-%H%M%S"));
    let card = {
        let Ok(store) = shared.store.lock() else {
            return false;
        };
        let Ok(Some(card)) = store.next_kanban_card(None, "agent") else {
            return false;
        };
        let Ok(board) = store.kanban_board_or_default(Some(&card.board)) else {
            return false;
        };
        let doing = if board.has("doing") {
            "doing"
        } else {
            // A board without `doing`: the column after the ready one.
            let at = board
                .columns
                .iter()
                .position(|c| c == &card.status)
                .unwrap_or(0);
            match board.columns.get(at + 1) {
                Some(next) => next.as_str(),
                None => return false,
            }
        };
        match store.take_kanban_card(card.id, &card.status, doing, actor) {
            Ok(true) => {}
            _ => return false,
        }
        let _ = store.create_session_with_id(
            &session,
            &shared.main().1,
            &shared.cfg.workspace.display().to_string(),
        );
        let _ = store.link_kanban_card(card.id, "session", &session, actor);
        card
    };
    eprintln!("kanban: working on card #{}", card.id);
    let (main_provider, main_model) = shared.main();
    let main_cfg = shared.main_cfg();
    let unattended = Unattended {
        cfg: &main_cfg,
        provider: main_provider,
        model: &main_model,
        store: &shared.store,
        system: &shared.system,
    };
    let text = prompt(shared, &card);
    let run = unattended.run(&session, &text, card.origin.clone());
    let output = match tokio::time::timeout(timeout, run).await {
        Ok(output) => output,
        Err(_) => oscar_cron::RunOutput {
            ok: false,
            text: format!(
                "Stopped after {} (cron_timeout).",
                human_duration(timeout.as_secs() as i64)
            ),
            ..Default::default()
        },
    };
    let mut comment = if output.ok {
        output.text.trim().to_string()
    } else {
        format!("The background run failed: {}", output.text.trim())
    };
    if !output.refused.is_empty() {
        comment.push_str("\n\nNot done — these need approval and nobody was there to give it:\n");
        comment.push_str(&output.refused.join("\n"));
    }
    let status = {
        let Ok(store) = shared.store.lock() else {
            return true;
        };
        let _ = store.add_kanban_comment(card.id, actor, "comment", &comment);
        if !output.ok {
            // An event, so chats watching the card hear that it failed.
            let why: String = output
                .text
                .lines()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("no reason given")
                .chars()
                .take(200)
                .collect();
            let _ =
                store.add_kanban_comment(card.id, actor, "event", &format!("run failed: {why}"));
        }
        let now = store.kanban_card(card.id).ok().flatten();
        let board = store.kanban_board_or_default(Some(&card.board)).ok();
        match (now, board) {
            // Left where the worker put it: someone should look.
            (Some(now), Some(board)) if now.status == "doing" && board.has("review") => store
                .move_kanban_card(card.id, "review", actor)
                .map(|c| c.status)
                .unwrap_or(now.status),
            (Some(now), _) => now.status,
            (None, _) => "removed".into(),
        }
    };
    if let Some(target) = card.origin.as_deref().and_then(Target::parse) {
        let message = Message {
            key: format!("card-{}-{session}", card.id),
            text: format!(
                "🗂 Card #{} \"{}\" is now in {status}.\n\n{comment}",
                card.id, card.title
            ),
            job_id: None,
            attachments: output.attachments,
        };
        if let Err(e) = deliver.deliver(&target, &message).await {
            tracing::info!(
                "kanban: could not tell {target} about card #{}: {e:?}",
                card.id
            );
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_unless_switched_on() {
        let lookup = Lookup::load(std::path::Path::new("/nonexistent-oscar-home"));
        assert!(!worker_on(&lookup));
    }
}

//! Background reports on the surfaces — background processes and background
//! helpers — shown to people as they happen, and handed to the model.
//!
//! The model gets a report with the result of its next tool call while a
//! turn runs (the toolbox does that); when no turn is running, the
//! full-screen chat and the chat gateways start a short turn for it.
//! Process reports do so when `process_notify_wake` is on (by default
//! there), at most once every 30 seconds and 20 times an hour per
//! conversation; a background helper's report always does, in every chat
//! (the line chat too), at most once every 10 seconds and 30 times an hour.
//! Reports that wait ride along with the next message.

use crate::Cfg;
use crate::connectors::Lookup;
use crate::toolsets::Surface;
use oscar_core::background;
use oscar_tools::process;
use std::time::Duration;

/// How often a surface looks again for reports waiting for a wake-up
/// (one that was rate-limited, or a turn that just ended).
pub const RECHECK: Duration = Duration::from_secs(5);

/// Whether process reports start a turn of their own on `surface`.
pub fn wake_on(cfg: &Cfg, surface: Surface) -> bool {
    crate::tool_setup::switch(
        &Lookup::load(&cfg.home),
        "OSCAR_PROCESS_NOTIFY_WAKE",
        surface.interactive() && surface != Surface::Cli,
    )
}

/// The message of a turn that should start now for `owner`'s reports, or
/// `None`. A background helper's report warrants one; a process report
/// when `processes` (`process_notify_wake`) says so. Either way, what else
/// waits rides along. The starts are rate-limited per conversation.
pub fn due(owner: &str, processes: bool) -> Option<String> {
    let board = background::global();
    let registry = process::global();
    let helpers_due = board.has_pending(owner) && board.may_wake(owner);
    // Heartbeats (`heartbeat_seconds`) never start a turn: they ride along.
    let processes_due =
        !helpers_due && processes && registry.has_urgent(owner) && registry.may_wake(owner);
    if !helpers_due && !processes_due {
        return None;
    }
    let reports = taken(owner);
    (!reports.is_empty()).then(|| format!("{reports}\n\n{}", background::WAKE_NOTE))
}

/// Every report waiting for `owner`, as one block (taken: not given again).
fn taken(owner: &str) -> String {
    let helpers = background::global().take_for_model(owner);
    let events = process::global().take_for_model(owner);
    let mut parts = Vec::new();
    if !helpers.is_empty() {
        parts.push(background::render_reports(&helpers));
    }
    if !events.is_empty() {
        parts.push(process::render_for_model(&events));
    }
    parts.join("\n\n")
}

/// Reports waiting for `owner`, as context for the next message.
pub fn pending_context(owner: &str) -> Option<String> {
    if !background::global().has_pending(owner) && !process::global().has_pending(owner) {
        return None;
    }
    let reports = taken(owner);
    (!reports.is_empty()).then_some(reports)
}

/// The line chat: print every report on stderr as it happens.
pub fn print_reports(style: crate::style::Style) -> tokio::task::JoinHandle<()> {
    use tokio::sync::broadcast::error::RecvError;
    let mut processes = process::global().subscribe();
    let mut helpers = background::global().subscribe();
    tokio::spawn(async move {
        loop {
            let notice = tokio::select! {
                event = processes.recv() => match event {
                    Ok(event) => event.notice(),
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                },
                event = helpers.recv() => match event {
                    Ok(event) => event.notice(),
                    Err(RecvError::Lagged(_)) => continue,
                    Err(RecvError::Closed) => return,
                },
            };
            eprintln!("\n{}", style.dim(&crate::visible_inline(&notice)));
        }
    })
}

/// Resolves with the message of a turn for `owner`'s helper reports once
/// one is due (the line chat, while it waits for a line).
pub async fn helper_wake(owner: &str) -> String {
    let mut events = background::global().subscribe();
    let mut tick = tokio::time::interval(RECHECK);
    loop {
        if let Some(text) = due(owner, false) {
            return text;
        }
        tokio::select! {
            _ = events.recv() => {}
            _ = tick.tick() => {}
        }
    }
}

/// A chat gateway: reports go into the room their conversation lives in,
/// and a short turn answers them once the room is idle. Runs for as long
/// as the gateway does.
pub(crate) async fn gateway(
    handler: &crate::chat_gateway::ChatHandler,
    platform: &'static str,
    chunk: usize,
) {
    use oscar_gateway::Handler;
    use tokio::sync::broadcast::error::RecvError;
    let mut rx = process::global().subscribe();
    let mut helper_rx = background::global().subscribe();
    let wake = wake_on(&handler.shared.cfg, Surface::of_platform(platform));
    let mut tick = tokio::time::interval(RECHECK);
    loop {
        let notice: Option<(String, String)> = tokio::select! {
            event = rx.recv() => match event {
                Ok(event) => Some((event.owner.clone(), event.notice())),
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => return,
            },
            event = helper_rx.recv() => match event {
                Ok(event) => Some((event.owner.clone(), event.notice())),
                Err(RecvError::Lagged(_)) => None,
                Err(RecvError::Closed) => return,
            },
            _ = tick.tick() => None,
        };
        if let Some((owner, text)) = notice
            && let Some(room) = handler.room_of(&owner)
        {
            let _ = handler.notifier.notice(&room, &text).await;
        }
        for (session, room) in handler.conversations() {
            if handler.session_busy(&session) {
                continue;
            }
            let Some(text) = due(&session, wake) else {
                continue;
            };
            // On behalf of the person whose conversation it is, so the turn
            // lands in that conversation (a person's own in a group room).
            let inbound = oscar_gateway::Inbound {
                platform: platform.to_string(),
                room: room.clone(),
                sender: handler
                    .sender_of(&session)
                    .unwrap_or_else(|| "oscar".into()),
                text,
                thread: None,
                mentioned: true,
                event_id: None,
                media: None,
                meta: Default::default(),
            };
            match handler
                .respond(&inbound, &oscar_gateway::Progress::default())
                .await
            {
                Ok(reply) if !reply.trim().is_empty() => {
                    for piece in oscar_gateway::chunk(&reply, chunk) {
                        let _ = handler.notifier.send(&room, &piece).await;
                    }
                }
                Ok(_) => {}
                Err(e) => eprintln!("{platform}: background report turn failed: {e}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_finished_background_helper_is_due_at_once_and_given_once() {
        let board = background::global();
        let owner = "process-notify-test-conversation";
        board.open(owner);
        assert!(due(owner, false).is_none(), "nothing waits");
        let helper = board.register(owner, "summarise the logs", true, 1);
        board.finish(
            &helper,
            background::Outcome::Done("report (1 turns):\nall quiet".into()),
        );
        let text = due(owner, false).expect("a helper report wakes the chat");
        assert!(text.starts_with("[Background helper report"), "{text}");
        assert!(text.contains("all quiet"), "{text}");
        assert!(text.contains("not by the user"), "{text}");
        assert!(due(owner, false).is_none(), "given once");
        // One that waits rides along with the next message.
        let helper = board.register(owner, "the second", true, 1);
        board.finish(&helper, background::Outcome::Failed("boom".into()));
        let context = pending_context(owner).expect("waiting");
        assert!(context.contains("failed after"), "{context}");
        assert!(pending_context(owner).is_none());
        board.close_now(owner);
    }
}

//! What runs in a conversation beside its turn: helpers (`task`, above all
//! those in the background) and background processes. `/agents` in the
//! full-screen and line chats and `!agents` in the chat gateways list them
//! and stop or steer one; the full-screen chat's live dock and work monitor
//! are fed from here. Nothing here is stored: the helper board and the
//! process registry live in memory.

use oscar_core::background::{self, HelperState};
use oscar_tools::process;
use std::time::Duration;

/// Finished work stays in `/agents` this long.
const RECENT: Duration = Duration::from_secs(15 * 60);
/// Lines of a helper's activity or a process's output `/agents <id>` shows.
const SHOW_LINES: usize = 20;
/// Lines of log the work monitor gets per item.
const LOG_LINES: usize = 200;

/// `/agents …`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentsCommand {
    List,
    /// One helper's or process's recent activity.
    Show(String),
    Stop(String),
    Steer(String, String),
}

pub fn parse(args: &str) -> Result<AgentsCommand, String> {
    let args = args.trim();
    let mut words = args.split_whitespace();
    let Some(first) = words.next() else {
        return Ok(AgentsCommand::List);
    };
    let usage = "usage: agents [id | stop <id> | steer <id> <text>]";
    match first.to_ascii_lowercase().as_str() {
        "list" | "ls" if words.next().is_none() => Ok(AgentsCommand::List),
        "stop" | "kill" | "cancel" => match (words.next(), words.next()) {
            (Some(id), None) => Ok(AgentsCommand::Stop(id.to_string())),
            _ => Err(usage.into()),
        },
        "steer" => {
            let id = words.next().ok_or(usage)?;
            let text = args
                .split_once(id)
                .map(|(_, rest)| rest.trim())
                .unwrap_or("");
            if text.is_empty() {
                return Err(usage.into());
            }
            Ok(AgentsCommand::Steer(id.to_string(), text.to_string()))
        }
        _ if words.next().is_none() => Ok(AgentsCommand::Show(first.to_string())),
        _ => Err(usage.into()),
    }
}

/// Run `/agents <args>` for `owner`'s conversation; the reply to show.
/// `prefix` is how commands are typed there (`/` or `!`).
pub fn command(owner: &str, args: &str, prefix: &str) -> String {
    match parse(args) {
        Err(usage) => usage.replace("agents", &format!("{prefix}agents")),
        Ok(AgentsCommand::List) => listing(owner, prefix),
        Ok(AgentsCommand::Show(id)) => show(owner, &id),
        Ok(AgentsCommand::Stop(id)) => stop(owner, &id),
        Ok(AgentsCommand::Steer(id, text)) => steer(owner, &id, &text),
    }
}

fn recent_helpers(owner: &str) -> Vec<background::HelperInfo> {
    background::global()
        .list(owner)
        .iter()
        .map(|h| h.info())
        .filter(|i| i.state == HelperState::Running || i.ended_ago.is_some_and(|e| e < RECENT))
        .collect()
}

fn recent_processes(owner: &str) -> Vec<std::sync::Arc<process::Proc>> {
    process::global()
        .list(owner)
        .into_iter()
        .filter(|p| p.is_running() || p.ended_ago().is_some_and(|e| e < RECENT))
        .collect()
}

fn process_line(p: &process::Proc) -> String {
    let mut parts = vec![p.id.clone()];
    parts.push(if p.is_running() {
        format!("running {}", background::duration(p.elapsed()))
    } else {
        format!(
            "{} after {}",
            process_word(p),
            background::duration(p.elapsed())
        )
    });
    parts.push(p.label());
    let last = last_output(p);
    if p.is_running() && !last.is_empty() {
        parts.push(last);
    }
    parts.join(" · ")
}

fn process_word(p: &process::Proc) -> &'static str {
    match p.exit_code() {
        None => "running",
        Some(_) if p.was_stopped() => "stopped",
        Some(_) if p.refused_reason().is_some() => "refused",
        Some(0) => "finished",
        Some(_) => "failed",
    }
}

fn last_output(p: &process::Proc) -> String {
    let text = p.last_lines(3);
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("");
    let line = crate::visible_inline(line.trim());
    if line.chars().count() > 80 {
        line.chars().take(80).collect::<String>() + "…"
    } else {
        line
    }
}

/// Running and recently finished helpers and processes, one line each.
pub fn listing(owner: &str, prefix: &str) -> String {
    let helpers = recent_helpers(owner);
    let processes = recent_processes(owner);
    if helpers.is_empty() && processes.is_empty() {
        return "Nothing runs in this conversation: no helpers, no background processes."
            .to_string();
    }
    let running = helpers
        .iter()
        .filter(|h| h.state == HelperState::Running)
        .count()
        + processes.iter().filter(|p| p.is_running()).count();
    let mut out = format!("{running} running in this conversation:");
    for helper in &helpers {
        let mark = match helper.state {
            HelperState::Running => "◆",
            HelperState::Finished => "✓",
            HelperState::Failed(_) => "✗",
            HelperState::Stopped => "■",
        };
        out.push_str(&format!(
            "\n{mark} {}",
            crate::visible_inline(&helper.line())
        ));
    }
    for p in &processes {
        let mark = if p.is_running() { "⚙" } else { "·" };
        out.push_str(&format!("\n{mark} {}", process_line(p)));
    }
    out.push_str(&format!(
        "\n{prefix}agents <id> shows one's recent activity · {prefix}agents stop <id> · \
         {prefix}agents steer <id> <text> (helpers)"
    ));
    out
}

/// One helper's or process's state and recent activity.
pub fn show(owner: &str, id: &str) -> String {
    match background::global().find(owner, id) {
        Ok(helper) => {
            let mut out = crate::visible_inline(&helper.info().line());
            let activity = helper.activity(SHOW_LINES);
            if !activity.is_empty() {
                out.push_str("\nRecent activity:");
                for line in activity {
                    out.push_str(&format!("\n{}", crate::visible_inline(&line)));
                }
            }
            if !helper.is_running()
                && let Some(report) = helper.report()
            {
                out.push_str(&format!("\n\n{}", crate::visible(&report)));
            }
            out
        }
        Err(helper_err) => match process::global().find(owner, id) {
            Ok(p) => {
                let mut out = process_line(&p);
                let tail = p.last_lines(SHOW_LINES);
                if !tail.trim().is_empty() {
                    out.push_str(&format!(
                        "\nLast output:\n{}",
                        crate::visible(tail.trim_end())
                    ));
                }
                out
            }
            Err(_) => format!("{helper_err} (and no background process `{id}`)"),
        },
    }
}

/// Stop a helper or a background process of `owner`.
pub fn stop(owner: &str, id: &str) -> String {
    match background::global().stop(owner, id) {
        Ok(reply) => reply,
        Err(helper_err) => {
            if background::global().find(owner, id).is_ok() {
                return helper_err;
            }
            match process::global().find(owner, id) {
                Ok(p) if !p.is_running() => format!("{} is not running.", p.id),
                Ok(p) => {
                    let id = p.id.clone();
                    // Killing waits a moment for the process group: not on
                    // the caller's thread.
                    std::thread::spawn(move || p.kill());
                    format!("Stopping background process {id}.")
                }
                Err(_) => format!("{helper_err} (and no background process `{id}`)"),
            }
        }
    }
}

/// Add `text` to a helper's work.
pub fn steer(owner: &str, id: &str, text: &str) -> String {
    match background::global().steer(owner, id, text) {
        Ok(reply) => reply,
        Err(helper_err) => {
            if process::global().find(owner, id).is_ok() {
                "A background process cannot be steered; ask Oscar to send it input \
                 (process_manage submit)."
                    .to_string()
            } else {
                helper_err
            }
        }
    }
}

/// Every helper and background process of `owner`, for the dock and the
/// work monitor.
pub fn items(owner: &str) -> Vec<oscar_tui::WorkItem> {
    use oscar_tui::{WorkItem, WorkKind, WorkState};
    let mut out: Vec<WorkItem> = background::global()
        .list(owner)
        .iter()
        .map(|helper| {
            let info = helper.info();
            WorkItem {
                id: info.id.clone(),
                kind: WorkKind::Helper,
                label: if info.background {
                    info.task.clone()
                } else {
                    format!("{} (foreground)", info.task)
                },
                state: match info.state {
                    HelperState::Running => WorkState::Running,
                    HelperState::Finished => WorkState::Done,
                    HelperState::Failed(_) => WorkState::Failed,
                    HelperState::Stopped => WorkState::Stopped,
                },
                secs: info.elapsed.as_secs(),
                ended_secs: info.ended_ago.map(|e| e.as_secs()),
                model: info.model.clone(),
                activity: info.last.clone(),
                log: helper.activity(LOG_LINES),
            }
        })
        .collect();
    for p in process::global().list(owner) {
        let state = match process_word(&p) {
            "running" => WorkState::Running,
            "stopped" => WorkState::Stopped,
            "finished" => WorkState::Done,
            _ => WorkState::Failed,
        };
        out.push(WorkItem {
            id: p.id.clone(),
            kind: WorkKind::Process,
            label: p.label(),
            state,
            secs: p.elapsed().as_secs(),
            ended_secs: p.ended_ago().map(|e| e.as_secs()),
            model: None,
            activity: last_output(&p),
            log: p
                .last_lines(LOG_LINES)
                .lines()
                .map(crate::visible_inline)
                .collect(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_commands_parse() {
        assert_eq!(parse(""), Ok(AgentsCommand::List));
        assert_eq!(parse("list"), Ok(AgentsCommand::List));
        assert_eq!(parse("h2"), Ok(AgentsCommand::Show("h2".into())));
        assert_eq!(parse("stop h2"), Ok(AgentsCommand::Stop("h2".into())));
        assert_eq!(
            parse("steer h2 use the staging db"),
            Ok(AgentsCommand::Steer(
                "h2".into(),
                "use the staging db".into()
            ))
        );
        assert!(parse("steer h2").is_err());
        assert!(parse("stop").is_err());
        assert!(parse("h2 h3").is_err());
        assert!(command("nobody", "stop", "!").starts_with("usage: !agents"));
    }

    #[tokio::test]
    async fn helpers_of_a_conversation_are_listed_shown_steered_and_stopped() {
        let board = background::global();
        let owner = "work-test-conversation";
        board.open(owner);
        assert!(listing(owner, "/").starts_with("Nothing runs"));
        let helper = board.register(owner, "fix the parser", true, 1);
        helper.set_model(Some("cheap-model".into()));
        helper.note("→ bash cargo test");
        let list = listing(owner, "/");
        assert!(list.starts_with("1 running"), "{list}");
        assert!(
            list.contains(&format!("◆ {} · running", helper.id)),
            "{list}"
        );
        assert!(list.contains("cheap-model · fix the parser"), "{list}");
        assert!(list.contains("/agents stop <id>"), "{list}");
        let shown = show(owner, &helper.id);
        assert!(shown.contains("Recent activity"), "{shown}");
        assert!(shown.contains("→ bash cargo test"), "{shown}");
        assert!(steer(owner, &helper.id, "be brief").contains("takes this"));
        assert_eq!(helper.take_steers(), vec!["be brief".to_string()]);
        let items = items(owner);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].state, oscar_tui::WorkState::Running);
        assert!(items[0].log.iter().any(|l| l.contains("cargo test")));
        assert!(stop(owner, &helper.id).contains("Stopping helper"));
        assert!(helper.stop_requested());
        // Its run ends as the stop asked.
        board.finish(&helper, background::Outcome::Failed("stopped".into()));
        assert_eq!(helper.state(), HelperState::Stopped);
        assert!(listing(owner, "/").contains("■"), "recently finished");
        assert!(stop(owner, &helper.id).contains("not running"));
        // Another conversation sees none of it.
        assert!(show("someone-else", &helper.id).contains("no helper"));
        assert!(stop("someone-else", &helper.id).contains("no helper"));
        board.close(owner).await;
        assert!(!board.is_open(owner));
    }
}

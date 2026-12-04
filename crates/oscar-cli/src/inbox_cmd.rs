//! The inbox: results of scheduled jobs that deliver to `inbox` (the
//! default for jobs made in a terminal or the dashboard), kept unread until
//! read. `oscar inbox` lists, shows, marks and removes them; replying opens
//! the run's own conversation in the chat, so "why did that fail?" carries
//! on with everything the run did. The full-screen chat counts the unread
//! ones in its status line and lists them with `/inbox`, the line chat
//! too, and the dashboard has an Inbox page.
//!
//! An item is a job run (`job_runs.inbox`); reading it sets `read_at`.
//! Chat gateways have no inbox: it is the owner's, and a gateway may be a
//! group (jobs deliver to chats for that).

use crate::Cfg;
use crate::connectors::Lookup;
use anyhow::{Result, anyhow};
use chrono::{TimeZone, Utc};
use clap::{Args, Subcommand};
use oscar_cron::Tz;
use oscar_state::{InboxItem, Store};
use serde_json::{Value, json};

/// How many items a listing shows by default.
pub const LISTED: usize = 30;

/// How to list the inbox (`oscar inbox`, `oscar inbox list`).
#[derive(Args, Debug, Clone)]
pub struct ListArgs {
    /// Only the unread results.
    #[arg(long)]
    pub unread: bool,
    /// How many to show.
    #[arg(long, default_value_t = LISTED)]
    pub limit: usize,
    /// One JSON object, for scripts.
    #[arg(long)]
    pub json: bool,
}

#[derive(Subcommand, Debug)]
pub enum InboxCmd {
    /// List the inbox, newest first (the default).
    List(ListArgs),
    /// Show one result in full, and mark it read.
    Show {
        /// The result's number (`#412`, as listed).
        id: String,
        /// Leave it unread.
        #[arg(long)]
        keep_unread: bool,
    },
    /// Mark results read: their numbers, or --all.
    Read {
        ids: Vec<String>,
        #[arg(long, conflicts_with = "ids")]
        all: bool,
    },
    /// Mark results unread again.
    Unread {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Take results out of the inbox (the job's history keeps them:
    /// `oscar cron runs`).
    Remove {
        #[arg(required = true)]
        ids: Vec<String>,
    },
    /// Continue a result's conversation in the chat: the run's own session,
    /// with everything it did. TEXT, when given, is the first message.
    Reply {
        id: String,
        #[arg(allow_hyphen_values = true)]
        text: Option<String>,
    },
}

/// `412`, `#412`.
pub fn parse_id(raw: &str) -> Result<i64, String> {
    raw.trim()
        .trim_start_matches('#')
        .parse::<i64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| format!("`{raw}` is no result number (`oscar inbox` lists them: #412)"))
}

fn not_found(id: i64) -> String {
    format!("the inbox has no result #{id} (`oscar inbox` lists them)")
}

/// The time zone results are shown in (`timezone` in config.toml, else
/// the system's).
pub fn zone(cfg: &Cfg) -> Tz {
    crate::cron_cmd::settings(&Lookup::load(&cfg.home)).0
}

fn now() -> i64 {
    Utc::now().timestamp()
}

/// When a run finished, in `tz`: `08:00` today, `Mon 08:00` this week,
/// else the date.
pub fn when(secs: i64, tz: Tz) -> String {
    let Some(at) = Utc.timestamp_opt(secs, 0).single() else {
        return String::new();
    };
    let local = at.with_timezone(&tz);
    let today = Utc::now().with_timezone(&tz).date_naive();
    let days = (today - local.date_naive()).num_days();
    match days {
        0 => local.format("%H:%M").to_string(),
        1 => local.format("yesterday %H:%M").to_string(),
        2..=6 => local.format("%a %H:%M").to_string(),
        _ => local.format("%Y-%m-%d %H:%M").to_string(),
    }
}

/// The first line of a result worth showing, at most `max` characters.
pub fn preview(output: &str, max: usize) -> String {
    let line = output
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.chars().all(|c| matches!(c, '#' | '-' | '=' | '*')))
        .unwrap_or("(no text)");
    let line = line.trim_start_matches(['#', ' ']);
    // `clip_inline` adds `…` past its limit: room for it within `max`.
    crate::clip_inline(line, max.saturating_sub(1).max(1))
}

/// `ok`, `failed`, `timed out`… in a few words.
pub fn status_word(status: &str) -> &str {
    match status {
        "ok" => "ok",
        "error" => "failed",
        "timeout" => "timed out",
        "interrupted" => "interrupted",
        "blocked_config" => "could not run",
        "missed" => "missed",
        other => other,
    }
}

/// The item's title: its job's name, or the job id once the job is gone.
pub fn title(item: &InboxItem) -> String {
    item.job_name
        .clone()
        .unwrap_or_else(|| format!("job {} (removed)", item.run.job_id))
}

fn finished(item: &InboxItem) -> i64 {
    item.run.finished_at.unwrap_or(item.run.started_at)
}

/// One line per item: `● #412  Morning summary  08:00  ok  The disk …`
/// (`●` unread).
pub fn line(item: &InboxItem, tz: Tz, width: usize) -> String {
    let mark = if item.unread() { "●" } else { " " };
    let head = format!(
        "{mark} #{:<5} {}  {}  {}",
        item.run.id,
        crate::clip_inline(&crate::visible_inline(&title(item)), 32),
        when(finished(item), tz),
        status_word(&item.run.status)
    );
    let room = width.saturating_sub(head.chars().count() + 2).max(20);
    format!("{head}  {}", preview(&item.run.output, room))
}

/// The listing, with a header and what to do next.
pub fn list_text(store: &Store, tz: Tz, limit: usize, unread_only: bool) -> Result<String, String> {
    let items = store.inbox(limit, unread_only).map_err(|e| e.to_string())?;
    let unread = store.inbox_unread().map_err(|e| e.to_string())?;
    if items.is_empty() {
        return Ok(if unread_only {
            "No unread results in the inbox.".to_string()
        } else {
            "The inbox is empty. Jobs made in a terminal or the dashboard deliver here \
             (`deliver: inbox` for others)."
                .to_string()
        });
    }
    let mut out = format!("Inbox: {unread} unread\n\n");
    for item in &items {
        out.push_str(&line(item, tz, 110));
        out.push('\n');
    }
    out.push_str(
        "\n`oscar inbox show <n>` reads one; `oscar inbox reply <n>` continues it in the chat.",
    );
    Ok(out)
}

/// One item in full: what ran, when, how it went, its whole answer, and
/// how to carry on.
pub fn show_text(item: &InboxItem, tz: Tz) -> String {
    let run = &item.run;
    let took = run
        .finished_at
        .map(|f| {
            format!(
                ", took {}",
                oscar_cron::schedule::human_duration((f - run.started_at).max(0))
            )
        })
        .unwrap_or_default();
    let mut out = format!(
        "{} (job {}) · #{} · {} · {}{took}\n\n",
        crate::visible_inline(&title(item)),
        run.job_id,
        run.id,
        status_word(&run.status),
        when(finished(item), tz)
    );
    out.push_str(&crate::visible(run.output.trim()));
    out.push('\n');
    if let Some(session) = &run.session_id {
        out.push_str(&format!(
            "\nConversation {session}: `oscar inbox reply {}` continues it in the chat.",
            run.id
        ));
    }
    out
}

/// An item as JSON (the dashboard and `--json`).
pub fn item_json(item: &InboxItem, tz: Tz) -> Value {
    let run = &item.run;
    json!({
        "id": run.id,
        "job_id": run.job_id,
        "job_name": item.job_name,
        "title": title(item),
        "status": run.status,
        "status_text": status_word(&run.status),
        "finished_at": finished(item),
        "when": when(finished(item), tz),
        "unread": item.unread(),
        "preview": preview(&run.output, 160),
        "output": run.output,
        "refused": run.refused,
        "session": run.session_id,
    })
}

/// Mark `ids` read or unread; the line to show.
fn mark(store: &Store, ids: &[String], read: bool) -> Result<String, String> {
    let mut done = Vec::new();
    for raw in ids {
        let id = parse_id(raw)?;
        if !store
            .mark_inbox_read(id, read, now())
            .map_err(|e| e.to_string())?
        {
            return Err(not_found(id));
        }
        done.push(format!("#{id}"));
    }
    Ok(format!(
        "{} {}",
        if read { "read:" } else { "unread again:" },
        done.join(", ")
    ))
}

/// What `/inbox …` does in the terminal chats: list (no argument),
/// `read all`, `read <n>`, `unread <n>`, `remove <n>`; a number on its
/// own is answered by the chat (it opens that conversation).
pub fn chat_command(store: &Store, tz: Tz, args: &str) -> Result<String, String> {
    let words: Vec<&str> = args.split_whitespace().collect();
    match words.as_slice() {
        [] | ["list"] => list_text(store, tz, LISTED, false).map(|t| chat_hints(&t)),
        ["unread"] => list_text(store, tz, LISTED, true).map(|t| chat_hints(&t)),
        ["read", "all"] | ["read", "--all"] => {
            let n = store
                .mark_inbox_all_read(now())
                .map_err(|e| e.to_string())?;
            Ok(format!("{n} marked read."))
        }
        ["read", ids @ ..] if !ids.is_empty() => mark(store, &owned(ids), true),
        ["unread", ids @ ..] => mark(store, &owned(ids), false),
        ["remove", ids @ ..] if !ids.is_empty() => remove(store, &owned(ids)),
        _ => Err(
            "/inbox lists; /inbox <n> opens one; /inbox read all | read <n> | unread <n> | \
             remove <n>"
                .to_string(),
        ),
    }
}

fn owned(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|s| s.to_string()).collect()
}

/// The listing's hints, as the chats spell them.
fn chat_hints(text: &str) -> String {
    text.replace(
        "`oscar inbox show <n>` reads one; `oscar inbox reply <n>` continues it in the chat.",
        "/inbox <n> opens one here, its conversation and all; /inbox read all marks them read.",
    )
}

fn remove(store: &Store, ids: &[String]) -> Result<String, String> {
    let mut done = Vec::new();
    for raw in ids {
        let id = parse_id(raw)?;
        if !store.remove_from_inbox(id).map_err(|e| e.to_string())? {
            return Err(not_found(id));
        }
        done.push(format!("#{id}"));
    }
    Ok(format!(
        "removed from the inbox: {} (`oscar cron runs` still has them)",
        done.join(", ")
    ))
}

/// The item `raw` names, marked read: for opening its conversation.
pub fn open(store: &Store, raw: &str) -> Result<InboxItem, String> {
    let id = parse_id(raw)?;
    let item = store
        .inbox_item(id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| not_found(id))?;
    let _ = store.mark_inbox_read(id, true, now());
    Ok(item)
}

/// The stored conversation of the result `raw` names, when it kept one:
/// what `/inbox <n>` opens in the line chat. Marks nothing read.
pub fn conversation(store: &Store, raw: &str) -> Option<String> {
    let id = parse_id(raw).ok()?;
    let session = store.inbox_item(id).ok()??.run.session_id?;
    store
        .session_exists(&session)
        .unwrap_or(false)
        .then_some(session)
}

/// The session `oscar inbox reply` continues, the item marked read.
pub fn reply_session(cfg: &Cfg, raw: &str) -> Result<String> {
    let store = Store::open(&cfg.db)?;
    let item = open(&store, raw).map_err(|e| anyhow!(e))?;
    item.run.session_id.clone().ok_or_else(|| {
        anyhow!(
            "result #{} kept no conversation to continue (`oscar inbox show {}` shows it)",
            item.run.id,
            item.run.id
        )
    })
}

pub fn run(cfg: &Cfg, cmd: Option<InboxCmd>, list: ListArgs) -> Result<()> {
    let store = Store::open(&cfg.db)?;
    let tz = zone(cfg);
    let fail = |e: String| anyhow!(crate::visible(&e));
    match cmd.unwrap_or(InboxCmd::List(list)) {
        InboxCmd::List(ListArgs {
            unread,
            limit,
            json: true,
        }) => {
            let items = store.inbox(limit, unread)?;
            let value = json!({
                "unread": store.inbox_unread()?,
                "items": items.iter().map(|i| item_json(i, tz)).collect::<Vec<_>>(),
            });
            println!("{}", serde_json::to_string_pretty(&value)?);
        }
        InboxCmd::List(ListArgs { unread, limit, .. }) => {
            println!("{}", list_text(&store, tz, limit, unread).map_err(fail)?);
        }
        InboxCmd::Show { id, keep_unread } => {
            let id = parse_id(&id).map_err(fail)?;
            let item = store.inbox_item(id)?.ok_or_else(|| fail(not_found(id)))?;
            println!("{}", show_text(&item, tz));
            if !keep_unread {
                store.mark_inbox_read(id, true, now())?;
            }
        }
        InboxCmd::Read { all: true, .. } => {
            let n = store.mark_inbox_all_read(now())?;
            println!("{n} marked read.");
        }
        InboxCmd::Read { ids, .. } if ids.is_empty() => {
            return Err(anyhow!("name the results to mark read, or --all"));
        }
        InboxCmd::Read { ids, .. } => println!("{}", mark(&store, &ids, true).map_err(fail)?),
        InboxCmd::Unread { ids } => println!("{}", mark(&store, &ids, false).map_err(fail)?),
        InboxCmd::Remove { ids } => println!("{}", remove(&store, &ids).map_err(fail)?),
        InboxCmd::Reply { .. } => unreachable!("main opens the chat for a reply"),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_with_or_without_the_hash() {
        assert_eq!(parse_id("412"), Ok(412));
        assert_eq!(parse_id(" #7 "), Ok(7));
        assert!(parse_id("x").is_err() && parse_id("0").is_err() && parse_id("-3").is_err());
    }

    #[test]
    fn the_preview_is_the_first_line_with_words_in_it() {
        assert_eq!(preview("\n# Morning\n\nAll good", 80), "Morning");
        assert_eq!(preview("---\n\nDisk at 81%", 80), "Disk at 81%");
        assert_eq!(preview("", 80), "(no text)");
        assert!(preview(&"x".repeat(300), 40).chars().count() <= 40);
        assert_eq!(status_word("error"), "failed");
    }
}

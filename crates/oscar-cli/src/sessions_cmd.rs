//! `oscar sessions`: list, find, show, rename, export, archive, pin, delete
//! and prune sessions, store statistics and maintenance; the housekeeping
//! the gateway applies once a day (`session_archive_after_days`,
//! `session_retention_days`); and the pieces the chats share for `/title`,
//! `/sessions`, `/resume`, `/branch`, `/rewind` and `/save`.
//!
//! Housekeeping never deletes a session something refers to — pinned, a
//! scheduled job created in it or run in it, a kanban card linking to it, a
//! chat gateway's chat being on it — it says it kept them instead. Deleting one by hand names what refers to
//! it and asks first.

use crate::export::{Export, Format};
use crate::gateway_cmd::Service;
use crate::setup::{confirm, terminal};
use crate::{Cfg, visible_inline};
use anyhow::{Result, anyhow, bail};
use clap::Subcommand;
use oscar_state::{Resolved, SessionInfo, SessionQuery, Store};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Subcommand, Debug)]
pub enum SessionsCmd {
    /// Check the session and gateway databases and rebuild a damaged one
    /// from what is readable (a backup first; the damaged file is kept).
    Repair(crate::db_repair::RepairArgs),
    /// Recent sessions, newest first (active ones unless --archived/--all).
    List {
        /// Only archived sessions.
        #[arg(long)]
        archived: bool,
        /// Active and archived sessions, and sessions without messages.
        #[arg(long)]
        all: bool,
        /// Words in the title, the id or the messages.
        #[arg(long, short = 's', value_name = "WORDS")]
        search: Option<String>,
        /// Only sessions from here: terminal, telegram, matrix, discord,
        /// cron, kanban, api, editor, dashboard or other.
        #[arg(long, value_name = "ORIGIN")]
        origin: Option<String>,
        /// Only sessions started in this folder (`.`: the current one).
        #[arg(long, value_name = "DIR")]
        workspace: Option<PathBuf>,
        /// Only sessions active since then: `7d`, `24h`, `30m`, or a date
        /// (`2026-11-01`).
        #[arg(long, value_name = "WHEN")]
        since: Option<String>,
        /// How many to show (0: all).
        #[arg(long, default_value_t = 30)]
        limit: usize,
        /// One JSON array on stdout.
        #[arg(long)]
        json: bool,
    },
    /// One session: what it is, what refers to it, its last messages.
    Show {
        /// An id, a unique id prefix, or a title.
        session: String,
    },
    /// Set a session's title (an empty title clears it).
    Rename {
        session: String,
        /// The new title (several words are joined).
        #[arg(num_args = 0..)]
        title: Vec<String>,
    },
    /// Write a session as Markdown, JSON or HTML (stdout without --out).
    /// Secrets are redacted; tool outputs are included as stored. `--all
    /// --out DIR` writes every session with messages, one file each.
    Export {
        #[arg(required_unless_present = "all")]
        session: Option<String>,
        #[arg(long, short = 'f', value_enum, default_value = "md")]
        format: Format,
        /// Write to this file instead of stdout (with --all: this folder).
        #[arg(long, short = 'o', value_name = "FILE")]
        out: Option<PathBuf>,
        /// Every session (needs --out DIR).
        #[arg(long, conflicts_with = "session", requires = "out")]
        all: bool,
    },
    /// Delete a session with its messages and usage (asks first).
    Delete {
        session: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Archive a session (it leaves the lists, stays searchable, and comes
    /// back when used), or every session idle for --older-than days.
    Archive {
        session: Option<String>,
        #[arg(long, value_name = "DAYS")]
        older_than: Option<u64>,
        /// Show what would be archived; change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Bring an archived session back to the lists.
    Unarchive {
        session: String,
    },
    /// Keep a session: housekeeping never archives or deletes it.
    Pin {
        session: String,
    },
    Unpin {
        session: String,
    },
    /// Delete sessions idle for more than DAYS days. Pinned sessions, those
    /// a scheduled job or a kanban card refers to, and each chat's current
    /// conversation are kept.
    Prune {
        #[arg(long, value_name = "DAYS", required_unless_present = "keep")]
        older_than: Option<u64>,
        /// Keep the N most recent sessions (of --origin, when given) and
        /// delete the older ones (with --older-than: only those idle that
        /// long).
        #[arg(long, value_name = "N")]
        keep: Option<usize>,
        /// Only sessions from here (terminal, telegram, cron…).
        #[arg(long, value_name = "ORIGIN")]
        origin: Option<String>,
        /// Show what would be deleted; change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
    /// Apply session_archive_after_days and session_retention_days now
    /// (the gateway does it once a day).
    Tidy {
        #[arg(long)]
        dry_run: bool,
    },
    /// Counts, tokens and the size of the store.
    Stats,
    /// Compact the search index and the database file.
    Optimize,
    /// A conversation from Claude Code or Codex CLI as an Oscar session
    /// (redacted, tool calls kept as text; credential files are never
    /// read). Without --session it lists them.
    Import(crate::session_import::ImportArgs),
}

/// `oscar sessions [cmd]` (no subcommand: `list`).
pub fn run(cfg: &Cfg, cmd: Option<SessionsCmd>) -> Result<()> {
    // Before the store opens: it may be the damaged one.
    if let Some(SessionsCmd::Repair(args)) = cmd {
        return crate::db_repair::run(&cfg.home, args);
    }
    let store = Store::open(&cfg.db)?;
    let cmd = cmd.unwrap_or(SessionsCmd::List {
        archived: false,
        all: false,
        search: None,
        origin: None,
        workspace: None,
        since: None,
        limit: 30,
        json: false,
    });
    match cmd {
        SessionsCmd::List {
            archived,
            all,
            search,
            origin,
            workspace,
            since,
            limit,
            json,
        } => {
            let origin = origin.map(|o| check_origin(&o)).transpose()?;
            let workspace = workspace.map(|w| workspace_key(cfg, &w));
            let since = since.as_deref().map(parse_since).transpose()?;
            let mut found = store.find_sessions(&SessionQuery {
                archived: if all { None } else { Some(archived) },
                search: search.as_deref(),
                origin: origin.as_deref(),
                workspace: workspace.as_deref(),
                include_empty: all,
                // `--since` and `--origin` filter first, then the limit
                // applies.
                limit: if since.is_some() || origin.is_some() {
                    0
                } else {
                    limit
                },
                ..Default::default()
            })?;
            if let Some(since) = &since {
                found.retain(|s| s.updated_at.as_str() >= since.as_str());
            }
            if limit > 0 {
                found.truncate(limit);
            }
            if json {
                let list: Vec<serde_json::Value> = found.iter().map(info_json).collect();
                println!("{}", serde_json::to_string_pretty(&list)?);
            } else if found.is_empty() {
                println!(
                    "{}",
                    if archived {
                        "no archived sessions"
                    } else {
                        "no sessions"
                    }
                );
            } else {
                for line in table(&found, None) {
                    println!("{line}");
                }
            }
        }
        SessionsCmd::Show { session } => {
            let info = resolve_one(&store, &session)?;
            println!("{}", show(&store, &info)?);
        }
        SessionsCmd::Rename { session, title } => {
            let info = resolve_one(&store, &session)?;
            let title = title.join(" ");
            let title = clean_title(&title);
            store.set_session_title(&info.id, title.as_deref())?;
            match title {
                Some(t) => println!("{}: {}", info.id, visible_inline(&t)),
                None => println!("{}: title cleared", info.id),
            }
        }
        SessionsCmd::Export {
            session,
            format,
            out,
            all,
        } => {
            if all {
                let dir = out.ok_or_else(|| anyhow!("--all needs --out DIR"))?;
                println!("{}", export_all(&store, &dir, format)?);
                return Ok(());
            }
            let session = session.ok_or_else(|| anyhow!("export needs a session (or --all)"))?;
            let info = resolve_one(&store, &session)?;
            let export = Export::load(&store, &info.id)?;
            let text = export.render(format);
            match out {
                Some(path) => {
                    write_private(&path, &text)?;
                    eprintln!("wrote {}", path.display());
                }
                None => print!("{text}"),
            }
        }
        SessionsCmd::Delete { session, yes } => {
            let info = resolve_one(&store, &session)?;
            let refs = references(&store, &info.id, &room_conversations(&store)?)?;
            if info.pinned {
                bail!(
                    "{} is pinned; `oscar sessions unpin {}` first",
                    info.id,
                    info.id
                );
            }
            let summary = format!(
                "{} \"{}\" ({} messages)",
                info.id,
                visible_inline(&info.label(50)),
                info.messages
            );
            for r in &refs {
                eprintln!("note: {} — {r}", info.id);
            }
            if !yes {
                if !terminal() {
                    bail!("deleting {summary} needs --yes when there is no terminal to ask");
                }
                if !confirm(&format!("Delete {summary}?"), false)? {
                    println!("kept");
                    return Ok(());
                }
            }
            store.delete_session(&info.id)?;
            println!("deleted {summary}");
        }
        SessionsCmd::Archive {
            session,
            older_than,
            dry_run,
        } => match (session, older_than) {
            (Some(session), None) => {
                let info = resolve_one(&store, &session)?;
                if !dry_run {
                    store.set_session_archived(&info.id, true)?;
                }
                println!(
                    "{}archived {} \"{}\"",
                    if dry_run { "would have " } else { "" },
                    info.id,
                    visible_inline(&info.label(50))
                );
            }
            (None, Some(days)) => {
                let report = archive_idle(&store, days, dry_run)?;
                println!("{}", report.join("\n"));
            }
            _ => bail!("archive takes a session, or --older-than DAYS"),
        },
        SessionsCmd::Unarchive { session } => {
            let info = resolve_one(&store, &session)?;
            store.set_session_archived(&info.id, false)?;
            println!("{} is back in the lists", info.id);
        }
        SessionsCmd::Pin { session } => {
            let info = resolve_one(&store, &session)?;
            store.set_session_pinned(&info.id, true)?;
            println!("{} pinned: housekeeping keeps it", info.id);
        }
        SessionsCmd::Unpin { session } => {
            let info = resolve_one(&store, &session)?;
            store.set_session_pinned(&info.id, false)?;
            println!("{} unpinned", info.id);
        }
        SessionsCmd::Prune {
            older_than,
            keep,
            origin,
            dry_run,
            yes,
        } => {
            let origin = origin.map(|o| check_origin(&o)).transpose()?;
            let plan = match (keep, older_than, origin.as_deref()) {
                (None, Some(days), None) => plan_prune(&store, days)?,
                _ => plan_prune_keep(&store, keep, older_than, origin.as_deref())?,
            };
            if plan.delete.is_empty() {
                println!("{}", plan.summary(true).join("\n"));
                return Ok(());
            }
            if !dry_run && !yes {
                if !terminal() {
                    bail!(
                        "deleting {} session(s) needs --yes when there is no terminal to ask \
                         (--dry-run lists them)",
                        plan.delete.len()
                    );
                }
                for s in &plan.delete {
                    eprintln!("  {}  {}", s.id, visible_inline(&s.label(50)));
                }
                if !confirm(
                    &format!("Delete these {} session(s)?", plan.delete.len()),
                    false,
                )? {
                    println!("nothing deleted");
                    return Ok(());
                }
            }
            if !dry_run {
                for s in &plan.delete {
                    store.delete_session(&s.id)?;
                }
            }
            println!("{}", plan.summary(dry_run).join("\n"));
        }
        SessionsCmd::Tidy { dry_run } => {
            let policy = Policy::load(cfg);
            if policy.is_off() {
                println!(
                    "nothing to do: session_archive_after_days and session_retention_days are not set"
                );
                return Ok(());
            }
            println!("{}", tidy(&store, &policy, dry_run)?.join("\n"));
        }
        SessionsCmd::Stats => println!("{}", stats(&store, &cfg.db)?),
        SessionsCmd::Import(args) => {
            drop(store);
            crate::session_import::command(cfg, args)?;
        }
        SessionsCmd::Optimize => {
            let before = db_size(&cfg.db);
            store.optimize()?;
            let after = db_size(&cfg.db);
            println!(
                "optimized: {} → {}",
                human_bytes(before),
                human_bytes(after)
            );
        }
        // Handled before the store opened.
        SessionsCmd::Repair(args) => crate::db_repair::run(&cfg.home, args)?,
    }
    Ok(())
}

/// The origins sessions have (see `oscar_state::origin`).
const ORIGINS: [&str; 11] = [
    "terminal",
    "telegram",
    "matrix",
    "discord",
    "slack",
    "cron",
    "kanban",
    "api",
    "editor",
    "dashboard",
    "other",
];

/// `--origin`: one of [`ORIGINS`] (any case).
fn check_origin(text: &str) -> Result<String> {
    let lower = text.trim().to_ascii_lowercase();
    ORIGINS
        .iter()
        .find(|o| **o == lower)
        .map(|o| o.to_string())
        .ok_or_else(|| {
            anyhow!(
                "--origin `{}`: one of {}",
                visible_inline(text),
                ORIGINS.join(", ")
            )
        })
}

/// `--workspace DIR` as sessions record it (`.`: the current workspace).
fn workspace_key(cfg: &Cfg, dir: &Path) -> String {
    let dir = if dir == Path::new(".") {
        cfg.workspace.clone()
    } else {
        dir.to_path_buf()
    };
    dir.canonicalize().unwrap_or(dir).display().to_string()
}

/// `--since`: `7d`, `24h`, `30m`, `2w`, or a date (`2026-11-01`) or an
/// RFC 3339 time, as an RFC 3339 time in UTC.
pub(crate) fn parse_since(text: &str) -> Result<String> {
    let t = text.trim();
    let bad = || {
        anyhow!(
            "--since `{}`: like 7d, 24h, 30m, 2w, or a date (2026-11-01)",
            visible_inline(text)
        )
    };
    if let Ok(at) = chrono::DateTime::parse_from_rfc3339(t) {
        return Ok(at.with_timezone(&chrono::Utc).to_rfc3339());
    }
    if let Ok(day) = chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d") {
        let at = day.and_hms_opt(0, 0, 0).ok_or_else(bad)?.and_utc();
        return Ok(at.to_rfc3339());
    }
    let split = t.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
    let (n, unit) = t.split_at(split);
    let n: i64 = n.parse().map_err(|_| bad())?;
    let span = match unit.to_ascii_lowercase().as_str() {
        "m" | "min" => chrono::Duration::minutes(n),
        "h" => chrono::Duration::hours(n),
        "d" => chrono::Duration::days(n),
        "w" => chrono::Duration::weeks(n),
        _ => return Err(bad()),
    };
    Ok((chrono::Utc::now() - span).to_rfc3339())
}

/// `export --all --out DIR`: every session with messages, one file each
/// (`<id>.<ext>`, mode 600), redacted like a single export.
fn export_all(store: &Store, dir: &Path, format: Format) -> Result<String> {
    std::fs::create_dir_all(dir).map_err(|e| anyhow!("could not make {}: {e}", dir.display()))?;
    let found = store.find_sessions(&SessionQuery {
        archived: None,
        limit: 0,
        ..Default::default()
    })?;
    let ext = match format {
        Format::Md => "md",
        Format::Json => "json",
        Format::Html => "html",
    };
    let mut written = 0usize;
    for info in &found {
        // An id is letters, digits and `.-_:`; `:` is left out of names.
        let name: String = info
            .id
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let export = Export::load(store, &info.id)?;
        write_private(&dir.join(format!("{name}.{ext}")), &export.render(format))?;
        written += 1;
    }
    Ok(format!(
        "wrote {written} session(s) to {} (secrets redacted)",
        dir.display()
    ))
}

/// `prune --keep N [--older-than DAYS] [--origin O]`: of the sessions (of
/// that origin), all but the N most recent (and of those, only the ones
/// idle that long), without what something refers to.
pub fn plan_prune_keep(
    store: &Store,
    keep: Option<usize>,
    older_than: Option<u64>,
    origin: Option<&str>,
) -> Result<PrunePlan> {
    let found = store.find_sessions(&SessionQuery {
        archived: None,
        origin,
        include_empty: true,
        limit: 0,
        ..Default::default()
    })?;
    let cut = older_than.map(cutoff);
    let rooms = room_conversations(store)?;
    let mut plan = PrunePlan {
        days: older_than.unwrap_or(0),
        rule: Some(
            [
                keep.map(|n| format!("beyond the {n} most recent")),
                origin.map(|o| format!("from {o}")),
                older_than.map(|d| format!("idle for more than {d} day(s)")),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join(", "),
        ),
        delete: Vec::new(),
        kept: Vec::new(),
    };
    for info in found.into_iter().skip(keep.unwrap_or(0)) {
        if let Some(cut) = &cut
            && info.updated_at.as_str() >= cut.as_str()
        {
            continue;
        }
        let mut refs = store.session_references(&info.id)?;
        if let Some(place) = rooms.get(&info.id) {
            refs.push(format!("the current conversation of {place}"));
        }
        if refs.is_empty() {
            plan.delete.push(info);
        } else {
            plan.kept.push((info, refs));
        }
    }
    Ok(plan)
}

/// Delete session `id` from the TUI's session picker: the session in use is
/// refused, as are pinned ones and ones something refers to (a chat's current
/// conversation, a scheduled job, a kanban card). Returns a one-line summary.
pub fn delete_from_picker(store: &Store, id: &str, current: &str) -> Result<String> {
    if id == current {
        bail!("Cannot delete the current session.");
    }
    let info = store
        .session_info(id)?
        .ok_or_else(|| anyhow!("no session {}", visible_inline(id)))?;
    if info.pinned {
        bail!(
            "{} is pinned; `oscar sessions unpin {}` first",
            visible_inline(&info.id),
            visible_inline(&info.id)
        );
    }
    let refs = references(store, &info.id, &room_conversations(store)?)?;
    if !refs.is_empty() {
        bail!(
            "{} is {}; oscar sessions delete {} deletes it anyway",
            visible_inline(&info.id),
            refs.join("; "),
            visible_inline(&info.id)
        );
    }
    store.delete_session(&info.id)?;
    Ok(format!(
        "{} \"{}\" ({} messages)",
        info.id,
        visible_inline(&info.label(50)),
        info.messages
    ))
}

/// The one session `name` names, or an error listing the candidates.
pub fn resolve_one(store: &Store, name: &str) -> Result<SessionInfo> {
    match store.resolve_session(name, &SessionQuery::default())? {
        Resolved::One(info) => Ok(*info),
        Resolved::Many(found) => {
            let list: Vec<String> = found
                .iter()
                .take(10)
                .map(|s| format!("  {}  {}", s.id, visible_inline(&s.label(50))))
                .collect();
            Err(anyhow!(
                "\"{}\" matches {} sessions; use an id:\n{}",
                visible_inline(name),
                found.len(),
                list.join("\n")
            ))
        }
        Resolved::None => Err(anyhow!(
            "no session matches \"{}\" (`oscar sessions list` shows them)",
            visible_inline(name)
        )),
    }
}

/// A title as typed: one line, trimmed, control characters dropped, at most
/// 120 characters; `None` when empty.
pub fn clean_title(text: &str) -> Option<String> {
    let text: String = text
        .chars()
        .filter(|c| !c.is_control() && !crate::is_format_control(*c))
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let text: String = text.chars().take(120).collect();
    (!text.is_empty()).then_some(text)
}

fn info_json(s: &SessionInfo) -> serde_json::Value {
    serde_json::json!({
        "id": s.id,
        "title": s.title,
        "label": s.label(80),
        "origin": s.origin(),
        "created_at": s.created_at,
        "updated_at": s.updated_at,
        "model": s.model,
        "workspace": s.workspace,
        "messages": s.messages,
        "archived_at": s.archived_at,
        "pinned": s.pinned,
        "parent": s.parent,
    })
}

/// How long ago an RFC 3339 time was, in one short word (`5m`, `3h`, `2d`).
pub fn ago(at: &str) -> String {
    let Ok(then) = chrono::DateTime::parse_from_rfc3339(at) else {
        return "?".into();
    };
    let secs = (chrono::Utc::now() - then.with_timezone(&chrono::Utc))
        .num_seconds()
        .max(0);
    match secs {
        0..=59 => "now".into(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86_399 => format!("{}h ago", secs / 3600),
        86_400..=2_591_999 => format!("{}d ago", secs / 86_400),
        _ => format!("{}mo ago", secs / 2_592_000),
    }
}

/// One line per session: id, when, messages, origin, label, marks.
/// `numbered`: a number in front (for `/resume <n>`); `current` is marked.
pub fn table(found: &[SessionInfo], current: Option<&str>) -> Vec<String> {
    let width = found
        .iter()
        .map(|s| s.id.chars().count())
        .max()
        .unwrap_or(0);
    found
        .iter()
        .map(|s| {
            let mut marks = Vec::new();
            if s.pinned {
                marks.push("pinned");
            }
            if s.archived_at.is_some() {
                marks.push("archived");
            }
            if current == Some(s.id.as_str()) {
                marks.push("current");
            }
            format!(
                "{:<width$}  {:>8}  {:>4} msg  {:<8}  {}{}",
                s.id,
                ago(&s.updated_at),
                s.messages,
                s.origin(),
                visible_inline(&s.label(60)),
                if marks.is_empty() {
                    String::new()
                } else {
                    format!("  [{}]", marks.join(", "))
                }
            )
        })
        .collect()
}

/// Numbered lines for a chat: `1. Title — 3h ago, 12 messages (id)`.
pub fn numbered(found: &[SessionInfo], current: Option<&str>) -> String {
    found
        .iter()
        .enumerate()
        .map(|(i, s)| {
            format!(
                "{}. {} — {}, {} messages ({}){}",
                i + 1,
                visible_inline(&s.label(60)),
                ago(&s.updated_at),
                s.messages,
                s.id,
                if current == Some(s.id.as_str()) {
                    " ← current"
                } else {
                    ""
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn show(store: &Store, info: &SessionInfo) -> Result<String> {
    use std::fmt::Write;
    let mut out = String::new();
    let (prompt, completion, cached, cost, unknown) = store.usage_totals(&info.id)?;
    let rows: Vec<(&str, String)> = vec![
        ("id", info.id.clone()),
        (
            "title",
            info.title
                .clone()
                .unwrap_or_else(|| "(none yet)".to_string()),
        ),
        ("origin", info.origin().to_string()),
        ("model", info.model.clone()),
        ("workspace", info.workspace.clone()),
        (
            "started",
            format!("{} ({})", info.created_at, ago(&info.created_at)),
        ),
        (
            "active",
            format!("{} ({})", info.updated_at, ago(&info.updated_at)),
        ),
        ("messages", info.messages.to_string()),
        (
            "tokens",
            format!(
                "{prompt} in, {completion} out, {cached} cached; cost {}{}",
                oscar_core::format_usd(cost),
                if unknown > 0 {
                    format!(" (+{unknown} turn(s) without a price)")
                } else {
                    String::new()
                }
            ),
        ),
        (
            "archived",
            info.archived_at.clone().unwrap_or_else(|| "no".to_string()),
        ),
        ("pinned", if info.pinned { "yes" } else { "no" }.to_string()),
    ];
    for (name, value) in rows {
        let _ = writeln!(out, "{name:<10} {}", visible_inline(&value));
    }
    if let Some(parent) = &info.parent {
        let _ = writeln!(out, "{:<10} {}", "branched", visible_inline(parent));
    }
    let refs = references(store, &info.id, &room_conversations(store)?)?;
    if !refs.is_empty() {
        let _ = writeln!(out, "{:<10} {}", "kept by", refs.join("; "));
    }
    let messages = store.messages(&info.id)?;
    let shown: Vec<&oscar_core::Message> = messages
        .iter()
        .filter(|m| {
            matches!(m.role, oscar_core::Role::User | oscar_core::Role::Assistant)
                && !m.content.trim().is_empty()
        })
        .collect();
    if !shown.is_empty() {
        let _ = writeln!(out, "last messages:");
        for m in shown.iter().rev().take(6).rev() {
            let who = if m.role == oscar_core::Role::User {
                "you"
            } else {
                "oscar"
            };
            let text = oscar_core::redact(&m.content)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ");
            let _ = writeln!(
                out,
                "  {who} › {}",
                visible_inline(&oscar_state::sessions::clip(&text, 100))
            );
        }
    }
    out.pop();
    Ok(out)
}

fn db_size(db: &Path) -> u64 {
    ["", "-wal", "-shm"]
        .iter()
        .map(|suffix| {
            let mut path = db.as_os_str().to_owned();
            path.push(suffix);
            std::fs::metadata(PathBuf::from(path))
                .map(|m| m.len())
                .unwrap_or(0)
        })
        .sum()
}

fn human_bytes(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} B"),
        1024..=1_048_575 => format!("{:.1} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

fn stats(store: &Store, db: &Path) -> Result<String> {
    let s = store.store_stats()?;
    let mut lines = vec![
        format!(
            "sessions   {} ({} archived, {} pinned, {} titled, {} empty)",
            s.sessions, s.archived, s.pinned, s.titled, s.empty
        ),
        format!(
            "messages   {} ({} tool results)",
            s.messages, s.tool_messages
        ),
        format!(
            "tokens     {} in, {} out; cost recorded {}",
            s.prompt_tokens,
            s.completion_tokens,
            oscar_core::format_usd(s.recorded_cost)
        ),
        format!(
            "by origin  {}",
            s.by_origin
                .iter()
                .map(|(o, n)| format!("{o} {n}"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
    ];
    if let (Some(oldest), Some(newest)) = (&s.oldest, &s.newest) {
        lines.push(format!(
            "span       {} → {}",
            oldest.get(..10).unwrap_or(oldest),
            newest.get(..10).unwrap_or(newest)
        ));
    }
    lines.push(format!(
        "database   {} ({})",
        db.display(),
        human_bytes(db_size(db))
    ));
    Ok(lines.join("\n"))
}

/// Write `text` to `path`, readable by the owner only (an export holds a
/// whole conversation).
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|e| anyhow!("{}: {e}", path.display()))?;
    file.write_all(text.as_bytes())
        .map_err(|e| anyhow!("{}: {e}", path.display()))?;
    Ok(())
}

// ---- housekeeping ----

/// The configured housekeeping: archive after, delete after (days idle).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Policy {
    pub archive_after: Option<u64>,
    pub retention: Option<u64>,
}

impl Policy {
    pub fn load(cfg: &Cfg) -> Self {
        let lookup = crate::connectors::Lookup::load(&cfg.home);
        let days = |var: &str| {
            lookup
                .get(var)
                .and_then(|v| v.trim().parse::<u64>().ok())
                .filter(|d| *d > 0)
        };
        Self {
            archive_after: days("OSCAR_SESSION_ARCHIVE_AFTER_DAYS"),
            retention: days("OSCAR_SESSION_RETENTION_DAYS"),
        }
    }

    pub fn is_off(&self) -> bool {
        self.archive_after.is_none() && self.retention.is_none()
    }
}

fn cutoff(days: u64) -> String {
    (chrono::Utc::now() - chrono::Duration::days(days.min(365_000) as i64)).to_rfc3339()
}

/// What a prune would do: delete these, keep those (and why).
pub struct PrunePlan {
    pub days: u64,
    /// What the plan deletes, in words, when it is not "idle for more than
    /// N days" (`prune --keep`).
    pub rule: Option<String>,
    pub delete: Vec<SessionInfo>,
    pub kept: Vec<(SessionInfo, Vec<String>)>,
}

impl PrunePlan {
    pub fn summary(&self, dry_run: bool) -> Vec<String> {
        let rule = self
            .rule
            .clone()
            .unwrap_or_else(|| format!("idle for more than {} day(s)", self.days));
        let mut lines = vec![format!(
            "{} {} session(s) {rule}",
            if dry_run { "would delete" } else { "deleted" },
            self.delete.len(),
        )];
        if dry_run {
            for s in &self.delete {
                lines.push(format!("  {}  {}", s.id, visible_inline(&s.label(50))));
            }
        }
        if !self.kept.is_empty() {
            lines.push(format!(
                "kept {} that something refers to:",
                self.kept.len()
            ));
            for (s, refs) in &self.kept {
                lines.push(format!("  {}  ({})", s.id, refs.join("; ")));
            }
        }
        lines
    }
}

/// The conversation each chat Oscar talks in is on now (the one it chose
/// with `new`, `resume` or `branch`, else its first), with where it is:
/// `id → "telegram chat 5"`.
pub fn room_conversations(store: &Store) -> Result<std::collections::HashMap<String, String>> {
    let mut out = std::collections::HashMap::new();
    for chat in store.known_chats(None)? {
        let current = store
            .room_settings(&chat.platform, &chat.room)?
            .0
            .unwrap_or_else(|| oscar_gateway::session_for(&chat.platform, &chat.room));
        let place = if chat.platform == "matrix" {
            "room"
        } else {
            "chat"
        };
        out.insert(current, format!("{} {place} {}", chat.platform, chat.room));
    }
    // What `new`, `resume` and `branch` chose, including each person's own
    // conversation in a group room (`<room>~<user>`).
    for (platform, room, session) in store.room_sessions()? {
        let place = if platform == "matrix" { "room" } else { "chat" };
        let label = match room.rsplit_once('~') {
            Some((room, user)) => format!("{platform} {place} {room} for {user}"),
            None => format!("{platform} {place} {room}"),
        };
        out.entry(session).or_insert(label);
    }
    Ok(out)
}

/// What keeps `id` from being deleted silently: the store's references,
/// and being a chat's current conversation.
pub fn references(
    store: &Store,
    id: &str,
    rooms: &std::collections::HashMap<String, String>,
) -> Result<Vec<String>> {
    let mut refs = store.session_references(id)?;
    if let Some(place) = rooms.get(id) {
        refs.push(format!("the current conversation of {place}"));
    }
    Ok(refs)
}

pub fn plan_prune(store: &Store, days: u64) -> Result<PrunePlan> {
    let mut plan = PrunePlan {
        days,
        rule: None,
        delete: Vec::new(),
        kept: Vec::new(),
    };
    let rooms = room_conversations(store)?;
    for (info, mut refs) in store.sessions_idle_since(&cutoff(days))? {
        if let Some(place) = rooms.get(&info.id) {
            refs.push(format!("the current conversation of {place}"));
        }
        if refs.is_empty() {
            plan.delete.push(info);
        } else {
            plan.kept.push((info, refs));
        }
    }
    Ok(plan)
}

/// Archive active sessions idle for more than `days` (pinned ones stay).
pub fn archive_idle(store: &Store, days: u64, dry_run: bool) -> Result<Vec<String>> {
    let idle: Vec<SessionInfo> = store
        .sessions_idle_since(&cutoff(days))?
        .into_iter()
        .map(|(info, _)| info)
        .filter(|s| s.archived_at.is_none() && !s.pinned && s.messages > 0)
        .collect();
    if !dry_run {
        for s in &idle {
            store.set_session_archived(&s.id, true)?;
        }
    }
    let mut lines = vec![format!(
        "{} {} session(s) idle for more than {} day(s)",
        if dry_run { "would archive" } else { "archived" },
        idle.len(),
        days
    )];
    if dry_run {
        for s in &idle {
            lines.push(format!("  {}  {}", s.id, visible_inline(&s.label(50))));
        }
    }
    Ok(lines)
}

/// Apply `policy` now: archive, then delete. Returns what happened.
pub fn tidy(store: &Store, policy: &Policy, dry_run: bool) -> Result<Vec<String>> {
    let mut lines = Vec::new();
    if let Some(days) = policy.archive_after {
        lines.extend(archive_idle(store, days, dry_run)?);
    }
    if let Some(days) = policy.retention {
        let plan = plan_prune(store, days)?;
        if !dry_run {
            for s in &plan.delete {
                store.delete_session(&s.id)?;
            }
        }
        lines.extend(plan.summary(dry_run));
    }
    Ok(lines)
}

/// Housekeeping is due when it never ran or ran a day ago.
pub fn housekeeping_due(last: Option<i64>, now: i64) -> bool {
    last.is_none_or(|at| now - at >= 86_400 || at > now)
}

/// The gateway's daily housekeeping, when a policy is set.
pub(crate) fn service(cfg: &Cfg) -> Option<Service> {
    let policy = Policy::load(cfg);
    if policy.is_off() {
        return None;
    }
    Some(Box::new(
        move |_outbox: oscar_gateway::outbox::Outbox, shared: Arc<crate::chat_gateway::Shared>| {
            Box::pin(async move {
                // Let the platforms start first.
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                loop {
                    let now = chrono::Utc::now().timestamp();
                    let report = shared.store.lock().ok().and_then(|store| {
                        let due = housekeeping_due(store.housekeeping_ran_at().ok().flatten(), now);
                        if !due {
                            return None;
                        }
                        let _ = store.set_housekeeping_ran_at(now);
                        Some(tidy(&store, &policy, false))
                    });
                    match report {
                        Some(Ok(lines)) => eprintln!("sessions: {}", lines.join("; ")),
                        Some(Err(e)) => eprintln!("sessions: housekeeping failed: {e}"),
                        None => {}
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
                }
            })
        },
    ))
}

// ---- the chats ----

/// `oscar -c` / `oscar chat -c`: this workspace's most recent terminal
/// session, if there is one.
pub fn continue_session(cfg: &Cfg) -> Result<Option<String>> {
    let store = Store::open(&cfg.db)?;
    let workspace = cfg.workspace.display().to_string();
    Ok(store
        .latest_session(&SessionQuery {
            workspace: Some(&workspace),
            origin: Some("terminal"),
            ..Default::default()
        })?
        .map(|s| s.id))
}

/// A fresh session id: `stem` and the time, made unique (two chats started
/// in the same second, or a branch, never share one).
pub fn fresh_id(store: &Store, stem: &str) -> String {
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let first = format!("{stem}{stamp}");
    if !store.session_exists(&first).unwrap_or(true) {
        return first;
    }
    (2..)
        .map(|n| format!("{first}-{n}"))
        .find(|id| !store.session_exists(id).unwrap_or(true))
        .unwrap_or(first)
}

/// `/title` shows the title, `/title <text>` sets it.
pub fn title_command(store: &Store, session: &str, arg: &str, prefix: &str) -> Result<String> {
    match clean_title(arg) {
        None => Ok(match store.session_title(session)? {
            Some(title) => format!("Title: {title}"),
            None => format!(
                "This session has no title yet (one is written after the first reply). \
                 {prefix}title <text> sets one."
            ),
        }),
        Some(title) => {
            store.set_session_title(session, Some(&title))?;
            Ok(format!("Title set: {title}"))
        }
    }
}

/// `/rewind [n]`: how many exchanges (default 1, at most 100).
pub fn rewind_count(arg: Option<&str>) -> Result<usize, String> {
    match arg.map(str::trim).filter(|a| !a.is_empty()) {
        None => Ok(1),
        Some(text) => match text.parse::<usize>() {
            Ok(n @ 1..=100) => Ok(n),
            _ => Err("rewind takes a number of exchanges from 1 to 100".into()),
        },
    }
}

/// The note after a rewind.
pub fn rewind_note(removed: &[String]) -> String {
    match removed {
        [] => "Nothing to rewind in this session.".into(),
        [only] => format!(
            "Rewound 1 exchange: {}",
            visible_inline(&oscar_state::sessions::clip(only.trim(), 60))
        ),
        many => format!(
            "Rewound {} exchanges, back to before: {}",
            many.len(),
            visible_inline(&oscar_state::sessions::clip(many[0].trim(), 60))
        ),
    }
}

/// `/save [md|json|html]` in a terminal chat: the session as a file in the
/// workspace. Returns where it went.
pub fn save_to_workspace(cfg: &Cfg, store: &Store, session: &str, arg: &str) -> Result<String> {
    let format = match arg.trim() {
        "" => Format::Md,
        other => Format::parse(other).ok_or_else(|| anyhow!("/save takes md, json or html"))?,
    };
    let export = Export::load(store, session)?;
    let path = cfg.workspace.join(export.file_name(format));
    write_private(&path, &export.render(format))?;
    Ok(format!("Saved this session to {}", path.display()))
}

/// What `/resume <name>` (or a number from the last list) picks among
/// `scope`: the id, or a message saying why not.
pub fn pick(
    store: &Store,
    name: &str,
    scope: &SessionQuery,
    last_list: &[String],
) -> Result<String, String> {
    let name = name.trim();
    if let Ok(n) = name.parse::<usize>() {
        if let Some(id) = n.checked_sub(1).and_then(|i| last_list.get(i)) {
            return Ok(id.clone());
        }
        if !last_list.is_empty() {
            return Err(format!(
                "There is no number {n} in the list (1 to {}).",
                last_list.len()
            ));
        }
    }
    match store.resolve_session(name, scope) {
        Ok(Resolved::One(info)) => Ok(info.id),
        Ok(Resolved::Many(found)) => Err(format!(
            "\"{}\" matches {} sessions:\n{}",
            visible_inline(name),
            found.len(),
            numbered(&found[..found.len().min(10)], None)
        )),
        Ok(Resolved::None) => Err(format!("No session matches \"{}\".", visible_inline(name))),
        Err(e) => Err(e.to_string()),
    }
}

/// The sessions a terminal chat lists: active ones, newest first.
pub fn terminal_list(store: &Store, limit: usize) -> Result<Vec<SessionInfo>> {
    Ok(store.find_sessions(&SessionQuery {
        archived: Some(false),
        limit,
        ..Default::default()
    })?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oscar_core::Message;

    #[test]
    fn the_pickers_delete_refuses_the_session_in_use_and_pinned_ones() {
        let store = Store::in_memory().unwrap();
        for id in ["s-keep", "s-delete", "s-pinned"] {
            store.create_session_with_id(id, "m", "/w").unwrap();
            store.append(id, &Message::user("hello")).unwrap();
        }
        store.set_session_pinned("s-pinned", true).unwrap();
        assert!(delete_from_picker(&store, "s-keep", "s-keep").is_err());
        let current = delete_from_picker(&store, "s-keep", "s-keep")
            .unwrap_err()
            .to_string();
        assert_eq!(current, "Cannot delete the current session.");
        let pinned = delete_from_picker(&store, "s-pinned", "s-keep")
            .unwrap_err()
            .to_string();
        assert!(pinned.contains("pinned"), "{pinned}");
        assert!(store.session_info("s-pinned").unwrap().is_some());
        let summary = delete_from_picker(&store, "s-delete", "s-keep").unwrap();
        assert!(summary.contains("s-delete"), "{summary}");
        assert!(store.session_info("s-delete").unwrap().is_none());
        assert!(store.session_info("s-keep").unwrap().is_some());
    }

    #[test]
    fn the_pickers_delete_refuses_a_session_something_refers_to() {
        let store = Store::in_memory().unwrap();
        for id in ["s-keep", "s-room", "s-card"] {
            store.create_session_with_id(id, "m", "/w").unwrap();
            store.append(id, &Message::user("hello")).unwrap();
        }
        store
            .note_chat("matrix", "!room:example", "!room:example")
            .unwrap();
        store
            .set_room_session("matrix", "!room:example", "s-room")
            .unwrap();
        let card = store
            .create_kanban_card(&oscar_state::NewCard {
                title: "c".into(),
                created_by: "user".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .link_kanban_card(card.id, "session", "s-card", "user")
            .unwrap();
        let room = delete_from_picker(&store, "s-room", "s-keep")
            .unwrap_err()
            .to_string();
        assert!(
            room.contains("current conversation of matrix room"),
            "{room}"
        );
        assert!(room.contains("oscar sessions delete s-room"), "{room}");
        assert!(store.session_info("s-room").unwrap().is_some());
        let card_ref = delete_from_picker(&store, "s-card", "s-keep")
            .unwrap_err()
            .to_string();
        assert!(card_ref.contains("kanban card #"), "{card_ref}");
        assert!(store.session_info("s-card").unwrap().is_some());
    }

    #[test]
    fn the_pickers_delete_refuses_sessions_a_scheduled_job_refers_to() {
        let store = Store::in_memory().unwrap();
        for id in ["s-keep", "s-created", "s-ran"] {
            store.create_session_with_id(id, "m", "/w").unwrap();
            store.append(id, &Message::user("hello")).unwrap();
        }
        let job = |id: &str, name: &str, created_session: Option<&str>| oscar_state::NewJob {
            id: id.into(),
            name: name.into(),
            prompt: "p".into(),
            schedule: "every 1h".into(),
            origin: None,
            deliver: None,
            next_run: Some(1000),
            max_runs: None,
            catch_up: true,
            enabled: true,
            created_session: created_session.map(Into::into),
        };
        store
            .insert_job(&job("j-created", "daily-brief", Some("s-created")))
            .unwrap();
        store.insert_job(&job("j-run", "nightly", None)).unwrap();
        store
            .claim_job_run("j-run", 1000, Some(4600), 1000, "s-ran")
            .unwrap()
            .unwrap();
        let created = delete_from_picker(&store, "s-created", "s-keep")
            .unwrap_err()
            .to_string();
        assert!(
            created.contains("scheduled job \"daily-brief\" was created here"),
            "{created}"
        );
        assert!(
            created.contains("oscar sessions delete s-created"),
            "{created}"
        );
        assert!(store.session_info("s-created").unwrap().is_some());
        let ran = delete_from_picker(&store, "s-ran", "s-keep")
            .unwrap_err()
            .to_string();
        assert!(ran.contains("a run of scheduled job \"nightly\""), "{ran}");
        assert!(store.session_info("s-ran").unwrap().is_some());
    }

    #[test]
    fn the_pickers_delete_names_a_telegram_conversation_as_a_chat() {
        let store = Store::in_memory().unwrap();
        for id in ["s-keep", "s-telegram"] {
            store.create_session_with_id(id, "m", "/w").unwrap();
            store.append(id, &Message::user("hello")).unwrap();
        }
        store.note_chat("telegram", "-100", "-100").unwrap();
        store
            .set_room_session("telegram", "-100", "s-telegram")
            .unwrap();
        let refused = delete_from_picker(&store, "s-telegram", "s-keep")
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("current conversation of telegram chat -100"),
            "{refused}"
        );
        assert!(!refused.contains("telegram room"), "{refused}");
        assert!(store.session_info("s-telegram").unwrap().is_some());
    }

    #[test]
    fn each_persons_current_conversation_in_a_group_room_is_kept() {
        let store = Store::in_memory().unwrap();
        store.note_chat("telegram", "-100", "7").unwrap();
        // Two people with a conversation of their own in the group room.
        store
            .set_room_session("telegram", "-100~5", "telegram-aaa")
            .unwrap();
        store
            .set_room_session("telegram", "-100~7", "telegram-bbb-20261123")
            .unwrap();
        let rooms = room_conversations(&store).unwrap();
        assert_eq!(
            rooms.get("telegram-aaa").map(String::as_str),
            Some("telegram chat -100 for 5")
        );
        assert_eq!(
            rooms.get("telegram-bbb-20261123").map(String::as_str),
            Some("telegram chat -100 for 7")
        );
        // The room's own (shared) conversation is still kept too.
        assert!(rooms.contains_key(&oscar_gateway::session_for("telegram", "-100")));
        let refs = references(&store, "telegram-aaa", &rooms).unwrap();
        assert!(
            refs.iter().any(|r| r.contains("current conversation")),
            "{refs:?}"
        );
    }

    #[test]
    fn housekeeping_archives_then_deletes_and_keeps_what_is_referred_to() {
        let dir = oscar_testkit::TempDir::new("tidy");
        let db = dir.join("oscar.db");
        let store = Store::open(&db).unwrap();
        for id in [
            "s-old",
            "s-older",
            "s-pinned",
            "s-card",
            "s-new",
            "telegram-room",
        ] {
            store.create_session_with_id(id, "m", "/w").unwrap();
            store.append(id, &Message::user("hello")).unwrap();
        }
        store.set_session_pinned("s-pinned", true).unwrap();
        let card = store
            .create_kanban_card(&oscar_state::NewCard {
                title: "c".into(),
                created_by: "user".into(),
                ..Default::default()
            })
            .unwrap();
        store
            .link_kanban_card(card.id, "session", "s-card", "user")
            .unwrap();
        // s-old was last active 10 days ago, the others 100 days ago, but
        // s-new.
        let back_date = |id: &str, days: i64| {
            let at = (chrono::Utc::now() - chrono::Duration::days(days)).to_rfc3339();
            rusqlite::Connection::open(&db)
                .unwrap()
                .execute(
                    "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
                    rusqlite::params![id, at],
                )
                .unwrap();
        };
        back_date("s-old", 10);
        for id in ["s-older", "s-pinned", "s-card", "telegram-room"] {
            back_date(id, 100);
        }
        // A chat Oscar talks in, on that conversation.
        store.note_chat("telegram", "5", "5").unwrap();
        store
            .set_room_session("telegram", "5", "telegram-room")
            .unwrap();

        let policy = Policy {
            archive_after: Some(7),
            retention: Some(30),
        };
        let dry = tidy(&store, &policy, true).unwrap().join("\n");
        assert!(dry.contains("would archive 4"), "{dry}");
        assert!(dry.contains("would delete 1"), "{dry}");
        assert!(store.session_info("s-older").unwrap().is_some(), "dry run");

        let lines = tidy(&store, &policy, false).unwrap().join("\n");
        assert!(lines.contains("archived 4"), "{lines}");
        assert!(lines.contains("deleted 1"), "{lines}");
        assert!(lines.contains("kept 3 that something refers to"), "{lines}");
        assert!(
            lines.contains("telegram-room  (the current conversation of telegram chat 5)"),
            "{lines}"
        );
        assert!(lines.contains("s-card  (kanban card #"), "{lines}");
        assert!(store.session_info("s-older").unwrap().is_none());
        let old = store.session_info("s-old").unwrap().unwrap();
        assert!(old.archived_at.is_some());
        let pinned = store.session_info("s-pinned").unwrap().unwrap();
        assert!(pinned.archived_at.is_none(), "pinned: never archived");
        assert!(
            store
                .session_info("s-card")
                .unwrap()
                .unwrap()
                .archived_at
                .is_some()
        );
        assert!(
            store
                .session_info("s-new")
                .unwrap()
                .unwrap()
                .archived_at
                .is_none()
        );

        assert!(housekeeping_due(None, 100));
        assert!(!housekeeping_due(Some(100), 100 + 3600));
        assert!(housekeeping_due(Some(100), 100 + 86_400));
        assert!(housekeeping_due(Some(9_999), 100), "a clock that went back");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn titles_and_counts_are_checked() {
        assert_eq!(
            clean_title("  my\u{1b} trip \n plans "),
            Some("my trip plans".into())
        );
        assert_eq!(clean_title("   "), None);
        assert_eq!(clean_title(&"x".repeat(300)).unwrap().len(), 120);
        assert_eq!(rewind_count(None), Ok(1));
        assert_eq!(rewind_count(Some("3")), Ok(3));
        assert!(rewind_count(Some("0")).is_err());
        assert!(rewind_count(Some("lots")).is_err());
        assert_eq!(rewind_note(&[]), "Nothing to rewind in this session.");
        assert!(rewind_note(&["a".into(), "b".into()]).starts_with("Rewound 2 exchanges"));
    }

    #[test]
    fn a_number_picks_from_the_last_list_and_names_resolve() {
        let store = Store::in_memory().unwrap();
        for (id, title) in [("s-1", "Alpha plan"), ("s-2", "Beta plan")] {
            store.create_session_with_id(id, "m", "/w").unwrap();
            store.append(id, &Message::user("x")).unwrap();
            store.set_session_title(id, Some(title)).unwrap();
        }
        let all = SessionQuery::default();
        let list = vec!["s-2".to_string(), "s-1".to_string()];
        assert_eq!(pick(&store, "2", &all, &list), Ok("s-1".into()));
        assert!(
            pick(&store, "3", &all, &list)
                .unwrap_err()
                .contains("no number 3")
        );
        assert_eq!(pick(&store, "beta", &all, &list), Ok("s-2".into()));
        assert!(
            pick(&store, "plan", &all, &list)
                .unwrap_err()
                .contains("matches 2")
        );
        assert!(pick(&store, "gamma", &all, &list).is_err());
        let id = fresh_id(&store, "s-");
        assert!(id.starts_with("s-20"), "{id}");
        store.create_session_with_id(&id, "m", "/w").unwrap();
        assert_ne!(fresh_id(&store, "s-"), id, "unique");
    }
}

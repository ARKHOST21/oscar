//! Chat commands shared by the full-screen chat, the line chat and (some)
//! the chat gateways, so each has one implementation: `/queue` editing,
//! `/compress here N` and `--preview`, `/rollback diff|N file…|--all`,
//! `/status`, `/context`, `/tools` for the session, `/copy`, `/diff`,
//! `/init`, `/plan`, `/subgoal`. Each surface only shows the text and runs
//! what it asks for.

use crate::{Cfg, toolsets};
use oscar_core::{Message, Provider, Role};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex};

// ---- /queue ----

/// `/queue …`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueCommand {
    List,
    Add(String),
    /// Entry N (from 1) becomes the text.
    Edit(usize, String),
    Remove(usize),
    /// Entry N moves to place M.
    Move(usize, usize),
    Clear,
    Run,
}

/// `""`/`list`, `add <text>`, `edit N <text>`, `rm N`, `move N M`, `clear`,
/// `run`; anything else is a message to queue.
pub fn parse_queue(args: &str) -> Result<QueueCommand, String> {
    let args = args.trim();
    let (word, rest) = args
        .split_once(char::is_whitespace)
        .map(|(w, r)| (w, r.trim()))
        .unwrap_or((args, ""));
    let number = |text: &str| -> Result<usize, String> {
        text.parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("`{text}` is not a queue number (/queue lists them)"))
    };
    Ok(match word.to_ascii_lowercase().as_str() {
        "" | "list" | "ls" => QueueCommand::List,
        "clear" if rest.is_empty() => QueueCommand::Clear,
        "run" if rest.is_empty() => QueueCommand::Run,
        "add" if !rest.is_empty() => QueueCommand::Add(rest.to_string()),
        "add" => return Err("usage: /queue add <text>".into()),
        "edit" => {
            let (n, text) = rest
                .split_once(char::is_whitespace)
                .map(|(n, t)| (n, t.trim()))
                .ok_or("usage: /queue edit <n> <new text>")?;
            if text.is_empty() {
                return Err("usage: /queue edit <n> <new text>".into());
            }
            QueueCommand::Edit(number(n)?, text.to_string())
        }
        "rm" | "remove" | "del" | "delete" => QueueCommand::Remove(number(rest)?),
        "move" | "mv" => {
            let mut parts = rest.split_whitespace();
            let (Some(from), Some(to), None) = (parts.next(), parts.next(), parts.next()) else {
                return Err("usage: /queue move <n> <m>".into());
            };
            QueueCommand::Move(number(from)?, number(to)?)
        }
        _ => QueueCommand::Add(args.to_string()),
    })
}

/// Apply an editing command to `queue`: what to tell the user. `List`,
/// `Add` and `Run` are the surface's (they start or show turns).
pub fn edit_queue(queue: &mut crate::live::Queue, command: &QueueCommand) -> String {
    let result = match command {
        QueueCommand::Edit(n, text) => queue.edit(*n, text).map(|_| {
            format!(
                "Queued message {n} is now: {}",
                crate::live::preview(text, 80)
            )
        }),
        QueueCommand::Remove(n) => queue.remove(*n).map(|old| {
            format!(
                "Dropped queued message {n}: {}",
                crate::live::preview(&old, 80)
            )
        }),
        QueueCommand::Move(from, to) => queue.move_to(*from, *to).map(|_| {
            format!(
                "Moved queued message {from} to place {to}.\n{}",
                queue.listing()
            )
        }),
        QueueCommand::Clear => Ok(format!("Dropped {} queued message(s).", queue.clear())),
        QueueCommand::List | QueueCommand::Add(_) | QueueCommand::Run => Ok(queue.listing()),
    };
    result.unwrap_or_else(|e| e)
}

// ---- /compress ----

/// `/compress [focus|here N] [--preview]`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompressArgs {
    pub focus: Option<String>,
    /// Keep the last N exchanges word for word.
    pub keep: Option<usize>,
    /// Show what would go, change nothing.
    pub preview: bool,
}

/// Exchanges `here` keeps when no number follows it.
pub const HERE_KEEPS: usize = 2;

pub fn parse_compress(args: &str) -> Result<CompressArgs, String> {
    let mut out = CompressArgs::default();
    let mut words: Vec<&str> = Vec::new();
    for w in args.split_whitespace() {
        if w == "--preview" || w == "-n" {
            out.preview = true;
        } else {
            words.push(w);
        }
    }
    if words
        .first()
        .is_some_and(|w| w.eq_ignore_ascii_case("here"))
    {
        let keep = match words.get(1) {
            None => HERE_KEEPS,
            Some(n) => n
                .parse::<usize>()
                .ok()
                .filter(|n| (1..=100).contains(n))
                .ok_or("usage: /compress here [n] (n: the exchanges to keep, 1 to 100)")?,
        };
        if words.len() > 2 {
            return Err("usage: /compress here [n] [--preview]".into());
        }
        out.keep = Some(keep);
    } else if !words.is_empty() {
        out.focus = Some(words.join(" "));
    }
    Ok(out)
}

/// What a preview says.
pub fn preview_text(preview: Option<&oscar_core::CompressPreview>, keep: Option<usize>) -> String {
    let Some(p) = preview else {
        return "Nothing to compress: the conversation is too short for that.".into();
    };
    let kept = match keep {
        Some(n) => format!("the last {n} exchange(s) word for word"),
        None => "the start and a recent tail word for word".into(),
    };
    let mut out = format!(
        "/compress would replace {} messages ({} of yours, about {} tokens) with a summary, \
         keeping {kept} (about {} tokens). Nothing was changed.",
        p.replaced, p.exchanges, p.replaced_tokens, p.kept_tokens
    );
    if let Some(first) = &p.first {
        out.push_str(&format!(
            "\nFirst message summarised: {}",
            crate::live::preview(first, 70)
        ));
    }
    if let Some(last) = &p.last {
        out.push_str(&format!(
            "\nLast message summarised: {}",
            crate::live::preview(last, 70)
        ));
    }
    out
}

// ---- /rollback ----

/// `/rollback …`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackCommand {
    List,
    /// What checkpoint N (or id) holds against the files now.
    Diff(String),
    /// Put the files of checkpoint N back (only `files` when given), and
    /// rewind the conversation to before that turn.
    Restore {
        which: String,
        files: Vec<String>,
    },
    /// Every checkpoint since this session started, newest first.
    All,
}

pub fn parse_rollback(args: &str) -> Result<RollbackCommand, String> {
    let mut words = args.split_whitespace();
    Ok(match words.next() {
        None | Some("list") => RollbackCommand::List,
        Some("diff") => RollbackCommand::Diff(
            words
                .next()
                .ok_or("usage: /rollback diff <n|id>")?
                .to_string(),
        ),
        Some("--all") | Some("all") => RollbackCommand::All,
        Some(which) => RollbackCommand::Restore {
            which: which.to_string(),
            files: words.map(str::to_string).collect(),
        },
    })
}

/// Lines a rollback diff shows at most.
const DIFF_LINES: usize = 400;

/// `/rollback diff N`: each file of the checkpoint as it was before that
/// turn against how it is now (`-` the checkpoint's, `+` now).
pub fn rollback_diff(cfg: &Cfg, which: &str) -> String {
    let id = match crate::rollback::resolve(cfg, which) {
        Ok(id) => id,
        Err(why) => return format!("No diff: {why}."),
    };
    let saved = match crate::rollback::store(cfg).saved_files(&id) {
        Ok(saved) => saved,
        Err(e) => return format!("No diff: {e}."),
    };
    if saved.is_empty() {
        return format!(
            "{id} holds no file it could show (binary or too large ones are not kept)."
        );
    }
    let mut out = vec![format!(
        "Checkpoint {id}: `-` as the files were before that turn, `+` as they are now."
    )];
    let mut lines = 0usize;
    for (path, before) in saved {
        let shown = Path::new(&path)
            .strip_prefix(&cfg.workspace)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|_| path.clone());
        let now = std::fs::read(&path).ok();
        let text = |b: &Option<Vec<u8>>| {
            b.as_deref()
                .map(|b| oscar_core::redact(&String::from_utf8_lossy(b)))
                .unwrap_or_default()
        };
        let (old, new) = (text(&before), text(&now));
        let what = match (&before, &now) {
            (None, None) => continue,
            (None, Some(_)) => "created in that turn",
            (Some(_), None) => "deleted since",
            _ if old == new => {
                out.push(format!("= {shown} (unchanged since)"));
                continue;
            }
            _ => "changed",
        };
        out.push(format!("--- {shown} ({what})"));
        for line in oscar_tui::diff::line_diff(&old, &new) {
            if lines >= DIFF_LINES {
                break;
            }
            let row = match line {
                oscar_tui::DiffLine::Added(t) => format!("+ {t}"),
                oscar_tui::DiffLine::Removed(t) => format!("- {t}"),
                oscar_tui::DiffLine::Header(t) => t,
                oscar_tui::DiffLine::Context(_) => continue,
            };
            out.push(row);
            lines += 1;
        }
    }
    if lines >= DIFF_LINES {
        out.push(format!("… (cut at {DIFF_LINES} lines)"));
    }
    out.join("\n")
}

/// The automatic checkpoints made since `since` (RFC 3339), newest first.
pub fn checkpoints_since(
    cfg: &Cfg,
    since: &str,
) -> Vec<oscar_tools::auto_checkpoint::CheckpointInfo> {
    let Ok(since) = chrono::DateTime::parse_from_rfc3339(since) else {
        return Vec::new();
    };
    crate::rollback::store(cfg)
        .recent(oscar_tools::auto_checkpoint::AUTO_KEEP * 4)
        .unwrap_or_default()
        .into_iter()
        .filter(|c| c.auto)
        .filter(|c| chrono::DateTime::parse_from_rfc3339(&c.created_at).is_ok_and(|at| at >= since))
        .collect()
}

/// When checkpoint `which` was made (RFC 3339), and its id.
pub fn checkpoint_time(cfg: &Cfg, which: &str) -> Result<(String, String), String> {
    let id = crate::rollback::resolve(cfg, which)?;
    let info = crate::rollback::store(cfg)
        .info(&id)
        .map_err(|e| e.to_string())?;
    Ok((id, info.created_at))
}

/// The exchanges of `session` sent at or after `at` (RFC 3339): what a
/// rollback to a checkpoint made then takes back from the conversation.
pub fn exchanges_since(store: &Arc<Mutex<crate::Store>>, session: &str, at: &str) -> usize {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(at) else {
        return 0;
    };
    let Ok(store) = store.lock() else {
        return 0;
    };
    let prompts = store.prompt_index(session).unwrap_or_default();
    // The turn that made the checkpoint started before it: its message is
    // the last one sent before the checkpoint's time.
    let before = prompts
        .iter()
        .filter(|p| chrono::DateTime::parse_from_rfc3339(&p.at).is_ok_and(|t| t <= at))
        .count();
    let start = before.saturating_sub(1);
    prompts.len().saturating_sub(start).min(prompts.len())
}

/// What `/rollback N` (or `--all`) is about to do, for the confirmation.
pub fn rollback_question(files: &[String], which: &str, rewind: usize, all: bool) -> String {
    let files = if files.is_empty() {
        "its files".to_string()
    } else {
        files.join(", ")
    };
    let what = if all {
        "every file Oscar changed since this session started".to_string()
    } else {
        format!("{files} as they were before checkpoint {which}")
    };
    if rewind == 0 {
        format!("Put back {what}?")
    } else {
        format!(
            "Put back {what}, and take the last {rewind} exchange(s) out of the conversation \
             (the turn that made the changes and what came after)?"
        )
    }
}

// ---- /status ----

/// What `/status` shows.
#[derive(Debug, Clone, Default)]
pub struct StatusFacts {
    pub provider: String,
    pub model: String,
    pub session: String,
    pub title: Option<String>,
    pub approvals: String,
    pub sandbox: String,
    pub busy_mode: String,
    pub context: Option<String>,
    pub tokens: (u64, u64, u64),
    pub cost: f64,
    pub workspace: String,
    pub branch: Option<String>,
    pub messages: usize,
    pub goal: Option<String>,
    pub repeats: Option<String>,
    pub reasoning: Option<String>,
}

pub fn status_text(f: &StatusFacts) -> String {
    let mut lines = vec![
        format!("Model       {} · {}", f.provider, f.model),
        format!(
            "Session     {}{} · {} messages",
            f.session,
            f.title
                .as_ref()
                .map(|t| format!(" ({t})"))
                .unwrap_or_default(),
            f.messages
        ),
        format!(
            "Approvals   {} · sandbox {} · typing while busy: {}",
            f.approvals, f.sandbox, f.busy_mode
        ),
        format!(
            "Context     {}",
            f.context
                .clone()
                .unwrap_or_else(|| "unknown (the model's window is not known)".into())
        ),
        format!(
            "Tokens      {} in, {} out, {} from cache{}",
            f.tokens.0,
            f.tokens.1,
            f.tokens.2,
            if f.cost > 0.0 {
                format!(" · {}", oscar_core::format_usd(f.cost))
            } else {
                String::new()
            }
        ),
        format!(
            "Folder      {}{}",
            f.workspace,
            f.branch
                .as_ref()
                .map(|b| format!(" (git branch {b})"))
                .unwrap_or_default()
        ),
    ];
    if let Some(r) = &f.reasoning {
        lines.push(format!("Reasoning   {r}"));
    }
    if let Some(goal) = &f.goal {
        lines.push(format!("Goal        {goal}"));
    }
    if let Some(repeats) = &f.repeats {
        lines.push(format!("Repeating   {repeats}"));
    }
    lines.join("\n")
}

/// The git branch of the repository `dir` is in, read from `.git/HEAD`
/// (no git process); a detached head shows its short id.
pub fn git_branch(dir: &Path) -> Option<String> {
    let mut at = Some(dir);
    while let Some(here) = at {
        let dot = here.join(".git");
        let git_dir = if dot.is_dir() {
            Some(dot)
        } else if dot.is_file() {
            // A worktree: `gitdir: <path>`.
            std::fs::read_to_string(&dot).ok().and_then(|t| {
                t.strip_prefix("gitdir:")
                    .map(|p| here.join(p.trim()))
                    .filter(|p| p.is_dir())
            })
        } else {
            None
        };
        if let Some(git_dir) = git_dir {
            let head = std::fs::read_to_string(git_dir.join("HEAD")).ok()?;
            let head = head.trim();
            return Some(match head.strip_prefix("ref: refs/heads/") {
                Some(branch) => branch.to_string(),
                None => head.chars().take(8).collect(),
            });
        }
        at = here.parent();
    }
    None
}

// ---- /context ----

/// `/context`: what fills the window, part by part (estimates).
pub fn context_text(
    cfg: &Cfg,
    model: &str,
    parts: &oscar_core::ContextParts,
    history: &[Message],
) -> String {
    let k = |tokens: u64| -> String {
        if tokens >= 10_000 {
            format!("{:.1}k", tokens as f64 / 1000.0)
        } else {
            tokens.to_string()
        }
    };
    let (prompt_parts, total_chars) = crate::prompt_size::prompt_parts(cfg, None);
    let tok = |chars: usize| crate::prompt_size::tokens(chars);
    let mut files: Vec<String> = Vec::new();
    let mut files_tokens = 0u64;
    let mut skills_tokens = 0u64;
    let mut skills_detail: Vec<String> = Vec::new();
    let mut rest_tokens = 0u64;
    let mut rest_detail: Vec<String> = Vec::new();
    for part in &prompt_parts {
        let t = tok(part.chars);
        if let Some(path) = part.name.strip_prefix("context file ") {
            let name = Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| path.to_string());
            files.push(format!("{name} {}", k(t)));
            files_tokens += t;
        } else if part.name.starts_with("skills") {
            skills_tokens += t;
            skills_detail.push(format!("{} {}", part.name, k(t)));
        } else if t > 0 {
            rest_tokens += t;
            rest_detail.push(format!("{} {}", part.name, k(t)));
        }
    }
    // The system prompt as the agent sends it may differ from the
    // configured one (a session's skills, the tools' note): the rest goes
    // to "system prompt".
    let configured = tok(total_chars);
    let system_extra = parts.system.saturating_sub(configured);
    rest_tokens += system_extra;
    if system_extra > 0 {
        rest_detail.push(format!("session additions {}", k(system_extra)));
    }
    // The conversation: what the user wrote, replies, tool results (and the
    // files read among them).
    let mut names: HashMap<String, String> = HashMap::new();
    let (mut yours, mut replies, mut results, mut read) = (0u64, 0u64, 0u64, 0u64);
    let (mut n_yours, mut n_replies) = (0usize, 0usize);
    for m in history {
        let t = oscar_core::compress::estimate_message_tokens(m);
        match m.role {
            Role::User => {
                yours += t;
                n_yours += 1;
            }
            Role::Assistant => {
                replies += t;
                if !m.content.trim().is_empty() {
                    n_replies += 1;
                }
                for call in &m.tool_calls {
                    names.insert(call.id.clone(), call.name.clone());
                }
            }
            Role::Tool => {
                results += t;
                let tool = m
                    .tool_call_id
                    .as_ref()
                    .and_then(|id| names.get(id))
                    .map(String::as_str);
                if matches!(tool, Some("read_file" | "search_files")) {
                    read += t;
                }
            }
            Role::System => yours += t,
        }
    }
    let total = parts.system + parts.tools + parts.conversation;
    let window = parts.window.or_else(|| {
        let w = crate::tuning::Tuning::load(cfg, model).context_window;
        (w > 0).then_some(w)
    });
    let mut out = vec![
        "What fills the context window (estimates, about four characters a token):".to_string(),
    ];
    let row = |name: &str, tokens: u64, detail: String| {
        if detail.is_empty() {
            format!("  {name:<18}{:>8}", k(tokens))
        } else {
            format!("  {name:<18}{:>8}  {detail}", k(tokens))
        }
    };
    out.push(row(
        "system prompt",
        rest_tokens,
        format!("({})", rest_detail.join(" · ")),
    ));
    out.push(row(
        "context files",
        files_tokens,
        if files.is_empty() {
            "(none: AGENTS.md and the like are read from the workspace)".into()
        } else {
            files.join(" · ")
        },
    ));
    out.push(row(
        "skills",
        skills_tokens,
        if skills_detail.is_empty() {
            String::new()
        } else {
            format!("({})", skills_detail.join(" · "))
        },
    ));
    out.push(row(
        "tool definitions",
        parts.tools,
        format!("({} tools; /tools lists them)", parts.tool_count),
    ));
    out.push(row(
        "conversation",
        parts.conversation,
        format!(
            "({n_yours} from you {}, {n_replies} replies {}, tool results {}{})",
            k(yours),
            k(replies),
            k(results),
            if read > 0 {
                format!(", of which files read {}", k(read))
            } else {
                String::new()
            }
        ),
    ));
    let used = parts.reported.unwrap_or(total);
    out.push(match window {
        Some(w) => format!(
            "  {:<18}{:>8}  of {} ({}%) · {} free{}",
            "total",
            k(used),
            k(w),
            used.saturating_mul(100) / w.max(1),
            k(w.saturating_sub(used)),
            if parts.reported.is_some() {
                " · the provider's own count for the last request, plus what came since"
            } else {
                ""
            }
        ),
        None => format!(
            "  {:<18}{:>8}  (the model's context window is not known)",
            "total",
            k(used)
        ),
    });
    out.push(
        "/compress summarises the older part; /tools disable <name> drops a tool for this session."
            .into(),
    );
    out.join("\n")
}

// ---- /tools ----

/// Tools turned off for one session with `/tools disable` (in memory).
static SESSION_OFF: Mutex<Option<HashMap<String, BTreeSet<String>>>> = Mutex::new(None);

/// The tools `session` turned off.
pub fn tools_off(session: &str) -> Vec<String> {
    SESSION_OFF
        .lock()
        .ok()
        .and_then(|m| m.as_ref().and_then(|m| m.get(session)).cloned())
        .map(|set| set.into_iter().collect())
        .unwrap_or_default()
}

/// `/tools [list|enable <name>|disable <name>]`: the reply, and whether the
/// agent must be rebuilt (the set changed). `offered`: the tools the
/// session's agent has now.
pub fn tools_command(
    session: &str,
    args: &str,
    offered: &[String],
    prefix: &str,
) -> (String, bool) {
    let args = args.trim();
    let (action, name) = args
        .split_once(char::is_whitespace)
        .map(|(a, n)| (a, n.trim()))
        .unwrap_or((args, ""));
    let off = tools_off(session);
    match action {
        "" | "list" => {
            let mut text = format!(
                "{} tools in this session: {}",
                offered.len(),
                offered.join(", ")
            );
            if !off.is_empty() {
                text.push_str(&format!(
                    "\nTurned off for this session: {} ({prefix}tools enable <name> brings one back)",
                    off.join(", ")
                ));
            }
            text.push_str(&format!(
                "\n{prefix}tools disable <name> turns one off for this session; `tools_<surface>` in \
                 config.toml chooses them for good."
            ));
            (text, false)
        }
        "disable" | "off" if !name.is_empty() => {
            if off.iter().any(|t| t == name) {
                return (format!("{name} is already off for this session."), false);
            }
            if !offered.iter().any(|t| t == name) {
                return (
                    format!("This session has no tool `{name}` ({prefix}tools lists them)."),
                    false,
                );
            }
            let mut map = SESSION_OFF.lock().unwrap_or_else(|e| e.into_inner());
            map.get_or_insert_with(HashMap::new)
                .entry(session.to_string())
                .or_default()
                .insert(name.to_string());
            (
                format!(
                    "{name} is off for this session: Oscar no longer sees or uses it \
                     ({prefix}tools enable {name} brings it back)."
                ),
                true,
            )
        }
        "enable" | "on" if !name.is_empty() => {
            if !off.iter().any(|t| t == name) {
                return (
                    if offered.iter().any(|t| t == name) {
                        format!("{name} is on.")
                    } else {
                        format!(
                            "{name} was not turned off here; if config.toml leaves it out \
                             (`tools_<surface>`), change it there."
                        )
                    },
                    false,
                );
            }
            let mut map = SESSION_OFF.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(set) = map.as_mut().and_then(|m| m.get_mut(session)) {
                set.remove(name);
            }
            (format!("{name} is on again for this session."), true)
        }
        _ => (
            format!("usage: {prefix}tools [list|enable <name>|disable <name>]"),
            false,
        ),
    }
}

// ---- /copy ----

/// The assistant's replies in `history`, oldest first (text only).
pub fn replies(history: &[Message]) -> Vec<String> {
    history
        .iter()
        .filter(|m| m.role == Role::Assistant && !m.content.trim().is_empty())
        .map(|m| m.content.clone())
        .collect()
}

/// How `/copy` put the text on the clipboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Copied {
    /// A clipboard program took it.
    Tool(&'static str),
    /// No program: this escape sequence (OSC 52) asks the terminal to.
    Osc52(String),
}

/// The longest text `/copy` sends through the terminal (its OSC 52
/// sequence stays under the ~100 KB some terminals take at most).
pub const OSC52_MAX: usize = 74_000;

/// Put `text` on the clipboard: `wl-copy`, `xclip`, `xsel` or `pbcopy`
/// when one is there, else an OSC 52 sequence for the caller to write.
pub fn copy_text(text: &str) -> Result<Copied, String> {
    if let Some(tool) = copy_with_program(text) {
        return Ok(Copied::Tool(tool));
    }
    if text.len() > OSC52_MAX {
        return Err(format!(
            "no clipboard program, and the reply is too long to send through the terminal \
             ({} characters)",
            text.chars().count()
        ));
    }
    Ok(Copied::Osc52(osc52(text)))
}

/// Text selected with the mouse onto the clipboard, as [`copy_text`]; what
/// goes through the terminal is cut at [`OSC52_MAX`] bytes (at a character)
/// rather than refused. How it went, and how many characters went.
pub fn copy_selection(text: &str) -> (Copied, usize) {
    match copy_with_program(text) {
        Some(tool) => (Copied::Tool(tool), text.chars().count()),
        None => {
            let sent = cut_at(text, OSC52_MAX);
            (Copied::Osc52(osc52(sent)), sent.chars().count())
        }
    }
}

/// At most `max` bytes of `text`, ending at a character.
fn cut_at(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The OSC 52 sequence that asks the terminal to put `text` on the
/// clipboard (works over SSH, where the terminal allows it).
fn osc52(text: &str) -> String {
    use base64::Engine;
    let encoded = base64::engine::general_purpose::STANDARD.encode(text.as_bytes());
    format!("\u{1b}]52;c;{encoded}\u{7}")
}

/// `text` to `wl-copy`, `xclip`, `xsel` or `pbcopy`, the first that takes
/// it, on a desktop (Wayland, X11, macOS); `None` elsewhere (over SSH).
fn copy_with_program(text: &str) -> Option<&'static str> {
    use std::io::Write;
    let tools: [(&'static str, &[&str]); 4] = [
        ("wl-copy", &[]),
        ("xclip", &["-selection", "clipboard"]),
        ("xsel", &["--clipboard", "--input"]),
        ("pbcopy", &[]),
    ];
    let graphical = std::env::var_os("WAYLAND_DISPLAY").is_some()
        || std::env::var_os("DISPLAY").is_some()
        || cfg!(target_os = "macos");
    if !graphical {
        return None;
    }
    for (tool, args) in tools {
        let Ok(mut child) = std::process::Command::new(tool)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        else {
            continue;
        };
        let wrote = child
            .stdin
            .take()
            .map(|mut stdin| stdin.write_all(text.as_bytes()).is_ok())
            .unwrap_or(false);
        if wrote && child.wait().is_ok_and(|s| s.success()) {
            return Some(tool);
        }
    }
    None
}

// ---- /diff ----

/// Longest diff shown, in characters.
const DIFF_CHARS: usize = 40_000;

/// `/diff [--stat] [path…]`: the workspace's git changes since this session
/// started (against the last commit before it), files not yet added named.
/// Git runs with nothing of the repository's own configuration that runs
/// programs (no pager, hooks, fsmonitor, external diff or text conversion);
/// `.env` files are left out and secrets redacted.
pub async fn diff_text(cfg: &Cfg, since: Option<&str>, args: &str) -> String {
    let local = matches!(
        cfg.sandbox,
        crate::SandboxMode::Host | crate::SandboxMode::Workspace
    );
    if !local {
        return "/diff reads the workspace on this machine; with a docker or ssh sandbox, ask \
                Oscar to run git there."
            .into();
    }
    let stat = args.split_whitespace().any(|a| a == "--stat");
    let paths: Vec<&str> = args.split_whitespace().filter(|a| *a != "--stat").collect();
    let workspace = cfg.workspace.clone();
    if git(&workspace, &["rev-parse", "--is-inside-work-tree"], &[])
        .await
        .is_err()
    {
        return "The workspace is not in a git repository: there is no diff to show.".into();
    }
    let base = match since {
        Some(at) => git(
            &workspace,
            &["rev-list", "-1", &format!("--before={at}"), "HEAD"],
            &[],
        )
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty()),
        None => None,
    };
    let base = match base {
        Some(b) => b,
        None => match git(&workspace, &["rev-parse", "HEAD"], &[]).await {
            Ok(b) => b.trim().to_string(),
            Err(_) => return "The repository has no commit yet: nothing to compare with.".into(),
        },
    };
    let mut diff_args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
    if stat {
        diff_args.push("--stat");
    }
    diff_args.push(&base);
    let diff = match git(&workspace, &diff_args, &paths).await {
        Ok(d) => d,
        Err(e) => return format!("git diff failed: {e}"),
    };
    let untracked = git(
        &workspace,
        &["ls-files", "--others", "--exclude-standard"],
        &paths,
    )
    .await
    .unwrap_or_default();
    let short_base: String = base.chars().take(10).collect();
    let mut out = String::new();
    if diff.trim().is_empty() && untracked.trim().is_empty() {
        return format!("No changes since this session started (compared with {short_base}).");
    }
    out.push_str(&format!(
        "Changes since this session started (compared with {short_base}):\n"
    ));
    if !diff.trim().is_empty() {
        let fence = if stat { "" } else { "diff" };
        out.push_str(&format!("```{fence}\n{}\n```\n", diff.trim_end()));
    }
    if !untracked.trim().is_empty() {
        out.push_str("New files not yet added to git:\n");
        for f in untracked.lines().take(50) {
            out.push_str(&format!("  {f}\n"));
        }
    }
    if out.chars().count() > DIFF_CHARS {
        out = out.chars().take(DIFF_CHARS).collect();
        out.push_str("\n… (cut; /diff --stat shows the summary, /diff <path> one file)\n```");
    }
    oscar_core::redact(out.trim_end())
}

/// One git command in `dir`, safely (see [`diff_text`]); its output.
async fn git(dir: &Path, args: &[&str], paths: &[&str]) -> Result<String, String> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.args([
        "-c",
        "core.fsmonitor=false",
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.pager=cat",
        "--no-pager",
        "-C",
    ])
    .arg(dir)
    .args(args);
    if matches!(args.first(), Some(&"diff") | Some(&"ls-files")) {
        cmd.arg("--");
        if paths.is_empty() {
            cmd.arg(".");
        } else {
            cmd.args(paths);
        }
        cmd.args([
            ":(exclude,glob)**/.env",
            ":(exclude,glob)**/.env.*",
            ":(exclude,glob)**/.envrc",
        ]);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_EXTERNAL_DIFF")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
        .await
        .map_err(|_| "git took longer than 20s".to_string())?
        .map_err(|e| format!("cannot run git: {e}"))?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        return Err(why
            .lines()
            .next()
            .unwrap_or("git failed")
            .trim()
            .to_string());
    }
    let mut bytes = output.stdout;
    bytes.truncate(4 * 1024 * 1024);
    Ok(String::from_utf8_lossy(&bytes).to_string())
}

// ---- /init ----

/// The turn `/init [notes]` starts: Oscar reads the repository with its
/// tools and writes (or refreshes) AGENTS.md with `write_file` or
/// `edit_file`, through the approval gate like any write.
pub fn init_prompt(cfg: &Cfg, notes: &str) -> String {
    let exists = cfg.workspace.join("AGENTS.md").exists();
    let mut prompt = String::from(
        "[/init: write the project instructions file AGENTS.md at the top of the workspace.]\n\
         Look at the repository first with your read tools: the manifests and build files, the \
         layout of the source, the test setup, linters and formatters, CI configuration, and the \
         README. Then write a concise AGENTS.md for an AI coding agent working here: what the \
         project is, how to build, test and lint it (the exact commands), the layout, the \
         conventions the code follows, and anything that must not be done. Keep it short and \
         factual; only what you saw in the files, no guesses.",
    );
    if exists {
        prompt.push_str(
            "\nAGENTS.md already exists: read it, keep what the user wrote, and update it with \
             edit_file where it is out of date or missing something, rather than replacing it.",
        );
    } else {
        prompt.push_str("\nCreate it with write_file.");
    }
    let notes = notes.trim();
    if !notes.is_empty() {
        prompt.push_str(&format!("\nThe user adds: {notes}"));
    }
    prompt
}

// ---- /plan ----

/// The rules of a plan-only turn.
const PLAN_RULES: &str = "\n\n[Plan mode] The user asked for a plan only. You have read-only \
     tools: read and search files, look at skills, search the web. Change nothing and run \
     nothing. Look at what you need, then write a numbered, concrete plan: the steps in order, \
     the files each one touches, how to check it worked, and the risks or open questions. End \
     with the plan; do not start on it.";

/// The tools a plan may use: the reviewer's (they only read).
pub const PLAN_TOOLS: [&str; 5] = crate::review_cmd::READ_ONLY_TOOLS;

/// Refuses whatever would need an approval: a plan changes nothing.
struct Refuse;

#[async_trait::async_trait]
impl oscar_core::Approver for Refuse {
    async fn ask(&self, _prompt: &oscar_core::ApprovalPrompt) -> oscar_core::Decision {
        oscar_core::Decision::Deny("plan mode only reads; nothing is changed or run".into())
    }
}

/// `/plan <task>`: a turn of this session with read-only tools and an
/// approver that refuses everything, so nothing is written or run. The
/// exchange is stored in the session like any other (the plan stays in the
/// conversation for the next turn to carry out). The plan's text and the
/// tokens it cost.
#[allow(clippy::too_many_arguments)]
pub async fn run_plan(
    cfg: &Cfg,
    provider: Arc<dyn Provider>,
    model: &str,
    store: &Arc<Mutex<crate::Store>>,
    session: &str,
    history: Vec<Message>,
    task: &str,
    surface: toolsets::Surface,
    events: Option<tokio::sync::mpsc::UnboundedSender<oscar_core::AgentEvent>>,
    control: Option<oscar_core::TurnControl>,
) -> Result<(String, oscar_core::Usage), oscar_core::AgentError> {
    let (tools, _jail) = crate::toolbox(
        cfg,
        provider.clone(),
        Arc::new(Refuse),
        Vec::new(),
        None,
        surface,
    );
    let tools: Arc<dyn oscar_core::Toolbox> = Arc::new(oscar_core::Only::new(tools, PLAN_TOOLS));
    let system = format!(
        "{}{PLAN_RULES}",
        crate::system_prompt_in(cfg, &crate::skill_view(surface, Some(tools.as_ref())))
    );
    let mut agent = oscar_core::Agent::new(
        provider,
        tools,
        Arc::new(Refuse) as Arc<dyn oscar_core::Approver>,
        model.to_string(),
        system,
        oscar_core::ToolContext::new(cfg.workspace.clone()).with_reach(cfg.reach()),
    )
    .with_recorder(Box::new(crate::SessionWriter::new(
        store.clone(),
        session.to_string(),
    )))
    .with_conversation(session.to_string());
    agent = crate::tuning::apply_for(agent, cfg, model, crate::tuning::Pace::Attended);
    if let Some(control) = control {
        agent = agent.with_control(control);
    }
    agent.set_history(history);
    let out = agent
        .run(
            &format!("Plan only, change nothing: {}", task.trim()),
            events,
        )
        .await?;
    Ok((out.text, out.usage))
}

/// The message that carries out the plan just written.
pub const PLAN_GO: &str =
    "Carry out the plan you just wrote, step by step, and say what you did at the end.";

// ---- the chat gateways ----

/// `!context`, `!diff`, `!init` and `!plan` in a chat room, on the same
/// logic as the terminal chats: the text to reply, or (`true`) the text to
/// run as the next message. `agent` is the conversation's agent, built for
/// `!context`.
#[allow(clippy::too_many_arguments)]
pub async fn room_command(
    cfg: &Cfg,
    store: &Arc<Mutex<crate::Store>>,
    command: oscar_gateway::commands::RoomCommand,
    session: &str,
    provider: Arc<dyn Provider>,
    model: &str,
    agent: Option<crate::ChatAgent>,
    surface: toolsets::Surface,
    prefix: &str,
) -> (String, bool) {
    use oscar_gateway::commands::RoomCommand;
    let since = || {
        store
            .lock()
            .ok()
            .and_then(|s| s.session_info(session).ok().flatten())
            .map(|i| i.created_at)
    };
    match command {
        RoomCommand::Context => match agent {
            Some(agent) => (
                context_text(cfg, model, &agent.context_parts(), agent.history())
                    .replace("/compress", &format!("{prefix}compress"))
                    .replace(
                        "/tools disable <name> drops a tool for this session",
                        "tools_<surface> in config.toml chooses the tools",
                    )
                    .replace("/tools lists them", "tools_<surface> chooses them"),
                false,
            ),
            None => ("The conversation is not loaded.".into(), false),
        },
        RoomCommand::Diff(args) => (
            diff_text(cfg, since().as_deref(), args.as_deref().unwrap_or("")).await,
            false,
        ),
        RoomCommand::Init(notes) => (init_prompt(cfg, notes.as_deref().unwrap_or("")), true),
        RoomCommand::Plan(task) if task.trim().eq_ignore_ascii_case("go") => (PLAN_GO.into(), true),
        RoomCommand::Plan(task) => {
            let history = store
                .lock()
                .ok()
                .and_then(|s| s.history_for_turn(session).ok())
                .map(|h| h.messages)
                .unwrap_or_default();
            match run_plan(
                cfg, provider, model, store, session, history, &task, surface, None, None,
            )
            .await
            {
                Ok((text, usage)) => {
                    crate::record_turn(store, session, model, usage);
                    (
                        format!(
                            "{}\n\nNothing was changed. {prefix}plan go carries it out; or say what to change.",
                            text.trim()
                        ),
                        false,
                    )
                }
                Err(e) => (format!("The plan failed: {e}"), false),
            }
        }
        _ => (String::new(), false),
    }
}

// ---- /subgoal ----

/// `/subgoal [text|remove N|clear]` on the active goal: what to say.
pub fn subgoal_command(goal: Option<&mut crate::live::Goal>, args: &str, prefix: &str) -> String {
    let Some(goal) = goal else {
        return format!(
            "No goal is set; {prefix}goal <text> sets one, then {prefix}subgoal adds to it."
        );
    };
    let args = args.trim();
    let (word, rest) = args
        .split_once(char::is_whitespace)
        .map(|(w, r)| (w, r.trim()))
        .unwrap_or((args, ""));
    match word.to_ascii_lowercase().as_str() {
        "" | "list" => {
            if goal.subgoals.is_empty() {
                format!("The goal has no sub-goals. {prefix}subgoal <text> adds one.")
            } else {
                let list: Vec<String> = goal
                    .subgoals
                    .iter()
                    .enumerate()
                    .map(|(i, s)| format!("{}. {s}", i + 1))
                    .collect();
                format!("Sub-goals the goal must also meet:\n{}", list.join("\n"))
            }
        }
        "clear" if rest.is_empty() => {
            let n = goal.subgoals.len();
            goal.subgoals.clear();
            format!("Dropped {n} sub-goal(s).")
        }
        "remove" | "rm" => match rest.parse::<usize>() {
            Ok(n) if (1..=goal.subgoals.len()).contains(&n) => {
                let gone = goal.subgoals.remove(n - 1);
                format!("Dropped sub-goal {n}: {gone}")
            }
            _ => format!("usage: {prefix}subgoal remove <n> ({prefix}subgoal lists them)"),
        },
        _ => {
            goal.subgoals.push(args.to_string());
            format!(
                "Sub-goal {} added: {args}\nThe goal is reached only when it and every sub-goal \
                 are met.",
                goal.subgoals.len()
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_commands_parse_and_edit_the_queue() {
        assert_eq!(parse_queue(""), Ok(QueueCommand::List));
        assert_eq!(
            parse_queue("run tests then deploy"),
            Ok(QueueCommand::Add("run tests then deploy".into()))
        );
        assert_eq!(
            parse_queue("add clear the cache"),
            Ok(QueueCommand::Add("clear the cache".into()))
        );
        assert_eq!(
            parse_queue("edit 2 new text"),
            Ok(QueueCommand::Edit(2, "new text".into()))
        );
        assert_eq!(parse_queue("rm 1"), Ok(QueueCommand::Remove(1)));
        assert_eq!(parse_queue("move 3 1"), Ok(QueueCommand::Move(3, 1)));
        assert_eq!(parse_queue("clear"), Ok(QueueCommand::Clear));
        assert!(parse_queue("rm x").is_err());
        assert!(parse_queue("edit 2").is_err());
        assert!(parse_queue("move 1").is_err());
        let mut q = crate::live::Queue::default();
        q.push_spaced("first");
        q.push_spaced("second");
        q.push_spaced("third");
        assert!(edit_queue(&mut q, &QueueCommand::Edit(2, "SECOND".into())).contains("SECOND"));
        let moved = edit_queue(&mut q, &QueueCommand::Move(3, 1));
        assert!(
            moved.contains("1. third") && moved.contains("3. SECOND"),
            "{moved}"
        );
        assert!(edit_queue(&mut q, &QueueCommand::Remove(2)).contains("first"));
        assert!(edit_queue(&mut q, &QueueCommand::Remove(9)).contains("no queued message 9"));
        assert_eq!(q.len(), 2);
        assert!(edit_queue(&mut q, &QueueCommand::Clear).contains("2"));
    }

    #[test]
    fn compress_and_rollback_arguments_parse() {
        assert_eq!(parse_compress(""), Ok(CompressArgs::default()));
        assert_eq!(
            parse_compress("keep the deploy steps"),
            Ok(CompressArgs {
                focus: Some("keep the deploy steps".into()),
                ..Default::default()
            })
        );
        assert_eq!(parse_compress("here").unwrap().keep, Some(HERE_KEEPS));
        let here = parse_compress("here 4 --preview").unwrap();
        assert_eq!((here.keep, here.preview), (Some(4), true));
        assert!(parse_compress("here lots").is_err());
        assert!(parse_compress("--preview").unwrap().preview);
        assert_eq!(parse_rollback(""), Ok(RollbackCommand::List));
        assert_eq!(
            parse_rollback("diff 2"),
            Ok(RollbackCommand::Diff("2".into()))
        );
        assert!(parse_rollback("diff").is_err());
        assert_eq!(parse_rollback("--all"), Ok(RollbackCommand::All));
        assert_eq!(
            parse_rollback("1 src/a.rs b.txt"),
            Ok(RollbackCommand::Restore {
                which: "1".into(),
                files: vec!["src/a.rs".into(), "b.txt".into()]
            })
        );
        assert!(rollback_question(&[], "1", 2, false).contains("last 2 exchange"));
        assert!(rollback_question(&["a.rs".into()], "1", 0, false).starts_with("Put back a.rs"));
        assert!(preview_text(None, None).contains("Nothing to compress"));
    }

    #[test]
    fn tools_turn_off_and_on_for_one_session_only() {
        let offered = vec!["bash".to_string(), "web_search".to_string()];
        let (text, rebuild) = tools_command("s-tools", "", &offered, "/");
        assert!(text.contains("2 tools") && !rebuild);
        let (text, rebuild) = tools_command("s-tools", "disable web_search", &offered, "/");
        assert!(text.contains("off for this session") && rebuild, "{text}");
        assert_eq!(tools_off("s-tools"), ["web_search"]);
        assert!(
            tools_off("s-other").is_empty(),
            "other sessions keep theirs"
        );
        let (text, rebuild) = tools_command("s-tools", "disable nope", &offered, "/");
        assert!(text.contains("no tool `nope`") && !rebuild);
        let (text, _) = tools_command("s-tools", "enable bash", &offered, "/");
        assert!(text.contains("bash is on"));
        let (text, rebuild) = tools_command("s-tools", "enable web_search", &offered, "/");
        assert!(text.contains("on again") && rebuild);
        assert!(tools_off("s-tools").is_empty());
        assert!(
            tools_command("s-tools", "frobnicate", &offered, "/")
                .0
                .starts_with("usage")
        );
    }

    #[test]
    fn subgoals_join_the_goal_and_its_judge() {
        let mut goal = crate::live::Goal::new("ship v2", (10, std::time::Duration::from_secs(600)));
        assert!(subgoal_command(None, "x", "/").contains("No goal"));
        assert!(subgoal_command(Some(&mut goal), "", "/").contains("no sub-goals"));
        assert!(subgoal_command(Some(&mut goal), "tests green", "/").contains("Sub-goal 1 added"));
        subgoal_command(Some(&mut goal), "docs updated", "/");
        assert!(subgoal_command(Some(&mut goal), "list", "/").contains("2. docs updated"));
        assert!(
            goal.judged_text().contains("tests green"),
            "{}",
            goal.judged_text()
        );
        assert!(subgoal_command(Some(&mut goal), "remove 1", "/").contains("tests green"));
        assert!(subgoal_command(Some(&mut goal), "remove 5", "/").starts_with("usage"));
        assert!(subgoal_command(Some(&mut goal), "clear", "/").contains("1 sub-goal"));
        assert_eq!(goal.judged_text(), "ship v2");
    }

    #[test]
    fn status_shows_the_essentials_and_the_branch_comes_from_head() {
        let text = status_text(&StatusFacts {
            provider: "openai".into(),
            model: "gpt-x".into(),
            session: "s-1".into(),
            title: Some("Trip".into()),
            approvals: "ask".into(),
            sandbox: "workspace".into(),
            busy_mode: "interrupt".into(),
            context: Some("12%".into()),
            tokens: (100, 20, 50),
            cost: 0.5,
            workspace: "/ws".into(),
            branch: Some("main".into()),
            messages: 4,
            ..Default::default()
        });
        for part in [
            "openai · gpt-x",
            "s-1 (Trip)",
            "approvals".to_lowercase().as_str(),
            "12%",
            "100 in, 20 out",
            "$0.50",
            "/ws (git branch main)",
        ] {
            assert!(
                text.to_lowercase().contains(&part.to_lowercase()),
                "{part}: {text}"
            );
        }
        let dir = oscar_testkit::TempDir::new("branch");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("src/deep")).unwrap();
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/feature/x\n").unwrap();
        assert_eq!(
            git_branch(&dir.join("src/deep")).as_deref(),
            Some("feature/x")
        );
        std::fs::write(dir.join(".git/HEAD"), "0123456789abcdef\n").unwrap();
        assert_eq!(git_branch(&dir).as_deref(), Some("01234567"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn replies_are_the_assistants_text() {
        let history = vec![
            Message::user("q"),
            Message::assistant("", Vec::new()),
            Message::assistant("first", Vec::new()),
            Message::user("q2"),
            Message::assistant("second", Vec::new()),
        ];
        assert_eq!(replies(&history), ["first", "second"]);
    }

    #[test]
    fn osc52_carries_the_text_and_a_long_selection_is_cut_at_a_character() {
        use base64::Engine;
        assert_eq!(osc52("hi ✓"), "\u{1b}]52;c;aGkg4pyT\u{7}");
        let decoded = base64::engine::general_purpose::STANDARD
            .decode("aGkg4pyT")
            .unwrap();
        assert_eq!(String::from_utf8(decoded).unwrap(), "hi ✓");
        assert_eq!(cut_at("short", OSC52_MAX), "short");
        // `é` is two bytes: the cut never splits it.
        let long = "é".repeat(OSC52_MAX);
        let cut = cut_at(&long, OSC52_MAX);
        assert_eq!(cut.len(), OSC52_MAX);
        assert_eq!(cut_at(&long, 7), "ééé");
        assert_eq!(
            cut_at(&format!("a{}", "é".repeat(10)), OSC52_MAX),
            format!("a{}", "é".repeat(10))
        );
    }
}

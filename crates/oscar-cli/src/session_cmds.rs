//! Terminal-chat commands that change how the session works, shared by the
//! full-screen and the line chat: `/personality` (a tone preset for this
//! session, see `personality`) and `/worktree` (work in a git worktree),
//! and `-w/--worktree` for `oscar` and `oscar chat`.
//!
//! `/worktree new [label]` makes a worktree on a new `oscar/…` branch from
//! the checkout's current commit and moves the chat into it; `/worktree
//! switch <name>` moves it to another of Oscar's worktrees, `switch main`
//! back to the checkout; `/worktree` (or `list`) lists them. The session
//! stays the same; tools, the prompt and approvals work in the new folder
//! from the next turn. Worktrees made by the chat are tidied when it ends,
//! exactly like `oscar run --worktree`'s: an unchanged one is removed with
//! its branch, one with changes is kept and reported.

use crate::{Cfg, helpers};
use anyhow::{Result, anyhow};
use oscar_state::Store;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// What a command did, for the chat to carry out.
pub struct Change {
    /// What to tell the user.
    pub text: String,
    /// The settings the chat runs on from now (another workspace).
    pub cfg: Option<Cfg>,
    /// The agent must be built again (its prompt or workspace changed).
    pub rebuild: bool,
}

impl Change {
    fn say(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            cfg: None,
            rebuild: false,
        }
    }
}

/// Worktrees this process made for chats, tidied when the chat ends.
static MADE: Mutex<Vec<helpers::Worktree>> = Mutex::new(Vec::new());

/// The checkout a chat started in (before `-w` moved it), when it moved.
static ORIGIN: Mutex<Option<PathBuf>> = Mutex::new(None);

fn remember(wt: helpers::Worktree) {
    MADE.lock().unwrap_or_else(|e| e.into_inner()).push(wt);
}

/// The checkout the chat's worktrees belong to: where it started.
fn origin(cfg: &Cfg) -> PathBuf {
    ORIGIN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_else(|| cfg.workspace.clone())
}

/// `cfg` with the checkout as its workspace (for listing and making
/// worktrees, which belong to the checkout).
fn at_origin(cfg: &Cfg) -> Cfg {
    let mut at = cfg.clone();
    at.workspace = origin(cfg);
    at
}

/// Run a chat, in a new worktree first when `worktree` (`-w`), and tidy
/// every worktree the chat made when it ends.
pub async fn in_worktree<F, Fut>(cfg: &Cfg, worktree: bool, run: F) -> Result<()>
where
    F: FnOnce(Cfg) -> Fut,
    Fut: std::future::Future<Output = Result<()>>,
{
    let inside = if worktree {
        let wt = make(cfg, "chat").map_err(|e| anyhow!("--worktree: {e}"))?;
        eprintln!(
            "[worktree] working in {} on branch {}",
            wt.workdir.display(),
            wt.branch
        );
        *ORIGIN.lock().unwrap_or_else(|e| e.into_inner()) = Some(cfg.workspace.clone());
        let mut inside = cfg.clone();
        inside.workspace = wt.workdir.clone();
        remember(wt);
        inside
    } else {
        cfg.clone()
    };
    let result = run(inside).await;
    for note in finish_all() {
        eprintln!("[worktree] {}", crate::visible_inline(&note));
    }
    result
}

/// A new worktree of the checkout `cfg` belongs to.
fn make(cfg: &Cfg, label: &str) -> Result<helpers::Worktree, String> {
    let at = at_origin(cfg);
    helpers::worktrees_available(&at, &at.workspace)?;
    let dir = helpers::worktrees_dir(&at, &at.workspace)?;
    helpers::create(&at.workspace, &dir, label)
}

/// Tidy the worktrees chats made: what became of each.
pub fn finish_all() -> Vec<String> {
    let made = std::mem::take(&mut *MADE.lock().unwrap_or_else(|e| e.into_inner()));
    made.iter().map(|wt| helpers::finish(wt).text).collect()
}

/// Where `path` (a worktree's top) puts the chat: the same place inside it
/// as the checkout's workspace has in the repository.
fn workdir_in(cfg: &Cfg, top: &Path) -> PathBuf {
    let checkout = origin(cfg);
    let rel = helpers::repo_root(&checkout)
        .ok()
        .and_then(|repo| {
            let real = checkout.canonicalize().unwrap_or(checkout.clone());
            real.strip_prefix(&repo).ok().map(Path::to_path_buf)
        })
        .unwrap_or_default();
    let inside = top.join(rel);
    if inside.is_dir() {
        inside
    } else {
        top.to_path_buf()
    }
}

/// `/worktree [list|new [label]|switch <name|main>]` in a chat now working
/// in `cfg`; `busy` while a turn runs (a switch must wait).
pub fn worktree(arg: &str, cfg: &Cfg, busy: bool) -> Change {
    // The first use remembers the checkout the chat started in (unless
    // `-w` already did), so `switch main` can go back to it.
    ORIGIN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(|| cfg.workspace.clone());
    let mut words = arg.split_whitespace();
    let action = words.next().unwrap_or("list").to_ascii_lowercase();
    let rest: Vec<&str> = words.collect();
    let here = cfg.workspace.clone();
    match action.as_str() {
        "list" | "ls" => match crate::worktree_cmd::listing(&at_origin(cfg), Some(&here)) {
            Ok(text) => Change::say(format!(
                "{text}\nThis chat works in {}. /worktree new [label] makes one and moves \
                 there; /worktree switch <name|main> moves.",
                here.display()
            )),
            Err(e) => Change::say(format!("No worktrees here: {e}")),
        },
        "new" | "create" | "add" => {
            if busy {
                return Change::say("Wait for the current turn to finish, or stop it first.");
            }
            let label = if rest.is_empty() {
                "chat".to_string()
            } else {
                rest.join(" ")
            };
            match make(cfg, &label) {
                Ok(wt) => {
                    let mut next = cfg.clone();
                    next.workspace = wt.workdir.clone();
                    let text = format!(
                        "This chat now works in the worktree {} on branch {} (from {}). Your \
                         checkout is not touched; when the chat ends an unchanged worktree is \
                         removed and one with changes kept. /worktree switch main goes back.",
                        wt.workdir.display(),
                        wt.branch,
                        wt.base.chars().take(12).collect::<String>()
                    );
                    remember(wt);
                    Change {
                        text,
                        cfg: Some(next),
                        rebuild: true,
                    }
                }
                Err(e) => Change::say(format!("No worktree made: {e}")),
            }
        }
        "switch" | "use" | "cd" => {
            if busy {
                return Change::say("Wait for the current turn to finish, or stop it first.");
            }
            let Some(name) = rest.first() else {
                return Change::say(
                    "/worktree switch <name> moves this chat into a worktree (/worktree list \
                     shows them); /worktree switch main goes back to the checkout.",
                );
            };
            let target = if matches!(*name, "main" | "checkout" | "origin") {
                Ok(origin(cfg))
            } else {
                crate::worktree_cmd::find(&at_origin(cfg), name).map(|top| workdir_in(cfg, &top))
            };
            let target = match target {
                Ok(path) => path,
                Err(e) => return Change::say(format!("Not switched: {e}")),
            };
            if target == here {
                return Change::say(format!("This chat already works in {}.", here.display()));
            }
            match cfg.with_workspace(&target) {
                Ok(next) => Change {
                    text: format!(
                        "This chat now works in {}; tools and the prompt follow from the next \
                         turn.",
                        next.workspace.display()
                    ),
                    cfg: Some(next),
                    rebuild: true,
                },
                Err(e) => Change::say(format!("Not switched: {e:#}")),
            }
        }
        _ => Change::say(
            "/worktree [list] lists the worktrees, /worktree new [label] makes one and moves \
             this chat there, /worktree switch <name|main> moves it.",
        ),
    }
}

/// `/personality` or `/worktree` typed in a terminal chat working in `cfg`
/// on `session`; `None` for any other line. `busy`: a turn is running.
pub fn command(
    line: &str,
    cfg: &Cfg,
    store: &Arc<Mutex<Store>>,
    session: &str,
    busy: bool,
) -> Option<Change> {
    let line = line.trim();
    let (name, arg) = line
        .split_once(char::is_whitespace)
        .map(|(n, a)| (n, a.trim()))
        .unwrap_or((line, ""));
    match name {
        "/personality" => {
            let (text, changed) = crate::personality::command(&cfg.home, store, session, arg, '/');
            Some(Change {
                text,
                cfg: None,
                rebuild: changed,
            })
        }
        "/worktree" | "/worktrees" => Some(worktree(arg, cfg, busy)),
        _ => None,
    }
}

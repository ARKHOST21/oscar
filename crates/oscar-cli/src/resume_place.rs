//! Where a resumed session works, and resuming a title that does not exist
//! yet.
//!
//! `-r <session>` (and `--session`) goes back to the folder the session
//! worked in when it differs from the current one: a chat on a terminal
//! asks first, `oscar run` moves there and says so. `--here` (or an
//! explicit `--workspace`) keeps the current folder. The folder passes the
//! same workspace checks as at start; one that is gone, or that the checks
//! refuse, leaves the chat where it is, with a note.
//!
//! `--create-if-missing` turns `-r <title>` that matches nothing into a new
//! session with that title, instead of an error.

use crate::Cfg;
use crate::session_pick::Choice;
use anyhow::Result;
use oscar_state::{Resolved, SessionQuery, Store};
use std::path::{Path, PathBuf};

/// `--create-if-missing`: for `-r <name>` / `-c <title>` that matches no
/// session, a new session titled `name` (its id as the choice). Anything
/// else comes back unchanged.
pub(crate) fn create_if_missing(cfg: &Cfg, choice: Choice, create: bool) -> Result<Choice> {
    let name = match (&choice, create) {
        // `@claude:<id>` and the like are imports, never titles.
        (Choice::Named(name) | Choice::Titled(name), true) if !name.starts_with('@') => {
            name.clone()
        }
        _ => return Ok(choice),
    };
    let store = Store::open(&cfg.db)?;
    if !matches!(
        store.resolve_session(&name, &SessionQuery::default())?,
        Resolved::None
    ) {
        return Ok(choice);
    }
    let model = cfg.settings.model_id().unwrap_or_default().to_string();
    let id = store.create_session(&model, &cfg.workspace.display().to_string())?;
    store.set_session_title(&id, Some(&name))?;
    eprintln!(
        "no session matched \"{}\": started session {id} with that title",
        crate::visible_inline(&name)
    );
    Ok(Choice::Named(id))
}

/// The folder `session` worked in, when it is not `current` (compared
/// after resolving links).
pub(crate) fn other_workspace(store: &Store, session: &str, current: &Path) -> Option<PathBuf> {
    let info = store.session_info(session).ok().flatten()?;
    let theirs = PathBuf::from(info.workspace.trim());
    if theirs.as_os_str().is_empty() {
        return None;
    }
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    (!same(&theirs, current)).then_some(theirs)
}

/// How the move is decided.
pub(crate) enum Ask<'a> {
    /// Keep the current folder (`--here`, `--workspace`).
    Stay,
    /// Move without asking (`oscar run`), saying so.
    Move,
    /// Ask this question; `true` moves.
    Question(&'a dyn Fn(&str) -> bool),
}

/// `cfg` working where `session` worked, as `ask` decides; the reasons it
/// stays are said on standard error.
pub(crate) fn place(cfg: &Cfg, session: Option<&str>, ask: Ask<'_>) -> Cfg {
    let Some(session) = session else {
        return cfg.clone();
    };
    if matches!(ask, Ask::Stay) {
        return cfg.clone();
    }
    let Some(theirs) = Store::open(&cfg.db)
        .ok()
        .and_then(|s| other_workspace(&s, session, &cfg.workspace))
    else {
        return cfg.clone();
    };
    if !theirs.is_dir() {
        eprintln!(
            "session {session} worked in {}, which is gone; working in {}",
            theirs.display(),
            cfg.workspace.display()
        );
        return cfg.clone();
    }
    let go = match ask {
        Ask::Stay => false,
        Ask::Move => true,
        Ask::Question(question) => question(&format!(
            "Session {session} worked in {}; you are in {}. Work in {} again?",
            theirs.display(),
            cfg.workspace.display(),
            theirs.display()
        )),
    };
    if !go {
        return cfg.clone();
    }
    match cfg.with_workspace(&theirs) {
        Ok(moved) => {
            eprintln!(
                "working in {} (where session {session} worked; --here keeps the current folder)",
                moved.workspace.display()
            );
            moved
        }
        Err(e) => {
            eprintln!(
                "staying in {}: {} cannot be the workspace ({e})",
                cfg.workspace.display(),
                theirs.display()
            );
            cfg.clone()
        }
    }
}

/// A chat's session from the flags (`--create-if-missing` applied), and
/// where it works: a named session's own folder, asked first on a
/// terminal. `keep` (`--here`, an explicit workspace) stays put.
pub(crate) fn chat_session(
    cfg: &Cfg,
    choice: Choice,
    create: bool,
    keep: bool,
) -> Result<(Cfg, Option<String>)> {
    let named = matches!(choice, Choice::Named(_) | Choice::Titled(_));
    let choice = create_if_missing(cfg, choice, create)?;
    let session = crate::session_pick::pick(cfg, &choice)?;
    let question = |q: &str| crate::confirm(q, true).unwrap_or(false);
    let ask = if keep || !named {
        Ask::Stay
    } else if crate::terminal() {
        Ask::Question(&question)
    } else {
        Ask::Move
    };
    Ok((place(cfg, session.as_deref(), ask), session))
}

/// `oscar run`'s choice with `--create-if-missing` applied, and the folder
/// a named session worked in (moved to without asking, unless `keep`).
pub(crate) fn run_session(
    cfg: &Cfg,
    choice: Choice,
    create: bool,
    keep: bool,
) -> Result<(Cfg, Choice)> {
    let choice = create_if_missing(cfg, choice, create)?;
    if keep || !matches!(choice, Choice::Named(_) | Choice::Titled(_)) {
        return Ok((cfg.clone(), choice));
    }
    let Some(id) = crate::session_pick::pick(cfg, &choice)? else {
        return Ok((cfg.clone(), choice));
    };
    Ok((place(cfg, Some(&id), Ask::Move), Choice::Named(id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_from_another_folder_is_found_and_the_same_one_is_not() {
        let dir = oscar_testkit::TempDir::new("resume-place");
        let a = dir.join("a");
        let b = dir.join("b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        let store = Store::in_memory().unwrap();
        let s = store.create_session("m", &a.display().to_string()).unwrap();
        assert_eq!(other_workspace(&store, &s, &b), Some(a.clone()));
        assert_eq!(other_workspace(&store, &s, &a), None);
        // Through a link to the same folder: the same.
        let link = dir.join("link-a");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        assert_eq!(other_workspace(&store, &s, &link), None);
        assert_eq!(other_workspace(&store, "no-such", &a), None);
    }
}

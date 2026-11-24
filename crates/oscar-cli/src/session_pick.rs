//! Which session a chat or a run works in, from the command line:
//! `-r/--resume <id|prefix|title|latest>`, `-c/--continue [title]`,
//! `--session <id|prefix|title>` and `--new-session-id <id>`.
//!
//! A name is looked up like `/resume` does (an exact id, an exact title, a
//! unique id prefix, then a title containing it). A name that matches
//! nothing is an error, never a new empty session that happens to carry
//! the name; a name that matches several lists them. Only
//! `--new-session-id` starts a session with an id of the caller's choosing.

use crate::{Cfg, visible_inline};
use anyhow::{Result, anyhow, bail};
use oscar_state::{Resolved, SessionQuery, Store};

/// What the command line asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Choice {
    /// A new session with a fresh id.
    Fresh,
    /// `-c` (bare) or `-r latest`: this workspace's most recent terminal
    /// session, or a new one when there is none.
    Latest,
    /// `-c <title>`: the most recent session with that title.
    Titled(String),
    /// `-r <name>` / `--session <name>`: exactly one session.
    Named(String),
    /// `--new-session-id <id>`: a new session with this id.
    New(String),
}

impl Choice {
    /// The choice from the flags; giving more than one is an error.
    pub fn from_flags(
        resume: Option<&str>,
        continue_title: Option<&str>,
        session: Option<&str>,
        new_id: Option<&str>,
    ) -> Result<Self> {
        let given: Vec<&str> = [
            resume.map(|_| "--resume"),
            continue_title.map(|_| "--continue"),
            session.map(|_| "--session"),
            new_id.map(|_| "--new-session-id"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if given.len() > 1 {
            bail!("give only one of {}", given.join(", "));
        }
        Ok(match (resume, continue_title, session, new_id) {
            (Some(name), ..) if name.trim().eq_ignore_ascii_case("latest") => Choice::Latest,
            (Some(name), ..) => Choice::Named(name.trim().to_string()),
            (_, Some(title), ..) if title.trim().is_empty() => Choice::Latest,
            (_, Some(title), ..) => Choice::Titled(title.trim().to_string()),
            (_, _, Some(name), _) => Choice::Named(name.trim().to_string()),
            (_, _, _, Some(id)) => Choice::New(id.trim().to_string()),
            _ => Choice::Fresh,
        })
    }
}

/// An id `--new-session-id` accepts: 1 to 128 letters, digits, `.`, `_`,
/// `-` and `:`, starting with a letter or digit.
pub(crate) fn check_new_id(id: &str) -> Result<()> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | ':'));
    if !ok {
        bail!(
            "`{}` cannot be a session id: use 1-128 letters, digits, `.`, `_`, `-` or `:`, \
             starting with a letter or digit",
            visible_inline(id)
        );
    }
    Ok(())
}

/// Several sessions, listed for the error.
fn listed(found: &[oscar_state::SessionInfo]) -> String {
    found
        .iter()
        .take(10)
        .map(|s| format!("  {}  {}", s.id, visible_inline(&s.label(50))))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The session to work in for `choice`: `None` for a fresh one, the id of
/// an existing session, or (`--new-session-id`) an id not yet in use.
pub(crate) fn resolve(
    store: &Store,
    choice: &Choice,
    latest: Option<String>,
) -> Result<Option<String>> {
    match choice {
        Choice::Fresh => Ok(None),
        Choice::Latest => Ok(latest),
        Choice::New(id) => {
            check_new_id(id)?;
            if store.session_exists(id)? {
                bail!("session {id} already exists; `--session {id}` (or `-r {id}`) continues it");
            }
            Ok(Some(id.clone()))
        }
        Choice::Named(name) => match store.resolve_session(name, &SessionQuery::default())? {
            Resolved::One(info) => Ok(Some(info.id)),
            Resolved::Many(found) => Err(anyhow!(
                "\"{}\" matches {} sessions; give an id (or a longer prefix):\n{}",
                visible_inline(name),
                found.len(),
                listed(&found)
            )),
            Resolved::None => Err(anyhow!(
                "no session matches \"{}\" (`oscar sessions list` shows them; \
                 `--new-session-id` starts a session with an id of your choosing)",
                visible_inline(name)
            )),
        },
        // The most recent of the sessions the title names.
        Choice::Titled(title) => match store.resolve_session(title, &SessionQuery::default())? {
            Resolved::One(info) => Ok(Some(info.id)),
            Resolved::Many(found) => Ok(found.into_iter().next().map(|s| s.id)),
            Resolved::None => Err(anyhow!(
                "no session matches \"{}\" (`oscar sessions list` shows them)",
                visible_inline(title)
            )),
        },
    }
}

/// [`resolve`] against the configured store, with this workspace's most
/// recent terminal session for `-c` / `-r latest` (said so when there is
/// none).
pub(crate) fn pick(cfg: &Cfg, choice: &Choice) -> Result<Option<String>> {
    if *choice == Choice::Fresh {
        return Ok(None);
    }
    // `-r @claude:<id>` / `@codex:<id>`: imported first (see
    // `session_import`).
    if let Choice::Named(name) = choice
        && let Some(session) = crate::session_import::shortcut(cfg, name)?
    {
        return Ok(Some(session));
    }
    let latest = if *choice == Choice::Latest {
        let found = crate::sessions_cmd::continue_session(cfg)?;
        if found.is_none() {
            eprintln!("no earlier session in this workspace; starting a new one");
        }
        found
    } else {
        None
    };
    let store = Store::open(&cfg.db)?;
    resolve(&store, choice, latest)
}

/// The command line with `-c` / `--continue` made bare where the word
/// after it is not a title: a subcommand's name (`oscar -c chat`) or, in
/// `oscar run`, the task (`oscar run -c "go on"`; a title for run is given
/// as `--continue=TITLE`, or with `-r`).
pub(crate) fn normalize_args(
    args: Vec<std::ffi::OsString>,
    subcommands: &[String],
) -> Vec<std::ffi::OsString> {
    let mut out = Vec::with_capacity(args.len());
    let mut current: Option<String> = None;
    let mut iter = args.into_iter().peekable();
    // The program name.
    if let Some(first) = iter.next() {
        out.push(first);
    }
    while let Some(arg) = iter.next() {
        let text = arg.to_string_lossy().to_string();
        if text == "--" {
            out.push(arg);
            out.extend(iter);
            break;
        }
        if current.is_none() && subcommands.contains(&text) {
            current = Some(text.clone());
        }
        if text == "-c" || text == "--continue" {
            let next = iter.peek().map(|n| n.to_string_lossy().to_string());
            let bare = match &next {
                None => false,
                Some(n) if n.starts_with('-') => false,
                Some(n) if current.is_none() && subcommands.iter().any(|s| s == n) => true,
                Some(_) => current.as_deref() == Some("run"),
            };
            if bare {
                out.push("--continue=".into());
                continue;
            }
        }
        out.push(arg);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<std::ffi::OsString> {
        list.iter().map(|s| (*s).into()).collect()
    }

    fn texts(list: Vec<std::ffi::OsString>) -> Vec<String> {
        list.into_iter()
            .map(|s| s.to_string_lossy().to_string())
            .collect()
    }

    #[test]
    fn continue_takes_a_title_only_where_one_can_be() {
        let subs = vec!["chat".to_string(), "run".to_string()];
        assert_eq!(
            texts(normalize_args(args(&["oscar", "-c", "chat"]), &subs)),
            ["oscar", "--continue=", "chat"]
        );
        assert_eq!(
            texts(normalize_args(args(&["oscar", "-c", "Trip plans"]), &subs)),
            ["oscar", "-c", "Trip plans"]
        );
        assert_eq!(
            texts(normalize_args(
                args(&["oscar", "chat", "-c", "Trip"]),
                &subs
            )),
            ["oscar", "chat", "-c", "Trip"]
        );
        assert_eq!(
            texts(normalize_args(
                args(&["oscar", "run", "-c", "go on"]),
                &subs
            )),
            ["oscar", "run", "--continue=", "go on"]
        );
        assert_eq!(
            texts(normalize_args(args(&["oscar", "-c", "--line"]), &subs)),
            ["oscar", "-c", "--line"]
        );
        assert_eq!(
            texts(normalize_args(
                args(&["oscar", "run", "--", "-c", "x"]),
                &subs
            )),
            ["oscar", "run", "--", "-c", "x"]
        );
    }

    #[test]
    fn flags_make_one_choice() {
        assert_eq!(
            Choice::from_flags(None, None, None, None).unwrap(),
            Choice::Fresh
        );
        assert_eq!(
            Choice::from_flags(Some("latest"), None, None, None).unwrap(),
            Choice::Latest
        );
        assert_eq!(
            Choice::from_flags(None, Some(""), None, None).unwrap(),
            Choice::Latest
        );
        assert_eq!(
            Choice::from_flags(None, Some("Trip"), None, None).unwrap(),
            Choice::Titled("Trip".into())
        );
        assert_eq!(
            Choice::from_flags(Some("s-1"), None, None, None).unwrap(),
            Choice::Named("s-1".into())
        );
        assert_eq!(
            Choice::from_flags(None, None, Some("s-1"), None).unwrap(),
            Choice::Named("s-1".into())
        );
        assert_eq!(
            Choice::from_flags(None, None, None, Some("job-7")).unwrap(),
            Choice::New("job-7".into())
        );
        let both = Choice::from_flags(Some("a"), None, Some("b"), None).unwrap_err();
        assert!(both.to_string().contains("only one"), "{both}");
    }

    #[test]
    fn names_resolve_to_one_session_or_say_why_not() {
        let dir = oscar_testkit::TempDir::new("pick");
        let store = Store::open(dir.join("oscar.db")).unwrap();
        for (id, title) in [
            ("s-20261101-100000", "Trip to Lisbon"),
            ("s-20261102-100000", "Trip to Porto"),
            ("s-20261103-100000", "Taxes"),
        ] {
            store.create_session_with_id(id, "m", "/ws").unwrap();
            store
                .append(id, &oscar_core::Message::user("hello"))
                .unwrap();
            store.set_session_title(id, Some(title)).unwrap();
        }
        let named = |n: &str| resolve(&store, &Choice::Named(n.into()), None);
        assert_eq!(
            named("s-20261103-100000").unwrap().as_deref(),
            Some("s-20261103-100000")
        );
        assert_eq!(
            named("taxes").unwrap().as_deref(),
            Some("s-20261103-100000")
        );
        assert_eq!(
            named("s-20261101").unwrap().as_deref(),
            Some("s-20261101-100000")
        );
        let many = named("Trip").unwrap_err().to_string();
        assert!(
            many.contains("matches 2 sessions") && many.contains("Lisbon"),
            "{many}"
        );
        let none = named("nonexistent").unwrap_err().to_string();
        assert!(none.contains("no session matches"), "{none}");
        assert!(
            !store.session_exists("nonexistent").unwrap(),
            "nothing created"
        );
        // `-c <title>` takes the most recent of several.
        let titled = resolve(&store, &Choice::Titled("Trip".into()), None).unwrap();
        assert!(titled.is_some());
        // A new id must be free and well formed.
        assert_eq!(
            resolve(&store, &Choice::New("job-7".into()), None)
                .unwrap()
                .as_deref(),
            Some("job-7")
        );
        assert!(resolve(&store, &Choice::New("s-20261103-100000".into()), None).is_err());
        assert!(resolve(&store, &Choice::New("../x".into()), None).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

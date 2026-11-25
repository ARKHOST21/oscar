//! A terminal that goes away (an SSH connection that drops) ends the chat
//! as it always did, but Oscar first notes which session was open in which
//! folder. The next chat started in that folder says the last one was cut
//! off and how to get back to it (`/resume <id>`, `oscar -c`), instead of
//! leaving you to look for it.
//!
//! The note is `hangups.json` in the Oscar home: one entry per folder, used
//! once. The session is looked up when the terminal goes (the one most
//! recently written in that folder), not at the next start, when the new
//! chat already has a session of its own.

use crate::Cfg;
use oscar_state::{SessionQuery, Store};
use std::collections::BTreeMap;
use std::path::Path;

const FILE: &str = "hangups.json";
/// A note older than this is dropped silently.
const KEEP_DAYS: i64 = 7;

#[derive(Clone, Debug, PartialEq)]
struct Cut {
    session: String,
    /// RFC 3339.
    at: String,
}

/// `{"<folder>": {"session": "…", "at": "…"}}`.
fn load(home: &Path) -> BTreeMap<String, Cut> {
    let Some(serde_json::Value::Object(map)) = std::fs::read_to_string(home.join(FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
    else {
        return BTreeMap::new();
    };
    map.into_iter()
        .filter_map(|(folder, cut)| {
            let field = |k: &str| cut.get(k).and_then(|v| v.as_str()).map(str::to_string);
            Some((
                folder,
                Cut {
                    session: field("session")?,
                    at: field("at")?,
                },
            ))
        })
        .collect()
}

fn save(home: &Path, cuts: &BTreeMap<String, Cut>) {
    let path = home.join(FILE);
    if cuts.is_empty() {
        let _ = std::fs::remove_file(path);
        return;
    }
    let map: serde_json::Map<String, serde_json::Value> = cuts
        .iter()
        .map(|(folder, cut)| {
            (
                folder.clone(),
                serde_json::json!({"session": cut.session, "at": cut.at}),
            )
        })
        .collect();
    if let Ok(text) = serde_json::to_string_pretty(&map) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Note this folder's latest terminal session as cut off.
fn record(home: &Path, db: &Path, workspace: &Path) {
    let workspace = workspace.display().to_string();
    let Ok(store) = Store::open(db) else {
        return;
    };
    let Ok(Some(session)) = store.latest_session(&SessionQuery {
        workspace: Some(&workspace),
        origin: Some("terminal"),
        ..Default::default()
    }) else {
        return;
    };
    let mut cuts = load(home);
    cuts.insert(
        workspace,
        Cut {
            session: session.id,
            at: chrono::Utc::now().to_rfc3339(),
        },
    );
    save(home, &cuts);
}

/// The chat's terminal is gone (its input ended without a quit): note the
/// session, as a hang-up does.
pub fn lost(cfg: &Cfg) {
    record(&cfg.home, &cfg.db, &cfg.workspace);
}

/// While a chat runs: when the terminal hangs up (SIGHUP), note the
/// session, then end as the hang-up would have (128 + 1). Nothing is
/// written to the terminal: it is gone.
pub fn watch(cfg: &Cfg) {
    use tokio::signal::unix::{SignalKind, signal};
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    let Ok(mut hangup) = signal(SignalKind::hangup()) else {
        return;
    };
    let (home, db, workspace) = (cfg.home.clone(), cfg.db.clone(), cfg.workspace.clone());
    runtime.spawn(async move {
        if hangup.recv().await.is_some() {
            record(&home, &db, &workspace);
            oscar_tools::jail::remove_scratch();
            std::process::exit(129);
        }
    });
}

/// At the start of a chat in `session`: when the last chat in this folder
/// was cut off by its terminal, say so and how to get back to it (once).
/// `fresh`: the chat started a new session (`-c` and `-r` did not pick
/// one); a chat that resumed the cut-off session just clears the note.
pub fn notice(cfg: &Cfg, session: &str, fresh: bool) -> Option<String> {
    notice_at(&cfg.home, &cfg.db, &cfg.workspace, session, fresh)
}

fn notice_at(
    home: &Path,
    db: &Path,
    workspace: &Path,
    session: &str,
    fresh: bool,
) -> Option<String> {
    let workspace = workspace.display().to_string();
    let mut cuts = load(home);
    let cut = cuts.remove(&workspace)?;
    save(home, &cuts);
    if !fresh || cut.session == session {
        return None;
    }
    let at = chrono::DateTime::parse_from_rfc3339(&cut.at).ok()?;
    if chrono::Utc::now() - at.with_timezone(&chrono::Utc) > chrono::Duration::days(KEEP_DAYS) {
        return None;
    }
    let info = Store::open(db).ok()?.session_info(&cut.session).ok()??;
    let label = info
        .title
        .or(info.first_prompt)
        .map(|t| t.chars().take(60).collect::<String>())
        .unwrap_or_else(|| "untitled".into());
    Some(format!(
        "Your last chat here was cut off when its terminal closed ({}, “{}”). /resume {} \
         takes it up where it stopped; `oscar -c` starts there next time.",
        crate::sessions_cmd::ago(&cut.at),
        crate::visible_inline(&label),
        cut.session
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cut_off_chat_is_named_once_at_the_next_fresh_start_here() {
        let home = oscar_testkit::TempDir::new("hangup");
        let home = home.path();
        let db = home.join("oscar.db");
        let here = home.join("project");
        let other = home.join("other");
        let workspace = here.display().to_string();
        {
            let store = Store::open(&db).unwrap();
            store
                .create_session_with_id("s-old", "m", &workspace)
                .unwrap();
            store
                .set_session_title("s-old", Some("fix the deploy"))
                .unwrap();
            store
                .append("s-old", &oscar_core::Message::user("fix the deploy"))
                .unwrap();
        }
        let notice =
            |place: &Path, session: &str, fresh: bool| notice_at(home, &db, place, session, fresh);
        // Nothing noted: nothing said.
        assert_eq!(notice(&here, "s-new", true), None);
        record(home, &db, &here);
        assert_eq!(load(home)[&workspace].session, "s-old");
        // Another folder hears nothing, and leaves this one's note.
        assert_eq!(notice(&other, "s-x", true), None);
        // The next fresh chat here: named, with the way back.
        let said = notice(&here, "s-new", true).unwrap();
        assert!(said.contains("“fix the deploy”"), "{said}");
        assert!(said.contains("/resume s-old"), "{said}");
        assert!(said.contains("oscar -c"), "{said}");
        // Once.
        assert_eq!(notice(&here, "s-newer", true), None);
        assert!(!home.join(FILE).exists());
        // Resuming it (`oscar -c`) clears the note without a word.
        record(home, &db, &here);
        assert_eq!(notice(&here, "s-old", false), None);
        assert!(load(home).is_empty());
    }
}

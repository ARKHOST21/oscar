//! Schema version 11: a job's own switch for priority processing
//! (`jobs.fast`) — the migration from a version 10 database, and how the
//! setting is stored.

use oscar_state::{JobSettings, NewJob, Store};

fn db(tag: &str) -> oscar_testkit::TempPath {
    oscar_testkit::TempPath::new(&format!("state-v11-{tag}"), "oscar.db")
}

fn columns(path: &std::path::Path, table: &str) -> Vec<String> {
    let conn = rusqlite::Connection::open(path).unwrap();
    let mut stmt = conn
        .prepare(&format!("SELECT name FROM pragma_table_info('{table}')"))
        .unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

fn job(id: &str) -> NewJob {
    NewJob {
        id: id.into(),
        name: format!("Job {id}"),
        prompt: "p".into(),
        schedule: "every 1h".into(),
        origin: None,
        deliver: None,
        next_run: Some(1_000),
        max_runs: None,
        catch_up: true,
        enabled: true,
        created_session: None,
    }
}

/// Turn a fresh database into what Oscar with schema 10 left: no
/// `jobs.fast`, version 10 recorded, a job with settings of its own.
fn as_version_10(path: &std::path::Path) {
    let store = Store::open(path).unwrap();
    let settings = JobSettings {
        reasoning: Some("low".into()),
        wrap: Some(false),
        ..Default::default()
    };
    store.insert_job_with(&job("j10"), &settings).unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "ALTER TABLE jobs DROP COLUMN fast; UPDATE schema_version SET version = 10;",
    )
    .unwrap();
    assert!(!columns(path, "jobs").contains(&"fast".to_string()));
}

#[test]
fn a_version_10_database_is_migrated_and_keeps_its_jobs() {
    let path = db("migrate");
    as_version_10(&path);
    let store = Store::open(&path).unwrap();
    const { assert!(oscar_state::SCHEMA_VERSION >= 11) };
    assert_eq!(store.schema_version().unwrap(), oscar_state::SCHEMA_VERSION);
    assert!(columns(&path, "jobs").contains(&"fast".to_string()));
    // The old job keeps its settings and follows `fast_mode`.
    let old = store.job("j10").unwrap().unwrap();
    assert_eq!(old.settings.reasoning.as_deref(), Some("low"));
    assert_eq!(old.settings.wrap, Some(false));
    assert_eq!(old.settings.fast, None);
    // Opening again changes nothing.
    drop(store);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), oscar_state::SCHEMA_VERSION);
    assert_eq!(store.job("j10").unwrap().unwrap().settings.fast, None);
}

#[test]
fn a_jobs_fast_switch_is_stored_on_off_and_unset() {
    let store = Store::in_memory().unwrap();
    for (id, fast) in [("off", Some(false)), ("on", Some(true)), ("unset", None)] {
        let settings = JobSettings {
            fast,
            ..Default::default()
        };
        store.insert_job_with(&job(id), &settings).unwrap();
        assert_eq!(store.job(id).unwrap().unwrap().settings.fast, fast, "{id}");
    }
    // Changed, and cleared again; the other settings stay.
    let mut stored = store.job("off").unwrap().unwrap();
    stored.settings.fast = Some(true);
    stored.settings.reasoning = Some("high".into());
    store.update_job(&stored).unwrap();
    let back = store.job("off").unwrap().unwrap();
    assert_eq!(back.settings.fast, Some(true));
    assert_eq!(back.settings.reasoning.as_deref(), Some("high"));
    stored.settings.fast = None;
    store.update_job(&stored).unwrap();
    let back = store.job("off").unwrap().unwrap();
    assert_eq!(back.settings.fast, None);
    assert!(!back.settings.is_default(), "reasoning is still its own");
    // Every list of jobs reads the column too.
    let listed = store.jobs().unwrap();
    assert_eq!(listed.len(), 3);
    assert!(listed.iter().any(|j| j.settings.fast == Some(true)));
}

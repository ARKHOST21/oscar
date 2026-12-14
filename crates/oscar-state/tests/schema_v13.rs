//! Schema version 13: how each turn ended (`turns`) — the migration from a
//! version 12 database, what a session's writer keeps when a turn ends,
//! and what `Store::insights` tells from it.

use oscar_core::{Message, Recorder, TurnRecord, Usage};
use oscar_state::{SessionWriter, Store};
use std::sync::{Arc, Mutex};

fn db(tag: &str) -> oscar_testkit::TempPath {
    oscar_testkit::TempPath::new(&format!("state-v13-{tag}"), "oscar.db")
}

fn turn(end: &'static str, model: &str, seconds: f64) -> TurnRecord {
    TurnRecord {
        end,
        error: (end != TurnRecord::ANSWERED && end != TurnRecord::AT_LIMIT)
            .then(|| format!("{end}: what went wrong")),
        model: model.into(),
        seconds,
        model_calls: 3,
        tool_calls: 2,
        compactions: 0,
        redirects: 0,
        usage: Usage {
            prompt_tokens: 1_000,
            completion_tokens: 100,
            cached_tokens: 400,
            ..Usage::default()
        },
    }
}

#[test]
fn a_version_12_database_gains_the_turns_and_keeps_its_sessions() {
    let path = db("migrate");
    let store = Store::open(&path).unwrap();
    let session = store.create_session("m", "/w").unwrap();
    store.append(&session, &Message::user("hello")).unwrap();
    drop(store);
    let conn = rusqlite::Connection::open(&path).unwrap();
    conn.execute_batch("DROP TABLE turns; UPDATE schema_version SET version = 12;")
        .unwrap();
    drop(conn);

    let store = Store::open(&path).unwrap();
    const { assert!(oscar_state::SCHEMA_VERSION >= 13) };
    assert_eq!(store.schema_version().unwrap(), oscar_state::SCHEMA_VERSION);
    assert_eq!(store.messages(&session).unwrap().len(), 1);
    store
        .record_turn_end(&session, &turn(TurnRecord::ANSWERED, "m", 2.0), "1.2.3")
        .unwrap();
    drop(store);
    // Opening again changes nothing and keeps the row.
    let store = Store::open(&path).unwrap();
    let turns = store.insights("2000-01-01").unwrap().turns;
    assert_eq!(turns.len(), 1);
    assert_eq!((turns[0].turns, turns[0].version.as_str()), (1, "1.2.3"));
}

#[test]
fn a_session_s_writer_keeps_every_end_and_counts_what_a_failed_turn_spent() {
    let store = Arc::new(Mutex::new(Store::in_memory().unwrap()));
    let session = store.lock().unwrap().create_session("m", "/w").unwrap();
    let writer = SessionWriter::new(store.clone(), session.clone());

    // An answered turn: its row, and no usage (its caller counts that from
    // the outcome it got).
    writer.turn_ended(&turn(TurnRecord::ANSWERED, "m", 1.0));
    let usage_rows = |store: &Arc<Mutex<Store>>| -> i64 {
        let store = store.lock().unwrap();
        store
            .insights("2000-01-01")
            .unwrap()
            .by_model
            .iter()
            .map(|m| m.turns as i64)
            .sum()
    };
    assert_eq!(usage_rows(&store), 0);

    // A failed one: nobody else can count it, so its usage is kept too.
    writer.turn_ended(&turn("provider_error", "m", 4.0));
    assert_eq!(usage_rows(&store), 1);
    let insights = store.lock().unwrap().insights("2000-01-01").unwrap();
    assert_eq!(insights.by_model[0].prompt_tokens, 1_000);
    assert_eq!(insights.by_model[0].completion_tokens, 100);

    // A failed turn that spent nothing (stopped before the first reply)
    // leaves no empty usage row.
    let mut nothing = turn("stopped", "m", 0.5);
    nothing.usage = Usage::default();
    writer.turn_ended(&nothing);
    assert_eq!(usage_rows(&store), 1);

    let turns = store.lock().unwrap().insights("2000-01-01").unwrap().turns;
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].turns, 3);
    assert_eq!(turns[0].version, env!("CARGO_PKG_VERSION"));
    // Deleting the session takes its turns with it.
    store.lock().unwrap().delete_session(&session).unwrap();
    assert!(
        store
            .lock()
            .unwrap()
            .insights("2000-01-01")
            .unwrap()
            .turns
            .is_empty()
    );
}

#[test]
fn insights_tell_how_turns_ended_by_model_and_version() {
    let store = Store::in_memory().unwrap();
    let session = store.create_session("m", "/w").unwrap();
    for seconds in [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 100.0] {
        store
            .record_turn_end(
                &session,
                &turn(TurnRecord::ANSWERED, "big", seconds),
                "2.0.0",
            )
            .unwrap();
    }
    let mut redirected = turn("stopped", "big", 50.0);
    redirected.redirects = 2;
    redirected.compactions = 1;
    store
        .record_turn_end(&session, &redirected, "2.0.0")
        .unwrap();
    store
        .record_turn_end(&session, &turn("loop_guard", "big", 60.0), "2.0.0")
        .unwrap();
    // Another version of Oscar, and another model: rows of their own.
    store
        .record_turn_end(&session, &turn(TurnRecord::ANSWERED, "big", 1.0), "1.9.0")
        .unwrap();
    store
        .record_turn_end(&session, &turn("provider_error", "small", 1.0), "2.0.0")
        .unwrap();

    let turns = store.insights("2000-01-01").unwrap().turns;
    assert_eq!(turns.len(), 3);
    let big = &turns[0];
    assert_eq!((big.model.as_str(), big.version.as_str()), ("big", "2.0.0"));
    assert_eq!(big.turns, 12);
    assert_eq!(
        big.outcomes,
        vec![
            ("answered".to_string(), 10),
            ("loop_guard".to_string(), 1),
            ("stopped".to_string(), 1)
        ]
    );
    assert_eq!(big.median_seconds, 7.0);
    assert_eq!(big.p90_seconds, 60.0);
    assert_eq!(big.model_calls, 36);
    assert_eq!((big.redirected, big.compactions), (1, 1));
    assert!(
        turns
            .iter()
            .any(|t| t.model == "big" && t.version == "1.9.0")
    );
    assert!(
        turns
            .iter()
            .any(|t| t.model == "small" && t.outcomes == vec![("provider_error".to_string(), 1)])
    );
    // Nothing before the window.
    assert!(store.insights("2999-01-01").unwrap().turns.is_empty());
}

#[test]
fn a_long_error_is_kept_short_and_without_secrets() {
    let store = Store::in_memory().unwrap();
    let session = store.create_session("m", "/w").unwrap();
    let mut failed = turn("provider_error", "m", 1.0);
    failed.error = Some(format!(
        "refused: Authorization: Bearer sk-ant-api03-{} {}",
        "A".repeat(40),
        "é".repeat(2_000)
    ));
    store.record_turn_end(&session, &failed, "1.0.0").unwrap();
    let ends = store.turn_ends(&session).unwrap();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].0, "provider_error");
    let kept = ends[0].1.as_deref().unwrap();
    assert!(kept.chars().count() <= 301, "{}", kept.chars().count());
    assert!(kept.ends_with('…'));
    assert!(!kept.contains("sk-ant-api03-AAAA"), "{kept}");
}

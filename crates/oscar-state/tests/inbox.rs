//! Schema version 12: the inbox. Job runs filed there stay unread until
//! read, can be marked unread again or taken out, survive the pruning of
//! old runs while unread, and a version 11 database gains the columns
//! with its runs intact.

use oscar_state::{NewJob, RunFinish, Store};

fn db(tag: &str) -> oscar_testkit::TempPath {
    oscar_testkit::TempPath::new(&format!("state-inbox-{tag}"), "oscar.db")
}

fn job(store: &Store, id: &str, deliver: &str) {
    store
        .insert_job(&NewJob {
            id: id.into(),
            name: format!("Job {id}"),
            prompt: "p".into(),
            schedule: "every 1h".into(),
            origin: None,
            deliver: Some(deliver.into()),
            next_run: Some(1_000),
            max_runs: None,
            catch_up: true,
            enabled: true,
            created_session: None,
        })
        .unwrap();
}

/// Claim `job`'s next run at `at` (the job moves on by one).
fn claim(store: &Store, job: &str, at: i64) -> i64 {
    let due = store.job(job).unwrap().unwrap().next_run.unwrap();
    store
        .claim_job_run(job, due, Some(due + 1), at, &format!("cron-{job}-{at}"))
        .unwrap()
        .unwrap()
}

/// One finished run of `job` at `at`, filed in the inbox or not.
fn run(store: &Store, job: &str, at: i64, output: &str, inbox: bool) -> i64 {
    let id = claim(store, job, at);
    store
        .finish_job_run(
            id,
            job,
            at + 5,
            &RunFinish {
                status: "ok".into(),
                output: output.into(),
                delivery: "none".into(),
                inbox,
                ..Default::default()
            },
        )
        .unwrap();
    id
}

#[test]
fn filed_runs_are_unread_until_read_and_can_be_taken_out() {
    let store = Store::in_memory().unwrap();
    job(&store, "j1", "inbox");
    let quiet = run(&store, "j1", 100, "not filed", false);
    let first = run(&store, "j1", 200, "Disk at 81%", true);
    let second = run(&store, "j1", 300, "All backups ran", true);

    let items = store.inbox(10, false).unwrap();
    let ids: Vec<i64> = items.iter().map(|i| i.run.id).collect();
    assert_eq!(ids, vec![second, first], "newest first, only filed runs");
    assert_eq!(items[0].job_name.as_deref(), Some("Job j1"));
    assert!(items.iter().all(|i| i.unread()));
    assert_eq!(store.inbox_unread().unwrap(), 2);
    assert!(store.inbox_item(quiet).unwrap().is_none());

    assert!(store.mark_inbox_read(first, true, 400).unwrap());
    assert_eq!(store.inbox_unread().unwrap(), 1);
    let unread: Vec<i64> = store
        .inbox(10, true)
        .unwrap()
        .iter()
        .map(|i| i.run.id)
        .collect();
    assert_eq!(unread, vec![second]);
    assert_eq!(
        store.inbox_item(first).unwrap().unwrap().run.read_at,
        Some(400)
    );
    assert!(store.mark_inbox_read(first, false, 500).unwrap());
    assert_eq!(store.inbox_unread().unwrap(), 2, "unread again");
    assert_eq!(store.mark_inbox_all_read(600).unwrap(), 2);
    assert_eq!(store.inbox_unread().unwrap(), 0);

    assert!(store.remove_from_inbox(second).unwrap());
    assert!(store.inbox_item(second).unwrap().is_none());
    assert_eq!(
        store.job_run(second).unwrap().unwrap().output,
        "All backups ran",
        "the job's history keeps it"
    );
    assert!(!store.remove_from_inbox(second).unwrap(), "not there twice");
    assert!(
        !store.mark_inbox_read(quiet, true, 700).unwrap(),
        "never filed"
    );
}

#[test]
fn unread_results_outlive_the_pruning_of_old_runs() {
    let store = Store::in_memory().unwrap();
    job(&store, "busy", "inbox");
    let kept = oscar_state::jobs::RUNS_KEPT_PER_JOB;
    let unread_first = run(&store, "busy", 10, "the first, unread", true);
    let read_early = run(&store, "busy", 20, "read early", true);
    store.mark_inbox_read(read_early, true, 25).unwrap();
    for i in 0..kept + 5 {
        run(&store, "busy", 100 + i * 10, "quiet", false);
    }
    assert!(
        store.inbox_item(unread_first).unwrap().is_some(),
        "unread: kept past the newest {kept}"
    );
    assert!(
        store.job_run(read_early).unwrap().is_none(),
        "read: pruned like any old run"
    );
    // Read now, it goes with the next prune.
    store.mark_inbox_read(unread_first, true, 2_000).unwrap();
    run(&store, "busy", 5_000, "quiet", false);
    assert!(store.job_run(unread_first).unwrap().is_none());
}

#[test]
fn a_stored_deliver_names_the_inbox_among_chats() {
    assert!(oscar_state::delivers_to_inbox("inbox"));
    assert!(oscar_state::delivers_to_inbox("telegram:5, Inbox"));
    assert!(!oscar_state::delivers_to_inbox("telegram:5,all"));
    assert!(!oscar_state::delivers_to_inbox("inboxes:1"));
}

#[test]
fn a_run_cut_off_by_a_dead_process_is_filed_when_its_job_delivers_there() {
    let store = Store::in_memory().unwrap();
    job(&store, "j2", "inbox,telegram:5");
    let id = claim(&store, "j2", 100);
    let cut = store.interrupt_stale_runs(200, "Oscar stopped").unwrap();
    assert_eq!(cut[0].id, id);
    assert!(cut[0].inbox && cut[0].read_at.is_none());
    assert_eq!(store.inbox_unread().unwrap(), 1);
}

/// What Oscar 11 left: no inbox columns or index, version 11 recorded, a
/// run written the version 11 way.
fn as_version_11(path: &std::path::Path) {
    drop(Store::open(path).unwrap());
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(
        "DROP INDEX job_runs_inbox;
         ALTER TABLE job_runs DROP COLUMN inbox;
         ALTER TABLE job_runs DROP COLUMN read_at;
         UPDATE schema_version SET version = 11;
         INSERT INTO jobs (id, name, prompt, schedule, deliver, next_run, created_at, updated_at)
           VALUES ('j11', 'Old report', 'p', 'every 1h', 'telegram:5', 100, '2026-01-01', '2026-01-01');
         INSERT INTO job_runs (job_id, started_at, status, output, delivery)
           VALUES ('j11', 50, 'ok', 'all quiet', 'sent');",
    )
    .unwrap();
}

#[test]
fn a_version_11_database_gains_the_inbox_and_keeps_its_runs() {
    let path = db("migrate");
    as_version_11(&path);
    let store = Store::open(&path).unwrap();
    assert_eq!(store.schema_version().unwrap(), oscar_state::SCHEMA_VERSION);
    let run = &store.job_runs(Some("j11"), 5).unwrap()[0];
    assert_eq!(run.output, "all quiet");
    assert!(
        !run.inbox && run.read_at.is_none(),
        "an old run is not filed"
    );
    assert_eq!(store.inbox_unread().unwrap(), 0);
    let filed = self::run(&store, "j11", 300, "new", true);
    assert_eq!(store.inbox(5, true).unwrap()[0].run.id, filed);
    drop(store);
    // Opening again changes nothing.
    let store = Store::open(&path).unwrap();
    assert_eq!(store.inbox_unread().unwrap(), 1);
}

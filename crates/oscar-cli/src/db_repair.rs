//! The databases' health: `oscar doctor` runs SQLite's `PRAGMA
//! quick_check` on the session database (`oscar.db`) and the gateway's
//! (`gateway.db`); `oscar sessions repair` rebuilds a damaged one.
//!
//! A repair never loses the original:
//! 1. the database file (and its `-wal` / `-shm`) is copied as it is to
//!    `<name>.backup-<time>` first;
//! 2. what can still be read is copied into a fresh file: `VACUUM INTO`
//!    when SQLite can read every page, else table by table, row by row,
//!    skipping what cannot be read (indexes and the search index are
//!    rebuilt from the rows);
//! 3. the fresh file passes `quick_check`, then takes the database's
//!    place; the damaged one is kept as `<name>.damaged-<time>` (with its
//!    `-wal` / `-shm`), never deleted.
//!
//! `--dry-run` checks and counts what is readable, writing nothing. A
//! repair is refused while this home's gateway runs (stop it, and close
//! the chats, first).

use anyhow::{Result, anyhow, bail};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};

/// `oscar sessions repair`.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct RepairArgs {
    /// Check and say what would be done; write nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// Which database: state (oscar.db), gateway (gateway.db) or all.
    #[arg(long, value_enum, default_value = "all")]
    pub db: Which,
    /// Rebuild even when the check finds nothing wrong.
    #[arg(long)]
    pub force: bool,
}

#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Which {
    State,
    Gateway,
    #[default]
    All,
}

/// The databases of `home` that exist: (label, path).
pub fn databases(home: &Path, which: Which) -> Vec<(&'static str, PathBuf)> {
    let mut out = Vec::new();
    if matches!(which, Which::State | Which::All) {
        out.push(("oscar.db", home.join("oscar.db")));
    }
    if matches!(which, Which::Gateway | Which::All) {
        out.push(("gateway.db", home.join("gateway.db")));
    }
    out.retain(|(_, p)| p.is_file());
    out
}

/// `PRAGMA quick_check` on `db`, read-only: `Ok(())` when it says `ok`,
/// else what it found (the first lines).
pub fn quick_check(db: &Path) -> Result<(), String> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| format!("cannot open: {e}"))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
    check_conn(&conn)
}

fn check_conn(conn: &Connection) -> Result<(), String> {
    let mut stmt = conn
        .prepare("PRAGMA quick_check(20)")
        .map_err(|e| e.to_string())?;
    let rows: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    if rows.len() == 1 && rows[0] == "ok" {
        Ok(())
    } else {
        Err(rows.into_iter().take(3).collect::<Vec<_>>().join("; "))
    }
}

/// `oscar doctor`: one line per database.
pub fn doctor_lines(home: &Path) -> Vec<(&'static str, String)> {
    databases(home, Which::All)
        .into_iter()
        .map(|(label, path)| {
            let line = match quick_check(&path) {
                Ok(()) => format!("{label} ok (quick_check)"),
                Err(why) => format!(
                    "{label} DAMAGED: {why} — `oscar sessions repair --dry-run` shows what a \
                     repair would keep"
                ),
            };
            ("integrity", line)
        })
        .collect()
}

/// `oscar sessions repair`.
pub fn run(home: &Path, args: RepairArgs) -> Result<()> {
    let found = databases(home, args.db);
    if found.is_empty() {
        println!("No database to check in {}.", home.display());
        return Ok(());
    }
    if !args.dry_run && !crate::ops::running_gateways(home).is_empty() {
        bail!(
            "this home's gateway is running: stop it first (`oscar gateway stop`), and close the \
             chats, so nothing writes to the database during the repair"
        );
    }
    for (label, path) in found {
        let health = quick_check(&path);
        match (&health, args.force) {
            (Ok(()), false) => {
                println!("{label}: ok (quick_check) — nothing to repair");
                continue;
            }
            (Ok(()), true) => println!("{label}: ok (quick_check); rebuilding anyway (--force)"),
            (Err(why), _) => println!("{label}: damaged: {why}"),
        }
        if args.dry_run {
            for line in survey(&path)? {
                println!("  {line}");
            }
            let stamp = stamp();
            println!(
                "  would copy it to {} first, rebuild it from what is readable, and keep the \
                 damaged file as {}",
                sibling(&path, "backup", &stamp).display(),
                sibling(&path, "damaged", &stamp).display()
            );
            continue;
        }
        let report = repair(&path)?;
        println!("  backup (as it was): {}", report.backup.display());
        println!("  kept (damaged):     {}", report.kept.display());
        println!(
            "  rebuilt by {}: {} row(s) in {} table(s){}",
            report.method,
            report.rows,
            report.tables,
            if report.skipped.is_empty() {
                String::new()
            } else {
                format!("; unreadable: {}", report.skipped.join(", "))
            }
        );
    }
    Ok(())
}

/// What a repair did.
#[derive(Debug)]
pub struct Report {
    pub backup: PathBuf,
    pub kept: PathBuf,
    /// `VACUUM INTO` or `row copy`.
    pub method: &'static str,
    pub tables: usize,
    pub rows: u64,
    /// Tables (or parts) that could not be read.
    pub skipped: Vec<String>,
}

/// `<file>.<what>-<stamp>` beside `db`.
fn sibling(db: &Path, what: &str, stamp: &str) -> PathBuf {
    let name = db
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "db".into());
    db.with_file_name(format!("{name}.{what}-{stamp}"))
}

fn stamp() -> String {
    chrono::Utc::now().format("%Y%m%d-%H%M%S").to_string()
}

/// `path` with `suffix` appended to its file name (`-wal`, `-shm`).
fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Rebuild `db` in place (see the module notes). The original is copied
/// first and kept; nothing is deleted.
pub fn repair(db: &Path) -> Result<Report> {
    let stamp = stamp();
    // 1. The file as it is, with its log.
    let backup = sibling(db, "backup", &stamp);
    std::fs::copy(db, &backup).map_err(|e| anyhow!("backup {}: {e}", backup.display()))?;
    for suffix in ["-wal", "-shm"] {
        let side = with_suffix(db, suffix);
        if side.exists() {
            std::fs::copy(&side, with_suffix(&backup, suffix))
                .map_err(|e| anyhow!("backup {}: {e}", side.display()))?;
        }
    }
    // 2. What is readable, into a fresh file.
    let fresh = sibling(db, "rebuilding", &stamp);
    let (method, tables, rows, skipped) = match vacuum_into(&backup, &fresh) {
        Ok((tables, rows)) => ("VACUUM INTO", tables, rows, Vec::new()),
        Err(why) => {
            tracing::info!("VACUUM INTO failed ({why}); copying row by row");
            let _ = std::fs::remove_file(&fresh);
            let copied = copy_rows(&backup, &fresh)?;
            ("row copy", copied.0, copied.1, copied.2)
        }
    };
    // 3. Checked, then in place; the damaged file is kept.
    if let Err(why) = quick_check(&fresh) {
        bail!(
            "the rebuilt copy {} does not pass the check ({why}); the database was left as it \
             was (backup: {})",
            fresh.display(),
            backup.display()
        );
    }
    let kept = sibling(db, "damaged", &stamp);
    std::fs::rename(db, &kept).map_err(|e| anyhow!("keep {}: {e}", kept.display()))?;
    // The old log belongs to the old file: it must not be applied to the
    // new one.
    for suffix in ["-wal", "-shm"] {
        let side = with_suffix(db, suffix);
        if side.exists() {
            std::fs::rename(&side, with_suffix(&kept, suffix))
                .map_err(|e| anyhow!("keep {}: {e}", side.display()))?;
        }
    }
    std::fs::rename(&fresh, db).map_err(|e| anyhow!("put the rebuilt file in place: {e}"))?;
    Ok(Report {
        backup,
        kept,
        method,
        tables,
        rows,
        skipped,
    })
}

/// `VACUUM INTO` from `source` (read-only) to `target`: (tables, rows).
fn vacuum_into(source: &Path, target: &Path) -> Result<(usize, u64), String> {
    let conn = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|e| e.to_string())?;
    conn.execute("VACUUM INTO ?1", [target.to_string_lossy()])
        .map_err(|e| e.to_string())?;
    let copy = Connection::open(target).map_err(|e| e.to_string())?;
    check_conn(&copy)?;
    let tables = user_tables(&copy).map_err(|e| e.to_string())?;
    let mut rows = 0u64;
    for table in &tables {
        rows += copy
            .query_row(&format!("SELECT count(*) FROM {}", quote(table)), [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap_or(0) as u64;
    }
    Ok((tables.len(), rows))
}

/// Ordinary tables (no SQLite internals, virtual tables or their shadow
/// tables).
fn user_tables(conn: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt = conn.prepare("PRAGMA table_list")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (schema, name, kind) = row?;
        if schema == "main" && kind == "table" && !name.starts_with("sqlite_") {
            out.push(name);
        }
    }
    out.sort();
    Ok(out)
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The schema of `conn` by kind: (type, name, sql), internals and shadow
/// tables left out.
fn schema(conn: &Connection) -> rusqlite::Result<Vec<(String, String, String)>> {
    let shadow: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_list")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?;
        rows.filter_map(Result::ok)
            .filter(|(_, kind)| kind == "shadow")
            .map(|(name, _)| name)
            .collect()
    };
    let mut stmt = conn.prepare(
        "SELECT type, name, sql FROM sqlite_master WHERE sql IS NOT NULL AND name NOT LIKE \
         'sqlite_%' ORDER BY rowid",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    Ok(rows
        .filter_map(Result::ok)
        .filter(|(_, name, _)| !shadow.contains(name))
        .collect())
}

/// Row by row from `source` into a new `target`: the schema first (tables,
/// indexes, virtual tables, then triggers, so the search index fills as
/// rows arrive), then each table's readable rows. (tables, rows, what was
/// skipped).
fn copy_rows(source: &Path, target: &Path) -> Result<(usize, u64, Vec<String>)> {
    let old = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let new = Connection::open(target)?;
    new.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA journal_mode = WAL;")?;
    let objects = schema(&old).map_err(|e| anyhow!("the schema cannot be read: {e}"))?;
    let mut skipped = Vec::new();
    for kind in ["table", "index", "view", "trigger"] {
        for (_, name, sql) in objects.iter().filter(|(k, _, _)| k == kind) {
            if let Err(e) = new.execute_batch(sql) {
                skipped.push(format!("{kind} {name} ({e})"));
            }
        }
    }
    let version: i64 = old
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    new.execute_batch(&format!("PRAGMA user_version = {version}"))?;

    let tables: Vec<String> = user_tables(&old).unwrap_or_else(|_| {
        objects
            .iter()
            .filter(|(k, _, sql)| k == "table" && !sql.to_ascii_uppercase().contains("VIRTUAL"))
            .map(|(_, n, _)| n.clone())
            .collect()
    });
    let mut total = 0u64;
    new.execute_batch("BEGIN")?;
    for table in &tables {
        let (rows, problem) = copy_table(&old, &new, table);
        total += rows;
        if let Some(problem) = problem {
            skipped.push(format!("part of {table} ({problem})"));
        }
    }
    // AUTOINCREMENT counters, so new ids never reuse old ones.
    if let Ok(mut stmt) = old.prepare("SELECT name, seq FROM sqlite_sequence") {
        let rows: Vec<(String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default();
        for (name, seq) in rows {
            let _ = new.execute(
                "UPDATE sqlite_sequence SET seq = max(seq, ?2) WHERE name = ?1",
                rusqlite::params![name, seq],
            );
        }
    }
    new.execute_batch("COMMIT")?;
    Ok((tables.len(), total, skipped))
}

/// Copy `table`'s readable rows: front to back until a read fails, then
/// back to front up to the same point. (rows copied, the read error).
fn copy_table(old: &Connection, new: &Connection, table: &str) -> (u64, Option<String>) {
    let columns: Vec<String> = match old.prepare(&format!("SELECT * FROM {} LIMIT 0", quote(table)))
    {
        Ok(stmt) => stmt.column_names().iter().map(|c| c.to_string()).collect(),
        Err(e) => return (0, Some(e.to_string())),
    };
    if columns.is_empty() {
        return (0, None);
    }
    let marks = vec!["?"; columns.len() + 1].join(", ");
    let names = std::iter::once("rowid".to_string())
        .chain(columns.iter().map(|c| quote(c)))
        .collect::<Vec<_>>()
        .join(", ");
    let insert = format!(
        "INSERT OR IGNORE INTO {} ({names}) VALUES ({marks})",
        quote(table)
    );
    let Ok(mut put) = new.prepare(&insert) else {
        return (0, Some("cannot write it".into()));
    };
    let mut copied = 0u64;
    let mut problem = None;
    let mut last_good: Option<i64> = None;
    for (order, bound) in [("ASC", None), ("DESC", Some(()))] {
        if order == "DESC" && problem.is_none() {
            break;
        }
        let filter = match (bound, last_good) {
            (Some(()), Some(rowid)) => format!(" WHERE rowid > {rowid}"),
            _ => String::new(),
        };
        let sql = format!(
            "SELECT rowid, {} FROM {}{filter} ORDER BY rowid {order}",
            columns
                .iter()
                .map(|c| quote(c))
                .collect::<Vec<_>>()
                .join(", "),
            quote(table)
        );
        let Ok(mut stmt) = old.prepare(&sql) else {
            problem.get_or_insert_with(|| "cannot read it".to_string());
            continue;
        };
        let Ok(mut rows) = stmt.query([]) else {
            problem.get_or_insert_with(|| "cannot read it".to_string());
            continue;
        };
        loop {
            match rows.next() {
                Ok(Some(row)) => {
                    let values: Vec<rusqlite::types::Value> = (0..=columns.len())
                        .map(|i| row.get(i).unwrap_or(rusqlite::types::Value::Null))
                        .collect();
                    if order == "ASC" {
                        last_good = row.get::<_, i64>(0).ok().or(last_good);
                    }
                    if put.execute(rusqlite::params_from_iter(values)).unwrap_or(0) > 0 {
                        copied += 1;
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    problem.get_or_insert_with(|| e.to_string());
                    break;
                }
            }
        }
    }
    (copied, problem)
}

/// For `--dry-run`: each table and how many of its rows can be read.
fn survey(db: &Path) -> Result<Vec<String>> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tables = match user_tables(&conn) {
        Ok(t) => t,
        Err(e) => return Ok(vec![format!("the table list cannot be read: {e}")]),
    };
    let mut lines = Vec::new();
    for table in tables {
        let line = match conn.prepare(&format!("SELECT rowid FROM {}", quote(&table))) {
            Ok(mut stmt) => match stmt.query([]) {
                Ok(mut rows) => {
                    let mut n = 0u64;
                    let mut error = None;
                    loop {
                        match rows.next() {
                            Ok(Some(_)) => n += 1,
                            Ok(None) => break,
                            Err(e) => {
                                error = Some(e.to_string());
                                break;
                            }
                        }
                    }
                    match error {
                        None => format!("{table}: {n} row(s) readable"),
                        Some(e) => format!("{table}: {n} row(s) readable before an error ({e})"),
                    }
                }
                Err(e) => format!("{table}: unreadable ({e})"),
            },
            Err(e) => format!("{table}: unreadable ({e})"),
        };
        lines.push(line);
    }
    Ok(lines)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session database made by the real store, with messages.
    fn store_with_messages(dir: &Path) -> PathBuf {
        let db = dir.join("oscar.db");
        let store = oscar_state::Store::open(&db).unwrap();
        let session = store.create_session("m", "/w").unwrap();
        for i in 0..50 {
            store
                .append(
                    &session,
                    &oscar_core::Message::user(format!("hello number {i} zebra")),
                )
                .unwrap();
        }
        drop(store);
        db
    }

    #[test]
    fn a_healthy_database_passes_and_doctor_says_so() {
        let dir = oscar_testkit::TempDir::new("db-ok");
        let db = store_with_messages(dir.path());
        assert_eq!(quick_check(&db), Ok(()));
        let lines = doctor_lines(dir.path());
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].1.contains("oscar.db ok"), "{lines:?}");
    }

    #[test]
    fn a_forced_repair_keeps_everything_and_the_original() {
        let dir = oscar_testkit::TempDir::new("db-force");
        let db = store_with_messages(dir.path());
        let report = repair(&db).unwrap();
        assert_eq!(report.method, "VACUUM INTO");
        assert!(report.backup.exists() && report.kept.exists());
        let store = oscar_state::Store::open(&db).unwrap();
        let sessions = store.list_sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        assert_eq!(store.messages(&sessions[0].0).unwrap().len(), 50);
    }

    #[test]
    fn rows_are_copied_one_by_one_and_the_search_index_rebuilt() {
        let dir = oscar_testkit::TempDir::new("db-rows");
        let db = store_with_messages(dir.path());
        let fresh = dir.path().join("fresh.db");
        let (tables, rows, skipped) = copy_rows(&db, &fresh).unwrap();
        assert!(tables >= 3, "{tables}");
        assert!(rows >= 51, "{rows}");
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(quick_check(&fresh), Ok(()));
        let conn = Connection::open(&fresh).unwrap();
        let found: i64 = conn
            .query_row(
                "SELECT count(*) FROM messages_fts WHERE messages_fts MATCH 'zebra'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(found, 50, "the search index is rebuilt from the rows");
        // The store opens it as its own.
        drop(conn);
        let store = oscar_state::Store::open(&fresh).unwrap();
        assert_eq!(store.list_sessions().unwrap().len(), 1);
    }

    #[test]
    fn a_damaged_database_is_rebuilt_from_what_is_readable() {
        let dir = oscar_testkit::TempDir::new("db-damaged");
        let db = dir.path().join("gateway.db");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "PRAGMA page_size = 4096; PRAGMA journal_mode = DELETE;
                 CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT NOT NULL);
                 CREATE INDEX notes_body ON notes(body);",
            )
            .unwrap();
            let tx = conn.unchecked_transaction().unwrap();
            for i in 0..3000 {
                tx.execute(
                    "INSERT INTO notes (id, body) VALUES (?1, ?2)",
                    rusqlite::params![i, format!("{i:05} {}", "x".repeat(100))],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        // Damage one page holding rows, in the middle of the table.
        let rowid_page: i64 = {
            let conn = Connection::open(&db).unwrap();
            let total: i64 = conn
                .query_row("PRAGMA page_count", [], |r| r.get(0))
                .unwrap();
            total / 4
        };
        let mut bytes = std::fs::read(&db).unwrap();
        let start = (rowid_page as usize - 1) * 4096;
        for b in &mut bytes[start..start + 4096] {
            *b = 0xA5;
        }
        std::fs::write(&db, &bytes).unwrap();
        assert!(quick_check(&db).is_err(), "the damage is seen");
        let doctor = doctor_lines(dir.path());
        assert!(doctor[0].1.contains("gateway.db DAMAGED"), "{doctor:?}");

        let original = std::fs::read(&db).unwrap();
        let report = repair(&db).unwrap();
        assert_eq!(report.method, "row copy", "{report:?}");
        assert!(
            report.rows > 2000 && report.rows < 3000,
            "most rows are kept: {report:?}"
        );
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.starts_with("part of notes")),
            "{report:?}"
        );
        assert_eq!(
            std::fs::read(&report.backup).unwrap(),
            original,
            "backed up first"
        );
        assert_eq!(
            std::fs::read(&report.kept).unwrap(),
            original,
            "the damaged file is kept as it was"
        );
        assert_eq!(quick_check(&db), Ok(()), "the rebuilt file is sound");
        let conn = Connection::open(&db).unwrap();
        let last: String = conn
            .query_row("SELECT body FROM notes WHERE id = 2999", [], |r| r.get(0))
            .unwrap();
        assert!(last.starts_with("02999"), "rows after the damage are kept");
    }

    #[test]
    fn a_dry_run_writes_nothing() {
        let dir = oscar_testkit::TempDir::new("db-dry");
        let db = store_with_messages(dir.path());
        let before = std::fs::read(&db).unwrap();
        run(
            dir.path(),
            RepairArgs {
                dry_run: true,
                force: true,
                db: Which::All,
            },
        )
        .unwrap();
        // The file is as it was, and no backup or copy was made (SQLite's
        // own -wal/-shm beside it come and go with any reader).
        assert_eq!(std::fs::read(&db).unwrap(), before);
        let made: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| {
                n.contains(".backup-") || n.contains(".damaged-") || n.contains(".rebuilding-")
            })
            .collect();
        assert!(made.is_empty(), "{made:?}");
        let lines = survey(&dir.path().join("oscar.db")).unwrap();
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with("messages: 50 row(s) readable")),
            "{lines:?}"
        );
    }
}

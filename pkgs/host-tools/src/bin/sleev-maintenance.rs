//! Trim old Sleev data between requests. Never open an absent database or
//! convert its storage format here: that requires the offline migration.
use anyhow::{Result, ensure};
use rusqlite::{
    Connection, Error, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior,
};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, SystemTime},
};

const DAY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, PartialEq)]
enum Schedule {
    Wait,
    Idle,
    Overdue,
}

// The first successful conversion starts the clock. Missed timer events,
// partial runs and busy checks never move the deadline.
fn schedule(state: &Path, now: SystemTime) -> Result<Schedule> {
    let converted = state.join("verified").metadata()?.modified()?;
    let last = match state.join("last-success").metadata() {
        Ok(file) => converted.max(file.modified()?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => converted,
        Err(e) => return Err(e.into()),
    };
    let age = now.duration_since(last)?;
    if age < DAY {
        return Ok(Schedule::Wait);
    }
    if age < 7 * DAY {
        return Ok(Schedule::Idle);
    }
    if !state.join("overdue").try_exists()? {
        eprintln!(
            "<4>Sleev maintenance overdue after seven days; waiting for a quiet gateway even if T3 has work"
        );
        fs::File::create_new(state.join("overdue"))?;
    }
    Ok(Schedule::Overdue)
}

fn completed(state: &Path) -> Result<()> {
    let warning = state.join("overdue");
    if warning.try_exists()? {
        fs::remove_file(warning)?;
    }
    fs::write(state.join("last-success"), "ok\n")?;
    Ok(())
}

const SCHEMAS: [&str; 2] = [
    "9fbeb1e68d4a37af5f6973b7ad368ffb47c382e4db1f57f51bc6c50c27338082",
    "d717abd025723b63efcedf420f126d8ae12464dcadf2511c48c0e0c9208b00ec",
];

fn number(db: &Connection, sql: &str) -> rusqlite::Result<i64> {
    db.query_row(sql, [], |row| row.get(0))
}

fn check_schema(db: &Connection) -> Result<()> {
    let mut sha = Sha256::new();
    let mut query =
        db.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")?;
    for sql in query.query_map([], |r| r.get::<_, String>(0))? {
        sha.update(sql?.as_bytes());
        sha.update([0]);
    }
    let digest = format!("{:x}", sha.finalize());
    ensure!(
        SCHEMAS.contains(&digest.as_str()),
        "unreviewed Sleev schema {digest}; refusing cleanup"
    );
    ensure!(
        number(db, "PRAGMA auto_vacuum")? == 2,
        "incremental vacuum not enabled"
    );
    ensure!(
        db.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))? == "wal",
        "expected WAL mode"
    );
    Ok(())
}

// Keep whole fork trees, including parents last written before the cutoff.
// The two high-water marks must survive because Sleev assigns MAX(seq)+1.
fn plan(db: &Connection) -> Result<()> {
    db.execute_batch("
        CREATE TEMP TABLE cutoff AS SELECT datetime('now','-30 days') AS since;
        CREATE TEMP TABLE protected(family TEXT PRIMARY KEY NOT NULL) WITHOUT ROWID;
        INSERT INTO protected SELECT family_id FROM sessions GROUP BY family_id
          HAVING count(datetime(updated_at))<>count(*) OR max(datetime(updated_at)) >= (SELECT since FROM cutoff);
        INSERT OR IGNORE INTO protected SELECT family_id FROM sessions ORDER BY seq DESC LIMIT 1;
        INSERT OR IGNORE INTO protected SELECT s.family_id FROM sessions s
          JOIN tracking_session_rollup r ON r.session_id=s.id WHERE r.last_received_at >= (SELECT since FROM cutoff);
        CREATE TEMP TABLE recent AS SELECT session_id,family_id FROM tracking
          WHERE received_at >= (SELECT since FROM cutoff) OR completed_at >= (SELECT since FROM cutoff)
             OR datetime(received_at) IS NULL;
        INSERT OR IGNORE INTO protected SELECT family_id FROM recent;
        INSERT OR IGNORE INTO protected SELECT s.family_id FROM recent r JOIN sessions s ON s.id=r.session_id;
    ")?;
    // Check before deleting any descendants. A session must fit in one write.
    let skipped = db.execute(
        "INSERT OR IGNORE INTO protected SELECT family_id FROM sessions s
         WHERE family_id NOT IN protected AND (
           EXISTS(SELECT 1 FROM messages WHERE session_id=s.id LIMIT 1 OFFSET 16384)
           OR EXISTS(SELECT 1 FROM messages WHERE session_id=s.id AND hashed_at >= (SELECT since FROM cutoff)))",
        [],
    )?;
    if skipped > 0 {
        eprintln!("<4>Keeping {skipped} expired Sleev families with oversized or recent snapshots");
    }
    db.execute_batch("
        -- SQLite assigns rowids in SELECT order. Retire descendants first so
        -- an interruption never leaves an orphaned session.
        CREATE TEMP TABLE expired AS SELECT id FROM sessions WHERE family_id NOT IN protected
          ORDER BY fork_depth DESC, seq DESC;
        CREATE TEMP TABLE old_requests(id INTEGER PRIMARY KEY);
        INSERT INTO old_requests SELECT rowid FROM tracking
          WHERE datetime(received_at) < (SELECT since FROM cutoff)
            AND (completed_at IS NULL OR datetime(completed_at) < (SELECT since FROM cutoff))
            AND seq < (SELECT max(seq) FROM tracking)
            AND (session_id IS NULL OR session_id NOT IN (SELECT id FROM sessions WHERE family_id IN protected))
            AND (family_id IS NULL OR family_id NOT IN protected);
        CREATE TEMP VIEW request_batch AS SELECT id FROM old_requests ORDER BY id LIMIT 256;
    ")?;
    Ok(())
}

#[derive(Default, Debug)]
struct Trim {
    sessions: usize,
    messages: usize,
    requests: usize,
    pages: i64,
}

#[derive(Debug, PartialEq)]
enum Step {
    More,
    Deferred,
    Complete,
}

// Never split a session's snapshot across commits.
fn remove_session(tx: &Transaction<'_>, id: &str) -> Result<usize> {
    let has_children: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sessions WHERE parent_session_id=?1)",
        [id],
        |r| r.get(0),
    )?;
    ensure!(!has_children, "session still has children");
    let messages = tx.execute("DELETE FROM messages WHERE session_id=?1", [id])?;
    ensure!(
        tx.execute("DELETE FROM sessions WHERE id=?1", [id])? == 1,
        "session missing"
    );
    Ok(messages)
}

// Check the plan after acquiring the write lock. A gateway commit since
// planning invalidates the rest of the run.
fn step(db: &mut Connection, version: i64, stats: &mut Trim) -> Result<Step> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if number(&tx, "PRAGMA data_version")? != version {
        eprintln!("Sleev database changed, deferring remaining work");
        return Ok(Step::Deferred);
    }
    let id: Option<String> = tx
        .query_row(
            "DELETE FROM expired WHERE rowid=(SELECT min(rowid) FROM expired) RETURNING id",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(id) = id {
        stats.messages += remove_session(&tx, &id)?;
        stats.sessions += 1;
    } else if number(&tx, "SELECT EXISTS(SELECT 1 FROM old_requests)")? != 0 {
        let removed = tx.execute("DELETE FROM tracking WHERE rowid IN request_batch", [])?;
        let planned = tx.execute("DELETE FROM old_requests WHERE id IN request_batch", [])?;
        ensure!(removed == planned, "tracking batch changed");
        stats.requests += removed;
    } else {
        let before = number(&tx, "PRAGMA freelist_count")?;
        if before == 0 {
            return Ok(Step::Complete);
        }
        // SQLite returns one row per page. execute_batch would stop after the first.
        {
            let mut query = tx.prepare("PRAGMA incremental_vacuum(128)")?;
            let mut rows = query.query([])?;
            while rows.next()?.is_some() {}
        }
        let reclaimed = before - number(&tx, "PRAGMA freelist_count")?;
        ensure!(reclaimed > 0, "incremental vacuum made no progress");
        stats.pages += reclaimed;
    }
    tx.commit()?;
    Ok(Step::More)
}

fn connected() -> Result<bool> {
    let output = Command::new("ss")
        .args(["-Htn", "state", "established", "sport = :17321"])
        .output()?;
    ensure!(
        output.status.success(),
        "cannot check Sleev connections: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(!output.stdout.is_empty())
}

fn t3_idle() -> Result<bool> {
    let output = Command::new("t3-idle-watchdog").arg("--once").output()?;
    match output.status.code() {
        Some(0) => Ok(true),
        Some(2) => Ok(false),
        _ => anyhow::bail!(
            "T3 idle check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        ),
    }
}

fn recent_activity(db: &Connection) -> Result<bool> {
    // Let SQLite answer recent starts from the received_at index before
    // scanning for long requests that started earlier and just finished.
    Ok(number(
        db,
        "SELECT CASE WHEN EXISTS (
            SELECT 1 FROM tracking WHERE received_at >= datetime('now','-5 minutes')
        ) THEN 1 ELSE EXISTS (
            SELECT 1 FROM tracking WHERE completed_at >= datetime('now','-5 minutes')
        ) END",
    )? != 0)
}

fn maintain() -> Result<()> {
    let dir = PathBuf::from(env::var_os("HOME").ok_or_else(|| anyhow::anyhow!("HOME missing"))?)
        .join(".local/share/sleev");
    let state = dir.join("trim-20261226");
    let when = schedule(&state, SystemTime::now())?;
    // A long-running build may keep T3 busy for days. After a week the
    // gateway's own idle checks still apply, including the five-minute gap.
    if when == Schedule::Wait || connected()? || (when == Schedule::Idle && !t3_idle()?) {
        return Ok(());
    }
    let mut db = Connection::open_with_flags(
        dir.join("sleeve.sqlite"),
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    db.busy_timeout(Duration::ZERO)?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA temp_store=MEMORY;")?;
    let version = number(&db, "PRAGMA data_version")?;
    check_schema(&db)?;
    if recent_activity(&db)? {
        eprintln!("Recent Sleev requests, deferring maintenance");
        return Ok(());
    }
    plan(&db)?;
    if when == Schedule::Idle && !t3_idle()? {
        return Ok(());
    }
    let mut stats = Trim::default();
    for batch in 0..8192 {
        if batch % 16 == 0 && connected()? {
            eprintln!("Gateway has clients, deferring remaining work");
            break;
        }
        match step(&mut db, version, &mut stats)? {
            Step::More => thread::sleep(Duration::from_millis(20)),
            Step::Deferred => break,
            Step::Complete => {
                completed(&state)?;
                println!("Sleev cleanup complete: {stats:?}");
                return Ok(());
            }
        }
    }
    println!("Sleev cleanup incomplete; retrying next check: {stats:?}");
    Ok(())
}

fn main() -> Result<()> {
    match maintain() {
        Err(e)
            if matches!(
                e.downcast_ref::<Error>().and_then(Error::sqlite_error_code),
                Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
            ) =>
        {
            eprintln!("Sleev database busy; deferring: {e}");
            Ok(())
        }
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn populate_and_plan(db: &Connection) -> Result<()> {
        db.execute_batch("
          PRAGMA auto_vacuum=INCREMENTAL;
          CREATE TABLE sessions(id TEXT PRIMARY KEY,family_id TEXT,parent_session_id TEXT,fork_depth INTEGER,seq INTEGER,updated_at TEXT);
          CREATE TABLE messages(session_id TEXT,hashed_at TEXT,content BLOB);
          CREATE TABLE tracking(seq INTEGER,session_id TEXT,family_id TEXT,received_at TEXT,completed_at TEXT);
          CREATE TABLE tracking_session_rollup(session_id TEXT,last_received_at TEXT);
          INSERT INTO sessions VALUES
            ('old','old',NULL,0,1,'2020-01-01'),('leaf','old','old',1,2,'2020-01-01'),
            ('root','root',NULL,0,3,'2020-01-01'),('busy','root','root',1,4,datetime('now')),
            ('request','request',NULL,0,5,'2020-01-01'),('latest','latest',NULL,0,6,'2020-01-01');
          INSERT INTO messages SELECT id,updated_at,zeroblob(524288) FROM sessions;
          INSERT INTO tracking VALUES (1,'old','old','2020-01-01',NULL),(2,'root','root','2020-01-01',NULL),
            (3,'request',NULL,datetime('now'),NULL),(4,NULL,NULL,'2020-01-01',NULL);
          INSERT INTO tracking_session_rollup VALUES('old','2020-01-01');")?;
        plan(db)
    }
    #[test]
    fn retains_recent_trees_requests_rollups_and_sequences() -> Result<()> {
        let mut db = Connection::open_in_memory()?;
        populate_and_plan(&db)?;
        let version = number(&db, "pragma data_version")?;
        let mut stats = Trim::default();
        while step(&mut db, version, &mut stats)? == Step::More {}
        assert_eq!((stats.sessions, stats.messages, stats.requests), (2, 2, 1));
        assert!(stats.pages > 128);
        assert_eq!(
            number(
                &db,
                "SELECT count(*) FROM sessions WHERE id IN ('root','busy','request','latest')"
            )?,
            4
        );
        assert_eq!(number(&db, "SELECT min(seq) FROM tracking")?, 2);
        assert_eq!(
            number(&db, "SELECT count(*) FROM tracking_session_rollup")?,
            1
        );
        Ok(())
    }
    #[test]
    fn gateway_commit_invalidates_the_plan() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        let mut db = Connection::open(file.path())?;
        db.execute_batch("PRAGMA journal_mode=WAL;")?;
        populate_and_plan(&db)?;
        let version = number(&db, "PRAGMA data_version")?;
        let gateway = Connection::open(file.path())?;
        gateway.execute(
            "UPDATE sessions SET updated_at=datetime('now') WHERE id='leaf'",
            [],
        )?;
        assert_eq!(
            step(&mut db, version, &mut Trim::default())?,
            Step::Deferred
        );
        assert_eq!(number(&db, "SELECT count(*) FROM messages")?, 6);
        Ok(())
    }
    #[test]
    fn retries_until_completed_and_warns_after_a_week() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let state = temp.path();
        let initial = fs::File::create_new(state.join("verified"))?;
        let start = initial.metadata()?.modified()?;
        assert_eq!(
            schedule(state, start + DAY - Duration::from_secs(1))?,
            Schedule::Wait
        );
        assert_eq!(schedule(state, start + DAY)?, Schedule::Idle);
        assert_eq!(schedule(state, start + 6 * DAY)?, Schedule::Idle);
        assert!(!state.join("overdue").exists());
        assert_eq!(schedule(state, start + 7 * DAY)?, Schedule::Overdue);
        assert_eq!(schedule(state, start + 8 * DAY)?, Schedule::Overdue);
        assert!(state.join("overdue").exists());
        completed(state)?;
        assert!(!state.join("overdue").exists());
        let last = state.join("last-success").metadata()?.modified()?;
        assert_eq!(schedule(state, last + DAY / 2)?, Schedule::Wait);
        assert_eq!(schedule(state, last + DAY)?, Schedule::Idle);
        Ok(())
    }
    #[test]
    fn quiet_period_includes_request_completion() -> Result<()> {
        let db = Connection::open_in_memory()?;
        populate_and_plan(&db)?;
        assert!(recent_activity(&db)?);
        db.execute("UPDATE tracking SET received_at=datetime('now','-1 hour'),completed_at=datetime('now','-4 minutes')",[])?;
        assert!(recent_activity(&db)?);
        db.execute(
            "UPDATE tracking SET completed_at=datetime('now','-6 minutes')",
            [],
        )?;
        assert!(!recent_activity(&db)?);
        Ok(())
    }
}

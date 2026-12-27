// Purpose: 미커밋 WAL 세대의 격리, 작업자의 임시 쓰기와 취소 후 복구를 검증한다.
// Pattern: Transaction Isolation Test.
// Usage: 실제 파일 DB와 두 해석용 연결에서 같은 행과 스키마의 가시성을 비교한다.
// Related: crates/kodstar-core/src/infrastructure/index/snapshot.rs, crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs.

use super::{capacity, readers};
use crate::{Cancellation, ErrorKind};
use rusqlite::{Connection, ErrorCode, OpenFlags};

fn state(db: &Connection) -> rusqlite::Result<(i64, bool)> {
    db.query_row(
        "SELECT id,EXISTS(SELECT 1 FROM main.sqlite_schema WHERE name='pending') FROM main.generation",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

#[test]
fn wal_snapshot_is_private_and_survives_writer_rollback() -> Result<(), Box<dyn std::error::Error>>
{
    let directory = tempfile::tempdir()?;
    let path = directory.path().join("index.sqlite");
    let mut writer = Connection::open(&path)?;
    let supported: bool = writer.query_row(
        "SELECT sqlite_compileoption_used('ENABLE_DBPAGE_VTAB')",
        [],
        |r| r.get(0),
    )?;
    if !supported {
        assert_eq!(capacity(&writer, 3)?, 0);
        return Ok(());
    }
    writer.pragma_update(None, "page_size", 8192)?;
    let mode: String = writer.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    assert_eq!(mode, "wal");
    writer.execute_batch(
        "PRAGMA cache_size=4;
         CREATE TABLE generation(id INTEGER);
         INSERT INTO generation VALUES(1);",
    )?;
    let previous = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(state(&previous)?, (1, false));
    writer.execute_batch(
        "BEGIN IMMEDIATE;
         UPDATE generation SET id=2;
         CREATE TABLE pending(payload BLOB);
         CREATE TEMP TABLE scratch(id INTEGER);",
    )?;
    // Exceed both the writer page cache and the snapshot copy buffer.
    let payload: Vec<u8> = (0..=255).cycle().take(512 * 1024 + 13).collect();
    writer.execute("INSERT INTO pending VALUES(?1)", [&payload])?;

    // Signal during SQLite work without interrupting the writer transaction.
    let cancel = Cancellation::default();
    let signal = cancel.clone();
    writer.progress_handler(
        100,
        Some(move || {
            signal.cancel();
            false
        }),
    )?;
    let failure = readers(&writer, 2, &cancel).unwrap_err();
    writer.progress_handler(0, None::<fn() -> bool>)?;
    assert_eq!(failure.kind, ErrorKind::Cancelled);
    assert_eq!(state(&writer)?, (2, true));

    let workers = readers(&writer, 2, &Cancellation::default())?;
    assert_eq!(workers.len(), 2);
    for (i, db) in workers.iter().enumerate() {
        assert_eq!(state(db)?, (2, true));
        let error = db
            .execute("UPDATE main.generation SET id=3", [])
            .unwrap_err();
        assert_eq!(error.sqlite_error_code(), Some(ErrorCode::ReadOnly));
        db.execute_batch("BEGIN; CREATE TEMP TABLE scratch(id INTEGER);")?;
        db.execute("INSERT INTO scratch VALUES(?1)", [i])?;
    }
    assert_eq!(state(&previous)?, (1, false));
    writer.execute_batch("ROLLBACK")?;
    assert_eq!(state(&writer)?, (1, false));
    for (i, db) in workers.iter().enumerate() {
        assert_eq!(state(db)?, (2, true));
        let id: usize = db.query_row("SELECT id FROM scratch", [], |r| r.get(0))?;
        assert_eq!(id, i);
        let copy: Vec<u8> = db.query_row("SELECT payload FROM pending", [], |r| r.get(0))?;
        assert_eq!(copy, payload);
    }
    Ok(())
}

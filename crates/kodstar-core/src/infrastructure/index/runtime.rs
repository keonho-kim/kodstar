// Purpose: SQLite 작업의 바이트 한도·취소·오류 경계.
// Pattern: Storage Adapter.
// Usage: 분석·조회가 소유 connection과 명시적 취소 값을 전달.
// Related: crates/kodstar-core/src/infrastructure/index/mod.rs, crates/kodstar-core/src/domain/diagnostics.rs.

use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use rusqlite::Connection;
use std::cell::RefCell;

// A synchronous command may hand the same connection from shared refresh to
// a single reader. Resolve its active token at callback time, including on reentry.
thread_local! {
    static SQL_REQUEST: RefCell<Option<Cancellation>> = const { RefCell::new(None) };
}
pub(crate) struct BusyScope(Option<Cancellation>);

impl BusyScope {
    pub(crate) fn cleanup() -> Self {
        Self(SQL_REQUEST.take())
    }

    pub(crate) fn enter(cancel: &Cancellation) -> Self {
        Self(SQL_REQUEST.replace(Some(cancel.clone())))
    }
}
impl Drop for BusyScope {
    fn drop(&mut self) {
        SQL_REQUEST.set(self.0.take());
    }
}
pub(crate) fn bind_wait(connection: &mut Connection) -> Result<()> {
    connection.progress_handler(
        10_000,
        Some(|| {
            SQL_REQUEST.with_borrow(|slot| slot.as_ref().is_some_and(Cancellation::is_cancelled))
        }),
    )?;
    connection.busy_handler(Some(|attempt: i32| {
        SQL_REQUEST.with_borrow(|slot| match slot {
            // WAL open and close often contend for much less than a millisecond.
            Some(cancel) => {
                let interval = (200_u64 << attempt.clamp(0, 5)).min(5000);
                cancel.wait_for_lock("SQLite", interval).is_ok()
            }
            None if attempt < 200 => {
                std::thread::sleep(std::time::Duration::from_millis(25));
                true
            }
            None => false,
        })
    }))?;
    Ok(())
}

pub(crate) fn limit_reads(connection: &Connection, memory_budget: usize) -> Result<()> {
    // A relationship may own several row copies. Bound each SQLite value/record independently
    // of graph output-row and visited-node limits.
    let bytes = (memory_budget / 8).min(i32::MAX as usize) as i32;
    connection.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, bytes)?;
    Ok(())
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        if let rusqlite::Error::SqliteFailure(code, _) = &error
            && matches!(
                code.code,
                rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
            )
        {
            let cancelled = SQL_REQUEST
                .with_borrow(|slot| slot.as_ref().is_some_and(Cancellation::is_cancelled));
            if cancelled {
                return Error::new(ErrorKind::Cancelled, "SQLite lock wait cancelled");
            }
            let waited =
                SQL_REQUEST.with_borrow(|slot| slot.as_ref().map_or(0, Cancellation::lock_wait_ms));
            return Error::caused_by(
                format!(
                    "SQLite contention ({:?}, extended code {}, {waited} ms cumulative)",
                    code.code, code.extended_code
                ),
                error,
            );
        }
        let (kind, message) = match &error {
            rusqlite::Error::SqliteFailure(code, _) if code.code == rusqlite::ErrorCode::TooBig => {
                (
                    ErrorKind::Limit,
                    "SQLite row/value exceeds the working-memory read limit",
                )
            }
            rusqlite::Error::SqliteFailure(code, _)
                if code.code == rusqlite::ErrorCode::OperationInterrupted =>
            {
                (ErrorKind::Cancelled, "SQLite operation cancelled")
            }
            _ => (ErrorKind::Operation, "SQLite index operation failed"),
        };
        let mut failure = Self::caused_by(message, error);
        failure.kind = kind;
        failure
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interruption_preserves_committed_data_and_allows_cleanup() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch(
            "CREATE TABLE items(id INTEGER PRIMARY KEY); INSERT INTO items VALUES(0);",
        )?;
        let cancel = Cancellation::default();
        bind_wait(&mut connection)?;
        let _scope = BusyScope::enter(&cancel);
        let transaction = connection.transaction()?;
        cancel.cancel();
        let failure = transaction.execute_batch(
            "WITH RECURSIVE input(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM input WHERE n<1000000) INSERT INTO items SELECT n FROM input;",
        ).expect_err("progress hook must interrupt SQL work");
        let error = Error::from(failure);
        let _cleanup = BusyScope::cleanup();
        transaction.finish()?;
        assert_eq!(error.kind, ErrorKind::Cancelled);
        let count: i64 =
            connection.query_row("SELECT COUNT(*) FROM items", [], |row| row.get(0))?;
        assert_eq!(count, 1);
        connection.execute("INSERT INTO items VALUES(1)", [])?;
        Ok(())
    }

    #[test]
    fn sqlite_wait_is_bounded_cancellable_and_reusable() -> Result<()> {
        let temp = tempfile::tempdir().map_err(|e| Error::caused_by("make lock fixture", e))?;
        let path = temp.path().join("locked.sqlite");
        let writer = Connection::open(&path)?;
        let mut reader = Connection::open(&path)?;
        bind_wait(&mut reader)?;
        writer.execute_batch("BEGIN IMMEDIATE")?;
        let cancel = Cancellation::default();
        let _scope = BusyScope::enter(&cancel);
        cancel.set_lock_timeout(10);
        let begin = || reader.execute_batch("BEGIN IMMEDIATE").map_err(Error::from);
        let busy = begin().unwrap_err();
        assert_eq!(busy.kind, ErrorKind::Operation);
        assert!(busy.to_string().contains("extended code 5"));
        cancel.cancel();
        assert_eq!(begin().unwrap_err().kind, ErrorKind::Cancelled);
        writer.execute_batch("ROLLBACK")?;
        let _next = BusyScope::enter(&Cancellation::default());
        begin()?;
        reader.execute_batch("ROLLBACK")?;
        Ok(())
    }

    #[test]
    fn opening_an_index_does_not_prepare_mutation_tables() -> Result<()> {
        let temp = tempfile::tempdir().map_err(|e| Error::caused_by("make index fixture", e))?;
        let path = temp.path().join("index.sqlite");
        for writable in [true, false] {
            let db = crate::infrastructure::index::open(&path, temp.path(), writable, 8 << 20)?;
            let count: i64 = db.query_row(
                "SELECT count(*) FROM sqlite_temp_schema
                 WHERE name IN ('dictionary_dirty_routes','relation_prior','dictionary_retirements',
                 'dictionary_retire_lookup','dictionary_retire_lookup_update')",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(count, 0, "unnecessary write state for writable={writable}");
        }
        Ok(())
    }
}

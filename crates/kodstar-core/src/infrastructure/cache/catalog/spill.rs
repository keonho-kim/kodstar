// Purpose: 대량의 캐시 관리 항목을 임시 DB에서 마지막 사용 시각 순으로 읽는다.
// Pattern: External Sort.
// Usage: 메모리 예산을 넘은 명시적 전역 관리 작업에서만 열린다.
// Related: crates/kodstar-core/src/infrastructure/cache/catalog.rs, crates/kodstar-core/src/infrastructure/cache/inspection.rs.

use super::{Inspection, Owner, Record};
use crate::domain::diagnostics::Result;
use crate::infrastructure::cache::paths::path_from_bytes;
use rusqlite::{Connection, params};

pub(super) struct Ordered(Connection);

impl Ordered {
    pub(super) fn new() -> Result<Self> {
        let db = Connection::open("")?;
        db.execute_batch(
            "PRAGMA temp_store=FILE; PRAGMA cache_size=-1024;
            CREATE TABLE caches(last_used INTEGER,directory BLOB,root BLOB,identity TEXT,
              bytes INTEGER,active INTEGER,safe INTEGER,bytes_complete INTEGER,
              PRIMARY KEY(last_used,directory)) WITHOUT ROWID;
            BEGIN",
        )?;
        Ok(Self(db))
    }

    pub(super) fn insert(&self, record: Record) -> Result<()> {
        self.0
            .prepare_cached("INSERT INTO caches VALUES(?1,?2,?3,?4,?5,?6,?7,?8)")?
            .execute(params![
                record.last_used,
                record.directory.as_os_str().as_encoded_bytes(),
                record.root.as_os_str().as_encoded_bytes(),
                match record.owner {
                    Owner::Local(id) => Some(id),
                    Owner::Legacy => None,
                },
                record.state.bytes,
                record.active,
                record.state.safe,
                record.state.bytes_complete
            ])?;
        Ok(())
    }

    pub(super) fn visit(self, mut consume: impl FnMut(Record) -> Result<()>) -> Result<()> {
        self.0.execute_batch("COMMIT")?;
        let mut stmt = self.0.prepare(
            "SELECT last_used,directory,root,identity,bytes,active,safe,bytes_complete
          FROM caches ORDER BY last_used,directory",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let safe = row.get::<_, bool>(6)?;
            consume(Record {
                root: path_from_bytes(row.get_ref(2)?.as_blob().map_err(rusqlite::Error::from)?)?,
                directory: path_from_bytes(
                    row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?,
                )?,
                owner: row
                    .get::<_, Option<String>>(3)?
                    .map_or(Owner::Legacy, Owner::Local),
                last_used: row.get(0)?,
                active: row.get(5)?,
                state: Inspection {
                    safe,
                    bytes: row.get(4)?,
                    bytes_complete: row.get(7)?,
                    populated: true,
                    reason: (!safe).then_some("unknown_data"),
                },
            })?;
        }
        Ok(())
    }
}

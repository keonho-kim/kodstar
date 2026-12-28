// Purpose: 작업자가 공유할 임시 표와 한도 초과 결과를 키 순서대로 묶어 전송한다.
// Pattern: Bounded Write Batch.
// Usage: 병렬 해석 준비와 순서가 확정된 작업자 결과 이관에만 사용한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs.

use super::{Cancellation, Result};
use crate::domain::diagnostics::Error;
use rusqlite::Connection as Database;

// Never interpret schema text or identifiers read from an input database.
// Only internal names are supplied by the fixed call sites below.
pub(super) fn transfer(
    source: &Database,
    target: &Database,
    table: &str,
    fields: &str,
    order: &str,
    cancel: &Cancellation,
) -> Result<()> {
    let mut read = source.prepare(&format!("SELECT {fields} FROM temp.{table}{order}"))?;
    let mut rows = read.query([])?;
    let Some(first) = rows.next()? else {
        return Ok(());
    };
    let columns = first.as_ref().column_count();
    const BATCH: usize = 32;
    let tuple = format!("({})", vec!["?"; columns].join(","));
    let batch = std::iter::repeat_n(tuple, BATCH)
        .collect::<Vec<_>>()
        .join(",");
    let mut write = target.prepare(&format!(
        "INSERT INTO temp.{table}({fields}) SELECT * FROM (VALUES {batch}) WHERE column1 IS NOT NULL"
    ))?;
    let limit =
        (target.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize / 16).min(65536);
    let mut pending = 0;
    let mut bytes = 0;
    let mut next = Some(first);
    while let Some(row) = next {
        cancel.check()?;
        // The first field is a mandatory key in every transfer. Only unused
        // parameter slots may be NULL there, including after a full batch.
        if matches!(row.get_ref(0)?, rusqlite::types::ValueRef::Null) {
            return Err(Error::operation("missing relationship transfer key"));
        }
        for col in 0..columns {
            let value = row.get_ref(col)?;
            if let rusqlite::types::ValueRef::Text(s) | rusqlite::types::ValueRef::Blob(s) = value {
                bytes += s.len();
            }
            write.raw_bind_parameter(
                pending * columns + col + 1,
                rusqlite::types::ToSqlOutput::Borrowed(value),
            )?;
        }
        pending += 1;
        if pending == BATCH || bytes >= limit {
            if write.raw_execute()? != pending {
                return Err(Error::operation("incomplete relationship transfer"));
            }
            write.clear_bindings();
            bytes = 0;
            pending = 0;
        }
        next = rows.next()?;
    }
    if pending > 0 && write.raw_execute()? != pending {
        return Err(Error::operation("incomplete relationship transfer"));
    }
    Ok(())
}

#[test]
fn worker_transfer_preserves_text_keys_order_and_nulls() -> Result<()> {
    let from = Database::open_in_memory()?;
    let to = Database::open_in_memory()?;
    for db in [&from, &to] {
        db.execute_batch("CREATE TEMP TABLE entries(root TEXT PRIMARY KEY,reason TEXT)")?;
    }
    from.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<35)
        INSERT INTO entries SELECT 'root-'||i,CASE WHEN i%2=0 THEN 'partial' END FROM n",
    )?;
    transfer(
        &from,
        &to,
        "entries",
        "root,reason",
        " ORDER BY rowid DESC",
        &Cancellation::default(),
    )?;
    let records = |db: &Database, order: &str| -> rusqlite::Result<Vec<(String, Option<String>)>> {
        db.prepare(&format!("SELECT * FROM entries ORDER BY rowid {order}"))?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    };
    assert_eq!(records(&from, "DESC")?, records(&to, "ASC")?);
    Ok(())
}

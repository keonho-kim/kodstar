// Purpose: 전체 파일 분석에서 문자열 참조 수를 일괄 집계하고 누락을 검증.
// Pattern: Transactional Batch.
// Usage: analysis가 같은 쓰기 transaction에서 추출 전에 begin, 미사용 문자열 회수 전에 finish를 호출.
// Related: crates/kodstar-core/src/infrastructure/index/records/references.rs, crates/kodstar-core/src/infrastructure/index/atoms/verification.rs.

use super::super::records::{LAYOUTS, references};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use rusqlite::{Connection, Transaction, limits::Limit, types::ValueRef};

// Both schema changes and row writes roll back on cancellation or failure.
// Existing generations keep their atom IDs until all files have been replaced.
pub(crate) fn begin(tx: &Transaction<'_>, initial: bool) -> Result<()> {
    if initial
        && tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM atoms) OR EXISTS(SELECT 1 FROM files_rows)
             OR EXISTS(SELECT 1 FROM symbols_rows) OR EXISTS(SELECT 1 FROM bindings_rows)
             OR EXISTS(SELECT 1 FROM facts_rows)",
            [],
            |r| r.get::<_, bool>(0),
        )?
    {
        return Err(Error::operation(
            "unpublished index contains existing records",
        ));
    }
    // Recount touches every live atom. Maintaining the zero-count partial
    // index during that pass would insert and immediately erase every key.
    // Both DDL statements belong to the writer transaction.
    tx.execute_batch("DROP INDEX main.atoms_unused")?;
    if !initial {
        // The final pass writes only live counts. Leave unmatched atoms at
        // zero so collection can also reclaim names absent from this build.
        tx.execute("UPDATE atoms SET refs=0 WHERE refs<>0", [])?;
    }
    for layout in LAYOUTS {
        references::suspend(tx, layout)?;
    }
    Ok(())
}

pub(crate) fn finish(tx: &Transaction<'_>, cancel: &Cancellation) -> Result<()> {
    cancel.check()?;
    let max: usize = tx.query_row("SELECT coalesce(max(id),0) FROM atoms", [], |r| r.get(0))?;
    let bytes = (tx.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize / 8).min(4 << 20);
    let mut counts = Vec::<i64>::new();
    if max <= bytes / size_of::<i64>() && counts.try_reserve_exact(max).is_ok() {
        counts.resize(max, 0);
        count_rows(tx, cancel, &mut counts)?;
    } else {
        // Use the same disk-backed aggregation as doctor for large or sparse IDs.
        super::verification::expected(tx)?;
        let expected: usize =
            tx.query_row("SELECT count(*) FROM atom_expected", [], |r| r.get(0))?;
        if tx.execute(
            "UPDATE atoms SET refs=e.refs FROM atom_expected e WHERE atoms.id=e.id AND e.id>0",
            [],
        )? != expected
        {
            return Err(missing());
        }
        tx.execute_batch("DROP TABLE temp.atom_expected")?;
    }
    tx.execute_batch("CREATE INDEX atoms_unused ON atoms(id) WHERE refs=0")?;
    for layout in LAYOUTS {
        references::create(tx, layout)?;
    }
    Ok(())
}

fn count_rows(c: &Connection, cancel: &Cancellation, counts: &mut [i64]) -> Result<()> {
    for layout in LAYOUTS {
        let mut query = c.prepare(&format!(
            "SELECT {} FROM {}_rows",
            layout.atoms.join(","),
            layout.name,
        ))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            for i in 0..layout.atoms.len() {
                match row.get_ref(i)? {
                    ValueRef::Null => continue,
                    ValueRef::Integer(id) if id > 0 => {
                        let refs = counts.get_mut((id - 1) as usize).ok_or_else(missing)?;
                        *refs = refs
                            .checked_add(1)
                            .ok_or_else(|| Error::operation("atom reference count overflow"))?;
                    }
                    _ => return Err(missing()),
                }
            }
        }
    }
    let mut update = c.prepare("UPDATE atoms SET refs=?1 WHERE id=?2")?;
    for (index, &count) in counts.iter().enumerate() {
        if index % 512 == 0 {
            cancel.check()?;
        }
        if count != 0 && update.execute([count, index as i64 + 1])? != 1 {
            return Err(missing());
        }
    }
    Ok(())
}

fn missing() -> Error {
    Error::operation("missing analysis string atom")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infrastructure::index::{self, atoms};

    fn insert(c: &Connection, status: i64, package: i64) -> Result<()> {
        c.execute(
            "INSERT INTO atoms(id,value) VALUES(1,'rust'),(?1,'analyzed')",
            [status],
        )?;
        c.execute(
            "INSERT INTO files_rows(path,language,module,declared_module,path_module,
                 path_package,package,content_hash,size,status)
             VALUES(X'61',1,1,1,1,1,?1,zeroblob(32),0,?2)",
            [package, status],
        )?;
        Ok(())
    }

    #[test]
    fn missing_references_roll_back_and_sparse_ids_keep_shared_counts() -> Result<()> {
        let mut c = Connection::open_in_memory()?;
        index::packed::register(&c)?;
        index::schema::create(&c)?;
        let cancel = Cancellation::default();
        for status in [3, i64::MAX] {
            let tx = c.transaction()?;
            begin(&tx, true)?;
            insert(&tx, status, 2)?;
            assert!(finish(&tx, &cancel).is_err());
            tx.rollback()?;
            let tx = c.transaction()?;
            begin(&tx, true)?;
            insert(&tx, status, 1)?;
            finish(&tx, &cancel)?;
            tx.commit()?;
            atoms::verify(&c)?;
            c.execute("DELETE FROM files_rows", [])?;
            atoms::collect(&c)?;
            assert_eq!(
                c.query_row("SELECT count(*) FROM atoms", [], |r| r.get::<_, i64>(0))?,
                0
            );
        }
        Ok(())
    }
}

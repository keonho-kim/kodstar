// Purpose: 기반 관계가 고정된 뒤 입력 구간별로 독립 해석하고 결과를 순서대로 병합한다.
// Pattern: Ordered Fork-Join.
// Usage: facts가 전체 분석에서만 호출하며 쓰기 연결 하나가 세대를 공개한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/facts/scan.rs, crates/kodstar-core/src/infrastructure/index/snapshot.rs.

use super::super::{clang, cxx, http, lisp, namespaces, preparation, source_quality};
use super::{Cancellation, Connection, Prepared, Progress, Result, Scan};
use crate::domain::diagnostics::Error;
use crate::infrastructure::index::{BusyScope, snapshot};
use rusqlite::Connection as Database;
use std::sync::{Arc, Mutex};
use std::thread;

pub(super) fn resolve<'conn>(
    c: &Connection<'conn>,
    prepared: &mut Prepared<'conn>,
    cancel: &Cancellation,
    scan: Scan,
    jobs: usize,
    processed: u64,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<Option<u64>> {
    // Small inputs stay on the caller without creating any readers.
    let count: usize = c.query_row("SELECT count(*) FROM facts_rows", [], |r| r.get(0))?;
    let ranges = count / 2048;
    if ranges < 2 {
        return Ok(None);
    }
    let parts = ranges.min(snapshot::capacity(c, jobs)? + 1);
    if parts < 2 || super::ordering::deep_mro(c)? {
        return Ok(None);
    }
    let (lo, hi): (Option<i64>, i64) = c.query_row(
        "SELECT (SELECT min(id) FROM facts_rows WHERE id>?1),(SELECT max(id) FROM facts_rows)",
        [scan.after],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let Some(lo) = lo else {
        return Ok(Some(processed));
    };
    // A range owns every observation of its facts. Bases were published in
    // order on the writer. Ordinary edges are invisible until all ranges join.
    let Some(readers) = snapshot::try_readers(c, parts - 1, cancel)? else {
        return Ok(None);
    };
    prepared.journal.get_mut().prepare_read()?;
    let boundary =
        |part: usize| lo - 1 + ((hi - lo + 1) as i128 * part as i128 / parts as i128) as i64;
    let shared = cancel.group(Arc::new(Mutex::new(vec![cancel.clone()])));
    let _span = tracing::info_span!("parallel_resolution", parts, count).entered();
    let failed = Mutex::new(None);
    let result: Result<Option<u64>> = thread::scope(|scope| {
        let mut handles = Vec::with_capacity(parts - 1);
        // An early return or unwinding progress callback cancels outstanding
        // work before the scoped threads are joined. Never cancel the caller.
        let _stop = Stop(&shared);
        for (index, db) in readers.into_iter().enumerate() {
            let part = index + 1;
            shared.check()?;
            let sub = Scan {
                after: boundary(part),
                end: boundary(part + 1),
                ..scan
            };
            prepare_reader(c, &db, &shared)?;
            let token = &shared;
            let failure = &failed;
            let handle = thread::Builder::new()
                .name("kodstar-resolve".into())
                .stack_size(4 << 20)
                .spawn_scoped(scope, move || {
                    let _scope = BusyScope::enter(token);
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let n = worker(&db, token, sub)?;
                        // The writer now needs only the two result tables.
                        db.release_memory()?;
                        Ok(n)
                    }))
                    .unwrap_or_else(|_| Err(Error::operation("relationship worker panicked")));
                    match result {
                        Ok(n) => Some((db, n)),
                        Err(error) => {
                            let mut slot = failure.lock().unwrap_or_else(|e| e.into_inner());
                            slot.get_or_insert(error);
                            token.cancel();
                            None
                        }
                    }
                })
                .map_err(|error| Error::caused_by("spawn relationship worker", error))?;
            handles.push(handle);
        }
        let head = Scan {
            end: boundary(1),
            ..scan
        };
        let _busy = BusyScope::enter(&shared);
        let mut total = head.run(c, prepared, &shared, processed, progress)?;
        for handle in handles {
            let (db, n) = handle
                .join()
                .map_err(|_| Error::operation("relationship worker panicked"))?
                .ok_or_else(|| Error::operation("relationship worker stopped"))?;
            cancel.check()?;
            transfer(
                &db,
                c,
                "resolution_dependencies",
                "fact_id,kind,lookup_key,found",
                "",
                cancel,
            )?;
            transfer(
                &db,
                c,
                "resolution_relationships",
                "fact_id,source_id,target_id,external_key,resolution,rule,reason",
                " ORDER BY id",
                cancel,
            )?;
            total += n;
            progress(&Progress::task(
                "resolve",
                String::new(),
                Some(format!("{total} facts checked")),
            ))?;
        }
        Ok(Some(total))
    });
    if let Some(error) = failed.into_inner().unwrap_or_else(|e| e.into_inner()) {
        // Preserve the primary failure when peers stopped because of it.
        if result
            .as_ref()
            .is_err_and(|e| e.kind != crate::ErrorKind::Cancelled)
            && error.kind == crate::ErrorKind::Cancelled
        {
            return result;
        }
        return Err(error);
    }
    result
}

struct Stop<'a>(&'a Cancellation);
impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

// Never interpret schema text or identifiers read from an input database.
// Only internal names are supplied by the fixed call sites below.
fn transfer(
    source: &Database,
    target: &Database,
    table: &str,
    fields: &str,
    order: &str,
    cancel: &Cancellation,
) -> Result<()> {
    let mut read = source.prepare(&format!("SELECT {fields} FROM temp.{table}{order}"))?;
    let columns = read.column_count();
    let args = vec!["?"; columns].join(",");
    let mut write = target.prepare(&format!(
        "INSERT INTO temp.{table}({fields}) VALUES({args})"
    ))?;
    let mut rows = read.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        for col in 0..columns {
            write.raw_bind_parameter(
                col + 1,
                rusqlite::types::ToSqlOutput::Borrowed(row.get_ref(col)?),
            )?;
        }
        write.raw_execute()?;
    }
    Ok(())
}

fn prepare_reader(c: &Connection<'_>, db: &Database, cancel: &Cancellation) -> Result<()> {
    db.execute_batch("BEGIN")?;
    // These decisions depend on the original project path or the state
    // reached during the sequential base pass. Do not re-infer them.
    let sql = &Connection::new(db)?;
    preparation::scratch(sql)?;
    super::super::super::swift_projects::reset(sql)?;
    http::routes::reset(sql)?;
    for (table, fields) in [
        ("swift_membership", "file_id,manifest,target"),
        ("http_routes", "file,slot,root,method,path,target,last"),
        ("http_effective", "root,method,path,target,last,depth"),
        ("python_mro", "root,position,id"),
        ("python_mro_state", "id,state"),
    ] {
        transfer(c, sql, table, fields, "", cancel)?;
    }
    if has_table(c, "cxx_conflicts")? {
        cxx::reset(sql, cancel)?;
        transfer(c, sql, "cxx_conflicts", "id,component", "", cancel)?;
    }
    if has_table(sql, "php_traits")? {
        for (table, fields) in [
            ("php_traits", "owner,trait"),
            ("php_excluded", "owner,id"),
            ("php_aliases", "owner,name,id,visibility"),
        ] {
            transfer(c, sql, table, fields, "", cancel)?;
        }
    }
    Ok(())
}
fn has_table(c: &Database, name: &str) -> Result<bool> {
    Ok(c.query_row(
        "SELECT EXISTS(SELECT 1 FROM temp.sqlite_schema WHERE name=?1)",
        [name],
        |r| r.get(0),
    )?)
}

fn worker(db: &Database, cancel: &Cancellation, scan: Scan) -> Result<u64> {
    cancel.check()?;
    let c = &Connection::new(db)?;
    namespaces::prepare_paths(c)?;
    namespaces::prepare_jvm(c)?;
    clang::prepare(c)?;
    let mut prepared = Prepared::new(db)?;
    prepared.partial_sources.set(source_quality::prepare(c)?);
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='commonlisp')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        c.execute_batch(lisp::PACKAGES)?;
    }
    prepared.reuse.get_mut().enable();
    scan.run(c, &mut prepared, cancel, 0, &mut |_| Ok(()))
}

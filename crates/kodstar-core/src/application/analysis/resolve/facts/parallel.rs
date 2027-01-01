// Purpose: 기반 관계가 고정된 뒤 입력 구간별로 독립 해석하고 결과를 순서대로 병합한다.
// Pattern: Ordered Fork-Join.
// Usage: facts가 전체 분석에서만 호출하며 쓰기 연결 하나가 세대를 공개한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/facts/scan.rs, crates/kodstar-core/src/infrastructure/index/snapshot.rs.

use super::super::{cxx, http, lisp, namespaces, preparation, source_quality};
use super::transfer::transfer;
use super::{Cancellation, Connection, Prepared, Progress, Result, Scan};
use crate::domain::diagnostics::Error;
use crate::infrastructure::index::dependencies::runs::Runs;
use crate::infrastructure::index::relations::bulk::Buffer;
use crate::infrastructure::index::{runtime::BusyScope, snapshot};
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
    // Every additional reader requires a copy of the current dirty pages.
    // Small local proofs are cheaper than copying and checking that image.
    let pages: usize = c.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let ranges = count / 2048usize.max(pages.saturating_mul(16).min(8192));
    if ranges < 2 || prepared.buffer.is_none() {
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
    let sorted = prepared.journal.get_mut().split()?;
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
            let indexes = Indexes {
                csharp: prepared.csharp.clone(),
                catalog: prepared.catalog.clone(),
                directives: prepared.directives.clone(),
                headers: prepared.headers.clone(),
                quality: prepared.quality.clone(),
            };
            let token = &shared;
            let failure = &failed;
            let handle = thread::Builder::new()
                .name("kodstar-resolve".into())
                .stack_size(4 << 20)
                .spawn_scoped(scope, move || {
                    let _scope = BusyScope::enter(token);
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let result = worker(&db, token, sub, indexes, sorted)?;
                        db.release_memory()?;
                        Ok(result)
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
            let (db, (n, mut range, evidence)) = handle
                .join()
                .map_err(|_| Error::operation("relationship worker panicked"))?
                .ok_or_else(|| Error::operation("relationship worker stopped"))?;
            cancel.check()?;
            let staged = evidence.is_none();
            prepared.journal.get_mut().append(evidence)?;
            if staged {
                transfer(
                    &db,
                    c,
                    "resolution_dependencies",
                    "fact_id,kind,lookup_key,found",
                    "",
                    cancel,
                )?;
            }
            let output = prepared
                .buffer
                .as_mut()
                .ok_or_else(|| Error::operation("missing writer result buffer"))?
                .get_mut();
            if range.spilled() || output.spilled() {
                output.spill(c)?;
                range.spill(&db)?;
                transfer(
                    &db,
                    c,
                    "resolution_relationships",
                    "fact_id,source_id,target_id,external_key,resolution,rule,reason",
                    " ORDER BY id",
                    cancel,
                )?;
            } else {
                output.append(c, range)?;
            }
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

fn prepare_reader(c: &Connection<'_>, db: &Database, cancel: &Cancellation) -> Result<()> {
    db.execute_batch("BEGIN")?;
    // These decisions depend on the original project path or the state
    // reached during the sequential base pass. Do not re-infer them.
    let sql = &Connection::new(db)?;
    preparation::scratch(sql)?;
    crate::application::analysis::configurations::swift::reset(sql)?;
    http::routes::reset(sql)?;
    for (table, fields) in [
        ("erl_links", "fact,target"),
        ("swift_membership", "file_id,manifest,target"),
        ("http_routes", "file,slot,root,method,path,target,last"),
        ("http_effective", "root,method,path,target,last,depth"),
        ("python_mro", "root,position,id"),
        ("python_mro_state", "id,state"),
    ] {
        transfer(c, sql, table, fields, "", cancel)?;
    }
    if has_table(c, "resolution_jvm")? {
        namespaces::jvm_tables(sql)?;
        super::super::modules::jvm::tables(sql)?;
        for (table, fields) in [
            (
                "resolution_jvm",
                "language,package,module,name,id,declared,importable",
            ),
            ("resolution_jvm_files", "language,package,module,id"),
            ("resolution_jvm_imports", "language,package,raw,local"),
            (
                "resolution_jvm_stars",
                "file,scope,binding,raw,prefix,local",
            ),
        ] {
            transfer(c, sql, table, fields, "", cancel)?;
        }
    }
    if has_table(c, "cxx_conflicts")? {
        cxx::schema::create(sql)?;
        for &(table, fields) in cxx::schema::SHARED {
            transfer(c, sql, table, fields, "", cancel)?;
        }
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

struct Indexes {
    csharp: Option<Arc<namespaces::csharp::Index>>,
    catalog: Option<Arc<super::super::catalog::Catalog>>,
    directives: Option<Arc<super::super::cxx::macros::directives::Index>>,
    headers: Option<Arc<super::super::cxx::providers::Index>>,
    quality: source_quality::Quality,
}

fn worker(
    db: &Database,
    cancel: &Cancellation,
    scan: Scan,
    indexes: Indexes,
    sorted: bool,
) -> Result<(u64, Buffer, Option<Runs>)> {
    cancel.check()?;
    let c = &Connection::new(db)?;
    namespaces::prepare_paths(c)?;
    let mut prepared = Prepared::new(db)?;
    prepared.csharp = indexes.csharp;
    prepared.catalog = indexes.catalog;
    prepared.directives = indexes.directives;
    prepared.headers = indexes.headers;
    if sorted {
        prepared.start_range(cancel)?;
    }
    prepared.buffer_results(cancel, 4 << 20)?;
    prepared.member_bases = super::super::members::prepare(c)?;
    if matches!(indexes.quality, source_quality::Quality::Sql) {
        source_quality::prepare(c)?;
    }
    prepared.quality = indexes.quality;
    if db.query_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='commonlisp')",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        c.execute_batch(lisp::PACKAGES)?;
    }
    prepared.reuse.get_mut().enable();
    let n = scan.run(c, &mut prepared, cancel, 0, &mut |_| Ok(()))?;
    let buffer = prepared
        .buffer
        .take()
        .ok_or_else(|| Error::operation("missing worker result buffer"))?;
    Ok((
        n,
        buffer.into_inner(),
        prepared.journal.into_inner().into_ranges()?,
    ))
}

// Purpose: 쓰기 중인 분석 세대의 페이지를 한 번만 복사해 읽기 전용 작업자들이 공유한다.
// Pattern: Transaction Snapshot.
// Usage: 기반 관계 확정 후 같은 트랜잭션 안에서 추가 작업자용 연결을 준비한다.
// Related: crates/kodstar-core/src/infrastructure/index/mod.rs, crates/kodstar-core/src/application/analysis/resolve/facts/parallel.rs.

use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use rusqlite::{Connection, OpenFlags, limits::Limit};
use std::error::Error as _;
use std::io::{BufWriter, Write};
use std::os::unix::fs::PermissionsExt;

#[cfg(test)]
mod tests;

fn layout(c: &Connection) -> Result<(u32, usize)> {
    let pages = c.pragma_query_value(Some("main"), "page_count", |r| r.get(0))?;
    let size = c.pragma_query_value(Some("main"), "page_size", |r| r.get(0))?;
    Ok((pages, size))
}

/// Preserve the existing admission ceiling even if all pages are cached by
/// the OS. A build overriding the bundled SQLite flags can run sequentially.
pub(crate) fn capacity(c: &Connection, jobs: usize) -> Result<usize> {
    let enabled: bool = c.query_row(
        "SELECT sqlite_compileoption_used('ENABLE_DBPAGE_VTAB')",
        [],
        |r| r.get(0),
    )?;
    if !enabled {
        return Ok(0);
    }
    let (pages, size) = layout(c)?;
    let budget = (c.limit(Limit::SQLITE_LIMIT_LENGTH)? as usize).saturating_mul(4);
    let cost = size.saturating_mul(pages as usize).saturating_add(16 << 20);
    Ok((budget / cost).min(jobs.saturating_sub(1)).min(3))
}

// Open every handle while the file is still empty. Unlink it before copying
// project bytes. No SQLite reads start until the only writer has closed.
fn handles(count: usize) -> Result<(std::fs::File, Vec<Connection>)> {
    let io = |e| Error::caused_by("create private relationship snapshot", e);
    let dir = tempfile::Builder::new()
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir()
        .map_err(io)?;
    let (file, path) = tempfile::NamedTempFile::new_in(dir.path().canonicalize().map_err(io)?)
        .map_err(io)?
        .into_parts();
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
        | OpenFlags::SQLITE_OPEN_NO_MUTEX
        | OpenFlags::SQLITE_OPEN_NOFOLLOW
        | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE;
    let mut readers = Vec::with_capacity(count);
    for _ in 0..count {
        readers.push(Connection::open_with_flags(&path, flags)?);
    }
    path.close().map_err(io)?;
    dir.close().map_err(io)?;
    Ok((file, readers))
}

pub(crate) fn try_readers(
    source: &Connection,
    count: usize,
    cancel: &Cancellation,
) -> Result<Option<Vec<Connection>>> {
    match readers(source, count, cancel) {
        Ok(readers) => Ok(Some(readers)),
        Err(error) => {
            // Only scratch allocation and writes return io::Error. Source
            // pager errors, incomplete images and cancellation must propagate.
            let Some(io) = error
                .source()
                .and_then(|e| e.downcast_ref::<std::io::Error>())
            else {
                return Err(error);
            };
            cancel.check()?;
            tracing::warn!(kind = ?io.kind(), "snapshot storage unavailable, resolving sequentially");
            Ok(None)
        }
    }
}

fn readers(source: &Connection, count: usize, cancel: &Cancellation) -> Result<Vec<Connection>> {
    cancel.check()?;
    if source.is_autocommit() || !(1..=3).contains(&count) {
        return Err(Error::operation("invalid relationship snapshot request"));
    }
    let (pages, size) = layout(source)?;
    let (file, mut readers) = handles(count)?;
    let _span = tracing::info_span!("resolution_snapshot", pages, size).entered();
    copy(source, file, pages, size, cancel)?;
    for db in &mut readers {
        cancel.check()?;
        // Main pages are immutable and shared by the OS. Each reader only
        // needs its own small working set and independent temp tables.
        super::configure(db, false, 768 << 10)?;
        db.set_limit(
            Limit::SQLITE_LIMIT_LENGTH,
            source.limit(Limit::SQLITE_LIMIT_LENGTH)?,
        )?;
        if layout(db)? != (pages, size) {
            return Err(Error::operation("truncated relationship snapshot"));
        }
    }
    let health: String = readers[0].query_row("PRAGMA main.quick_check(1)", [], |r| r.get(0))?;
    if health != "ok" {
        return Err(Error::operation("invalid relationship snapshot"));
    }
    Ok(readers)
}

fn copy(
    source: &Connection,
    file: std::fs::File,
    pages: u32,
    size: usize,
    cancel: &Cancellation,
) -> Result<()> {
    let io = |e| Error::caused_by("write relationship snapshot", e);
    let mut out = BufWriter::with_capacity(128 << 10, file);
    // The pager includes dirty and WAL-resident pages of this transaction.
    let mut query = source.prepare("SELECT pgno,data FROM sqlite_dbpage('main') ORDER BY pgno")?;
    let mut rows = query.query([])?;
    let mut seen = 0;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let number = row.get::<_, u32>(0)?;
        let data = row.get_ref(1)?.as_blob().map_err(rusqlite::Error::from)?;
        if number != seen + 1 || data.len() != size {
            return Err(Error::operation("invalid relationship snapshot page"));
        }
        if number == 1 {
            if data.len() < 100 || !data.starts_with(b"SQLite format 3\0") {
                return Err(Error::operation("invalid relationship snapshot header"));
            }
            // This private image has no WAL. Its page count may still refer
            // to the previous commit, so use the writer's current pager size.
            out.write_all(&data[..18]).map_err(io)?;
            out.write_all(&[1, 1]).map_err(io)?;
            out.write_all(&data[20..28]).map_err(io)?;
            out.write_all(&pages.to_be_bytes()).map_err(io)?;
            out.write_all(&data[32..]).map_err(io)?;
        } else {
            out.write_all(data).map_err(io)?;
        }
        seen = number;
    }
    if seen != pages || seen == 0 {
        return Err(Error::operation("missing relationship snapshot pages"));
    }
    out.flush().map_err(io)
}

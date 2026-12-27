// Purpose: 새 의존성과 선택된 이전 소비를 제한된 블록으로 대조·공개.
// Pattern: Incremental Merge.
// Usage: resolver publication이 같은 분석 transaction에서 호출.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/selection.rs, crates/kodstar-core/src/infrastructure/index/dependencies/writer.rs.

use super::{codec, initial::Ordered, selection, writer::Writer};
use crate::domain::diagnostics::Result;
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn publish(c: &Connection, initial: Option<Ordered>) -> Result<()> {
    selection::initialize(c)?;
    match initial {
        Some(buffer) => buffer.publish(c)?,
        None => publish_staged(c)?,
    }
    c.execute_batch("DELETE FROM dependency_groups; UPDATE dependency_selection SET partial=0;")?;
    Ok(())
}

fn publish_staged(c: &Connection) -> Result<()> {
    let empty: bool = c.query_row("SELECT NOT EXISTS(SELECT 1 FROM lookup_pages)", [], |r| {
        r.get(0)
    })?;
    if empty && !c.is_autocommit() && direct(c)? {
        return Ok(());
    }
    super::super::dictionary::publish(c)?;
    if empty {
        fresh(c, "SELECT k.key_id,f.file_id,d.fact_id,d.found
        FROM resolution_dependencies d JOIN dictionary_pending k ON k.kind=d.kind AND k.lookup_key=d.lookup_key
        JOIN facts f ON f.id=d.fact_id ORDER BY f.file_id,(k.key_id-1)/128,k.key_id,d.fact_id")?;
    } else {
        merge_staged(c)?;
    }
    c.execute_batch("DROP TABLE dictionary_pending;")?;
    Ok(())
}

fn merge_staged(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TEMP TABLE dependency_rows(key_id INTEGER,file_id INTEGER,fact_id INTEGER,found INTEGER,
        PRIMARY KEY(key_id,file_id,fact_id)) WITHOUT ROWID;
        INSERT INTO dependency_rows SELECT k.key_id,f.file_id,d.fact_id,d.found
        FROM resolution_dependencies d JOIN dictionary_pending k ON k.kind=d.kind AND k.lookup_key=d.lookup_key
        JOIN facts f ON f.id=d.fact_id;")?;
    let partial: bool =
        c.query_row("SELECT partial FROM dependency_selection", [], |r| r.get(0))?;
    if partial {
        // A replaced file has no surviving slots to reconcile. Build its pages
        // once, while consumers in other files still use the differential writer.
        c.execute_batch(
            "CREATE TEMP TABLE dependency_new_files(file_id INTEGER PRIMARY KEY);
            INSERT INTO dependency_new_files SELECT id FROM changed_files c
            WHERE NOT EXISTS(SELECT 1 FROM lookup_pages p WHERE p.file_id=c.id);",
        )?;
        fresh(
            c,
            "SELECT key_id,file_id,fact_id,found FROM dependency_rows
            WHERE file_id IN (SELECT file_id FROM dependency_new_files)
            ORDER BY file_id,(key_id-1)/128,key_id,fact_id",
        )?;
        // Every key just written has at least one live consumer. Only check
        // retired keys that disappeared from all replaced files.
        c.execute_batch(
            "DELETE FROM dictionary_retirements WHERE id IN (
                SELECT key_id FROM dependency_rows WHERE file_id IN dependency_new_files);
             DELETE FROM dependency_rows WHERE file_id IN dependency_new_files;
             DROP TABLE dependency_new_files;",
        )?;
    }
    c.execute_batch("INSERT OR IGNORE INTO dependency_groups SELECT DISTINCT key_id,file_id FROM dependency_rows;")?;
    let mut writer = Writer::new(c, partial)?;
    let mut groups = c.prepare(
        "SELECT key_id,file_id FROM dependency_groups
        WHERE (key_id,file_id)>(?1,?2) ORDER BY key_id,file_id LIMIT 1",
    )?;
    let mut after = (0i64, 0i64);
    loop {
        let next: Option<(i64, i64)> = groups
            .query_row(params![after.0, after.1], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((key, file)) = next else { break };
        writer.merge(key, file)?;
        after = (key, file);
    }
    drop(groups);
    drop(writer);
    c.execute_batch("DROP TABLE dependency_rows;")?;
    Ok(())
}

fn fresh(c: &Connection, query: &str) -> Result<()> {
    let mut select = c.prepare(query)?;
    let input = select.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    write_pages(c, input.map(|row| row.map_err(Into::into)))
}

type Posting = (i64, i64, i64, bool);
pub(super) fn write_pages(
    c: &Connection,
    input: impl Iterator<Item = Result<Posting>>,
) -> Result<()> {
    let mut writer = super::pages::publication::Writer::new(c);
    let (mut group, mut part, mut count, mut previous) = (None, 0, 0, 0);
    let mut bytes = Vec::with_capacity(codec::MAX_COUNT * 2);
    for row in input {
        let (key, file, fact, found) = row?;
        let current = (key, file);
        if group != Some(current) || count == codec::MAX_COUNT {
            if let Some((key, file)) = group {
                writer.push(
                    file,
                    super::pages::Row {
                        slot: 0,
                        key,
                        part,
                        count,
                        payload: std::mem::take(&mut bytes),
                    },
                )?;
            }
            part = if group == Some(current) { part + 1 } else { 0 };
            group = Some(current);
            count = 0;
            previous = 0;
        }
        codec::push(&mut bytes, fact, previous, found)?;
        previous = fact;
        count += 1;
    }
    if let Some((key, file)) = group {
        writer.push(
            file,
            super::pages::Row {
                slot: 0,
                key,
                part,
                count,
                payload: bytes,
            },
        )?;
    }
    writer.flush()?;
    Ok(())
}

// A new dictionary assigns dense IDs in key order. Feed each spelling to it once
// and sort only numeric postings, without a second text join or permanent index.
fn direct(c: &Connection) -> Result<bool> {
    type Compact = (u32, u32, u32, bool);
    let budget = (c.limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH)? as usize / 8).min(4 << 20);
    let fresh: bool = c.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM dictionary_blocks)
         AND NOT EXISTS(SELECT 1 FROM dictionary_routes)
         AND NOT EXISTS(SELECT 1 FROM facts WHERE id<0 OR id>?1)
         AND NOT EXISTS(SELECT 1 FROM files_rows WHERE id<0 OR id>?1)",
        [u32::MAX as i64],
        |r| r.get(0),
    )?;
    if !fresh {
        return Ok(false);
    }
    let count: usize = c.query_row("SELECT count(*) FROM resolution_dependencies", [], |r| {
        r.get(0)
    })?;
    let mut postings = Vec::<Compact>::new();
    let max = budget / size_of::<Compact>();
    if count > max || postings.try_reserve_exact(count).is_err() || postings.capacity() > max {
        return Ok(false);
    }
    let mut keys = super::super::dictionary::SortedKeys::new(c)?;
    let mut select = c.prepare(
        "SELECT d.kind,d.lookup_key,f.file_id,d.fact_id,d.found
         FROM resolution_dependencies d JOIN facts f ON f.id=d.fact_id
         ORDER BY d.kind,d.lookup_key",
    )?;
    let mut rows = select.query([])?;
    while let Some(row) = rows.next()? {
        let kind = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        let key = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
        let id = keys.intern(kind, key)?;
        let id = u32::try_from(id).map_err(|_| rusqlite::Error::InvalidQuery)?;
        postings.push((row.get(2)?, id, row.get(3)?, row.get(4)?));
    }
    drop(rows);
    drop(select);
    keys.finish()?;
    postings.sort_unstable();
    write_pages(
        c,
        postings
            .into_iter()
            .map(|(file, key, fact, found)| Ok((key.into(), file.into(), fact.into(), found))),
    )?;
    Ok(true)
}

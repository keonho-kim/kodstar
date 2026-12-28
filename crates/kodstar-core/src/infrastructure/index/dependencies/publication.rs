// Purpose: 새 의존성과 선택된 이전 소비를 제한된 블록으로 대조·공개.
// Pattern: Incremental Merge.
// Usage: resolver publication이 같은 분석 transaction에서 호출.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/pages/publication.rs, crates/kodstar-core/src/infrastructure/index/dependencies/writer.rs.

use super::{codec, initial::Ordered, selection, writer::Writer};
use crate::domain::diagnostics::Result;
use rusqlite::{Connection, OptionalExtension, params};

pub(super) fn publish(c: &Connection, initial: Option<Ordered>) -> Result<()> {
    selection::initialize(c)?;
    match initial {
        Some(buffer) => buffer.publish(c)?,
        None => publish_staged(c)?,
    }
    reset(c)
}

pub(super) fn reset(c: &Connection) -> Result<()> {
    c.execute_batch("DELETE FROM dependency_groups; UPDATE dependency_selection SET partial=0;")?;
    Ok(())
}

fn publish_staged(c: &Connection) -> Result<()> {
    let empty: bool = c.query_row("SELECT NOT EXISTS(SELECT 1 FROM lookup_pages)", [], |r| {
        r.get(0)
    })?;
    if empty && !c.is_autocommit() && super::compact::publish(c)? {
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
    let mut writer = super::pages::publication::Writer::new(c)?;
    let mut row = super::pages::Row {
        slot: 0,
        key: 0,
        part: 0,
        count: 0,
        payload: Vec::with_capacity(codec::MAX_COUNT * 2),
    };
    let (mut file, mut previous) = (0, 0);
    for posting in input {
        let (key, owner, fact, found) = posting?;
        let same = (file, row.key) == (owner, key);
        // Strict input order guarantees unique slots across page boundaries.
        if (owner, key, fact) <= (file, row.key, previous) {
            return Err(crate::domain::diagnostics::Error::operation(
                "unordered lookup postings",
            ));
        }
        if !same || row.count == codec::MAX_COUNT {
            if row.count > 0 {
                writer.push(file, &mut row)?;
            }
            row.part = if same { row.part + 1 } else { 0 };
            row.key = key;
            row.count = 0;
            row.payload.clear();
            file = owner;
            previous = 0;
        }
        codec::push(&mut row.payload, fact, previous, found)?;
        previous = fact;
        row.count += 1;
    }
    if row.count > 0 {
        writer.push(file, &mut row)?;
    }
    writer.finish()?;
    Ok(())
}

// Purpose: 압축된 조회 의존성에서 다시 해석할 소비자와 대조할 키·파일 그룹을 선택한다.
// Pattern: Deferred Mutation.
// Usage: 부분 resolver가 changed_files·affected_facts를 정한 뒤 호출.
// Related: crates/kodstar-core/src/infrastructure/index/dependencies/publication.rs.

use super::codec;
use crate::domain::diagnostics::{Error, Result};
use rusqlite::{Connection, params};

pub(super) fn initialize(c: &Connection) -> Result<()> {
    c.execute_batch("CREATE TEMP TABLE IF NOT EXISTS dependency_groups(
        key_id INTEGER,file_id INTEGER,PRIMARY KEY(key_id,file_id)) WITHOUT ROWID;
        CREATE TEMP TABLE IF NOT EXISTS dependency_selection(partial INTEGER);
        CREATE TEMP TABLE IF NOT EXISTS body_files(id INTEGER PRIMARY KEY);
        INSERT INTO dependency_selection SELECT 0 WHERE NOT EXISTS(SELECT 1 FROM dependency_selection);")?;
    Ok(())
}

pub(in crate::infrastructure::index) fn prepare_selected(c: &Connection) -> Result<()> {
    initialize(c)?;
    c.execute_batch(
        "DELETE FROM dependency_groups; UPDATE dependency_selection SET partial=1;
        INSERT INTO dependency_groups SELECT DISTINCT key_id,file_id FROM lookup_rows
            WHERE file_id IN (SELECT id FROM changed_files) AND file_id NOT IN (SELECT id FROM body_files);",
    )?;
    let mut selected = c.prepare("SELECT EXISTS(SELECT 1 FROM affected_facts WHERE id=?1)")?;
    let mut blocks = c.prepare(
        "SELECT key_id,file_id,count,payload FROM lookup_rows
        WHERE file_id IN (SELECT id FROM dependent_files)
            AND file_id NOT IN (SELECT id FROM changed_files WHERE id NOT IN (SELECT id FROM body_files))",
    )?;
    let mut rows = blocks.query([])?;
    let mut remember = c.prepare("INSERT OR IGNORE INTO dependency_groups VALUES(?1,?2)")?;
    while let Some(row) = rows.next()? {
        let mut affected = false;
        codec::visit(
            row.get_ref(3)?
                .as_blob()
                .map_err(|e| Error::caused_by("lookup payload", e))?,
            row.get(2)?,
            |id, _| {
                // Keep decoding to validate the complete block after the first hit.
                if !affected {
                    affected = selected.query_row([id], |r| r.get(0))?;
                }
                Ok(())
            },
        )?;
        if affected {
            remember.execute(params![row.get::<_, i64>(0)?, row.get::<_, i64>(1)?])?;
        }
    }
    Ok(())
}

pub(in crate::infrastructure::index) enum Consumers {
    Imports,
    All,
}

pub(in crate::infrastructure::index) fn affect(c: &Connection, selection: Consumers) -> Result<()> {
    let mut blocks = c.prepare(
        "SELECT b.count,b.payload FROM pending_lookup_keys k
        CROSS JOIN lookup_rows b ON b.key_id=k.id
        WHERE k.id NOT IN (SELECT id FROM invalidated_lookup_keys)",
    )?;
    let mut rows = blocks.query([])?;
    let mut insert = c.prepare(if matches!(selection,Consumers::Imports) {
        "INSERT OR IGNORE INTO affected_facts SELECT id FROM facts_rows WHERE id=?1 AND relation IN
         (SELECT id FROM atoms WHERE value IN ('imports','reexports','includes','depends_on','template_include','template_extends'))"
    } else { "INSERT OR IGNORE INTO affected_facts VALUES(?1)" })?;
    while let Some(row) = rows.next()? {
        let bytes = row
            .get_ref(1)?
            .as_blob()
            .map_err(|e| Error::caused_by("lookup payload", e))?;
        codec::visit(bytes, row.get(0)?, |fact, _| {
            insert.execute([fact])?;
            Ok(())
        })?;
    }
    if matches!(selection, Consumers::All) {
        c.execute_batch(
            "INSERT OR IGNORE INTO invalidated_lookup_keys SELECT id FROM pending_lookup_keys;",
        )?;
    }
    c.execute("DELETE FROM pending_lookup_keys", [])?;
    Ok(())
}

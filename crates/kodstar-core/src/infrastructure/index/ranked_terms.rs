// Purpose: 바뀐 이름·경로의 순위 검색 단어를 같은 분석 세대에 반영.
// Pattern: Derived Index.
// Usage: 분석 transaction이 정의와 별칭을 확정한 뒤 호출.
// Related: crates/kodstar-core/src/domain/query/terms.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result, query::terms::words};
use rusqlite::{Connection, params};

pub(super) const INSERT_TRIGGER: &str = r#"CREATE TRIGGER ranked_symbol_insert AFTER INSERT ON symbols_rows BEGIN
    INSERT OR IGNORE INTO ranked_symbols_pending VALUES(NEW.id);
END;"#;

pub(super) const SCHEMA: &str = r#"CREATE TABLE ranked_symbol_terms(term TEXT,id INTEGER REFERENCES symbols_rows(id) ON DELETE CASCADE ON UPDATE CASCADE,
    PRIMARY KEY(term,id)) WITHOUT ROWID;
CREATE INDEX ranked_symbol_terms_owner ON ranked_symbol_terms(id);
CREATE TABLE ranked_file_terms(term TEXT,id INTEGER REFERENCES files_rows(id) ON DELETE CASCADE ON UPDATE CASCADE,
    PRIMARY KEY(term,id)) WITHOUT ROWID;
CREATE INDEX ranked_file_terms_owner ON ranked_file_terms(id);
CREATE TABLE ranked_symbols_pending(id INTEGER PRIMARY KEY REFERENCES symbols_rows(id) ON DELETE CASCADE ON UPDATE CASCADE);
CREATE TABLE ranked_files_pending(id INTEGER PRIMARY KEY REFERENCES files_rows(id) ON DELETE CASCADE ON UPDATE CASCADE);
CREATE TRIGGER ranked_symbol_update
AFTER UPDATE OF name,syntax_qualified_name,resolved_qualified_name,syntax_kind,resolved_kind ON symbols_rows
WHEN NEW.name<>OLD.name OR NEW.qualified_id<>OLD.qualified_id OR NEW.kind_value<>OLD.kind_value BEGIN
    INSERT OR IGNORE INTO ranked_symbols_pending VALUES(NEW.id);
END;
CREATE TRIGGER ranked_file_insert AFTER INSERT ON files_rows BEGIN
    INSERT OR IGNORE INTO ranked_files_pending VALUES(NEW.id);
END;
CREATE TRIGGER ranked_file_path_update AFTER UPDATE OF path ON files_rows
WHEN NEW.path<>OLD.path BEGIN
    INSERT OR IGNORE INTO ranked_files_pending VALUES(NEW.id);
END;"#;

// On an empty generation every definition is pending. There is no need
// to append a second copy of its ID and maintain two B-trees during parsing.
pub(crate) fn begin_initial(tx: &rusqlite::Transaction<'_>) -> Result<()> {
    tx.execute_batch(
        "DROP TRIGGER main.ranked_symbol_insert; DROP INDEX main.ranked_symbol_terms_owner;",
    )?;
    Ok(())
}

pub(crate) fn refresh(connection: &Connection, cancel: &Cancellation, initial: bool) -> Result<()> {
    let _span = tracing::info_span!("search_terms").entered();
    if !initial {
        connection.execute_batch(
            "DELETE FROM ranked_symbol_terms WHERE id IN ranked_symbols_pending;
            DELETE FROM ranked_file_terms WHERE id IN ranked_files_pending;",
        )?;
    }
    let symbols = if initial {
        "symbols_rows s"
    } else {
        "ranked_symbols_pending p CROSS JOIN symbols_rows s ON s.id=p.id"
    };
    for (select, table) in [
        (
            format!(
                "SELECT s.id,n.value,CASE WHEN n.id<>q.id THEN q.value END FROM {symbols}
            CROSS JOIN atoms n ON n.id=s.name CROSS JOIN atoms q ON q.id=s.qualified_id
            WHERE s.kind_value<>(SELECT id FROM atoms WHERE value='file')"
            ),
            "ranked_symbol_terms",
        ),
        (
            String::from(
                "SELECT f.id,f.display_path,NULL FROM ranked_files_pending p CROSS JOIN files f ON f.id=p.id",
            ),
            "ranked_file_terms",
        ),
    ] {
        let mut input = connection.prepare(&select)?;
        let mut rows = input.query([])?;
        let batch = if initial { 64 } else { 1 };
        let values = vec!["(?,?)"; batch].join(",");
        let mut insert=connection.prepare(&format!("INSERT OR IGNORE INTO {table} SELECT * FROM (VALUES {values}) WHERE column2 IS NOT NULL"))?;
        let mut used = 0usize;
        let mut bytes = 0;
        let mut tail = connection.prepare(&format!("INSERT OR IGNORE INTO {table} VALUES(?,?)"))?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let id: i64 = row.get(0)?;
            let name = row.get_ref(1)?.as_str().map_err(rusqlite::Error::from)?;
            let mut terms = words(name);
            if let Some(qualified) = row
                .get_ref(2)?
                .as_str_or_null()
                .map_err(rusqlite::Error::from)?
            {
                terms.extend(words(qualified));
            }
            if terms.len() > 1 {
                terms.sort_unstable();
                terms.dedup();
            }
            for term in terms {
                if bytes + term.len() > 65536 {
                    tail.execute(params![term, id])?;
                    continue;
                }
                insert.raw_bind_parameter(used * 2 + 1, &term)?;
                insert.raw_bind_parameter(used * 2 + 2, id)?;
                bytes += term.len();
                used += 1;
                if used == batch {
                    insert.raw_execute()?;
                    insert.clear_bindings();
                    used = 0;
                    bytes = 0;
                }
            }
        }
        if used != 0 {
            insert.raw_execute()?;
        }
    }
    if initial {
        connection
            .execute_batch("CREATE INDEX ranked_symbol_terms_owner ON ranked_symbol_terms(id);")?;
        connection.execute_batch(INSERT_TRIGGER)?;
    }
    connection
        .execute_batch("DELETE FROM ranked_symbols_pending; DELETE FROM ranked_files_pending;")?;
    Ok(())
}

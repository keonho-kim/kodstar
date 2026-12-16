// Purpose: 바뀐 이름·경로의 순위 검색 단어를 같은 분석 세대에 반영.
// Pattern: Derived Index.
// Usage: 분석 transaction이 정의와 별칭을 확정한 뒤 호출.
// Related: crates/kodstar-core/src/domain/query/terms.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result, query::terms::words};
use rusqlite::{Connection, params};

pub(super) const SCHEMA: &str = r#"CREATE TABLE ranked_symbol_terms(term TEXT,id INTEGER REFERENCES symbols_rows(id) ON DELETE CASCADE ON UPDATE CASCADE,
    PRIMARY KEY(term,id)) WITHOUT ROWID;
CREATE INDEX ranked_symbol_terms_owner ON ranked_symbol_terms(id);
CREATE TABLE ranked_file_terms(term TEXT,id INTEGER REFERENCES files_rows(id) ON DELETE CASCADE ON UPDATE CASCADE,
    PRIMARY KEY(term,id)) WITHOUT ROWID;
CREATE INDEX ranked_file_terms_owner ON ranked_file_terms(id);
CREATE TABLE ranked_symbols_pending(id INTEGER PRIMARY KEY REFERENCES symbols_rows(id) ON DELETE CASCADE ON UPDATE CASCADE);
CREATE TABLE ranked_files_pending(id INTEGER PRIMARY KEY REFERENCES files_rows(id) ON DELETE CASCADE ON UPDATE CASCADE);
CREATE TRIGGER ranked_symbol_insert AFTER INSERT ON symbols_rows BEGIN
    INSERT OR IGNORE INTO ranked_symbols_pending VALUES(NEW.id);
END;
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

pub(crate) fn refresh(connection: &Connection, cancel: &Cancellation) -> Result<()> {
    connection.execute_batch(
        "DELETE FROM ranked_symbol_terms WHERE id IN (SELECT id FROM ranked_symbols_pending);
         DELETE FROM ranked_file_terms WHERE id IN (SELECT id FROM ranked_files_pending);",
    )?;
    for (select, insert) in [
        (
            "SELECT s.id,s.name,s.qualified_name FROM ranked_symbols_pending p
             CROSS JOIN symbols s ON s.id=p.id WHERE s.kind<>'file'",
            "INSERT OR IGNORE INTO ranked_symbol_terms VALUES(?1,?2)",
        ),
        (
            "SELECT f.id,f.display_path,NULL FROM ranked_files_pending p
             CROSS JOIN files f ON f.id=p.id",
            "INSERT OR IGNORE INTO ranked_file_terms VALUES(?1,?2)",
        ),
    ] {
        let mut read = connection.prepare(select)?;
        let mut write = connection.prepare(insert)?;
        let mut rows = read.query([])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let id: i64 = row.get(0)?;
            let name: String = row.get(1)?;
            let qualified: Option<String> = row.get(2)?;
            let mut terms = words(&name);
            if let Some(qualified) = qualified.filter(|qualified| qualified != &name) {
                terms.extend(words(&qualified));
            }
            terms.sort_unstable();
            terms.dedup();
            for term in terms {
                write.execute(params![term, id])?;
            }
        }
    }
    connection
        .execute_batch("DELETE FROM ranked_symbols_pending; DELETE FROM ranked_files_pending;")?;
    Ok(())
}

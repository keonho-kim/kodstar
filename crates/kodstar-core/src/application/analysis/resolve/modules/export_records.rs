// Purpose: 명시 export SQL 레코드와 단일 후보의 제한된 읽기.
// Pattern: Simple Module.
// Usage: export 해석 정책이 재수출 행이나 단일 행을 빌려 사용.
// Related: crates/kodstar-core/src/application/analysis/resolve/modules/exports.rs, crates/kodstar-core/src/application/analysis/resolve/modules/scopes.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::diagnostics::Result;
use rusqlite::{Row, params};

pub(in crate::application::analysis::resolve) struct Export {
    pub(in crate::application::analysis::resolve) file: i64,
    pub(in crate::application::analysis::resolve) scope: u32,
    pub(in crate::application::analysis::resolve) module: Option<String>,
    pub(in crate::application::analysis::resolve) imported: Option<String>,
    pub(in crate::application::analysis::resolve) position: usize,
    pub(in crate::application::analysis::resolve) kind: String,
    pub(in crate::application::analysis::resolve) name: String,
    pub(in crate::application::analysis::resolve) condition: Option<String>,
}
impl Export {
    pub(in crate::application::analysis::resolve) fn read(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            file: row.get(0)?,
            scope: row.get(1)?,
            module: row.get(2)?,
            imported: row.get(3)?,
            position: row.get(4)?,
            kind: row.get(5)?,
            name: row.get(6)?,
            condition: row.get(7)?,
        })
    }
}

// Index only export bindings for this resolution pass. Keep every declaration
// so repeated spellings in different scopes remain independently selectable.
pub(in crate::application::analysis::resolve) fn prepare_exports(
    c: &rusqlite::Connection,
) -> Result<bool> {
    c.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS resolution_exports(
        file_id INTEGER,name_key INTEGER,binding_id INTEGER,PRIMARY KEY(file_id,name_key,binding_id)) WITHOUT ROWID;
        DELETE FROM resolution_exports;",
    )?;
    Ok(c.execute("INSERT INTO resolution_exports
        SELECT file_id,name_key,id FROM bindings_rows WHERE kind IN
        (SELECT id FROM atoms WHERE value IN ('export','export_type','commonjs_export_module','commonjs_export_exports'))",[])? > 0)
}

impl Lookup<'_, '_> {
    // A negative result rules out both named and star re-exports. Positive
    // matches still need the existing lexical ownership and precedence checks.
    pub(super) fn export_possible(&self, depth: usize, head: &str, key: &str) -> Result<bool> {
        Ok(self.connection.cached_row(
            "SELECT EXISTS(SELECT 1 FROM resolution_modules m
             CROSS JOIN resolution_exports b ON b.file_id=m.id
             WHERE m.depth=?1 AND b.name_key IN (SELECT id FROM atoms WHERE value IN (?2,?3,'*')))",
            params![depth, head, key],
            |row| row.get(0),
        )?)
    }

    pub(in crate::application::analysis::resolve) fn single_export(
        &self,
        head: &str,
        rust_key: Option<&str>,
        depth: usize,
        indexed: bool,
    ) -> Result<Option<Export>> {
        let file:Option<i64>=self.connection.cached_row("SELECT CASE WHEN COUNT(*)=1 AND NOT EXISTS(SELECT 1 FROM resolution_module_owners WHERE depth=?1) THEN MIN(id) END FROM resolution_modules WHERE depth=?1",[depth],|r|r.get(0))?;
        let Some(file) = file else {
            return Ok(None);
        };
        let name_filter = if indexed {
            "e.name_key IN (SELECT id FROM atoms WHERE value IN (?2,?3)) AND"
        } else {
            ""
        };
        let mut statement = self.connection.cached_prepare(&format!(
            "SELECT b.file_id,b.scope_id,b.module_name,b.imported_name,b.start_byte,b.kind,b.name,b.type_name
             FROM resolution_exports e CROSS JOIN bindings b ON b.id=e.binding_id
             WHERE {name_filter} e.file_id=?1 AND (b.name=?2 OR b.name_key=?3) LIMIT 2"
        ))?;
        let mut records = statement.query_map(params![file, head, rust_key], Export::read)?;
        let first = records.next().transpose()?;
        if records.next().transpose()?.is_some() {
            return Ok(None);
        }
        Ok(first.filter(|record| record.scope == 0))
    }
}

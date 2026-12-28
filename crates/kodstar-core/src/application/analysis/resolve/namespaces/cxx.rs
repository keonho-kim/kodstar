// Purpose: 현재 파일에서 이미 선언한 C++ namespace만 한정 이름의 소유자로 선택.
// Pattern: Indexed Query Adapter.
// Usage: namespace resolver가 C++의 정규 이름·package·lookup depth를 전달.
// Related: crates/kodstar-core/src/application/analysis/resolve/namespaces.rs, crates/kodstar-core/src/infrastructure/index/records/mod.rs.

use crate::application::analysis::resolve::Lookup;
use crate::domain::diagnostics::Result;
use crate::infrastructure::index::cached::Sql;
use rusqlite::params;

// Other files are reachable only through the include resolver. A failed
// include must not turn into a package-wide namespace search.
pub(in crate::application::analysis::resolve) fn cutoff(
    lookup: &Lookup<'_, '_>,
    file: i64,
) -> Result<i64> {
    if file != lookup.origin_file {
        return Ok(i64::MAX);
    }
    if let Some(position) = lookup.position {
        return Ok(position as i64);
    }
    Ok(lookup.connection.cached_row(
        "SELECT coalesce((SELECT start_byte FROM facts_rows WHERE id=?1),
                         (SELECT start_byte FROM symbols_rows WHERE id=?2),0)",
        params![lookup.fact, lookup.source],
        |r| r.get(0),
    )?)
}

pub(super) fn declared(
    c: &Sql<'_>,
    file: i64,
    package: &str,
    name: &str,
    before: i64,
) -> Result<bool> {
    Ok(c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM symbols_rows s CROSS JOIN files_rows f ON f.id=s.file_id
        WHERE s.qualified_id=(SELECT id FROM atoms WHERE value=?2)
        AND s.file_id=?3 AND s.start_byte<?4
        AND s.language=(SELECT id FROM atoms WHERE value='cpp')
        AND s.kind_value=(SELECT id FROM atoms WHERE value='module')
        AND f.package=(SELECT id FROM atoms WHERE value=?1))",
        params![package, name, file, before],
        |row| row.get(0),
    )?)
}

pub(super) fn owners(
    c: &Sql<'_>,
    file: i64,
    package: &str,
    name: &str,
    before: i64,
    depth: usize,
) -> Result<()> {
    c.cached_execute(
        "INSERT OR IGNORE INTO resolution_module_owners
        SELECT ?5,s.file_id,s.id FROM symbols_rows s CROSS JOIN files_rows f ON f.id=s.file_id
        WHERE s.qualified_id=(SELECT id FROM atoms WHERE value=?2)
        AND s.file_id=?3 AND s.start_byte<?4
        AND s.language=(SELECT id FROM atoms WHERE value='cpp')
        AND s.kind_value=(SELECT id FROM atoms WHERE value='module')
        AND f.package=(SELECT id FROM atoms WHERE value=?1)
        AND f.status=(SELECT id FROM atoms WHERE value='analyzed')",
        params![package, name, file, before, depth],
    )?;
    Ok(())
}

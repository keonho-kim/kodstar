// Purpose: 현재 세대의 매크로 호출 범위와 이름별 전달 대상을 구성한다.
// Pattern: Transaction Staging.
// Usage: 포함 경로를 확정한 뒤 C/C++ 해석 준비 단계가 실행한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/cxx/schema.rs, crates/kodstar-core/src/application/analysis/resolve/cxx/macros/forward.rs.

use crate::domain::{cancellation::Cancellation, diagnostics::Result};
use crate::infrastructure::index::cached::Sql;
use rusqlite::params;

pub(in crate::application::analysis::resolve::cxx) fn prepare(
    c: &Sql<'_>,
    cancel: &Cancellation,
) -> Result<()> {
    c.execute_batch("DELETE FROM macro_sites;
        INSERT OR IGNORE INTO macro_sites
        SELECT b.file_id,b.scope_id,b.start_byte,b.end_byte,k.id,b.module_name,0
          FROM bindings_rows b CROSS JOIN atoms a ON a.id=b.imported_name
          CROSS JOIN atoms k ON k.value='@native-macro:'||a.value
          WHERE b.kind=(SELECT id FROM atoms WHERE value='native_call')
          AND EXISTS(SELECT 1 FROM symbols_rows s WHERE s.name_key=a.id
                     AND s.kind_value=(SELECT id FROM atoms WHERE value='macro'));
        DELETE FROM macro_callees;
        INSERT OR IGNORE INTO macro_callees(hash)
        SELECT substr(a.value,1,64) FROM bindings_rows b JOIN atoms a ON a.id=b.module_name
        WHERE b.kind IN (SELECT id FROM atoms WHERE value IN ('native_macro_object','native_macro_definition'));")?;
    external_accessors(c, cancel)?;
    if !c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM macro_callees) AND EXISTS(SELECT 1 FROM macro_sites)",
        [],
        |r| r.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let mut q=c.cached_prepare("SELECT DISTINCT a.value FROM symbols_rows s
        JOIN atoms a ON a.id=s.name
        WHERE s.kind_value IN (SELECT id FROM atoms WHERE value IN ('function','method'))
          AND s.language IN (SELECT id FROM atoms WHERE value IN ('c','cpp')) AND length(a.value)<=256")?;
    let mut rows = q.query([])?;
    let mut update = c.cached_prepare("UPDATE macro_callees SET name=?2 WHERE hash=?1")?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let name = row.get_ref(0)?.as_str().map_err(rusqlite::Error::from)?;
        update.execute(params![
            blake3::hash(name.as_bytes()).to_hex().as_str(),
            name
        ])?;
    }
    Ok(())
}

// External evidence is deliberately weaker than a visible definition.
// Require a matching, earlier system header and reject every indexed
// definition, removal or name collision. Never read external headers.
fn external_accessors(c: &Sql<'_>, cancel: &Cancellation) -> Result<()> {
    let mut operands = c.cached_prepare(
        "SELECT b.file_id,b.start_byte,b.name_key,a.value
        FROM bindings_rows b JOIN atoms a ON a.id=b.name_key
        WHERE b.kind=(SELECT id FROM atoms WHERE value='native_pointer_requirement')",
    )?;
    let mut rows = operands.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let raw = row.get_ref(3)?.as_str().map_err(rusqlite::Error::from)?;
        let Some(name) = raw.strip_prefix("@native-macro:") else {
            continue;
        };
        let Some((prefix, suffix)) = name.split_once('_') else {
            continue;
        };
        if !(2..=64).contains(&prefix.len())
            || suffix.is_empty()
            || !prefix.bytes().all(|b| b.is_ascii_uppercase())
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        {
            continue;
        }
        let (file, site, key) = (
            row.get::<_, i64>(0)?,
            row.get::<_, i64>(1)?,
            row.get::<_, i64>(2)?,
        );
        c.cached_execute(
            EXTERNAL,
            params![file, site, key, name, prefix.to_ascii_lowercase()],
        )?;
    }
    Ok(())
}

const EXTERNAL: &str = r#"INSERT OR IGNORE INTO macro_sites
    SELECT b.file_id,b.scope_id,b.start_byte,b.end_byte,?3,b.module_name,1
      FROM bindings_rows b
      WHERE b.file_id=?1 AND b.start_byte=?2
        AND b.kind=(SELECT id FROM atoms WHERE value='native_call')
        AND b.imported_name=(SELECT id FROM atoms WHERE value=?4)
        AND NOT EXISTS(SELECT 1 FROM symbols_rows s WHERE s.name_key=b.imported_name
              AND s.language IN (SELECT id FROM atoms WHERE value IN ('c','cpp')))
        AND NOT EXISTS(SELECT 1 FROM bindings_rows u WHERE u.name_key=?3
              AND (u.file_id<>?1 OR u.start_byte<?2)
              AND u.kind=(SELECT id FROM atoms WHERE value='native_macro_undef'))
        AND EXISTS(SELECT 1 FROM cxx_include_conditions i JOIN atoms h ON h.id=i.module
              WHERE i.file=?1 AND i.scope=0 AND i.site<?2 AND i.conditional=0 AND i.target IS NULL
                AND (h.value='@include:<'||?5||'.h>' OR
                     (h.value GLOB '@include:<'||?5||'_[a-zA-Z0-9]*.h>'
                      AND h.value NOT GLOB '*[^a-zA-Z0-9_@:.<>]*')))"#;

pub(super) fn external(
    c: &Sql<'_>,
    index: Option<&super::directives::Index>,
    file: i64,
    site: usize,
) -> Result<bool> {
    if let Some(index) = index {
        return Ok(index.external.binary_search(&(file, site)).is_ok());
    }
    Ok(c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM macro_sites WHERE file=?1 AND site=?2 AND external=1)",
        params![file, site],
        |row| row.get(0),
    )?)
}

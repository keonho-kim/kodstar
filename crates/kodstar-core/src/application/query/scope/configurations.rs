// Purpose: 선택한 JS·TS 소스가 실제로 사용하는 설정과 상속 경로를 포함한다.
// Pattern: Graph Traversal.
// Usage: 누락 설정이 있는 세대의 범위 판정에서만 호출한다.
// Related: crates/kodstar-core/src/application/analysis/resolve/indexed_paths.rs, crates/kodstar-core/src/application/query/scope.rs.

use crate::{
    Cancellation, Result,
    application::analysis::resolve::indexed_paths,
    infrastructure::{cache::paths::path_from_bytes, index::cached::Sql},
};
use rusqlite::{Connection, OptionalExtension};
use std::path::Path;

pub(super) fn include(db: &Connection, cancel: &Cancellation) -> Result<()> {
    let c = Sql::new(db)?;
    // Queue and visited set share one key. Configuration cycles and multiple
    // sources of the same package cannot repeat inheritance work.
    c.execute_batch(
        "CREATE TEMP TABLE q_configs(id INTEGER PRIMARY KEY,processed INTEGER DEFAULT 0);
        CREATE INDEX q_configs_pending ON q_configs(id) WHERE processed=0;",
    )?;
    let mut add = c.prepare("INSERT OR IGNORE INTO q_configs(id) VALUES(?1)")?;
    let mut stmt = c.prepare(
        "SELECT f.id,f.path,l.value FROM q_scope_files q
        CROSS JOIN files_rows f ON f.id=q.id CROSS JOIN atoms l ON l.id=f.language
        WHERE l.value IN ('javascript','typescript','vue','svelte','astro','ejs','auxiliary')",
    )?;
    let mut files = stmt.query([])?;
    let mut last = None;
    while let Some(r) = files.next()? {
        cancel.check()?;
        if r.get_ref(2)?.as_str().map_err(rusqlite::Error::from)? == "auxiliary" {
            add.execute([r.get::<_, i64>(0)?])?;
            continue;
        }
        let path = path_from_bytes(&r.get::<_, Vec<u8>>(1)?)?;
        let directory = path.parent().unwrap_or(Path::new(""));
        if last.as_deref() == Some(directory) {
            continue;
        }
        if let Some(root) = indexed_paths::nearest_configuration(&c, directory)? {
            add.execute([root])?;
        }
        last = Some(directory.to_owned());
    }
    let mut next=c.prepare("SELECT f.id,f.path FROM q_configs q CROSS JOIN files_rows f ON f.id=q.id WHERE processed=0 ORDER BY q.id LIMIT 1")?;
    let mut mark = c.prepare("UPDATE q_configs SET processed=1 WHERE id=?1")?;
    let mut links = c.prepare(
        "SELECT name,module_name FROM bindings WHERE file_id=?1 AND kind='configuration_link'",
    )?;
    while let Some((id, raw)) = next
        .query_row([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
        .optional()?
    {
        cancel.check()?;
        mark.execute([id])?;
        let path = path_from_bytes(&raw)?;
        let parent = path.parent().unwrap_or(Path::new(""));
        let mut rows = links.query([id])?;
        while let Some(row) = rows.next()? {
            cancel.check()?;
            let kind: String = row.get(0)?;
            let name: String = row.get(1)?;
            if let Some(link) = indexed_paths::configuration_file(&c, parent, &name, &kind)? {
                add.execute([link])?;
            }
        }
    }
    c.execute(
        "INSERT OR IGNORE INTO q_scope_files SELECT id,1 FROM q_configs",
        [],
    )?;
    Ok(())
}

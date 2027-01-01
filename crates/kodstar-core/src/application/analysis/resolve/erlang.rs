// Purpose: Connect Erlang clause prefixes to matching uses in the saved include graph.
// Pattern: Snapshot Projection.
// Usage: Resolution builds the links before readers start and preserves open-fragment diagnostics.
// Related: crates/kodstar-core/src/infrastructure/parse/erlang/mod.rs, crates/kodstar-core/src/application/analysis/resolve/inputs.rs.

use super::{Connection, indexed_paths::normalize};
use crate::{Cancellation, Result, infrastructure::cache::paths::path_from_bytes};
use rusqlite::{OptionalExtension, params};
use std::path::Path;

// -include searches alongside the caller. Standard application layouts
// also use src/ and include/. Do not guess between conflicting roots.
fn header(c: &Connection<'_>, path: &Path, name: &str) -> Result<Option<i64>> {
    let mut found = None;
    let base = path.parent().unwrap_or(Path::new(""));
    for (i, dir) in [
        base.to_owned(),
        base.join("../include"),
        base.join("../src"),
    ]
    .iter()
    .enumerate()
    {
        let Some(file) = normalize(Path::new(""), &dir.join(name).to_string_lossy()) else {
            continue;
        };
        let hit: Option<i64> = c
            .cached_row(
                "SELECT id FROM files WHERE path=?1 AND language='erlang' AND status='analyzed'",
                [file.as_os_str().as_encoded_bytes()],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = hit {
            if i == 0 {
                return Ok(Some(id));
            }
            if found.replace(id).is_some_and(|other| other != id) {
                return Ok(None);
            }
        }
    }
    Ok(found)
}

pub(super) fn prepare(c: &Connection<'_>, cancel: &Cancellation) -> Result<()> {
    c.cached_execute(
        "DELETE FROM diagnostics WHERE code='erlang_open_clause'",
        [],
    )?;
    if !c.cached_row(
        "SELECT EXISTS(SELECT 1 FROM atoms WHERE value='erlang_clause')",
        [],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    c.execute_batch("CREATE TEMP TABLE erl_includes(file INTEGER, site INTEGER, header INTEGER, PRIMARY KEY(file,site,header)) WITHOUT ROWID;
        CREATE TEMP TABLE erl_parts(file INTEGER, site INTEGER, role INTEGER, name INTEGER, target INTEGER, line INTEGER);
        CREATE INDEX erl_part_key ON erl_parts(file,name);
        INSERT INTO erl_parts
          SELECT b.file_id,b.start_byte,b.module_name,b.imported_name,s.id,coalesce(s.line,u.line)
          FROM bindings_rows b
          LEFT JOIN symbols_rows s ON s.file_id=b.file_id AND s.local_id=b.target_local
          LEFT JOIN facts_rows u ON b.target_local IS NULL AND u.file_id=b.file_id AND u.start_byte=b.start_byte AND u.expression=b.imported_name
          WHERE b.kind=(SELECT id FROM atoms WHERE value='erlang_clause');")?;
    let mut list = c.cached_prepare(
        "SELECT f.path,b.file_id,b.start_byte,b.module_name FROM bindings b
        JOIN files f ON f.id=b.file_id WHERE b.kind='include' AND f.language='erlang'",
    )?;
    let mut rows = list.query([])?;
    while let Some(r) = rows.next()? {
        cancel.check()?;
        let module: String = r.get(3)?;
        let Some(raw) = module.strip_prefix("@erlang-include:") else {
            continue;
        };
        let path = path_from_bytes(&r.get::<_, Vec<u8>>(0)?)?;
        if Path::new(raw).is_relative()
            && let Some(target) = header(c, &path, raw)?
        {
            c.cached_execute(
                "INSERT OR IGNORE INTO erl_includes VALUES(?1,?2,?3)",
                params![r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, target],
            )?;
        }
    }
    // A macro's spelling includes arity. All provider variants must have
    // the required syntactic role, even if the active branch is unknown.
    c.execute_batch("INSERT OR IGNORE INTO erl_links
        SELECT f.id,d.target FROM erl_parts u
        JOIN facts_rows f ON f.file_id=u.file AND f.start_byte=u.site AND f.expression=u.name
        JOIN erl_parts d ON d.name=u.name AND d.role=u.role
        WHERE u.target IS NULL AND d.target IS NOT NULL AND
           ((u.file=d.file AND d.site<u.site) OR EXISTS(
            SELECT 1 FROM erl_includes i WHERE i.file=u.file AND i.site<u.site AND i.header=d.file))
        AND NOT EXISTS(SELECT 1 FROM erl_parts other WHERE other.file=d.file AND other.name=d.name AND other.role<>u.role);
        INSERT INTO diagnostics(file_id,code,message,line)
        SELECT DISTINCT p.file,'erlang_open_clause','Macro clause prefix lacks a matching indexed definition or continuation',p.line
          FROM erl_parts p WHERE
          CASE WHEN p.target IS NULL THEN NOT EXISTS(
            SELECT 1 FROM facts_rows f JOIN erl_links e ON e.fact=f.id
            WHERE f.file_id=p.file AND f.start_byte=p.site AND f.expression=p.name)
          ELSE NOT EXISTS(SELECT 1 FROM erl_links e WHERE e.target=p.target) END;
        DROP TABLE erl_parts;
        DROP TABLE erl_includes;")?;
    Ok(())
}

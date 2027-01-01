// Purpose: 명시적으로 참조한 설정을 인덱스 내부에서 제한적으로 추가 분석.
// Pattern: Coordinator.
// Usage: 일반 파일 분석과 삭제 반영 후 같은 갱신 transaction에서 호출.
// Related: crates/kodstar-core/src/application/analysis/mod.rs, crates/kodstar-core/src/application/analysis/resolve/indexed_paths.rs.

pub(super) mod dotnet;
mod input;
pub(super) mod swift;

use super::{module_identity::module_identity, resolve::indexed_paths};
use crate::application::workspace::SelectedProject;
use crate::domain::cancellation::Cancellation;
use crate::domain::diagnostics::{Error, ErrorKind, Result};
use crate::domain::results::Progress;
use crate::infrastructure::cache::paths::path_from_bytes;
use crate::infrastructure::index;
use crate::infrastructure::parse::ParseSession;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;

pub(super) fn run(
    selected: &SelectedProject,
    connection: &Connection,
    cancel: &Cancellation,
    progress: &mut dyn FnMut(&Progress) -> Result<()>,
) -> Result<(bool, u64)> {
    let connection = &crate::infrastructure::index::cached::Sql::new(connection)?;
    connection.execute("DELETE FROM diagnostics WHERE code IN ('configuration_incomplete','external_configuration')", [])?;
    // Both root and transitively included configurations are auxiliary files.
    // Dropping the last root must still process any remaining orphan.
    let auxiliary: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM files_rows WHERE language=(SELECT id FROM atoms WHERE value='auxiliary'))",
        [], |r| r.get(0),
    )?;
    if !auxiliary {
        return Ok((false, 0));
    }
    connection.execute_batch("CREATE TEMP TABLE IF NOT EXISTS configuration_queue(id INTEGER PRIMARY KEY,depth INTEGER,done INTEGER); DELETE FROM configuration_queue;
        INSERT OR IGNORE INTO configuration_queue SELECT file_id,0,0 FROM bindings WHERE kind='configuration' AND name='root';")?;
    let mut skipped = connection
        .prepare("SELECT id,path FROM files WHERE status='skipped' AND language='auxiliary'")?;
    let mut skipped_rows = skipped.query([])?;
    while let Some(row) = skipped_rows.next()? {
        cancel.check()?;
        let id: i64 = row.get(0)?;
        let path = path_from_bytes(&row.get::<_, Vec<u8>>(1)?)?;
        if crate::infrastructure::formats::auxiliary::configuration::recognized(&path) {
            connection.execute(
                "INSERT OR IGNORE INTO configuration_queue VALUES(?1,0,0)",
                [id],
            )?;
        }
    }
    drop(skipped_rows);
    drop(skipped);
    let snapshot = selected
        .snapshot
        .as_ref()
        .ok_or_else(|| Error::operation("configuration analysis requires a captured inventory"))?;
    let pending: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM configuration_queue)",
        [],
        |r| r.get(0),
    )?;
    let input_connection = if pending {
        Some(std::rc::Rc::new(snapshot.open(cancel)?))
    } else {
        None
    };
    let mut inputs = input_connection
        .as_ref()
        .map(crate::infrastructure::inventory::inputs::Reader::new)
        .transpose()?;
    let mut parser = None;
    let mut parsed = 0;
    loop {
        cancel.check()?;
        let next: Option<(i64, usize)> = connection
            .query_row(
                "SELECT id,depth FROM configuration_queue WHERE done=0 ORDER BY depth,id LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((id, depth)) = next else { break };
        if depth > 32 {
            return Err(Error::new(
                ErrorKind::Limit,
                "configuration references exceed 32 levels",
            ));
        }
        connection.execute("UPDATE configuration_queue SET done=1 WHERE id=?1", [id])?;
        let known: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM bindings WHERE file_id=?1 AND kind='configuration')",
            [id],
            |r| r.get(0),
        )?;
        let raw_path: Vec<u8> =
            connection.query_row("SELECT path FROM files WHERE id=?1", [id], |r| r.get(0))?;
        let path = path_from_bytes(&raw_path)?;
        let status: String =
            connection.query_row("SELECT status FROM files WHERE id=?1", [id], |r| r.get(0))?;
        if status == "skipped" || (!known && status != "unsupported") {
            crate::infrastructure::index::failures::report(
                connection,
                id,
                "configuration_incomplete",
                "configuration input is unavailable or classified as a different input kind",
                None,
            )?;
            continue;
        }
        if !known {
            input::parse(
                selected,
                inputs
                    .as_mut()
                    .ok_or_else(|| Error::operation("missing configuration reader"))?,
                connection,
                input::File { id, path: &path },
                parser.get_or_insert_with(|| ParseSession::new(selected.settings.fact_batch_bytes)),
                cancel,
            )?;
            parsed += 1;
            progress(&Progress {
                completed_files: parsed,
                source_bytes: 0,
                ..Progress::phase("configuration")
            })?;
        }
        let mut links=connection.prepare("SELECT name,module_name FROM bindings WHERE file_id=?1 AND kind='configuration_link' ORDER BY start_byte,id")?;
        let links = links.query_map([id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for link in links {
            let (kind, raw) = link?;
            let target = indexed_paths::configuration_file(
                connection,
                path.parent().unwrap_or_else(|| Path::new("")),
                &raw,
                &kind,
            )?;
            if let Some(target) = target {
                connection.execute(
                    "INSERT OR IGNORE INTO configuration_queue VALUES(?1,?2,0)",
                    params![target, depth + 1],
                )?;
            } else if raw.starts_with('.') || raw.starts_with('/') {
                index::failures::report(
                    connection,
                    id,
                    "configuration_incomplete",
                    &format!(
                        "referenced configuration is outside the indexed inputs or missing: {raw}"
                    ),
                    None,
                )?;
                progress(&Progress::task(
                    "configuration_incomplete",
                    path.to_string_lossy().into_owned(),
                    Some(format!("unavailable configuration: {raw}")),
                ))?;
            } else {
                external(connection, id, &raw)?;
            }
        }
        let count: u64 =
            connection.query_row("SELECT COUNT(*) FROM configuration_queue", [], |r| r.get(0))?;
        if count > 4096 {
            return Err(Error::new(
                ErrorKind::Limit,
                "configuration references exceed 4096 files",
            ));
        }
    }
    connection.execute_batch("CREATE TEMP TABLE IF NOT EXISTS configuration_orphans(id INTEGER PRIMARY KEY); DELETE FROM configuration_orphans;
        INSERT INTO configuration_orphans SELECT f.id FROM files f WHERE f.id NOT IN (SELECT id FROM configuration_queue) AND
        (EXISTS(SELECT 1 FROM bindings b WHERE b.file_id=f.id AND b.kind='configuration' AND b.name='referenced')
        OR EXISTS(SELECT 1 FROM diagnostics d WHERE d.file_id=f.id AND d.code='configuration_invalid'));")?;
    let mut changed = parsed > 0;
    loop {
        cancel.check()?;
        let orphan:Option<(i64,Vec<u8>)>=connection.query_row("SELECT f.id,f.path FROM files f JOIN configuration_orphans o ON o.id=f.id ORDER BY f.id LIMIT 1",[],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((id, path)) = orphan else { break };
        connection.execute("DELETE FROM configuration_orphans WHERE id=?1", [id])?;
        let path = path_from_bytes(&path)?;
        let (package, module) = module_identity(&selected.root, &path, None, Path::new(""));
        index::write::clear_file(connection, id)?;
        connection.execute("UPDATE files SET status='unsupported',language='unsupported',package=?2,module=?3,path_module=?3 WHERE id=?1",params![id,package,module])?;
        crate::infrastructure::index::failures::report(
            connection,
            id,
            "unsupported_input",
            "unsupported_input",
            None,
        )?;
        changed = true;
    }
    Ok((changed, parsed))
}

fn external(connection: &Connection, file: i64, raw: &str) -> Result<()> {
    // Only display package-like names. A URI may contain credentials.
    let message = if raw.len() <= 192
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"@/._-".contains(&b))
    {
        format!(
            "Missing indexed configuration package {raw}. Check the local dependency and its configuration entry."
        )
    } else {
        "External configuration is outside the indexed inputs.".to_owned()
    };
    connection.execute(
        "INSERT INTO diagnostics(file_id,code,message)
         SELECT ?1,'external_configuration',?2 WHERE NOT EXISTS(
           SELECT 1 FROM diagnostics WHERE file_id=?1 AND code='external_configuration' AND message=?2)",
        params![file, message],
    )?;
    Ok(())
}

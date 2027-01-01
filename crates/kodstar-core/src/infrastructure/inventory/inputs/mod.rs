// Purpose: 현재 인벤토리를 분석 입력으로 순회.
// Pattern: Input Adapter.
// Usage: analysis discovery와 명시 설정 읽기가 저장된 소스를 선택.
// Related: crates/kodstar-core/src/infrastructure/inventory/inputs/entry.rs.

mod entry;
use super::View;
use crate::domain::source::validate_project_path;
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
    languages::Language,
};
use crate::infrastructure::{
    cache::paths::{path_bytes, path_from_bytes},
    languages,
};
pub(crate) use entry::Entry;
use rusqlite::OptionalExtension;
use std::path::Path;
use std::rc::Rc;

pub(crate) fn walk(
    connection: Rc<View>,
    changed_only: bool,
    excludes: &[String],
    overrides: &[(globset::GlobMatcher, Language)],
    cancel: &Cancellation,
    emit: &mut dyn FnMut(Entry) -> Result<()>,
) -> Result<()> {
    let excluded = excludes
        .iter()
        .map(|s| globset::Glob::new(s).map(|g| g.compile_matcher()))
        .collect::<std::result::Result<Vec<_>, _>>()
        .map_err(|e| Error::caused_by("compile snapshot exclusions", e))?;
    let source = if changed_only {
        "snapshot_files f JOIN snapshot_changes delta ON f.path=delta.path"
    } else {
        "snapshot_files f"
    };
    let mut statement = connection.prepare(&format!(
        "SELECT f.size,f.hash,f.path FROM {source} ORDER BY f.path"
    ))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        cancel.check()?;
        let path = row
            .get_ref(2)?
            .as_blob()
            .map_err(|e| Error::caused_by("invalid inventory path", e))?;
        let relative = path_from_bytes(path)?;
        validate_project_path(&relative)?;
        if relative
            .ancestors()
            .filter(|p| !p.as_os_str().is_empty())
            .any(|p| excluded.iter().any(|g| g.is_match(p)))
        {
            continue;
        }
        let language = overrides
            .iter()
            .find(|(pattern, _)| pattern.is_match(&relative))
            .map(|(_, language)| *language);
        let has_override = language.is_some();
        let language = language.or_else(|| languages::detect(&relative, &[]));
        let detect_prefix = !has_override
            && (relative
                .extension()
                .is_some_and(|v| v == "h" || v == "in" && languages::is_header(&relative))
                || relative.extension().is_none() && language.is_none());
        emit(Entry {
            relative,
            connection: Rc::clone(&connection),
            size: row.get(0)?,
            hash: row.get(1)?,
            language,
            detect_prefix,
        })?;
    }
    Ok(())
}

pub(crate) struct Reader<'conn> {
    connection: &'conn Rc<View>,
    statement: rusqlite::CachedStatement<'conn>,
}

impl<'conn> Reader<'conn> {
    pub(crate) fn new(connection: &'conn Rc<View>) -> Result<Self> {
        Ok(Self {
            connection,
            statement: connection
                .prepare_cached("SELECT size,hash FROM snapshot_files WHERE path=?1")?,
        })
    }

    pub(crate) fn get(&mut self, path: &Path) -> Result<Entry> {
        validate_project_path(path)?;
        let (size, hash) = self
            .statement
            .query_row([path_bytes(path)], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?
            .ok_or_else(|| Error::not_found("file is absent from the inventory"))?;
        Ok(Entry {
            relative: path.to_path_buf(),
            connection: Rc::clone(self.connection),
            size,
            hash,
            language: None,
            detect_prefix: false,
        })
    }
}

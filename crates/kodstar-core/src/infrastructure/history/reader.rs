// Purpose: 검증한 이력 파일을 복원과 쓰기 없이 열고 교체와 미완료 checkout을 감지.
// Pattern: Storage Adapter.
// Usage: 저장 조회와 MCP 프로젝트 바인딩이 사용.
// Related: crates/kodstar-core/src/infrastructure/history/mod.rs, crates/kodstar-core/src/application/execution/cached.rs.

use super::{CACHE_BYTES, Repository, VERSION, configure_cache, content, paths};
use crate::domain::{
    cancellation::Cancellation,
    diagnostics::{Error, Result},
};
use rusqlite::{Connection, OpenFlags};
use std::{os::unix::fs::MetadataExt, path::Path};

pub(super) fn stamp(path: &Path) -> Result<(u64, u64)> {
    let meta = path
        .symlink_metadata()
        .map_err(|e| Error::io("inspect history file", path, e))?;
    Ok((meta.dev(), meta.ino()))
}

impl Repository {
    pub(crate) fn reader(root: &Path, cancel: &Cancellation) -> Result<Self> {
        Self::open_reader(root, cancel, false)
    }

    pub(crate) fn for_binding(root: &Path, cancel: &Cancellation) -> Result<Self> {
        Self::open_reader(root, cancel, true)
    }

    fn open_reader(root: &Path, cancel: &Cancellation, allow_upgrade: bool) -> Result<Self> {
        let dir = root.join(".kodstar");
        let path = dir.join("repository.sqlite");
        if !path
            .try_exists()
            .map_err(|e| Error::io("inspect history database", &path, e))?
        {
            return Err(Error::not_found(
                "project is not initialized; run kodstar init first",
            ));
        }
        paths::real_directory(&dir)?;
        paths::regular_database(&path)?;
        let before = stamp(&path)?;
        let mut connection = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        crate::infrastructure::index::bind_wait(&mut connection)?;
        connection.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=FILE;")?;
        connection.set_limit(rusqlite::limits::Limit::SQLITE_LIMIT_LENGTH, 256 * 1024)?;
        configure_cache(&connection, CACHE_BYTES)?;
        content::chunks::register(&connection)?;
        let version: u32 = connection.pragma_query_value(None, "user_version", |r| r.get(0))?;
        let app: u32 = connection.pragma_query_value(None, "application_id", |r| r.get(0))?;
        if version == 0 && app == 0 {
            return Err(Error::not_found("history initialization incomplete"));
        }
        if (!allow_upgrade && version != VERSION)
            || !super::recognized_format(app, version)
            || before != stamp(&path)?
        {
            return Err(Error::operation(
                "history format or file changed; check project locally",
            ));
        }
        cancel.check()?;
        Ok(Self {
            connection,
            root: root.to_owned(),
            lock: None,
        })
    }

    pub(crate) fn has_checkout(&self) -> Result<bool> {
        has_checkout(&self.connection)
    }

    pub(crate) fn check_binding(&self, identity: &str) -> Result<()> {
        check_binding(&self.connection, identity)
    }

    pub(crate) fn read_stamp(&self) -> Result<(u64, u64, i64)> {
        let (dev, ino) = stamp(&self.root.join(".kodstar/repository.sqlite"))?;
        let version = self
            .connection
            .pragma_query_value(None, "data_version", |row| row.get(0))?;
        Ok((dev, ino, version))
    }
}

fn has_checkout(connection: &Connection) -> Result<bool> {
    Ok(
        connection.query_row("SELECT EXISTS(SELECT 1 FROM checkout)", [], |row| {
            row.get(0)
        })?,
    )
}

pub(super) fn check_binding(connection: &Connection, expected: &str) -> Result<()> {
    let identity: String =
        connection.query_row("SELECT identity FROM repository", [], |r| r.get(0))?;
    if identity != expected {
        return Err(Error::operation("bound repository changed"));
    }
    if has_checkout(connection)? {
        return Err(Error::operation(
            "recovery_required: finish checkout locally",
        ));
    }
    Ok(())
}
